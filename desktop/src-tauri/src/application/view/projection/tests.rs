use std::path::Path;

use shellx_drive_desktop_core::{
    DesktopState, FakeCredentialStore, LocalIssueKind, LocalPathIssue, LocalTreeInspection,
    StateStore, SyncPair,
};

use super::policy::sync_location_status;
use crate::application::{runtime::tests::TestPlatform, Runtime};

#[test]
fn retained_review_stays_actionable_when_its_root_also_has_an_error() {
    assert_eq!(
        sync_location_status(1, Some("Drive returned an error"), false, false, false),
        "needs_review"
    );
}

#[test]
fn root_without_a_review_still_surfaces_its_error() {
    assert_eq!(
        sync_location_status(0, Some("Drive returned an error"), false, false, false),
        "error"
    );
}

#[test]
fn a_location_with_work_left_says_that_it_is_still_syncing() {
    let row =
        |reviews, paused, completed| sync_location_status(reviews, None, paused, completed, true);
    assert_eq!(row(0, false, false), "syncing");
    assert_eq!(row(0, false, true), "current");
    assert_eq!(row(0, true, false), "paused");
    assert_eq!(row(1, false, false), "needs_review");
}

/// It is ordinary work, so it changes neither the status nor any message.
#[test]
fn the_window_hears_which_files_are_open_in_another_program() {
    let folder = tempfile::tempdir().unwrap();
    let mut state = DesktopState::default();
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: folder.path().join("Drive"),
        local_root_identity: None,
    };
    state.configure_pair(pair).unwrap();
    let runtime = Runtime::from_loaded_state(
        Box::new(TestPlatform(FakeCredentialStore::default())),
        StateStore::new(folder.path().join("state.json")),
        state,
    );
    assert_eq!(runtime.view().open_files, [""; 0]);
    let mut run = runtime.coordinator.begin_run().unwrap();
    let path = Path::new("docs").join("report.docx");
    let here = LocalTreeInspection {
        entries: Vec::new(),
        issues: vec![LocalPathIssue {
            path: path.clone(),
            reason: "it is open in another program".to_string(),
            kind: LocalIssueKind::Open,
            is_file: true,
            size_bytes: None,
            content_hash: None,
        }],
    };
    let plan = run.plan(&[], &here, chrono::Utc::now()).unwrap();
    run.begin_actions(&plan);
    let complete = run.finish_pass(&[], &[], &here, chrono::Utc::now());
    assert!(complete.unwrap());
    let shown = run.selected_pair_id().unwrap();
    let state = run.finalize_all_roots_state(&shown).unwrap();
    run.finish_state(state);
    let view = runtime.view();
    assert_eq!(view.open_files, [path.display().to_string()]);
    assert_eq!((view.review_count, view.error), (0, None));
}
