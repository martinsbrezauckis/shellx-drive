//! A large file is on its way from Drive on a slow line, and somebody does not want to
//! wait for it.

use shellx_drive_desktop_core::ReviewKind;

use super::*;
use crate::application::{lifecycle::persist_paused_state, request_disconnect_after_sync};

#[derive(Clone, Copy, Debug)]
enum Wanted {
    Pause,
    /// A new sign-in begins in the same way.
    RemoveServer,
}

/// Something is stopped in the middle of a body from Drive.
fn stopped_in(films: &Films, wanted: Wanted, work: impl FnOnce(&Runtime) -> CoreResult<()> + Send) {
    let app = started_in(films.it.folder.path());
    block_on(system::begin(&app)).unwrap();
    {
        let mut plan = plan();
        plan.seen.clear();
        (plan.watching, plan.stop) = (true, Some((When::Body, Cut::Slow)));
        plan.reached = false;
    }
    std::thread::scope(|threads| {
        let work = threads.spawn(|| work(&app));
        wait_until(|| plan().reached);
        match wanted {
            Wanted::Pause => block_on(persist_paused_state(&app, true)).unwrap(),
            Wanted::RemoveServer => {
                block_on(request_disconnect_after_sync(&app)).unwrap();
            }
        }
        let ended = work.join().unwrap();
        let stopped = matches!(ended, Err(DesktopError::SyncCancelledForDisconnect));
        assert!(stopped, "{wanted:?}: {ended:?}");
    });
    plan().watching = false;
    if matches!(wanted, Wanted::Pause) {
        assert!(films.it.state().paused);
        block_on(persist_paused_state(&app, false)).unwrap();
    }
}

/// What the app has put beside the location, without the few bytes of its markers.
fn private_bytes(folder: &Path) -> u64 {
    let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
    let sizes = entries.map(|entry| {
        let its_own = entry
            .file_name()
            .to_string_lossy()
            .starts_with(".shellx-drive");
        match entry.file_type().unwrap().is_dir() {
            true if its_own => bytes_in(&entry.path()),
            _ => 0,
        }
    });
    sizes.sum::<u64>() / 10_000
}

fn bytes_in(folder: &Path) -> u64 {
    let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
    let sizes = entries.map(|entry| match entry.file_type().unwrap().is_dir() {
        true => bytes_in(&entry.path()),
        false => entry.metadata().unwrap().len(),
    });
    sizes.sum()
}

#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_download_ends_when_somebody_stops_the_sync() {
    for wanted in [Wanted::Pause, Wanted::RemoveServer] {
        let mut films = Films::new();
        let folder = films.it.in_drive(&films.folder).unwrap().id;
        let body = film(1, SIZE);
        let made = films.it.make_in_drive(Some(&folder), "film 1.bin", &body);
        made.unwrap();
        let path = films.folder.join("film 1.bin");
        let here = films.it.pair.local_root.join(&path);
        stopped_in(&films, wanted, |app| {
            let mut run = app.coordinator.begin_run().unwrap();
            block_on(reconcile_all_roots(app, &mut run, false))
        });
        assert!(!here.exists(), "{wanted:?}");
        assert_eq!(private_bytes(films.it.folder.path()), 0, "{wanted:?}");
        films.it.rest("the next pass");
        films.it.check_film(&path, &body, &format!("{wanted:?}"));
    }
}

/// The question stays, and the same button works afterwards.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_restore_ends_when_somebody_stops_the_sync() {
    for wanted in [Wanted::Pause, Wanted::RemoveServer] {
        let mut films = Films::new();
        let (path, body) = films.next(false);
        films.it.rest("the film");
        let here = films.it.pair.local_root.join(&path);
        fs::remove_file(&here).unwrap();
        films.it.pass(Kill::Never);
        let question = |films: &Films| {
            let reviews = films.it.state().reviews;
            assert_eq!(reviews.len(), 1, "{wanted:?}: {reviews:?}");
            assert_eq!(reviews[0].kind, ReviewKind::LocalDeletion);
            reviews[0].clone()
        };
        let item = question(&films);
        let button = ReviewAction::RestoreLocalCopy;
        stopped_in(&films, wanted, |app| {
            let mut run = app.coordinator.begin_run().unwrap();
            let decision = resolve_review_decision(&item, button).unwrap();
            block_on(execute_review(app, &mut run, &item, decision)).map(|_| ())
        });
        assert!(!here.exists(), "{wanted:?}");
        assert_eq!(private_bytes(films.it.folder.path()), 0, "{wanted:?}");
        let item = question(&films);
        films.it.choose(&item, button);
        films.it.rest("restored");
        films.it.check_film(&path, &body, &format!("{wanted:?}"));
    }
}
