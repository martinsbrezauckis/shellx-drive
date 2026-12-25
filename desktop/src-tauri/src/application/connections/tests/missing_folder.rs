//! A connection whose own local folder is gone.

use shellx_drive_desktop_core::{ReviewItem, ReviewKind, SyncStatus};

use super::*;
use crate::application::sync_terminal::failure::{persist_terminal_failure, TerminalFailure};
#[cfg(unix)]
use crate::application::unix_sync::story_tests::system;
#[cfg(windows)]
use crate::application::windows::story_tests::system;

#[test]
fn a_missing_folder_turns_the_connection_to_error_and_names_the_folder() {
    let harness = Harness::fresh();
    harness.preferences();
    let id = harness.add("Work", "work@example.test");
    let folder = harness.pair(&id, "work@example.test", "work");
    let runtime = harness.manager.resolve(Some(&id)).unwrap();
    let check =
        || tauri::async_runtime::block_on(harness.manager.validate_connection_folders(&runtime));
    check().unwrap();
    assert_ne!(runtime.status(), SyncStatus::Error);

    // Every sync pass and recheck settles this error like any other failure.
    let moved = folder.with_file_name("moved");
    std::fs::rename(&folder, &moved).unwrap();
    let failure = persist_terminal_failure(&runtime, check().unwrap_err()).unwrap();
    assert!(matches!(failure, TerminalFailure::Persistent(_)));
    assert_eq!(runtime.status(), SyncStatus::Error);
    let shown = runtime.store.load().unwrap().last_error.unwrap();
    assert!(shown.contains("cannot find its local folder"), "{shown}");
    assert!(shown.contains(folder.file_name().unwrap().to_str().unwrap()));

    std::fs::rename(&moved, &folder).unwrap();
    check().unwrap();
}

/// It is there, so nobody has to look for it, and its own pass says what is wrong. The
/// other locations of this server go on, and those of the other servers.
#[test]
fn a_folder_that_may_not_be_opened_is_not_missing() {
    let harness = Harness::fresh();
    harness.preferences();
    let id = harness.add("Work", "work@example.test");
    let folder = harness.pair(&id, "work@example.test", "work");
    let other = harness.add("Home", "home@example.test");
    harness.pair(&other, "home@example.test", "home");
    system::close(&folder);
    let checked = [&id, &other].map(|id| {
        let runtime = harness.manager.resolve(Some(id)).unwrap();
        tauri::async_runtime::block_on(harness.manager.validate_connection_folders(&runtime))
    });
    system::open(&folder);
    assert!(checked.iter().all(Result::is_ok), "{checked:?}");
}

#[test]
fn a_missing_folder_leads_over_a_review_and_can_be_changed_or_put_back() {
    let harness = Harness::fresh();
    harness.preferences();
    let id = harness.add("Work", "work@example.test");
    let folder = harness.pair(&id, "work@example.test", "work");
    let runtime = harness.manager.resolve(Some(&id)).unwrap();
    let manager = &harness.manager;
    let check = || tauri::async_runtime::block_on(manager.validate_connection_folders(&runtime));
    let may_change = || tauri::async_runtime::block_on(manager.ensure_folder_may_change(&runtime));
    let review = ReviewItem {
        id: "RemoteDeletion:plan.txt".to_string(),
        kind: ReviewKind::RemoteDeletion,
        relative_path: "plan.txt".into(),
        descendant_count: 0,
        is_directory: false,
        summary: "Deleted in Drive.".to_string(),
        actions: Vec::new(),
    };
    let mut run = runtime.coordinator.begin_run().unwrap();
    run.record_reviews(vec![review.clone()]);
    let state = run.state().clone();
    run.finish_state(state);
    assert_eq!(runtime.status(), SyncStatus::NeedsReview);
    may_change().expect_err("a review that can be decided comes first");

    let moved = folder.with_file_name("moved");
    std::fs::rename(&folder, &moved).unwrap();
    may_change().expect("no wait for the next check");
    persist_terminal_failure(&runtime, check().unwrap_err()).unwrap();
    assert_eq!(runtime.status(), SyncStatus::Error);
    assert_eq!(runtime.view().sync_locations[0].sync_status, "error");
    may_change().unwrap();
    // The review is kept, also over a restart of the app.
    let stored = runtime.store.load().unwrap();
    assert_eq!(stored.reviews, std::slice::from_ref(&review));
    assert_eq!(stored.status(false, false, true), SyncStatus::Error);

    // An ordinary pass leaves a location with a review alone, so the folder
    // check itself has to end the error once the folder is back.
    std::fs::rename(&moved, &folder).unwrap();
    check().unwrap();
    assert_eq!(runtime.status(), SyncStatus::NeedsReview);
    assert_eq!(runtime.coordinator.snapshot().last_error, None);
    assert_eq!(runtime.coordinator.snapshot().reviews, [review]);
    may_change().expect_err("the review can be decided again");

    // Another folder now stands in its place: Recheck reports that, and the
    // review cannot be decided either.
    runtime
        .coordinator
        .record_error("the paired local folder identity changed");
    assert_eq!(runtime.status(), SyncStatus::NeedsReview);
    check().unwrap();
    assert!(runtime.coordinator.snapshot().last_error.is_some());
    may_change().expect("otherwise only Remove server is left");
}
