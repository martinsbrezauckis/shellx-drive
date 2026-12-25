//! Removal that 0.1.15 left stuck, continued from its saved state file.

use std::{fs, path::Path};

use shellx_drive_desktop_core::{PairMarker, SyncPair};

use super::*;

/// The state 0.1.15 saves after Drive confirmed the sign-out: the pair is gone,
/// one marker and one credential are still to be removed, and every further
/// Remove server stopped at the marker.
fn stuck_state_file(marker: &PairMarker, local_root: &Path) -> String {
    serde_json::json!({
        "schema_version": 7,
        "pair": null,
        "baseline": {},
        "change_cursor": 0,
        "reviews": [],
        "activity": [],
        "paused": false,
        "launch_at_login": true,
        "last_successful_sync": null,
        "last_error": CLEANUP_PENDING,
        "pending_disconnect_cleanup": {
            "remote_retirement_confirmed": true,
            "marker": { "local_root": local_root, "marker": marker },
            "additional_markers": [],
            "credential_slots": [{
                "namespace": "canonical",
                "account_key": "https://drive.example.test/|person@example.test",
            }],
        },
    })
    .to_string()
}

/// Returns the final state, and whether a marker is left in the folder. With
/// `restarted` the disk had another number when the folder was paired.
fn finish_removal_after(
    restarted: bool,
    change_folder: impl FnOnce(&Path),
) -> (DesktopState, bool) {
    let directory = crate::platform::unix::filesystem::test_fixture_directory();
    let root = directory.path().join("My files");
    fs::create_dir(&root).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    let mut identity = guard.identity().clone();
    identity.volume_serial += u64::from(restarted);
    let marker = PairMarker::from(&SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "person@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "My files".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: Some(identity),
    });
    guard.write_or_recognize_pair_marker(&marker).unwrap();
    change_folder(&root);
    let store = StateStore::new(directory.path().join("state.json"));
    fs::write(store.path(), stuck_state_file(&marker, &root)).unwrap();
    // It names files of the person.
    let uploads = directory.path().join("uploads.json");
    fs::write(&uploads, "{}").unwrap();

    let mut state = store.load().unwrap();
    assert!(state.has_pending_disconnect_cleanup());
    let mut credentials_removed = 0;
    complete_local_cleanup_with_slot_cleanup(
        &store,
        &mut state,
        DesktopState::finish_disconnect_cleanup,
        |_| {
            credentials_removed += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(credentials_removed, 1);
    assert!(!uploads.exists());
    assert!(store.load().unwrap().uninstall_cleanup_ready());
    (state, root.join(".shellx-drive-pair.json").exists())
}

#[test]
fn a_removal_stuck_on_a_deleted_folder_finishes() {
    let (state, _) = finish_removal_after(false, |root| fs::remove_dir_all(root).unwrap());
    assert!(state.last_error.is_none());
}

#[test]
fn a_removal_stuck_on_a_recreated_folder_finishes_and_leaves_that_folder_alone() {
    finish_removal_after(false, |root| {
        fs::rename(root, root.with_file_name("moved away")).unwrap();
        fs::create_dir(root).unwrap();
        fs::write(root.join("mine.txt"), b"mine").unwrap();
    });
}

#[test]
fn a_removal_removes_the_marker_also_after_a_restart() {
    for restarted in [false, true] {
        let (state, marker_left) = finish_removal_after(restarted, |_| {});
        assert!(state.last_error.is_none());
        assert!(!marker_left, "after a restart: {restarted}");
    }
}
