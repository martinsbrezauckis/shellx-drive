use std::path::Path;

use shellx_drive_desktop_core::SyncPair;

use super::*;

#[test]
fn marker_rollback_never_deletes_the_selected_base() {
    let directory = tempfile::tempdir().expect("temp directory");
    let base = directory.path().join("Drive");
    std::fs::create_dir(&base).expect("base");
    let base_guard = UnixRootGuard::acquire(&base, None).expect("base guard");
    base_guard
        .ensure_directory(Path::new("My files"))
        .expect("root directory");
    let root = base.join("My files");
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "person@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "My files".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: Some(guard.identity().clone()),
    };
    guard
        .write_or_recognize_pair_marker(&PairMarker::from(&pair))
        .expect("marker");
    rollback_created_markers(&[pair], None);
    assert!(base.is_dir());
    assert!(root.is_dir());
    assert!(!root.join(".shellx-drive-pair.json").exists());
}

/// A second location under the same folder, and a refresh of the first one, when
/// the disk has another number than at the first pairing.
#[test]
fn a_location_is_added_beside_an_earlier_one_after_a_restart() {
    let directory = tempfile::tempdir().expect("temp directory");
    let base = directory.path().canonicalize().unwrap().join("Drive");
    std::fs::create_dir(&base).expect("base");
    let root = |id: &str, label: &str| SyncRoot {
        id: format!("workspace:{id}"),
        kind: shellx_drive_desktop_core::SyncRootKind::Workspace,
        workspace_id: id.to_string(),
        root_file_id: None,
        grant_id: None,
        owner_label: label.to_string(),
        role: shellx_drive_desktop_core::SyncRootRole::Owner,
        access_generation: 1,
        expires_at: None,
        label: label.to_string(),
    };
    let session = SessionIdentity::new("https://drive.example.test", "person@example.test");
    let add = |state: &mut DesktopState, roots: &[SyncRoot]| {
        materialize_discovered_roots(state, roots, None, &session, "https://drive.example.test")
            .expect("locations")
    };
    let marker = |pair: &SyncPair| pair.local_root.join(".shellx-drive-pair.json");
    let mut state = DesktopState {
        sync_root_base: Some(base.clone()),
        ..DesktopState::default()
    };
    let (first, second) = (root("one", "First"), root("two", "Second"));
    assert_eq!(add(&mut state, std::slice::from_ref(&first)).len(), 1);

    // The first one was paired before the restart.
    let saved = state.pair.as_mut().expect("first location");
    saved.local_root_identity.as_mut().unwrap().volume_serial += 1;
    let saved = saved.clone();
    let bytes = serde_json::to_vec(&PairMarker::from(&saved)).unwrap();
    std::fs::write(marker(&saved), &bytes).unwrap();

    assert!(add(&mut state, std::slice::from_ref(&first)).is_empty());
    let created = add(&mut state, &[first, second]);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].workspace_id, "two");
    assert_eq!(state.pair_count(), 2);
    assert_eq!(std::fs::read(marker(&saved)).unwrap(), bytes);
    for pair in state.pairs() {
        UnixRootGuard::acquire(&pair.local_root, pair.local_root_identity.as_ref())
            .expect("the same folder")
            .require_exact_pair_marker(&PairMarker::from(pair))
            .expect("state and marker agree");
    }
    assert!(state.pairs().any(|pair| *pair == saved));
}

/// Another user can give a folder of the person the name of the next location.
#[test]
fn a_new_location_never_takes_over_the_files_in_a_folder() {
    let directory = tempfile::tempdir().expect("temp directory");
    let base = directory.path().canonicalize().unwrap();
    let mine = base.join("My files");
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&mine)
        .unwrap();
    std::fs::write(mine.join("private.txt"), b"not for Drive").unwrap();
    let root = SyncRoot {
        id: "workspace:one".to_string(),
        kind: shellx_drive_desktop_core::SyncRootKind::Workspace,
        workspace_id: "one".to_string(),
        root_file_id: None,
        grant_id: None,
        owner_label: "Owner".to_string(),
        role: shellx_drive_desktop_core::SyncRootRole::Owner,
        access_generation: 1,
        expires_at: None,
        label: "My files".to_string(),
    };
    let mut state = DesktopState {
        sync_root_base: Some(base.clone()),
        ..DesktopState::default()
    };
    let result = materialize_discovered_roots(
        &mut state,
        &[root],
        None,
        &SessionIdentity::new("https://drive.example.test", "person@example.test"),
        "https://drive.example.test",
    );
    assert!(matches!(
        result,
        Err(DesktopError::LocalFolderNotEmpty(folder)) if folder == mine
    ));
    assert_eq!(state.pair_count(), 0);
    assert!(!mine.join(".shellx-drive-pair.json").exists());
}
