use std::future::ready;

use shellx_drive_desktop_core::{
    desktop_agent_enrollment_fingerprint, DisconnectCleanupIntent, FakeCredentialStore, SyncPair,
};

use super::*;

fn rejected() -> CoreResult<()> {
    Err(DesktopError::Server {
        status: 401,
        message: "sign-in was not accepted".to_string(),
    })
}

fn offline() -> CoreResult<()> {
    Err(DesktopError::Server {
        status: 503,
        message: "the Drive server is temporarily unavailable".to_string(),
    })
}

fn outcome(as_owner: CoreResult<()>, as_device: CoreResult<()>) -> bool {
    tauri::async_runtime::block_on(turn_off(ready(as_owner), ready(as_device))).is_ok()
}

#[test]
fn an_ended_sign_in_leaves_the_device_to_retire_itself() {
    let no_sign_in = || Err(DesktopError::NeedsReconnect);
    assert!(outcome(Ok(()), offline()), "the owner's sign-in is enough");
    for ended in [no_sign_in(), rejected()] {
        assert!(outcome(ended, Ok(())), "the device retired itself");
    }
    assert!(outcome(no_sign_in(), rejected()), "Drive ended the device");
    assert!(!outcome(no_sign_in(), offline()), "control may still be on");
    assert!(!outcome(offline(), Ok(())), "a retry can still sign out");
}

/// Remote agent control is on and Drive cannot be reached: nothing listens at
/// this address.
fn controlled() -> (DesktopState, SyncPair) {
    let pair = SyncPair {
        server_url: "https://127.0.0.1:9".to_string(),
        account_email: "person@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: "/tmp/Drive".into(),
        local_root_identity: None,
    };
    let fingerprint = desktop_agent_enrollment_fingerprint(&pair.server_url, &pair.account_email);
    let mut state = DesktopState::default();
    state.configure_pair(pair.clone()).unwrap();
    state
        .desktop_agent_control
        .enroll("device-1".to_string(), None, fingerprint)
        .unwrap();
    (state, pair)
}

fn pending_removal() -> DesktopState {
    let (mut state, pair) = controlled();
    let intent = DisconnectCleanupIntent::for_disconnect_pairs(vec![pair], Vec::new()).unwrap();
    state.begin_disconnect_cleanup(intent).unwrap();
    state
}

/// The owner's sign-in is gone in every one of these removals.
fn remove(
    state: &mut DesktopState,
    devices: &FakeCredentialStore,
    leave_session: bool,
) -> CoreResult<()> {
    tauri::async_runtime::block_on(turn_off_for_pending_disconnect(
        state,
        None,
        devices,
        leave_session,
    ))
}

#[test]
fn a_lost_device_credential_does_not_prove_that_control_is_off() {
    let devices = FakeCredentialStore::default();
    let mut state = pending_removal();
    let before = state.clone();
    let error = remove(&mut state, &devices, false).expect_err("Drive confirmed nothing");
    assert!(
        error.to_string().contains("could not be turned off"),
        "{error}"
    );
    assert_eq!(state, before, "the removal and agent control stay pending");
    assert!(!state.abandon_remote_sessions(), "control is still on");
}

#[test]
fn leaving_without_signing_out_completes_when_the_device_credential_is_lost() {
    let devices = FakeCredentialStore::default();
    let mut state = pending_removal();
    remove(&mut state, &devices, true).unwrap();
    assert!(!state.desktop_agent_control.enabled);
    assert!(state.abandon_remote_sessions());
    state
        .pending_disconnect_cleanup_mut()
        .unwrap()
        .confirm_remote_retirement();
    let state = state.into_disconnected(chrono::Utc::now());
    assert!(state.pair.is_none() && !state.desktop_agent_control.enabled);
}

#[test]
fn a_present_device_credential_still_has_to_turn_control_off_first() {
    let mut state = pending_removal();
    let key = state.desktop_agent_control.credential_key.clone().unwrap();
    let devices = FakeCredentialStore::default();
    devices.set(&key, "sxdad_present").unwrap();
    for leave_session in [false, true] {
        remove(&mut state, &devices, leave_session).expect_err("Drive is not reachable");
        assert!(state.desktop_agent_control.enabled);
    }
}

#[test]
fn only_a_pending_removal_turns_control_off() {
    let (mut state, _) = controlled();
    remove(&mut state, &FakeCredentialStore::default(), true).expect_err("no removal is pending");
}
