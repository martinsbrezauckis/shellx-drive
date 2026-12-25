//! The item of an unfinished upload waits: another program has it open, or a
//! person has to answer something first.

use std::sync::atomic::Ordering;

use super::{app::Pass, drive::Fate, *};
use crate::{MirrorCoordinator, SyncRoot, SyncRootKind, SyncRootRole};

/// A backup program holds the file for a moment. That is no reason to begin a
/// large upload again.
#[test]
fn an_upload_goes_on_after_its_file_was_open_elsewhere() {
    for changed in [false, true] {
        let (drive, mut app) = if changed { changed_file() } else { new_file() };
        line_down(&drive, Kind::Piece, 3);
        block_on(app.pass()).unwrap_err();
        drive.log();
        app.open.push(NAME.into());
        for _ in 0..3 {
            app.restart();
            block_on(app.pass()).unwrap();
        }
        assert_eq!(drive.log(), [], "nothing is asked meanwhile");
        assert_eq!(app.unfinished_uploads(), 1);
        app.open.clear();
        block_on(app.finish(true));
        let log = drive.log();
        assert_eq!(count(&log, Kind::Create), 0);
        // Three of six pieces were there.
        assert_eq!(count(&log, Kind::Piece) + count(&log, Kind::Finish), 3);
        assert_settled(&drive, &app, 1 + i64::from(changed), "");
    }
}

/// The owner lets this person only look for a while. Drive then refuses everything
/// about the upload, also to cancel it.
#[test]
fn an_upload_goes_on_when_the_right_to_write_is_back() {
    let (drive, mut app) = changed_file();
    line_down(&drive, Kind::Piece, 3);
    block_on(app.pass()).unwrap_err();
    drive.log();
    for role in [SyncRootRole::Viewer, SyncRootRole::Editor] {
        let mut state = app.coordinator.snapshot();
        let pair = state.pair.clone().unwrap();
        let root = SyncRoot {
            id: "workspace:1".to_string(),
            kind: SyncRootKind::Workspace,
            workspace_id: pair.workspace_id.clone(),
            root_file_id: None,
            grant_id: None,
            owner_label: "owner".to_string(),
            role,
            access_generation: 1,
            expires_at: None,
            label: "Workspace".to_string(),
        };
        state.record_sync_root(&pair, root).unwrap();
        app.coordinator = MirrorCoordinator::new(state);
        if role == SyncRootRole::Viewer {
            let asked = block_on(app.pass());
            assert!(matches!(asked, Ok(Pass::Question(_))), "{asked:?}");
            assert_eq!(drive.log(), []);
            assert_eq!(app.unfinished_uploads(), 1);
        }
    }
    block_on(app.finish(false));
    let log = drive.log();
    assert_eq!(count(&log, Kind::Piece) + count(&log, Kind::Finish), 3);
    assert_settled(&drive, &app, 2, "");
}

/// Meanwhile somebody edits it in Drive. The old upload cannot end there any more,
/// so it gives its space back at once.
#[test]
fn an_upload_that_drive_has_overtaken_does_not_wait() {
    let (drive, mut app) = changed_file();
    line_down(&drive, Kind::Piece, 3);
    block_on(app.pass()).unwrap_err();
    app.open.push(NAME.into());
    drive.with(|state| state.files[0].revision += 1);
    block_on(app.pass()).unwrap();
    assert_eq!(drive.open_sessions(), 0);
    assert_eq!(app.unfinished_uploads(), 0);
}

/// Drive has completed the upload, but nobody here has heard of it. The file is
/// edited and still open. What is in Drive came from here, so nobody is asked
/// about a conflict afterwards.
#[test]
fn a_finished_upload_is_recorded_while_its_file_is_open() {
    let (drive, mut app) = new_file();
    drive.fate(Kind::Finish, 0, Fate::AnswerLost);
    for _ in 0..TRIES {
        drive.fate(Kind::Ask, 0, Fate::Lost);
    }
    block_on(app.pass()).unwrap_err();
    app.put(NAME, body(5 * PIECE_BYTES + 1000, 4));
    app.open.push(NAME.into());
    let first = block_on(app.pass());
    // The open file waits, everything else is done.
    assert!(matches!(first, Ok(Pass::Complete)), "{first:?}");
    let state = app.coordinator.snapshot();
    let mut saved = state.baseline.values();
    assert!(saved.any(|saved| saved.relative_path.ends_with(NAME)));
    app.open.clear();
    let ended = block_on(app.pass());
    assert!(!matches!(ended, Ok(Pass::Question(_))), "{ended:?}");
    block_on(app.finish(false));
    assert_settled(&drive, &app, 2, "");
}

/// Hours can pass between the first piece and the last one, and only the last one
/// changes something in Drive. When its place is not the planned one any more, it
/// is not sent, and what was sent is not lost.
#[test]
fn the_place_is_looked_at_again_right_before_the_last_piece() {
    for changed in [false, true] {
        let (drive, mut app) = if changed { changed_file() } else { new_file() };
        app.looks = Default::default();
        app.place_is_gone = true;
        let ended = block_on(app.pass());
        assert!(matches!(ended, Err(DesktopError::ChangedDuringSync)));
        let log = drive.log();
        assert_eq!(
            (count(&log, Kind::Piece), count(&log, Kind::Finish)),
            (5, 0)
        );
        assert_eq!(app.looks.load(Ordering::Relaxed), 1);
        app.place_is_gone = false;
        block_on(app.finish(true));
        let log = drive.log();
        assert_eq!(
            (count(&log, Kind::Piece), count(&log, Kind::Finish)),
            (0, 1)
        );
        assert_settled(&drive, &app, 1 + i64::from(changed), "");
    }
    // The caller has looked a moment before the only piece of a small file.
    let (_drive, mut app) = new_file();
    app.put(NAME, body(PIECE_BYTES, 1));
    block_on(app.finish(false));
    assert_eq!(app.looks.load(Ordering::Relaxed), 0);
}
