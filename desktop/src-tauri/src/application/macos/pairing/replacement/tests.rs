use super::*;

fn pair(path: &str, workspace: &str) -> SyncPair {
    SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "person@example.test".to_string(),
        workspace_id: workspace.to_string(),
        workspace_name: workspace.to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: PathBuf::from(path),
        local_root_identity: None,
    }
}

fn activity(result: &str) -> shellx_drive_desktop_core::ActivityEntry {
    shellx_drive_desktop_core::ActivityEntry {
        at: Utc::now(),
        direction: "download".to_string(),
        relative_path: PathBuf::from("retained.txt"),
        result: result.to_string(),
    }
}

#[test]
fn fresh_candidate_preserves_auth_and_original_binding_until_publication() {
    let mut old = DesktopState::default();
    old.configure_pair(pair("/old/one", "one")).unwrap();
    old.activity.push(activity("one"));
    old.change_cursor = 71;
    old.paused = true;
    old.launch_at_login = false;
    old.active_remote_session = Some(
        shellx_drive_desktop_core::RemoteSessionRecord::new(
            "https://drive.example.test",
            "person@example.test",
            "session-one",
            Utc::now() + chrono::Duration::hours(1),
        )
        .unwrap(),
    );
    old.desktop_agent_control
        .enroll("device-one".to_string(), None, "a".repeat(64))
        .unwrap();
    let candidate = fresh_folder_state(&old, PathBuf::from("/new"));
    assert_eq!(
        old.pair.as_ref().unwrap().local_root,
        PathBuf::from("/old/one")
    );
    assert_eq!(old.change_cursor, 71);
    assert_eq!(old.activity.len(), 1);
    assert!(candidate.pair.is_none());
    assert_eq!(candidate.change_cursor, 0);
    assert_eq!(candidate.active_remote_session, old.active_remote_session);
    assert_eq!(candidate.desktop_agent_control, old.desktop_agent_control);
    assert!(candidate.paused);
    assert!(!candidate.launch_at_login);
}

#[test]
fn replacement_preserves_each_roots_history_pause_and_active_selection() {
    let mut old = DesktopState::default();
    old.configure_pair(pair("/old/one", "one")).unwrap();
    old.activity.push(activity("one"));
    old.paused = true;
    old.configure_pair(pair("/old/two", "two")).unwrap();
    old.activity.push(activity("two"));
    old.paused = false;
    let selected = old.pair.as_ref().map(remote_subject);
    let history = pair_history(&old);
    let mut candidate = fresh_folder_state(&old, PathBuf::from("/new"));
    candidate.configure_pair(pair("/new/two", "two")).unwrap();
    candidate.configure_pair(pair("/new/one", "one")).unwrap();
    restore_pair_history(&mut candidate, &history, selected).unwrap();
    assert_eq!(candidate.pair.as_ref().unwrap().workspace_id, "two");
    assert_eq!(candidate.activity[0].result, "two");
    assert!(!candidate.paused);
    assert_eq!(candidate.inactive_pairs[0].activity[0].result, "one");
    assert!(candidate.inactive_pairs[0].paused);
    assert_eq!(
        candidate.inactive_pairs[0].pair.local_root,
        PathBuf::from("/new/one")
    );
}

#[test]
fn after_a_change_of_folder_the_old_one_has_only_the_files_of_the_person() {
    use shellx_drive_desktop_core::{
        download_staging_root, initialize_owned_staging_root, MirrorCoordinator,
    };
    let root = SyncRoot {
        id: "workspace:one".to_string(),
        kind: SyncRootKind::Workspace,
        workspace_id: "one".to_string(),
        root_file_id: None,
        grant_id: None,
        owner_label: "Owner".to_string(),
        role: SyncRootRole::Owner,
        access_generation: 1,
        expires_at: None,
        label: "My files".to_string(),
    };
    let server = "https://drive.example.test";
    let session = SessionIdentity::new(server, "person@example.test");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let prepare = |state: &DesktopState, name: &str| {
        let base = path.join(name);
        std::fs::create_dir(&base).unwrap();
        let mut candidate = fresh_folder_state(state, base.clone());
        let guard = UnixRootGuard::acquire(&base, None).unwrap();
        let roots = std::slice::from_ref(&root);
        let created =
            materialize_roots_with_guard(&mut candidate, roots, &session, server, &base, &guard)
                .unwrap();
        let location = base.join("My files");
        let area = download_staging_root(&location).unwrap();
        initialize_owned_staging_root(&location, &area, "download").unwrap();
        (candidate, created)
    };
    let names = |folder: PathBuf| {
        let entries = std::fs::read_dir(folder).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        names.collect::<Vec<_>>()
    };
    let (old, _) = prepare(&DesktopState::default(), "Drive");
    std::fs::write(path.join("Drive/My files/mine.txt"), b"mine").unwrap();
    let coordinator = MirrorCoordinator::new(old.clone());
    let mut operation = coordinator.begin_lifecycle_operation().unwrap();

    // The new folder could not be saved: the old one is used as before.
    std::fs::write(path.join("a file"), b"").unwrap();
    let blocked = StateStore::new(path.join("a file/state.json"));
    let (candidate, created) = prepare(&old, "Refused");
    use_new_folder(&blocked, &mut operation, &old, candidate, &created).unwrap_err();
    assert_eq!(names(path.join("Drive")).len(), 2);
    assert_eq!(names(path.join("Drive/My files")).len(), 2);

    let store = StateStore::new(path.join("state.json"));
    let (candidate, created) = prepare(&old, "New");
    use_new_folder(&store, &mut operation, &old, candidate, &created).unwrap();
    assert_eq!(names(path.join("Drive")), ["My files"]);
    assert_eq!(names(path.join("Drive/My files")), ["mine.txt"]);
    assert_eq!(names(path.join("New")).len(), 2);
    let saved = store.load().unwrap();
    assert_eq!(saved.sync_root_base, Some(path.join("New")));
}
