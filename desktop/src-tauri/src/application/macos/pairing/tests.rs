use std::{
    path::Path,
    sync::{atomic::Ordering, Arc, Mutex},
};

use shellx_drive_desktop_core::{
    CredentialStore, DesktopError, DesktopState, FakeCredentialStore, Result as CoreResult,
    StateStore,
};

use super::Runtime;

struct RollbackFailingPlatform {
    credentials: FakeCredentialStore,
    calls: Arc<Mutex<Vec<bool>>>,
}

impl crate::platform::PlatformServices for RollbackFailingPlatform {
    fn credentials(&self) -> &dyn CredentialStore {
        &self.credentials
    }

    fn desktop_agent_credentials(&self) -> &dyn CredentialStore {
        &self.credentials
    }

    fn desktop_agent_disconnect_credentials(&self) -> &dyn CredentialStore {
        &self.credentials
    }

    fn set_launch_at_login(&self, enabled: bool) -> CoreResult<()> {
        self.calls.lock().expect("autostart calls").push(enabled);
        if enabled {
            Ok(())
        } else {
            Err(DesktopError::InvalidState(
                "fixture rollback failed".to_string(),
            ))
        }
    }

    fn open_local_root(&self, _: &Path) -> CoreResult<()> {
        Ok(())
    }

    fn open_drive_url(&self, _: &str) -> CoreResult<()> {
        Ok(())
    }
}

#[test]
fn folder_materialization_retains_saved_startup_and_pause_choices() {
    use shellx_drive_desktop_core::{SyncRoot, SyncRootKind, SyncRootRole};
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
    for launch_at_login in [false, true] {
        let directory = tempfile::tempdir().expect("temporary Drive folder");
        // macOS exposes its temporary directory through /var, a symlink to
        // /private/var. Native root guards require the physical parent chain.
        let base = directory
            .path()
            .canonicalize()
            .expect("physical Drive folder");
        let mut candidate = DesktopState {
            launch_at_login,
            paused: true,
            sync_root_base: Some(base.clone()),
            ..DesktopState::default()
        };
        super::pairing::materialize_roots(
            &mut candidate,
            std::slice::from_ref(&root),
            &crate::session_identity::SessionIdentity::new(
                "https://drive.example.test",
                "owner@example.test",
            ),
            "https://drive.example.test",
            &base,
        )
        .unwrap();
        assert_eq!(candidate.launch_at_login, launch_at_login);
        assert!(candidate.paused);
        assert_eq!(candidate.pair_count(), 1);
        assert!(candidate
            .pair
            .as_ref()
            .unwrap()
            .local_root
            .starts_with(&base));
    }
}

#[test]
fn pairing_repair_stops_an_existing_poller_before_lifecycle_release() {
    let directory = tempfile::tempdir().expect("temporary state directory");
    let runtime = Runtime::from_loaded_state(
        Box::new(RollbackFailingPlatform {
            credentials: FakeCredentialStore::default(),
            calls: Arc::new(Mutex::new(Vec::new())),
        }),
        StateStore::new(directory.path().join("state.json")),
        DesktopState::default(),
    );
    runtime.polling_enabled.store(true, Ordering::Release);
    let before = runtime.poll_generation.load(Ordering::Acquire);
    let operation = runtime
        .coordinator
        .begin_lifecycle_operation()
        .expect("pairing lifecycle reservation");

    super::sync::stop_polling(&runtime);

    assert!(!runtime.polling_enabled.load(Ordering::Acquire));
    assert_eq!(runtime.poll_generation.load(Ordering::Acquire), before + 1);
    assert!(matches!(
        runtime.coordinator.begin_run(),
        Err(DesktopError::SyncAlreadyRunning)
    ));
    drop(operation);
}

/// Remove server, and the same folder again. The person looked into it with Finder.
#[test]
fn the_folder_of_a_removed_server_can_be_chosen_again() {
    use shellx_drive_desktop_core::{
        download_staging_root, initialize_owned_staging_root, remove_leftovers,
        DisconnectCleanupIntent, SyncRoot, SyncRootKind, SyncRootRole,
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
    let session = crate::session_identity::SessionIdentity::new(server, "owner@example.test");
    for with_finder in [false, true] {
        let directory = tempfile::tempdir().expect("temporary Drive folder");
        let base = directory.path().canonicalize().unwrap().join("Drive");
        std::fs::create_dir(&base).unwrap();
        let connect = || {
            remove_leftovers(&base).unwrap();
            let mut state = DesktopState {
                sync_root_base: Some(base.clone()),
                ..DesktopState::default()
            };
            let roots = std::slice::from_ref(&root);
            super::pairing::materialize_roots(&mut state, roots, &session, server, &base).unwrap();
            state
        };
        let mut state = connect();
        let location = base.join("My files");
        let area = download_staging_root(&location).unwrap();
        initialize_owned_staging_root(&location, &area, "download").unwrap();
        if with_finder {
            for folder in [&base, &location] {
                std::fs::write(folder.join(".DS_Store"), b"Finder").unwrap();
            }
        }
        let pairs = state.pairs().cloned().collect();
        let mut intent = DisconnectCleanupIntent::for_disconnect_pairs(pairs, vec![]).unwrap();
        intent.confirm_remote_retirement();
        state.begin_disconnect_cleanup(intent).unwrap();
        let mut state = state.into_disconnected(chrono::Utc::now());
        let store = StateStore::new(directory.path().join("state.json"));
        let uploads = directory.path().join("uploads.json");
        std::fs::write(&uploads, b"{}").unwrap();
        super::offboarding::complete_local_cleanup(&store, &mut state).unwrap();
        assert!(!uploads.exists());
        let left = std::fs::read_dir(&base).unwrap().count();
        assert_eq!(left, if with_finder { 2 } else { 0 });
        connect();
    }
}

/// A second location under the same folder, and a refresh of the first one, when
/// the disk has another number than at the first pairing.
#[test]
fn a_location_is_added_beside_an_earlier_one_after_a_restart() {
    use crate::platform::unix::filesystem::UnixRootGuard;
    use shellx_drive_desktop_core::{PairMarker, SyncPair, SyncRoot, SyncRootKind, SyncRootRole};
    let directory = tempfile::tempdir().expect("temporary Drive folder");
    let base = directory.path().canonicalize().unwrap();
    let root = |id: &str, label: &str| SyncRoot {
        id: format!("workspace:{id}"),
        kind: SyncRootKind::Workspace,
        workspace_id: id.to_string(),
        root_file_id: None,
        grant_id: None,
        owner_label: label.to_string(),
        role: SyncRootRole::Owner,
        access_generation: 1,
        expires_at: None,
        label: label.to_string(),
    };
    let session = crate::session_identity::SessionIdentity::new(
        "https://drive.example.test",
        "owner@example.test",
    );
    let add = |state: &mut DesktopState, roots: &[SyncRoot]| {
        let server = "https://drive.example.test";
        super::pairing::materialize_roots(state, roots, &session, server, &base).expect("locations")
    };
    let marker = |pair: &SyncPair| pair.local_root.join(".shellx-drive-pair.json");
    let mut state = DesktopState {
        sync_root_base: Some(base.clone()),
        ..DesktopState::default()
    };
    let (first, second) = (root("one", "First"), root("two", "Second"));
    assert_eq!(add(&mut state, std::slice::from_ref(&first)).len(), 1);

    // The first one was paired before the restart, and holds files by now.
    let saved = state.pair.as_mut().expect("first location");
    saved.local_root_identity.as_mut().unwrap().volume_serial += 1;
    let saved = saved.clone();
    let bytes = serde_json::to_vec(&PairMarker::from(&saved)).unwrap();
    std::fs::write(marker(&saved), &bytes).unwrap();
    std::fs::write(saved.local_root.join("file.txt"), b"file").unwrap();

    assert!(add(&mut state, std::slice::from_ref(&first)).is_empty());
    let created = add(&mut state, &[first, second]);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].workspace_id, "two");
    assert_eq!(std::fs::read(marker(&saved)).unwrap(), bytes);
    for pair in state.pairs() {
        UnixRootGuard::acquire(&pair.local_root, pair.local_root_identity.as_ref())
            .expect("the same folder")
            .require_exact_pair_marker(&PairMarker::from(pair))
            .expect("state and marker agree");
    }
    assert!(state.pairs().any(|pair| *pair == saved));
}
