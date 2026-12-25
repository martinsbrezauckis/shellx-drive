//! Native retry coverage using disposable roots and no credential entries.

use std::fs;

use shellx_drive_desktop_core::{PairMarker, SyncPair};

use super::*;

fn cleanup_fixture(root: &std::path::Path) -> (DesktopState, PairMarker) {
    fs::create_dir(root).unwrap();
    let identity = pair_root_identity::guard_configured_pair_roots(&DesktopState::default(), root)
        .unwrap()
        .required_identity
        .clone();
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.to_path_buf(),
        local_root_identity: Some(identity),
    };
    let marker = PairMarker::from(&pair);
    pair_marker::write_or_recognize(root, &marker).unwrap();
    let mut state = DesktopState::default();
    state.configure_pair(pair.clone()).unwrap();
    state
        .begin_disconnect_cleanup(
            DisconnectCleanupIntent::for_disconnect_pairs(vec![pair], Vec::new()).unwrap(),
        )
        .unwrap();
    (state, marker)
}

#[test]
fn marker_removal_resumes_after_acknowledgement_save_failure() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Drive");
    let (mut state, _) = cleanup_fixture(&root);
    fs::write(root.join("kept.txt"), b"local user file").unwrap();
    state
        .pending_disconnect_cleanup_mut()
        .unwrap()
        .confirm_remote_retirement();
    let mut state = state.into_disconnected(Utc::now());
    let store = StateStore::new(fixture.path().join("state.json"));
    store.save(&state).unwrap();
    let original_journal = fs::read(store.path()).unwrap();

    let blocked_parent = fixture.path().join("blocked-parent");
    fs::write(&blocked_parent, b"not a directory").unwrap();
    let failing_store = StateStore::new(blocked_parent.join("state.json"));
    assert!(complete_pending_local_cleanup(&failing_store, &mut state).is_err());
    assert!(!root.join(pair_marker::MARKER_FILE).exists());
    assert!(state.pending_disconnect_cleanup().unwrap().marker.is_some());
    assert_eq!(fs::read(store.path()).unwrap(), original_journal);

    // Startup sees the old journal but the exact marker deletion already ran.
    let mut restored = store.load().unwrap();
    resume_disconnected_local_cleanup(&store, &mut restored).unwrap();
    assert!(!restored.has_pending_disconnect_cleanup());
    assert!(!store.load().unwrap().has_pending_disconnect_cleanup());
    assert_eq!(fs::read(root.join("kept.txt")).unwrap(), b"local user file");
}

#[test]
fn a_removal_stuck_on_a_deleted_folder_finishes_from_its_saved_state() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Drive");
    let (mut state, _) = cleanup_fixture(&root);
    state
        .pending_disconnect_cleanup_mut()
        .unwrap()
        .confirm_remote_retirement();
    let store = StateStore::new(fixture.path().join("state.json"));
    store.save(&state.into_disconnected(Utc::now())).unwrap();
    fs::remove_dir_all(&root).unwrap();

    let mut restored = store.load().unwrap();
    resume_disconnected_local_cleanup(&store, &mut restored).unwrap();
    assert!(store.load().unwrap().uninstall_cleanup_ready());
}

#[test]
fn local_cleanup_does_not_remove_a_marker_before_remote_retirement() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Drive");
    let (mut state, marker) = cleanup_fixture(&root);
    let store = StateStore::new(fixture.path().join("state.json"));
    store.save(&state).unwrap();

    assert!(complete_pending_local_cleanup(&store, &mut state).is_err());
    pair_marker::require_exact(&root, &marker).unwrap();
    assert!(state.pair.is_some());
    assert!(!state
        .pending_disconnect_cleanup()
        .unwrap()
        .remote_retirement_confirmed());
}

/// The folders and transfer folders as the app makes them, with one transfer that was
/// interrupted, removed from the saved state.
#[test]
fn a_removed_server_leaves_the_chosen_folder_empty() {
    use shellx_drive_desktop_core::{
        download_staging_root, ensure_only_leftovers, initialize_owned_staging_root,
        upload_staging_root,
    };
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().join("Drive");
    let kept = base.join(r"Shared with me\Avery\Plans");
    let locations = [
        base.join("My files"),
        kept.clone(),
        base.join(r"Shared with me\Avery\Reports"),
    ];
    let remove = |with_file: bool| {
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        let mut pairs = Vec::new();
        for (number, root) in locations.iter().enumerate() {
            let (state, _) = cleanup_fixture(root);
            let mut pair = state.pair.unwrap();
            pair.workspace_id = format!("workspace {number}");
            fs::remove_file(root.join(pair_marker::MARKER_FILE)).unwrap();
            pair_marker::write_or_recognize(root, &PairMarker::from(&pair)).unwrap();
            for (kind, area) in [
                ("download", download_staging_root(root).unwrap()),
                ("upload", upload_staging_root(root).unwrap()),
            ] {
                let area = initialize_owned_staging_root(root, &area, kind).unwrap();
                if kind == "download" {
                    let batch = area.create_batch(1).unwrap();
                    fs::write(batch.join("payload"), b"half a file").unwrap();
                }
            }
            pairs.push(pair);
        }
        if with_file {
            fs::write(kept.join("mine.txt"), b"mine").unwrap();
        }
        let mut intent = DisconnectCleanupIntent::for_disconnect_pairs(pairs, vec![]).unwrap();
        intent.confirm_remote_retirement();
        let mut state = DesktopState {
            sync_root_base: Some(base.clone()),
            ..DesktopState::default()
        };
        state.begin_disconnect_cleanup(intent).unwrap();
        let store = StateStore::new(fixture.path().join("state.json"));
        store.save(&state.into_disconnected(Utc::now())).unwrap();
        let mut restored = store.load().unwrap();
        resume_disconnected_local_cleanup(&store, &mut restored).unwrap();
        assert!(store.load().unwrap().uninstall_cleanup_ready());
    };
    remove(false);
    assert_eq!(fs::read_dir(&base).unwrap().count(), 0);

    remove(true);
    assert_eq!(fs::read(kept.join("mine.txt")).unwrap(), b"mine");
    for (folder, count) in [(&*base, 1), (kept.parent().unwrap(), 1), (&*kept, 1)] {
        assert_eq!(fs::read_dir(folder).unwrap().count(), count);
    }
    assert!(ensure_only_leftovers(&base).is_err());
}

/// Drive has signed out by then, so the server goes from the app whatever is in the
/// folder. What the app cannot tell to be its own stays there as it is.
#[test]
fn nothing_in_the_folder_stops_the_end_of_remove_server() {
    use std::os::windows::fs::OpenOptionsExt;
    const MARKER: &str = pair_marker::MARKER_FILE;
    // What a change keeps open stays open until the removal ended.
    type Change = fn(&std::path::Path, &std::path::Path) -> Option<fs::File>;
    let changes: [(&str, Change, &str); 6] = [
        (
            "a link",
            |it, other| {
                let mut link = std::process::Command::new("cmd.exe");
                link.args(["/c", "mklink", "/J"]).arg(it.join("link"));
                assert!(link.arg(other).output().unwrap().status.success());
                None
            },
            "link",
        ),
        (
            "half a marker",
            |it, _| {
                fs::write(it.join(MARKER), b"{").unwrap();
                None
            },
            MARKER,
        ),
        (
            "another marker",
            |it, _| {
                let marker = fs::read_to_string(it.join(MARKER)).unwrap();
                fs::write(
                    it.join(MARKER),
                    marker.replace("drive.example", "other.example"),
                )
                .unwrap();
                None
            },
            MARKER,
        ),
        (
            "a marker with a second name",
            |it, other| {
                fs::hard_link(it.join(MARKER), other.join("marker")).unwrap();
                None
            },
            MARKER,
        ),
        (
            "a folder as marker",
            |it, _| {
                fs::remove_file(it.join(MARKER)).unwrap();
                fs::create_dir(it.join(MARKER)).unwrap();
                None
            },
            MARKER,
        ),
        (
            "a marker that another program holds",
            |it, _| {
                let mut open = fs::OpenOptions::new();
                Some(open.read(true).share_mode(0).open(it.join(MARKER)).unwrap())
            },
            MARKER,
        ),
    ];
    for (what, change, left) in changes {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Drive");
        let elsewhere = fixture.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("file"), b"mine").unwrap();
        let (mut state, _) = cleanup_fixture(&root);
        let held = change(&root, &elsewhere);
        let journal = state.pending_disconnect_cleanup_mut().unwrap();
        journal.confirm_remote_retirement();
        let store = StateStore::new(fixture.path().join("state.json"));
        let uploads = fixture.path().join("uploads.json");
        fs::write(&uploads, b"{}").unwrap();
        let mut state = state.into_disconnected(Utc::now());
        complete_pending_local_cleanup(&store, &mut state).expect(what);
        assert!(!uploads.exists(), "{what}");
        assert!(store.load().unwrap().uninstall_cleanup_ready(), "{what}");
        drop(held);
        assert_eq!(names(&root), [left], "{what}");
        assert_eq!(fs::read(elsewhere.join("file")).unwrap(), b"mine", "{what}");
    }
}

fn names(folder: &std::path::Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names = names.collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn after_a_change_of_folder_the_old_one_has_only_the_files_of_the_person() {
    use shellx_drive_desktop_core::{
        download_staging_root, initialize_owned_staging_root, MirrorCoordinator,
    };
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path();
    let prepare = |name: &str| {
        let base = path.join(name);
        fs::create_dir(&base).unwrap();
        let root = base.join("My files");
        let pair = cleanup_fixture(&root).0.pair.unwrap();
        let area = download_staging_root(&root).unwrap();
        initialize_owned_staging_root(&root, &area, "download").unwrap();
        let mut state = DesktopState {
            sync_root_base: Some(base),
            ..DesktopState::default()
        };
        state.configure_pair(pair.clone()).unwrap();
        (state, [pair])
    };
    let (old, _) = prepare("Drive");
    fs::write(path.join(r"Drive\My files\mine.txt"), b"mine").unwrap();
    let coordinator = MirrorCoordinator::new(old.clone());
    let mut operation = coordinator.begin_lifecycle_operation().unwrap();

    // The new folder could not be saved: the old one is used as before.
    fs::write(path.join("a file"), b"").unwrap();
    let blocked = StateStore::new(path.join(r"a file\state.json"));
    let (new, created) = prepare("Refused");
    root_sync::use_new_folder(&blocked, &mut operation, &old, new, &created).unwrap_err();
    assert_eq!(names(&path.join("Drive")).len(), 2);
    assert_eq!(names(&path.join(r"Drive\My files")).len(), 2);

    let store = StateStore::new(path.join("state.json"));
    let (new, created) = prepare("New");
    root_sync::use_new_folder(&store, &mut operation, &old, new, &created).unwrap();
    assert_eq!(names(&path.join("Drive")), ["My files"]);
    assert_eq!(names(&path.join(r"Drive\My files")), ["mine.txt"]);
    assert_eq!(names(&path.join("New")).len(), 2);
    assert_eq!(store.load().unwrap().sync_root_base, Some(path.join("New")));
}
