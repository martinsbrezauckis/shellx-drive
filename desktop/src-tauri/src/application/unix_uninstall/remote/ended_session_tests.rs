//! Removal after Drive ended the session, or after its saved sign-in was lost.

use chrono::{Duration, Utc};
use shellx_drive_desktop_core::FakeCredentialStore;

use super::*;

/// The state 0.1.15 keeps after a failed Remove server: Drive had answered 401,
/// so the bearer is gone, but nothing in this file says why.
fn stuck_state_file(directory: &std::path::Path) -> StateStore {
    let root = directory.join("deleted folder");
    let store = StateStore::new(directory.join("state.json"));
    let state = serde_json::json!({
        "schema_version": 7,
        "pair": {
            "server_url": "https://drive.example.test",
            "account_email": "person@example.test",
            "workspace_id": "workspace",
            "workspace_name": "My files",
            "remote_root_id": null,
            "remote_root_name": null,
            "local_root": root,
            "local_root_identity": null,
        },
        "baseline": {},
        "change_cursor": 0,
        "reviews": [],
        "activity": [],
        "paused": false,
        "launch_at_login": true,
        "last_successful_sync": null,
        "last_error": null,
        "active_remote_session": {
            "server_url": "https://drive.example.test",
            "account_email": "person@example.test",
            "session_id": "saved-session",
            "expires_at": Utc::now() + Duration::days(20),
        },
        "pending_disconnect_cleanup": {
            "remote_retirement_confirmed": false,
            "marker": {
                "local_root": root,
                "marker": {
                    "schema_version": 1,
                    "workspace_id": "workspace",
                    "remote_root_id": null,
                    "server_url": "https://drive.example.test",
                },
            },
            "additional_markers": [],
            "credential_slots": [],
        },
    });
    std::fs::write(store.path(), state.to_string()).unwrap();
    store
}

/// Synthetic bearer of the session `saved-session`.
const ENDED_BEARER: &str = concat!(
    "sso.v1.eyJqdGkiOiJzYXZlZC1zZXNzaW9uIiwiZW1haWwiOiJwZXJzb25AZXhhbXBsZS50ZXN0IiwiaXN",
    "zdWVyIjoibG9jYWwtcGFzc3dvcmQiLCJleHBpcmVzX2F0Ijo0MTAyNDQ0ODAwfQ.opaque-signature"
);

fn sign_out_without_a_bearer(store: &StateStore, state: &mut DesktopState) -> CoreResult<()> {
    let empty = FakeCredentialStore::default();
    let stored = load_stored_credentials_from(state, &empty, &empty)?;
    assert!(stored.is_empty());
    tauri::async_runtime::block_on(retire_stored_sessions(
        store,
        state,
        &stored,
        |_, _| -> std::future::Ready<CoreResult<RemoteSessionRevocationOutcome>> {
            panic!("no bearer can revoke a session")
        },
        |_| -> std::future::Ready<CoreResult<LogoutOutcome>> { panic!("no bearer can log out") },
    ))
}

#[test]
fn a_session_that_drive_rejected_needs_no_sign_out() {
    let directory = tempfile::tempdir().unwrap();
    let store = stuck_state_file(directory.path());
    let mut state = store.load().unwrap();
    // Since 0.1.16 the 401 itself is remembered.
    let account = ("https://drive.example.test", "person@example.test");
    state.forget_rejected_session(account.0, account.1, ENDED_BEARER);
    sign_out_without_a_bearer(&store, &mut state).unwrap();
    assert!(store
        .load()
        .unwrap()
        .pending_disconnect_cleanup()
        .unwrap()
        .remote_retirement_confirmed());
}

#[test]
fn a_removal_stuck_since_0_1_15_finishes_once_the_person_leaves_the_session() {
    let directory = tempfile::tempdir().unwrap();
    let store = stuck_state_file(directory.path());
    let mut state = store.load().unwrap();
    let error = sign_out_without_a_bearer(&store, &mut state).unwrap_err();
    assert!(error.to_string().contains("saved sign-in is missing"));
    assert!(error
        .for_person()
        .ends_with("Choose \u{201c}Remove without signing out\u{201d}."));
    assert!(
        state.active_remote_session.is_some(),
        "a retry may still work"
    );

    assert!(state.abandon_remote_sessions());
    state
        .pending_disconnect_cleanup_mut()
        .unwrap()
        .confirm_remote_retirement();
    let mut state = state.into_disconnected(Utc::now());
    crate::application::linux::disconnect::complete_local_cleanup_with_slot_cleanup(
        &store,
        &mut state,
        DesktopState::finish_disconnect_cleanup,
        |_| Ok(()),
    )
    .unwrap();
    assert!(store.load().unwrap().uninstall_cleanup_ready());
}
