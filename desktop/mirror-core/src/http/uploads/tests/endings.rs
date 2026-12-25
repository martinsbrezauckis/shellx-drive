//! What becomes of an interrupted upload when something changed meanwhile.

use std::{future::Future, path::Path, pin::Pin};

use super::{drive::OF_SOMEBODY, *};
use crate::{forget_open_uploads, sync_pair_id, MirrorCoordinator, SyncAction, SyncPair};

fn interrupted() -> (Drive, App) {
    let (drive, mut app) = new_file();
    line_down(&drive, Kind::Piece, 3);
    block_on(app.pass()).unwrap_err();
    app.restart();
    drive.log();
    (drive, app)
}

/// "Canceled" is believed at once, "not found" only with the next listing.
#[test]
fn a_session_that_drive_ended_or_forgot_is_begun_anew() {
    for forgotten in [true, false] {
        let (drive, mut app) = interrupted();
        drive.with(|state| {
            if forgotten {
                state.sessions.clear();
            } else {
                state.sessions[0].canceled = true;
            }
        });
        assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
        assert_eq!(count(&drive.log(), Kind::Create), 1);
        assert_eq!(app.unfinished_uploads(), usize::from(forgotten));
        block_on(app.finish(false));
        assert_eq!(drive.log().len(), usize::from(forgotten));
        assert_settled(&drive, &app, 1, "");
    }
}

/// The same for the new version of a file. Its place is never away, so after two
/// answers nobody asks any more.
#[test]
fn a_session_that_drive_forgot_is_not_asked_about_for_ever() {
    let (drive, mut app) = changed_file();
    line_down(&drive, Kind::Piece, 3);
    block_on(app.pass()).unwrap_err();
    drive.with(|state| state.sessions.clear());
    block_on(app.finish(true));
    for _ in 0..2 {
        block_on(app.pass()).unwrap();
    }
    drive.log();
    block_on(app.pass()).unwrap();
    assert_eq!(drive.log(), []);
    assert_settled(&drive, &app, 2, "");
}

#[test]
fn a_session_that_ends_during_the_upload_is_begun_anew_once() {
    let (drive, mut app) = interrupted();
    drive.fate(Kind::Piece, 1, refuses(404, "not_found"));
    drive.fate(Kind::Piece, 4, refuses(404, "not_found"));
    let ended = block_on(app.pass());
    assert!(matches!(ended, Err(DesktopError::ChangedDuringSync)));
    assert_eq!(count(&drive.log(), Kind::Create), 1);
    // Both may only be hidden. The next pass finds them, goes on with one and
    // cancels the other.
    assert_eq!(app.unfinished_uploads(), 2);
    block_on(app.finish(false));
    assert_eq!(count(&drive.log(), Kind::Create), 0);
    assert_settled(&drive, &app, 1, "");
}

/// Under this ID Drive has an upload to another place or of another size. That
/// is not the one that was saved, whatever the file says.
#[test]
fn a_session_for_something_else_is_not_continued() {
    type Change = fn(&mut drive::Session);
    let changes: [Change; 4] = [
        |session| session.name = "other.bin".to_string(),
        |session| session.parent = Some("folder".to_string()),
        |session| session.total += 1,
        |session| session.target = Some(("item".to_string(), 1)),
    ];
    for change in changes {
        let (drive, mut app) = interrupted();
        drive.with(|state| change(&mut state.sessions[0]));
        assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
        drive.with(|state| assert!(state.sessions[0].canceled));
        assert_settled(&drive, &app, 1, "");
    }
}

/// A power failure can take back what the server had, and a restored backup too.
#[test]
fn a_server_that_was_set_back_gets_the_missing_part_again() {
    let (drive, mut app) = interrupted();
    drive.with(|state| state.sessions[0].body.truncate(PIECE_BYTES));
    assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
    let log = drive.log();
    assert_eq!(count(&log, Kind::Piece) + count(&log, Kind::Finish), 5);
    assert_settled(&drive, &app, 1, "");

    // The same between two pieces of one pass.
    let (drive, mut app) = new_file();
    drive.fate(Kind::Piece, 3, Fate::Lost);
    drive.fate(Kind::Ask, 0, Fate::SetBack(PIECE_BYTES));
    assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
    assert_settled(&drive, &app, 1, "");
}

/// The app was killed after Drive made the file and before that was noted.
#[test]
fn a_completed_upload_is_not_sent_again() {
    for new in [true, false] {
        let (drive, mut app) = if new { new_file() } else { changed_file() };
        let revision = if new { 1 } else { 2 };
        drive.fate(Kind::Finish, 0, Fate::AnswerLost);
        for _ in 0..TRIES {
            drive.fate(Kind::Ask, 0, Fate::Lost);
        }
        block_on(app.pass()).unwrap_err();
        app.restart();
        drive.log();
        assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
        let log = drive.log();
        assert_eq!(count(&log, Kind::Create) + count(&log, Kind::Piece), 0);
        assert_settled(&drive, &app, revision, "");
    }
}

/// The same, and the file was edited before the next pass. The version that is
/// in Drive came from here, so this is no conflict.
#[test]
fn an_edit_after_an_unnoticed_finish_is_an_ordinary_change() {
    for new in [true, false] {
        for requests in [0, 1, 2, 3, 4, 5, 6, 8, 12] {
            let (drive, mut app) = if new { new_file() } else { changed_file() };
            let case = format!("{new} {requests}");
            drive.fate(Kind::Finish, 0, Fate::RunsFor(requests));
            for _ in 0..TRIES {
                drive.fate(Kind::Ask, 0, Fate::Lost);
            }
            let broken = block_on(app.pass()).unwrap_err();
            // On a machine that stands still for seconds an earlier request can
            // fail. Drive never had that version then, and the number below is another.
            let finished = count(&drive.log(), Kind::Finish);
            assert_eq!(finished, 1, "{case}: {broken:?}");
            app.put(NAME, body(3 * PIECE_BYTES, 9));
            block_on(app.finish(true));
            assert_settled(&drive, &app, if new { 2 } else { 3 }, &case);
            let state = app.coordinator.snapshot();
            assert_eq!(state.last_error, None, "{case}");
        }
    }
}

/// The same while Drive is in trouble. Nobody is asked about a conflict that is
/// none; the pass ends until Drive can tell what became of the upload.
#[test]
fn an_edit_is_no_conflict_when_drive_cannot_tell_yet() {
    for kind in [Kind::Cancel, Kind::Result] {
        for fate in [refuses(503, "maintenance"), Fate::Lost] {
            let (drive, mut app) = new_file();
            drive.fate(Kind::Finish, 0, Fate::AnswerLost);
            for _ in 0..TRIES {
                drive.fate(Kind::Ask, 0, Fate::Lost);
            }
            block_on(app.pass()).unwrap_err();
            app.put(NAME, body(3 * PIECE_BYTES, 9));
            for _ in 0..TRIES {
                drive.fate(kind, 0, fate.clone());
            }
            let ended = block_on(app.pass());
            assert!(ended.is_err(), "{kind:?} {fate:?}: {ended:?}");
            block_on(app.finish(true));
            assert_settled(&drive, &app, 2, "");
        }
    }
}

/// Somebody else worked with the finished file before this app heard of it.
#[test]
fn a_finished_file_that_changed_since_is_planned_anew() {
    let (drive, mut app) = new_file();
    drive.fate(Kind::Finish, 0, Fate::AnswerLost);
    drive.fate(Kind::Ask, 0, Fate::Renamed("plan.bin"));
    let ended = block_on(app.pass());
    assert!(matches!(ended, Err(DesktopError::ChangedDuringSync)));
    assert_eq!(app.unfinished_uploads(), 0);
    assert_eq!(count(&drive.log(), Kind::Create), 1);
}

/// Drive refuses the last piece as if one were still at work, but none is. The
/// pass does not wait for that.
#[test]
fn a_real_conflict_does_not_hold_the_pass() {
    let (drive, mut app) = new_file();
    for _ in 0..TRIES {
        drive.fate(Kind::Finish, 0, refuses(409, "conflict"));
    }
    let ended = block_on(app.pass());
    assert!(matches!(ended, Err(DesktopError::ChangedDuringSync)));
    assert_eq!(count(&drive.log(), Kind::Finish), TRIES as usize);
    assert_eq!(drive.open_sessions(), 0);
    block_on(app.finish(false));
    assert_settled(&drive, &app, 1, "");
}

/// Drive needs longer than any pass waits. It is asked with little requests, the
/// last piece does not go up again and again.
#[test]
fn a_finish_that_takes_very_long_ends_the_pass_and_nothing_else() {
    let (drive, mut app) = new_file();
    drive.fate(Kind::Finish, 0, Fate::RunsFor(100_000));
    let ended = block_on(app.pass());
    let busy = matches!(ended, Err(DesktopError::Server { status: 503, .. }));
    assert!(busy, "{ended:?}");
    assert!(app.saved_uploads().exists());
    let log = drive.log();
    assert_eq!(
        (count(&log, Kind::Create), count(&log, Kind::Finish)),
        (1, 1)
    );
    drive.with(|state| state.end_running(3));
    block_on(app.finish(true));
    assert_eq!(count(&drive.log(), Kind::Create), 0);
    assert_settled(&drive, &app, 1, "");
}

/// Remove server, a new sign-in and a change of the folder ask the pass to stop.
/// It hears that between pieces and while it waits.
#[test]
fn a_request_to_stop_is_heard_while_waiting() {
    for waiting in [true, false] {
        let (drive, mut app) = new_file();
        if waiting {
            drive.fate(Kind::Finish, 0, Fate::RunsFor(100_000));
        }
        let coordinator = app.coordinator.clone();
        let (tell, told) = std::sync::mpsc::channel();
        let ask = move || {
            let request = coordinator.request_disconnect().unwrap();
            tell.send(request).unwrap();
        };
        let kind = if waiting { Kind::Probe } else { Kind::Piece };
        drive.with(|state| state.meanwhile = Some((kind, 1, Box::new(ask))));
        let person = std::thread::spawn(move || {
            let request = told.recv().unwrap();
            while !request.is_ready().unwrap() {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let ended = block_on(app.pass());
        let stopped = matches!(ended, Err(DesktopError::SyncCancelledForDisconnect));
        assert!(stopped, "{waiting}: {ended:?} after {:?}", drive.log());
        person.join().unwrap();
        assert!(
            app.saved_uploads().exists(),
            "a new sign-in goes on with it"
        );
    }
}

/// Also in the middle of one pause, which takes seconds outside of tests.
#[test]
fn a_request_to_stop_ends_a_pause() {
    let (_drive, app) = new_file();
    let run = app.coordinator.begin_run().unwrap();
    let coordinator = app.coordinator.clone();
    let began = Instant::now();
    let person = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        coordinator.request_disconnect().unwrap()
    });
    let ended = block_on(wait(Duration::from_secs(60), &run.current_upload()));
    assert!(matches!(
        ended,
        Err(DesktopError::SyncCancelledForDisconnect)
    ));
    assert!(began.elapsed() < Duration::from_secs(20));
    drop(person.join().unwrap());
}

#[test]
fn a_session_ended_by_the_server_keeps_the_upload_for_the_next_sign_in() {
    let (drive, mut app) = interrupted();
    drive.fate(Kind::Piece, 0, refuses(401, "unauthenticated"));
    let ended = block_on(app.pass());
    assert!(matches!(
        ended,
        Err(DesktopError::Server { status: 401, .. })
    ));
    assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
    assert_eq!(count(&drive.log(), Kind::Create), 0);
    assert_settled(&drive, &app, 1, "");
}

/// Only what Drive itself says in its own form ends a saved upload.
#[test]
fn an_unknown_answer_keeps_the_saved_upload() {
    let page = json!("<html>not found</html>");
    for (status, answer) in [
        (404, page.clone()),
        (403, page.clone()),
        (400, page),
        (418, json!({"error": "not_found", "message": ""})),
        (302, json!(null)),
        (200, json!({"something": "else"})),
    ] {
        for kind in [Kind::Ask, Kind::Piece, Kind::Finish, Kind::Cancel] {
            let (drive, mut app) = interrupted();
            let before = std::fs::read(app.saved_uploads()).unwrap();
            if kind == Kind::Cancel {
                // Nobody needs it any more.
                app.files.clear();
            }
            let case = format!("{kind:?} {status}");
            if (kind, status) == (Kind::Piece, 200) {
                // Not believed either: Drive is asked when the next piece is refused.
                continue;
            }
            drive.fate(kind, 0, Fate::Says(status, answer.clone()));
            let ended = block_on(app.pass());
            assert_eq!(ended.is_err(), kind != Kind::Cancel, "{case}: {ended:?}");
            let after = std::fs::read(app.saved_uploads()).unwrap();
            assert!(before == after, "{case}");
            assert_eq!(count(&drive.log(), Kind::Create), 0, "{case}");
        }
    }
}

/// Every upload to this workspace gets the same answer, so it has a kind of its
/// own and a text that says what to do.
#[test]
fn a_full_workspace_is_told_by_its_own_error() {
    let full = Fate::Says(400, json!({"error": "validation_error", "message": FULL}));
    for kind in [Kind::Create, Kind::Piece, Kind::Finish] {
        let (drive, mut app) = new_file();
        drive.fate(kind, 0, full.clone());
        let error = block_on(app.pass()).unwrap_err();
        assert!(matches!(error, DesktopError::StorageLimitReached));
        assert!(error.to_string().contains("storage limit"));
        assert_eq!(drive.open_sessions(), 0, "{kind:?}");
        block_on(app.finish(false));
        assert_settled(&drive, &app, 1, &format!("{kind:?}"));
    }
    // Other refusals with that status are not taken for it.
    let (drive, mut app) = new_file();
    drive.fate(Kind::Create, 0, refuses(400, "validation_error"));
    let error = block_on(app.pass()).unwrap_err();
    assert!(matches!(error, DesktopError::Server { status: 400, .. }));
}

/// Another location of this connection goes on with its upload in its own turn.
/// One that is no longer configured never has a turn.
#[test]
fn only_the_uploads_of_this_location_and_of_none_are_cancelled() {
    for configured in [true, false] {
        let (drive, mut app) = interrupted();
        let own = app.coordinator.snapshot().pair.unwrap();
        let other = SyncPair {
            workspace_id: "other workspace".to_string(),
            local_root: app.data.path().join("Other"),
            ..own.clone()
        };
        let text = std::fs::read_to_string(app.saved_uploads()).unwrap();
        let text = text.replace(&sync_pair_id(&own), &sync_pair_id(&other));
        std::fs::write(app.saved_uploads(), text).unwrap();
        if configured {
            let mut state = app.coordinator.snapshot();
            state.configure_pair(other).unwrap();
            state.activate_pair(&sync_pair_id(&own)).unwrap();
            app.coordinator = MirrorCoordinator::new(state);
        }
        app.files.clear();
        let foreign = drive.foreign_session();
        assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
        assert_eq!(drive.open_sessions(), if configured { 2 } else { 1 });
        assert_eq!(app.saved_uploads().exists(), configured);
        drive.assert_untouched(&foreign);
    }
}

#[test]
fn remove_server_cancels_what_this_app_began_and_nothing_else() {
    let (drive, app) = interrupted();
    let foreign = drive.foreign_session();
    let pair = app.coordinator.snapshot().pair.unwrap();
    let cancel = |app: &App| {
        let client = app.client();
        let store = app.store();
        block_on(async {
            let all = client.cancel_open_uploads(&app.token, &store, &pair);
            all.await;
        });
    };
    cancel(&app);
    assert_eq!(drive.open_sessions(), 1);
    assert_eq!(app.unfinished_uploads(), 0);
    drive.assert_untouched(&foreign);

    // A server that does not answer holds nobody up.
    let (_drive, mut app) = interrupted();
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    app.url = format!("http://{}/", silent.local_addr().unwrap());
    let began = Instant::now();
    cancel(&app);
    assert!(began.elapsed() < CANCEL_ALL * 10);
    assert!(app.saved_uploads().exists());
    forget_open_uploads(&app.store()).unwrap();
    assert_eq!(app.unfinished_uploads(), 0);
}

/// What comes from the server or from the disk does not get into an address
/// unless it has the exact form of an ID.
#[test]
fn an_id_of_another_form_is_never_used() {
    for id in [
        "../files/01900000-0000-7000-8000-000000000001",
        "01900000-0000-7000-8000-00000000000A",
        "01900000-0000-7000-8000-000000000001/cancel",
        "",
    ] {
        let (drive, mut app) = new_file();
        let answer = json!({"session": {"id": id}});
        drive.fate(Kind::Create, 0, Fate::Says(201, answer));
        block_on(app.pass()).unwrap_err();
        assert_eq!(drive.log().len(), 1, "only the first request");
        assert_eq!(app.unfinished_uploads(), 0);
    }
}

/// The desktops run a pass on whatever thread is free.
#[test]
fn a_pass_with_uploads_may_change_threads() {
    fn moves<T: Send>(work: T) {
        drop(work);
    }
    let (_drive, app) = new_file();
    let client = app.client();
    let mut run = app.coordinator.begin_run().unwrap();
    let (mut remote, local) = (Vec::new(), app.local());
    moves(run.plan_and_settle(&client, "token", &mut remote, &local, || app.listing()));
    let file = tempfile::tempfile().unwrap();
    let look = || -> Pin<Box<dyn Future<Output = crate::Result<()>> + Send + '_>> {
        Box::pin(async { run.ensure_not_cancelled() })
    };
    let current = run.current_upload().looking_again(&look);
    moves(client.send_new_file("token", WORKSPACE, None, NAME, &file, 0, &current));
    moves(client.send_replacement("token", "file", 1, &file, 0, &current));
}

/// The app's own folder gives everything to read, but nothing can be saved there.
#[cfg(unix)]
fn while_nothing_is_saved<T>(app: &App, work: impl FnOnce() -> T) -> T {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |mode| {
        let rights = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(app.data.path(), rights).unwrap();
    };
    mode(0o500);
    let done = work();
    mode(0o700);
    done
}

/// Another program has the list open and lets others only read it.
#[cfg(windows)]
fn while_nothing_is_saved<T>(app: &App, work: impl FnOnce() -> T) -> T {
    std::fs::write(app.saved_uploads(), "{}").unwrap();
    let _held = crate::state::saved_file_tests::hold(&app.saved_uploads(), 1);
    work()
}

/// An upload that cannot be saved could not be found again after a break. It does
/// not begin: no byte is sent, and its session does not stay. The error is one of
/// the app and not of the file, which nothing is wrong with.
#[test]
fn an_upload_that_cannot_be_saved_does_not_begin() {
    for (size, readable) in [(1000, true), (3 * PIECE_BYTES, true), (1000, false)] {
        let (drive, mut app) = new_file();
        app.put(NAME, body(size, 1));
        let action = SyncAction::UploadNew {
            relative_path: NAME.into(),
            is_directory: false,
            local: app.local().entries[0].clone(),
        };
        let mut run = app.coordinator.begin_run().unwrap();
        run.save_progress_in(&app.store());
        assert!(run.begin_item(&action).unwrap());
        let send = || {
            let file = std::io::Cursor::new(app.body(NAME).to_vec());
            block_on(app.client().send_new_file(
                "token",
                WORKSPACE,
                None,
                NAME,
                file,
                size as u64,
                &run.current_upload(),
            ))
        };
        let sent = if readable {
            while_nothing_is_saved(&app, send)
        } else {
            std::fs::create_dir(app.saved_uploads()).unwrap();
            send()
        };
        let own = matches!(sent, Err(DesktopError::AppDataNotSaved(_)));
        assert!(own, "{size} {readable}: {sent:?}");
        let log = drive.log();
        assert_eq!(count(&log, Kind::Piece) + count(&log, Kind::Finish), 0);
        assert_eq!(count(&log, Kind::Create), usize::from(readable));
        assert_eq!(drive.open_sessions(), 0);
    }
}

/// While its item is in the trash, Drive does not let anybody at a session. It is
/// not over: its size stays reserved, and a replacement that is almost as large
/// as the free space has no room a second time. When the item is back, the app
/// frees the space, for which it has to remember the session.
#[test]
fn a_session_hidden_by_the_trash_is_cancelled_when_its_place_is_back() {
    for in_folder in [false, true] {
        let (drive, mut app) = changed_file();
        let mut trashed = NAME;
        let mut revision = 4;
        if in_folder {
            app.folder = Some("films".into());
            block_on(app.finish(false));
            app.put("films/party.bin", body(3 * PIECE_BYTES, 3));
            trashed = "films";
            revision = 2;
        }
        let used = drive.with(|state| {
            state
                .files
                .iter()
                .map(|file| file.body.len())
                .sum::<usize>()
        });
        let size = if in_folder {
            3 * PIECE_BYTES
        } else {
            5 * PIECE_BYTES + 1000
        };
        drive.with(|state| state.limit = Some(used + size + 100));
        drive.fate(Kind::Piece, 1, Fate::Trashed);
        let ended = block_on(app.pass());
        drive.log();
        assert!(matches!(
            ended,
            Err(DesktopError::Server { status: 404, .. })
        ));
        // Everything was trashed; what this is not about comes back.
        drive.with(|state| {
            let others = state.files.iter().filter(|file| file.name != trashed);
            let others = others.map(|file| file.name.clone());
            for name in others.collect::<Vec<_>>() {
                state.trash(&name, false);
            }
        });
        for _ in 0..4 {
            app.restart();
            let ended = block_on(app.pass());
            assert!(!matches!(ended, Ok(Pass::Complete)), "{ended:?}");
            assert_eq!(app.unfinished_uploads(), 1);
            // Nothing is asked about the session.
            let log = drive.log();
            assert_eq!(count(&log, Kind::Create), log.len(), "{log:?}");
        }
        drive.with(|state| state.trash(trashed, false));
        let ended = block_on(app.pass());
        assert!(matches!(ended, Ok(Pass::Complete)), "{ended:?}");
        assert_eq!(drive.open_sessions(), 0);
        assert_eq!(app.unfinished_uploads(), 0);
        let live = drive.with(|state| state.files.clone());
        assert!(live.iter().all(|file| !file.trashed));
        let changed = live.iter().find(|file| file.name == NAME).unwrap();
        assert!(changed.body == app.body(NAME));
        assert!(in_folder || changed.revision == revision, "{changed:?}");
    }
}

/// A hidden session is over a day later at the latest, whatever the clock says. It
/// does not stand in the way of a new file with the same name.
#[test]
fn a_hidden_session_blocks_nothing_and_is_forgotten_after_a_day() {
    for (hours, kept) in [(0, true), (24, true), (26, false), (-26, false)] {
        let (drive, mut app) = changed_file();
        drive.fate(Kind::Piece, 2, Fate::Trashed);
        block_on(app.pass()).unwrap_err();
        block_on(app.pass()).unwrap();
        let text = std::fs::read(app.saved_uploads()).unwrap();
        let mut saved: serde_json::Value = serde_json::from_slice(&text).unwrap();
        let hidden = saved["uploads"][0].clone();
        assert!(hidden["stage"]["hidden"]["since"].is_string(), "{hidden}");
        let since = chrono::Utc::now() - chrono::TimeDelta::hours(hours);
        saved["uploads"][0]["stage"]["hidden"]["since"] = json!(since);
        std::fs::write(app.saved_uploads(), saved.to_string()).unwrap();
        // The person keeps the file here, which makes it a new one.
        let mut state = app.coordinator.snapshot();
        state.baseline.clear();
        app.coordinator = MirrorCoordinator::new(state);
        drive.log();
        let ended = block_on(app.pass());
        assert!(matches!(ended, Ok(Pass::Complete)), "{hours}: {ended:?}");
        let session = hidden["session"].as_str().unwrap();
        let log = drive.log();
        assert!(log.iter().all(|(_, path)| !path.contains(session)));
        assert_eq!(app.unfinished_uploads(), usize::from(kept), "{hours}");
        let live = drive.with(|state| state.files.iter().filter(|file| !file.trashed).count());
        assert_eq!(live, 1);
    }
}

/// The item goes to the trash after the pass has listed it and before the app
/// asks how far its upload got. The answer is no proof that the session is over.
#[test]
fn an_answer_that_is_newer_than_the_listing_forgets_nothing() {
    let (drive, mut app) = changed_file();
    line_down(&drive, Kind::Piece, 2);
    block_on(app.pass()).unwrap_err();
    drive.fate(Kind::Ask, 0, Fate::Trashed);
    let ended = block_on(app.pass());
    let gone = matches!(ended, Err(DesktopError::Server { status: 404, .. }));
    assert!(gone, "{ended:?}");
    assert_eq!(app.unfinished_uploads(), 1);
    drive.with(|state| state.trash(NAME, false));
    block_on(app.finish(true));
    assert_settled(&drive, &app, 4, "");
}

/// The same moment, but the person has edited the file again, so the app wants to
/// cancel the old upload. It must try once more when the item is back, or the new
/// content has no room. That can happen more than once.
#[test]
fn a_cancellation_that_finds_nothing_is_repeated_after_a_newer_listing() {
    let (drive, mut app) = changed_file();
    let size = 5 * PIECE_BYTES + 1000;
    line_down(&drive, Kind::Piece, 2);
    block_on(app.pass()).unwrap_err();
    drive.with(|state| state.limit = Some(state.files[0].body.len() + size + 100));
    app.put(NAME, body(size, 9));
    for _ in 0..2 {
        drive.fate(Kind::Cancel, 0, Fate::Trashed);
        let ended = block_on(app.pass());
        let gone = matches!(ended, Err(DesktopError::Server { status: 404, .. }));
        assert!(gone, "{ended:?}");
        drive.with(|state| state.trash(NAME, false));
        app.restart();
    }
    let ended = block_on(app.pass());
    assert!(matches!(ended, Ok(Pass::Complete)), "{ended:?}");
    assert_settled(&drive, &app, 6, "");
}

/// Drive has answered the last piece, and the app is killed before that is saved.
/// The person edits the file before the next start. What is in Drive came from
/// here, so nobody is asked about a conflict.
#[test]
fn an_edit_after_a_kill_behind_the_last_answer_is_no_conflict() {
    for new in [true, false] {
        for size in [1000, 2 * PIECE_BYTES] {
            for edited in [false, true] {
                let (drive, mut app) = if new { new_file() } else { changed_file() };
                app.put(NAME, body(size, 5));
                app.killed_after = Some(1);
                block_on(app.pass()).unwrap_err();
                app.restart();
                if edited {
                    app.put(NAME, body(size, 6));
                }
                block_on(app.finish(true));
                let revision = if new { 1 } else { 2 } + i64::from(edited);
                assert_settled(&drive, &app, revision, &format!("{new} {size} {edited}"));
                // The pass after that has nothing left to ask.
                drive.log();
                block_on(app.finish(true));
                assert_eq!(drive.log(), []);
                assert!(!app.saved_uploads().exists());
            }
        }
    }
}

/// The same kill, and by the next start Drive has changed that file. It came from here, so
/// that is a change of Drive like any other: nobody is asked whose file this is, and a new
/// one that was deleted in Drive does not go up again.
#[test]
fn what_drive_changed_after_a_kill_behind_the_last_answer_is_no_conflict() {
    for new in [true, false] {
        for (edited, trashed) in [(true, false), (false, true), (true, true)] {
            // Drive lets nobody at a session whose item is in the trash.
            if trashed && !new {
                continue;
            }
            let told = format!("new {new}, edited {edited}, trashed {trashed}");
            let (drive, mut app) = if new { new_file() } else { changed_file() };
            app.killed_after = Some(1);
            block_on(app.pass()).unwrap_err();
            app.restart();
            let mine = app.local().entries[0].content_hash.clone();
            drive.with(|state| {
                let file = &mut state.files[0];
                assert_eq!(Some(&file.hash), mine.as_ref(), "{told}");
                if edited {
                    file.body = body(1000, 9);
                    file.hash = super::drive::hash(&file.body);
                    file.revision += 1;
                }
                if trashed {
                    state.trash(NAME, true);
                }
            });
            let mut files = drive.with(|state| state.files.clone());
            let ended = block_on(app.pass());
            let state = app.coordinator.snapshot();
            let asked = state.reviews.iter().map(|review| review.kind.clone());
            let asked = asked.collect::<Vec<_>>();
            if trashed {
                assert_eq!(
                    asked,
                    [crate::ReviewKind::RemoteDeletion],
                    "{told}: {ended:?}"
                );
            } else {
                // Nothing downloads in these tests.
                assert_eq!(asked, [], "{told}");
                let text = format!("{ended:?}");
                assert!(text.contains("unexpected Download"), "{told}: {text}");
                files[0].trashed = false;
            }
            let after = drive.with(|state| state.files.clone());
            let row = |files: &[super::drive::File]| {
                let rows = files.iter().map(|file| (file.name.clone(), file.revision));
                rows.collect::<Vec<_>>()
            };
            assert_eq!(row(&after), row(&files), "{told}");
        }
    }
}

/// Somebody makes a file of the same name right before the last piece arrives. No look
/// before it can see that, and Drive must not put this file beside the other one, under
/// a name that nobody chose. With a small file that is a matter of a second, and asking
/// Drive for it is too expensive, see `LONG_UPLOAD`: then both are there.
#[test]
fn a_name_that_is_taken_at_the_last_moment_loses_nothing() {
    for (size, is_long) in [(1000, false), (PIECE_BYTES, false), (3 * PIECE_BYTES, true)] {
        let (drive, mut app) = new_file();
        let mine = body(size, 1);
        app.put(NAME, mine.clone());
        drive.fate(Kind::Finish, 0, Fate::NameTaken);
        let ended = block_on(app.pass());
        if is_long {
            let changed = matches!(ended, Err(DesktopError::ChangedDuringSync));
            assert!(changed, "{size}: {ended:?}");
            // Now the plan sees both, and nothing of this one holds space in Drive.
            let next = block_on(app.pass());
            assert!(matches!(next, Ok(Pass::Question(_))), "{size}: {next:?}");
        }
        assert_eq!(drive.open_sessions(), 0, "{size}");
        drive.with(|state| {
            let files = state.files.iter().map(|file| (&*file.name, &*file.body));
            let files = files.collect::<Vec<_>>();
            let beside = NAME.replacen('.', " (copy).", 1);
            let expected = match is_long {
                true => vec![(NAME, OF_SOMEBODY)],
                false => vec![(NAME, OF_SOMEBODY), (&*beside, &*mine)],
            };
            assert!(files == expected, "{size}: {} files", files.len());
        });
    }
}

/// A new version is in Drive, and the app was killed before it had saved that. Only
/// its list of uploads knows it.
fn killed_after_an_upload() -> (Drive, App) {
    let (drive, mut app) = changed_file();
    app.killed_after = Some(1);
    block_on(app.pass()).unwrap_err();
    app.restart();
    (drive, app)
}

/// Another program holds the list, for example, and the person has edited the file.
/// Without the list it would look changed on both sides. Nobody is asked from half
/// the knowledge.
#[test]
fn nothing_is_planned_while_the_list_of_uploads_cannot_be_read() {
    let (drive, mut app) = killed_after_an_upload();
    app.put(NAME, body(1000, 6));
    let (list, aside) = (
        app.saved_uploads(),
        app.saved_uploads().with_extension("aside"),
    );
    std::fs::rename(&list, &aside).unwrap();
    std::fs::create_dir(&list).unwrap();
    drive.log();
    for _ in 0..2 {
        app.restart();
        let ended = block_on(app.pass());
        let unread = matches!(ended, Err(DesktopError::AppDataNotSaved(_)));
        assert!(unread, "{ended:?}");
        assert!(app.coordinator.snapshot().reviews.is_empty());
    }
    assert_eq!(drive.log(), []);
    std::fs::remove_dir(&list).unwrap();
    std::fs::rename(&aside, &list).unwrap();
    block_on(app.finish(true));
    assert_settled(&drive, &app, 3, "");
}

/// The next pass finds both sides equal and is killed too, before that is saved. The
/// list still has to know the upload when the person edits the file then.
#[test]
fn a_finished_upload_stays_in_the_list_until_the_state_is_saved() {
    let (drive, mut app) = killed_after_an_upload();
    app.killed_after = Some(0);
    block_on(app.pass()).unwrap();
    app.put(NAME, body(1000, 6));
    block_on(app.finish(true));
    assert_settled(&drive, &app, 3, "");
}

/// The app was killed before it had saved the new folder around a file that is up. The
/// file cannot be noted before its folder, and it is not always the next plan that knows
/// the folder: the person has renamed it since, or it was one that somebody deleted in
/// Drive. That is no reason to begin each pass again for ever.
#[test]
fn a_file_in_a_folder_that_nobody_knows_yet_does_not_stop_the_location() {
    for deleted_there in [false, true] {
        let (drive, mut app) = new_file();
        app.folder = deleted_there.then(|| "films".into());
        block_on(app.finish(false));
        drive.with(|state| {
            let films = state.files.iter_mut().filter(|file| file.name == "films");
            films.for_each(|file| file.trashed = true);
        });
        app.folder = Some("kept".into());
        app.put("kept/party.bin", body(3 * PIECE_BYTES, 3));
        let state = app.data.path().join("state.json");
        let before = std::fs::read(&state).unwrap();
        app.killed_after = Some(1);
        block_on(app.pass()).unwrap_err();
        std::fs::write(&state, before).unwrap();
        if !deleted_there {
            app.folder = Some("renamed".into());
            let party = app.files.remove(Path::new("kept/party.bin")).unwrap();
            app.files.insert("renamed/party.bin".into(), party);
        }
        app.put("more.bin", body(1000, 5));
        for _ in 0..3 {
            app.restart();
            let mut run = app.coordinator.begin_run().unwrap();
            run.save_progress_in(&app.store());
            let (client, local) = (app.client(), app.local());
            let mut listing = block_on(app.listing()).unwrap();
            let again = || app.listing();
            let plan = run.plan_and_settle(&client, &app.token, &mut listing, &local, again);
            let plan = block_on(plan).unwrap();
            let goes_up = |name: &str| {
                let mut actions = plan.actions.iter();
                actions.any(|action| {
                    matches!(action, SyncAction::UploadNew { .. })
                        && action.item() == Path::new(name)
                })
            };
            assert!(goes_up("more.bin"), "{:?}", plan.actions);
            assert_eq!(goes_up("renamed/party.bin"), !deleted_there);
            assert!(!goes_up("kept/party.bin"), "Drive has it");
        }
    }
}

/// Two uploads that nobody here has heard of. One is found finished, so the plan is made
/// anew. The other one is still at work in Drive and ends at any moment of that, and its
/// file has another name here by now. No plan may know that file and miss it in the
/// listing, or it goes up a second time.
#[test]
fn an_upload_that_ends_while_another_is_settled_is_in_the_listing_of_the_plan() {
    for requests in 0..12 {
        let (drive, mut app) = new_file();
        drive.fate(Kind::Finish, 0, Fate::RunsFor(10_000));
        block_on(app.pass()).unwrap_err();
        // Its turn comes before the one that is still at work.
        app.put("first.bin", body(1000, 1));
        app.killed_after = Some(1);
        block_on(app.pass()).unwrap_err();
        app.restart();
        app.put("first.bin", body(1000, 2));
        let film = app.files.remove(Path::new(NAME)).unwrap();
        app.files.insert("renamed.bin".into(), film);
        drive.with(|state| state.end_running(requests));
        let mut run = app.coordinator.begin_run().unwrap();
        run.save_progress_in(&app.store());
        let (client, local) = (app.client(), app.local());
        let mut listing = block_on(app.listing()).unwrap();
        let plan = run.plan_and_settle(&client, &app.token, &mut listing, &local, || app.listing());
        let plan = block_on(plan).unwrap();
        // The list of uploads says which files the app has heard of.
        let saved = std::fs::read(app.saved_uploads()).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        for upload in saved["uploads"].as_array().unwrap() {
            let Some(file) = upload["stage"]["done"].as_str() else {
                continue;
            };
            let listed = listing.iter().any(|row| row.id == file);
            assert!(listed, "after {requests} requests: {:?}", plan.actions);
        }
        let mut actions = plan.actions.iter();
        let moves = actions.any(|action| matches!(action, SyncAction::MoveRemote { .. }));
        assert!(moves, "after {requests} requests: {:?}", plan.actions);
    }
}

/// The app is killed around the last piece of a new file, and the person renames the file
/// before the next start. That is a rename, wherever the app was: `saves` says how many
/// of its saves it still did, and Drive may still be at work with the last piece.
#[test]
fn a_file_that_is_renamed_after_a_kill_around_the_last_piece_is_a_rename() {
    let name = "renamed.bin";
    for requests in [0, 1, 2, 3, 5, 9, 30] {
        for saves in 0..4 {
            let case = format!("{saves} saves, at work for {requests} requests");
            let (drive, mut app) = new_file();
            let state = app.data.path().join("state.json");
            let before = std::fs::read(&state).unwrap();
            drive.fate(Kind::Finish, 0, Fate::RunsFor(10_000));
            block_on(app.pass()).unwrap_err();
            let begun = std::fs::read(app.saved_uploads()).unwrap();
            if saves > 0 {
                // It has heard the answer. These are the lists and states of that pass.
                drive.with(|state| state.end_running(0));
                app.restart();
                block_on(app.finish(false));
            } else {
                drive.with(|state| state.end_running(requests));
            }
            if saves == 1 {
                // Only the list of uploads was saved.
                std::fs::write(&state, &before).unwrap();
            }
            if saves == 0 {
                std::fs::write(app.saved_uploads(), &begun).unwrap();
                std::fs::write(&state, &before).unwrap();
            }
            if saves == 3 {
                // A later pass has cleared the list.
                block_on(app.pass()).unwrap();
            }
            app.restart();
            let film = app.files.remove(Path::new(NAME)).unwrap();
            app.files.insert(name.into(), film);
            let mut run = app.coordinator.begin_run().unwrap();
            run.save_progress_in(&app.store());
            let (client, local) = (app.client(), app.local());
            let mut listing = block_on(app.listing()).unwrap();
            let plan =
                run.plan_and_settle(&client, &app.token, &mut listing, &local, || app.listing());
            let plan = block_on(plan).unwrap();
            let renames = |action: &SyncAction| {
                matches!(action, SyncAction::MoveRemote { from, to, .. }
                    if from == Path::new(NAME) && to == Path::new(name))
            };
            let [action] = &plan.actions[..] else {
                panic!("{case}: {:?}", plan.actions);
            };
            assert!(renames(action), "{case}: {action:?}");
            assert_eq!(plan.reviews, [], "{case}");
        }
    }
}

/// Drive gives every request some minutes. While it takes them, this location waits, as
/// it does when the line is down.
#[test]
fn nothing_is_planned_while_drive_is_at_work_with_an_upload_that_nobody_needs() {
    let (drive, mut app) = new_file();
    drive.fate(Kind::Finish, 0, Fate::RunsFor(100_000));
    block_on(app.pass()).unwrap_err();
    let film = app.files.remove(Path::new(NAME)).unwrap();
    app.files.insert("renamed.bin".into(), film);
    app.restart();
    let ended = block_on(app.pass());
    let waits = matches!(ended, Err(DesktopError::Server { status: 503, .. }));
    assert!(waits, "{ended:?}");
    assert_eq!(count(&drive.log(), Kind::Create), 1, "only the first one");
}
