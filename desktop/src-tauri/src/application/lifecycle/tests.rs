use shellx_drive_desktop_core::{
    DesktopState, FakeCredentialStore, ReviewItem, ReviewKind, StateStore, SyncPair,
};

use super::*;
use crate::application::runtime::tests::TestPlatform;

fn question() -> ReviewItem {
    ReviewItem {
        id: "RemoteDeletion:a.txt".to_string(),
        kind: ReviewKind::RemoteDeletion,
        relative_path: "a.txt".into(),
        descendant_count: 0,
        is_directory: false,
        summary: "Deleted in Drive.".to_string(),
        actions: Vec::new(),
    }
}

/// A pass that has hours of uploading before it, and hears a request to stop
/// between two pieces.
fn with_a_long_pass(work: impl FnOnce(&Runtime)) {
    let directory = tempfile::tempdir().unwrap();
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example.test".to_string(),
            account_email: "person@example.test".to_string(),
            workspace_id: "workspace".to_string(),
            workspace_name: "My files".to_string(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: directory.path().join("My files"),
            local_root_identity: None,
        }),
        reviews: vec![question()],
        ..DesktopState::default()
    };
    let runtime = Runtime::from_loaded_state(
        Box::new(TestPlatform(FakeCredentialStore::default())),
        StateStore::new(directory.path().join("state.json")),
        state,
    );
    let run = runtime.coordinator.begin_run().unwrap();
    std::thread::scope(|threads| {
        let pass = threads.spawn(move || {
            for _ in 0..2_000 {
                if run.ensure_not_cancelled().is_err() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            false
        });
        work(&runtime);
        assert!(pass.join().unwrap(), "nobody asked it to stop");
    });
}

#[test]
fn pause_does_not_wait_until_a_large_upload_is_complete() {
    with_a_long_pass(|runtime| {
        let pause = persist_paused_state(runtime, true);
        tauri::async_runtime::block_on(pause).unwrap();
        assert!(runtime.coordinator.snapshot().paused);
        assert!(runtime.store.load().unwrap().paused);
        let next = runtime.coordinator.begin_run();
        assert!(matches!(next, Err(DesktopError::SyncPaused)));
    });
}

#[test]
fn an_update_does_not_wait_until_a_large_upload_is_complete() {
    with_a_long_pass(|runtime| {
        let stopped = crate::application::stop_sync(runtime);
        drop(tauri::async_runtime::block_on(stopped).unwrap());
        // The update takes the app for itself.
        drop(runtime.coordinator.begin_lifecycle_operation().unwrap());
    });
}

#[test]
fn remote_agent_control_does_not_wait_until_a_large_upload_is_complete() {
    use crate::application::desktop_agent as agent;
    with_a_long_pass(|runtime| {
        let off = agent::disable_after_local_confirmation(runtime);
        tauri::async_runtime::block_on(off).unwrap();
    });
    with_a_long_pass(|runtime| {
        let on = agent::enable_after_local_confirmation(runtime);
        let on = tauri::async_runtime::block_on(on);
        assert!(matches!(on, Err(DesktopError::NeedsReconnect)), "{on:?}");
    });
}

/// Somebody adds a second location, or opens a question of another one. "Try again when it
/// has finished" can be hours away.
#[test]
fn a_change_of_the_locations_does_not_wait_until_a_large_upload_is_complete() {
    with_a_long_pass(|runtime| {
        let stopped = crate::application::stop_sync(runtime);
        let mut stopped = tauri::async_runtime::block_on(stopped).unwrap();
        let change = begin_stopped(&mut stopped).unwrap();
        assert!(runtime.coordinator.begin_run().is_err(), "one at a time");
        drop(change);
        drop(
            runtime
                .coordinator
                .begin_run()
                .expect("and the sync goes on"),
        );
    });
}

/// After a start of the app an open question is told once. Pause and Resume are no start.
#[test]
fn nobody_is_told_again_of_a_question_after_resume() {
    with_a_long_pass(|runtime| {
        assert!(runtime.coordinator.should_notify(true));
        for paused in [true, false] {
            let change = persist_paused_state(runtime, paused);
            tauri::async_runtime::block_on(change).unwrap();
            assert!(!runtime.coordinator.should_notify(true));
        }
        let mut run = runtime.coordinator.begin_run().unwrap();
        run.finish_with_reviews(vec![question()]);
        assert!(!runtime.coordinator.should_notify(true), "nothing is new");
        // A Drive without room is, also when the question is still the same.
        let mut run = runtime.coordinator.begin_run().unwrap();
        run.record_active_error("The storage limit of this Drive workspace is reached.");
        run.finish_state(run.state().clone());
        assert!(runtime.coordinator.should_notify(true));
        assert!(!runtime.coordinator.should_notify(true));
    });
}
