//! Turn remote agent control off before its connection is removed.

use std::future::Future;

use shellx_drive_desktop_core::{
    CredentialStore, DesktopAgentDeviceAssertion, DesktopAgentObservedStatus, DesktopError,
    DesktopState, DriveHttpClient, Result as CoreResult,
};

use super::{current_agent_assertion, current_device_credential_key, Runtime};

/// Persisted Disconnect intent freezes this exact broker device before any
/// remote retirement or local credential deletion. A failure leaves the
/// cleanup journal intact and prevents cleanup from advancing.
pub(crate) async fn freeze_for_pending_disconnect(runtime: &Runtime) -> CoreResult<()> {
    let state = runtime.coordinator.snapshot();
    let Some(device_id) = state
        .desktop_agent_control
        .device_id
        .as_deref()
        .filter(|_| state.desktop_agent_control.enabled)
    else {
        return Ok(());
    };
    let key = current_device_credential_key(&state)?;
    let Some(credential) = runtime.platform.desktop_agent_credentials().get(&key)? else {
        return Ok(());
    };
    let assertion = current_agent_assertion(runtime)?;
    if !assertion.pending_disconnect_cleanup {
        return Err(DesktopError::InvalidState(
            "desktop-agent freeze requires durable Disconnect cleanup".to_string(),
        ));
    }
    let session = runtime.current_session()?;
    let client = DriveHttpClient::new(&session.server_url)?;
    accept_rejected_device(
        client
            .heartbeat_desktop_agent_device(device_id, &credential, &assertion)
            .await,
    )
}

/// Turn remote agent control off in Drive, then in the state the caller saves.
/// The owner's sign-in does it while Drive accepts it. After that sign-in has
/// ended or is lost, the device retires with its own credential. Offline, or
/// with a locked credential store, control stays on and the removal waits.
///
/// When that credential is lost too, Drive still accepts any other copy of it
/// until the session that enrolled the device ends. Only `leave_session`, the
/// person's choice to remove without signing out, goes on from there.
pub(crate) async fn turn_off_for_pending_disconnect(
    state: &mut DesktopState,
    owner_bearer: Option<&str>,
    device_credentials: &dyn CredentialStore,
    leave_session: bool,
) -> CoreResult<()> {
    if !state.desktop_agent_control.enabled {
        return Ok(());
    }
    if !state.has_pending_disconnect_cleanup() {
        return Err(DesktopError::InvalidState(
            "desktop-agent revoke requires durable Disconnect cleanup".to_string(),
        ));
    }
    let key = current_device_credential_key(state)?;
    let pair = state.pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
    let control = &state.desktop_agent_control;
    let device_id = control.device_id.as_deref().unwrap_or_default();
    let assertion = DesktopAgentDeviceAssertion {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        pair_fingerprint: control.pair_fingerprint.clone().unwrap_or_default(),
        status: DesktopAgentObservedStatus::Error,
        pending_disconnect_cleanup: true,
        candidate_recovery: false,
        last_terminal_command_id: control.last_terminal_command_id.clone(),
    };
    let client = DriveHttpClient::new(&pair.server_url)?;
    turn_off(
        async {
            let bearer = owner_bearer.ok_or(DesktopError::NeedsReconnect)?;
            client.revoke_desktop_agent_device(device_id, bearer).await
        },
        async {
            let Some(credential) = device_credentials.get(&key)? else {
                return if leave_session {
                    Ok(())
                } else {
                    Err(DesktopError::Credential(
                        "Remote agent control could not be turned off, because the saved sign-in of this computer is missing. Choose \u{201c}Remove without signing out\u{201d}."
                            .to_string(),
                    ))
                };
            };
            client
                .retire_desktop_agent_device(device_id, &credential, &assertion)
                .await
        },
    )
    .await?;
    state.clear_desktop_agent_disconnect_retirement_block()?;
    state.retire_desktop_agent_control();
    Ok(())
}

/// This computer cannot turn control off itself. A locked credential store is
/// not a lost credential.
pub(crate) fn device_credential_is_lost(
    state: &DesktopState,
    device_credentials: &dyn CredentialStore,
) -> bool {
    state.desktop_agent_control.enabled
        && current_device_credential_key(state)
            .and_then(|key| device_credentials.get(&key))
            .is_ok_and(|credential| credential.is_none())
}

async fn turn_off(
    as_owner: impl Future<Output = CoreResult<()>>,
    as_device: impl Future<Output = CoreResult<()>>,
) -> CoreResult<()> {
    match as_owner.await {
        Err(DesktopError::NeedsReconnect | DesktopError::Server { status: 401, .. }) => {
            accept_rejected_device(as_device.await)
        }
        result => result,
    }
}

/// Drive serves a device only while it is enrolled and the session that
/// enrolled it is active. A rejected device can no longer receive commands.
fn accept_rejected_device(result: CoreResult<()>) -> CoreResult<()> {
    match result {
        Err(DesktopError::Server { status: 401, .. }) => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests;
