//! macOS planning-only recheck terminal regressions.

use std::path::PathBuf;

use shellx_drive_desktop_core::{
    DesktopState, DownloadPrecondition, LocalEntry, MirrorCoordinator, ReconcilePlan,
    RemoteEntryKind, ReviewAction, ReviewItem, ReviewKind, SyncAction, SyncPair, SyncRoot,
    SyncRootKind, SyncRootRole,
};

use super::*;

#[test]
fn a_recheck_without_reviews_releases_every_earlier_review_and_its_pending_transfer() {
    let coordinator = MirrorCoordinator::new(DesktopState {
        pair: Some(pair()),
        ..DesktopState::default()
    });
    let mut path_only = coordinator.begin_run().expect("path review reservation");
    path_only.finish_with_reviews(vec![path_review()]);

    let transfer = upload_plan();
    let mut recheck = coordinator.begin_run().expect("recheck reservation");
    assert!(!recheck.record_recheck_plan(transfer.clone(), Utc::now()));
    assert!(recheck.state().reviews.is_empty());
    assert!(recheck.state().baseline.is_empty());
    assert!(recheck.state().last_successful_sync.is_none());
    let rechecked_state = recheck.state().clone();
    recheck.finish_state(rechecked_state);

    let mut mixed = coordinator.begin_run().expect("mixed review reservation");
    mixed.finish_with_reviews(vec![path_review(), content_conflict_review()]);
    let mut settled = coordinator.begin_run().expect("mixed recheck reservation");
    assert!(!settled.record_recheck_plan(transfer, Utc::now()));
    assert!(settled.state().reviews.is_empty());
}

fn pair() -> SyncPair {
    SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: PathBuf::from("/tmp/Drive"),
        local_root_identity: None,
    }
}

fn upload_plan() -> ReconcilePlan {
    ReconcilePlan {
        actions: vec![SyncAction::UploadNew {
            relative_path: PathBuf::from("ordinary.txt"),
            is_directory: false,
            local: LocalEntry {
                relative_path: PathBuf::from("ordinary.txt"),
                content_hash: Some("a".repeat(64)),
                size_bytes: 1,
                is_directory: false,
                directory_identity: None,
            },
        }],
        reviews: Vec::new(),
        remote_paths: Default::default(),
    }
}

fn path_review() -> ReviewItem {
    ReviewItem {
        id: "local-path:AUX.txt".to_string(),
        kind: ReviewKind::UnsafePath,
        relative_path: PathBuf::from("AUX.txt"),
        descendant_count: 0,
        is_directory: false,
        summary: "A local path was incompatible.".to_string(),
        actions: Vec::new(),
    }
}

fn content_conflict_review() -> ReviewItem {
    ReviewItem {
        id: "ContentConflict:ordinary.txt".to_string(),
        kind: ReviewKind::ContentConflict,
        relative_path: PathBuf::from("ordinary.txt"),
        descendant_count: 0,
        is_directory: false,
        summary: "Both copies changed.".to_string(),
        actions: vec![ReviewAction::OpenConflictCopies],
    }
}

/// “k” was renamed here after the plan was made. The pass ends there, and makes
/// no second folder under the old name.
#[tokio::test]
async fn nothing_goes_into_a_folder_that_was_renamed_meanwhile() {
    let directory = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(directory.path()).unwrap();
    std::fs::create_dir(root.join("k-here-name")).unwrap();
    let pair = SyncPair {
        local_root: root.clone(),
        ..pair()
    };
    let row = |id: &str, kind, parent: Option<&str>, name: &str| RemoteEntry {
        id: id.to_string(),
        parent_id: parent.map(str::to_string),
        name: name.to_string(),
        kind,
        revision: 1,
        content_hash: Some("hash".to_string()),
        size_bytes: Some(4),
        trashed: false,
    };
    let remote = [
        row("k", RemoteEntryKind::Folder, None, "k"),
        row("sub", RemoteEntryKind::Folder, Some("k"), "sub"),
        row("file", RemoteEntryKind::File, Some("k"), "k3.bin"),
    ];
    let folder = SyncAction::EnsureLocalDirectory {
        remote_id: "sub".to_string(),
        relative_path: "k/sub".into(),
    };
    let file = SyncAction::Download {
        remote_id: "file".to_string(),
        relative_path: "k/k3.bin".into(),
        revision: 1,
        precondition: DownloadPrecondition::Absent,
    };
    let coordinator = MirrorCoordinator::new(DesktopState {
        pair: Some(pair.clone()),
        ..DesktopState::default()
    });
    // Nothing listens there: both steps end before the first request.
    let client = DriveHttpClient::new("https://127.0.0.1:9").unwrap();
    let guard = crate::platform::unix::filesystem::UnixRootGuard::acquire(&root, None).unwrap();
    let sync_root = SyncRoot {
        id: "workspace-owner".to_string(),
        kind: SyncRootKind::Workspace,
        workspace_id: "workspace".to_string(),
        root_file_id: None,
        grant_id: None,
        owner_label: "Owner".to_string(),
        role: SyncRootRole::Owner,
        access_generation: 1,
        expires_at: None,
        label: "My files".to_string(),
    };
    for action in [folder, file] {
        let mut run = coordinator.begin_run().unwrap();
        let error = executor::execute_actions(
            &mut run,
            &guard,
            &client,
            "",
            &pair,
            &sync_root,
            &remote,
            &[action],
        )
        .await
        .unwrap_err();
        assert!(
            run.record_refused_item(&error, &remote, Utc::now()),
            "{error}"
        );
        assert_eq!(run.state().last_error, None);
        assert!(!root.join("k").exists());
    }
}
