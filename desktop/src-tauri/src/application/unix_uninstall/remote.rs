//! Remote session retirement shared by Unix Disconnect and uninstall.

use std::collections::BTreeSet;

use shellx_drive_desktop_core::{
    CredentialStore, DesktopError, DesktopState, DriveHttpClient, Result as CoreResult, StateStore,
    SyncPair,
};

#[cfg(test)]
use shellx_drive_desktop_core::{
    LogoutOutcome, RemoteSessionRecord, RemoteSessionRevocationOutcome,
};

#[cfg(target_os = "linux")]
use shellx_drive_desktop_core::{
    LinuxCredentialStore as CanonicalStore, LinuxDesktopAgentCredentialStore as DeviceStore,
    PendingLinuxCredentialStore as PendingStore,
};
#[cfg(target_os = "macos")]
use shellx_drive_desktop_core::{
    MacOsCredentialStore as CanonicalStore, MacOsDesktopAgentCredentialStore as DeviceStore,
    PendingMacOsCredentialStore as PendingStore,
};

use crate::application::desktop_agent::turn_off_for_pending_disconnect;
use crate::session_identity::{
    canonical_credential_identity, pending_credential_slot, SessionIdentity,
};

#[cfg(all(test, target_os = "linux"))]
mod ended_session_tests;
#[cfg(test)]
mod identity_tests;
mod retirement;
#[cfg(all(test, target_os = "linux"))]
mod tests;
use retirement::retire_stored_sessions;

/// Retire remote sessions before a Unix caller deletes local state.
pub(crate) async fn retire_remote_credentials(
    store: &StateStore,
    state: &mut DesktopState,
    leave_session: bool,
) -> CoreResult<()> {
    let (canonical, pending) = (&CanonicalStore, &PendingStore);
    retire_remote_credentials_from(store, state, canonical, pending, leave_session).await
}

pub(crate) async fn retire_remote_credentials_from(
    store: &StateStore,
    state: &mut DesktopState,
    canonical: &dyn CredentialStore,
    pending: &dyn CredentialStore,
    leave_session: bool,
) -> CoreResult<()> {
    if state
        .pending_disconnect_cleanup()
        .is_some_and(|cleanup| cleanup.remote_retirement_confirmed())
    {
        return Ok(());
    }
    let stored = load_stored_credentials_from(state, canonical, pending)?;
    if let (Some(pair), Some(owner)) = (&state.pair, owner_of(state, &stored)) {
        cancel_uploads(store, pair, &owner.token).await;
    }
    revoke_desktop_agent_device(store, state, &stored, leave_session).await?;
    retire_stored_sessions(
        store,
        state,
        &stored,
        |credential, record| {
            let server_url = credential.identity.server_url.clone();
            let token = credential.token.clone();
            let session_id = record.session_id.clone();
            async move {
                DriveHttpClient::new(&server_url)?
                    .revoke_session(&token, &session_id)
                    .await
            }
        },
        |credential| {
            let server_url = credential.identity.server_url.clone();
            let token = credential.token.clone();
            async move { DriveHttpClient::new(&server_url)?.logout(&token).await }
        },
    )
    .await
}

/// Nobody will go on with them, and Drive would hold their space for a day.
async fn cancel_uploads(store: &StateStore, pair: &SyncPair, token: &str) {
    if let Ok(client) = DriveHttpClient::new(&pair.server_url) {
        client.cancel_open_uploads(token, store, pair).await;
    }
}

/// The sign-in of the account whose locations these are.
fn owner_of<'a>(
    state: &DesktopState,
    stored: &'a [StoredCredential],
) -> Option<&'a StoredCredential> {
    let pair = state.pair.as_ref()?;
    stored.iter().find(|credential| {
        credential.identity.server_url == pair.server_url.trim_end_matches('/')
            && credential
                .identity
                .email
                .eq_ignore_ascii_case(pair.account_email.trim())
    })
}

async fn revoke_desktop_agent_device(
    store: &StateStore,
    state: &mut DesktopState,
    stored: &[StoredCredential],
    leave_session: bool,
) -> CoreResult<()> {
    if !state.desktop_agent_control.enabled {
        return Ok(());
    }
    let owner = owner_of(state, stored).map(|owner| owner.token.as_str());
    turn_off_for_pending_disconnect(state, owner, &DeviceStore, leave_session).await?;
    store.save(state)
}

fn load_stored_credentials_from(
    state: &DesktopState,
    canonical: &dyn CredentialStore,
    pending: &dyn CredentialStore,
) -> CoreResult<Vec<StoredCredential>> {
    use shellx_drive_desktop_core::DisconnectCredentialNamespace;
    let intent = state.pending_disconnect_cleanup().ok_or_else(|| {
        DesktopError::InvalidState(
            "Remote retirement requires the exact connection cleanup journal.".into(),
        )
    })?;
    let mut stored = Vec::new();
    for slot in &intent.credential_slots {
        match slot.namespace {
            DisconnectCredentialNamespace::Canonical => {
                let identity = canonical_credential_identity(state, &slot.account_key)?;
                if let Some(token) = canonical.get(&slot.account_key)? {
                    stored.push(StoredCredential {
                        identity,
                        token,
                        session_id: None,
                    });
                }
            }
            DisconnectCredentialNamespace::PendingCandidate => {
                let locator = pending_credential_slot(state, &slot.account_key)?;
                if let Some(token) = pending.get(&slot.account_key)? {
                    stored.push(StoredCredential {
                        identity: locator.identity,
                        token,
                        session_id: Some(locator.session_id),
                    });
                }
            }
            DisconnectCredentialNamespace::DesktopAgentDevice
            | DisconnectCredentialNamespace::DesktopAgentDeviceScoped => {}
        }
    }
    Ok(stored)
}

fn direct_sessions(state: &DesktopState, stored: &[StoredCredential]) -> BTreeSet<String> {
    let mut sessions = BTreeSet::new();
    for credential in stored {
        if let Some(session_id) = &credential.session_id {
            sessions.insert(session_id.clone());
        } else if let Some(record) = state.active_remote_session.as_ref().filter(|record| {
            record.identity_matches(&credential.identity.server_url, &credential.identity.email)
        }) {
            sessions.insert(record.session_id.clone());
        }
    }
    sessions
}

struct StoredCredential {
    identity: SessionIdentity,
    token: String,
    session_id: Option<String>,
}

fn remove_direct_session_record(state: &mut DesktopState, credential: &StoredCredential) {
    let matches_identity = |record: &shellx_drive_desktop_core::RemoteSessionRecord| {
        record.identity_matches(&credential.identity.server_url, &credential.identity.email)
            && credential
                .session_id
                .as_ref()
                .is_none_or(|session_id| record.session_id == *session_id)
    };
    if state
        .active_remote_session
        .as_ref()
        .is_some_and(matches_identity)
    {
        state.active_remote_session = None;
    }
    if state
        .pending_candidate_session
        .as_ref()
        .is_some_and(matches_identity)
    {
        state.pending_candidate_session = None;
    }
    state
        .pending_remote_revocations
        .retain(|record| !matches_identity(record));
}
