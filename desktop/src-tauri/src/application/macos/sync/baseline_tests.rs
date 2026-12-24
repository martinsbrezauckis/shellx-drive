//! End a pass over real files.

use std::fs;

use shellx_drive_desktop_core::{
    DesktopState, MirrorCoordinator, PairMarker, RemoteEntry, RemoteEntryKind, SyncAction,
    SyncPair, SyncStatus,
};

use super::*;
use crate::platform::unix::filesystem::UnixRootGuard;

#[test]
fn a_change_during_the_pass_leaves_only_the_changed_files_to_the_next_one() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Drive");
    fs::create_dir_all(root.join("Folder")).unwrap();
    fs::write(root.join("Folder/same.txt"), b"same").unwrap();
    fs::write(root.join("old name.txt"), b"renamed in Drive").unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: Some(guard.identity().clone()),
    };
    guard
        .write_or_recognize_pair_marker(&PairMarker::from(&pair))
        .unwrap();
    // A pass scans the folders with their identity, so the test does too.
    let mut local = inspect_local_tree(&root).unwrap();
    guard
        .observe_directory_identities(&mut local, || Ok(()))
        .unwrap();
    let row = |id: &str, parent: Option<&str>, name: &str, path: &str, revision| {
        let local = local
            .entries
            .iter()
            .find(|entry| entry.relative_path.ends_with(path))
            .unwrap();
        RemoteEntry {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            name: name.to_string(),
            kind: if local.is_directory {
                RemoteEntryKind::Folder
            } else {
                RemoteEntryKind::File
            },
            revision,
            content_hash: local.content_hash.clone(),
            size_bytes: (!local.is_directory).then_some(local.size_bytes),
            trashed: false,
        }
    };
    let folder = row("folder", None, "Folder", "Folder", 1);
    let same = row("same", Some("folder"), "same.txt", "same.txt", 1);
    let planned = [
        folder.clone(),
        same.clone(),
        row("moved", None, "old name.txt", "old name.txt", 1),
    ];
    let current = [
        folder,
        same,
        row("moved", None, "new name.txt", "old name.txt", 2),
        row("late", None, "late.txt", "same.txt", 1),
    ];
    let coordinator = MirrorCoordinator::new(DesktopState {
        pair: Some(pair.clone()),
        ..DesktopState::default()
    });
    let mut run = coordinator.begin_run().unwrap();

    baseline::finish(&mut run, &pair, &guard, &planned, &current)
        .expect("a change during a pass is no failure");
    let baseline = &run.state().baseline;
    assert_eq!(
        baseline.keys().collect::<Vec<_>>(),
        ["folder", "moved", "same"]
    );
    assert!(baseline["folder"].directory_identity.is_some());
    let next = run.plan(&current, &local, Utc::now()).unwrap();
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(next.actions.iter().all(|action| matches!(
        action,
        SyncAction::MoveLocal { .. } | SyncAction::Download { .. }
    )));
    assert_eq!(next.actions.len(), 2, "{:?}", next.actions);
    let state = run.state().clone();
    run.finish_state(state);
    assert_eq!(coordinator.status(true), SyncStatus::Syncing);
    assert!(!coordinator.should_notify(true));
}
