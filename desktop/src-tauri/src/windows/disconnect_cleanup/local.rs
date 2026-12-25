//! Exact local Disconnect cleanup steps and durable acknowledgements.

use super::*;
use shellx_drive_desktop_core::DisconnectMarkerCleanup;

pub(crate) const DISCONNECT_CLEANUP_PENDING_ERROR: &str =
    "Disconnect local cleanup remains pending; retry Disconnect to complete it.";

/// Resume only a cleanup whose disconnected projection was already durable.
/// A retained pair means remote retirement did not reach its commit point, so
/// local marker and credential deletion remain prohibited.
pub(crate) fn resume_disconnected_local_cleanup(
    store: &StateStore,
    state: &mut DesktopState,
) -> CoreResult<()> {
    if state
        .pending_disconnect_cleanup()
        .is_some_and(DisconnectCleanupIntent::remote_retirement_confirmed)
        && state.pair.is_none()
    {
        complete_pending_local_cleanup(store, state)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

pub(crate) fn persist_disconnect_cleanup_intent(
    runtime: &Runtime,
    state: &mut DesktopState,
) -> CoreResult<()> {
    if state.has_pending_disconnect_cleanup() {
        return Ok(());
    }
    let intent = DisconnectCleanupIntent::for_disconnect_pairs(
        state.pairs().cloned().collect(),
        scoped_credential_slots(runtime, state)?,
    )?;
    let mut next = state.clone();
    next.begin_disconnect_cleanup(intent)?;
    runtime.store.save(&next)?;
    *state = next;
    Ok(())
}

pub(crate) fn scoped_credential_slots(
    runtime: &Runtime,
    state: &DesktopState,
) -> CoreResult<Vec<shellx_drive_desktop_core::DisconnectCredentialSlot>> {
    use shellx_drive_desktop_core::{DisconnectCredentialNamespace, DisconnectCredentialSlot};
    let session = runtime.session.lock().expect("session lock").clone();
    let canonical =
        pending_session_retirement::owned_canonical_keys(runtime, state, session.as_ref())
            .into_iter()
            .map(|account_key| DisconnectCredentialSlot {
                namespace: DisconnectCredentialNamespace::Canonical,
                account_key,
            });
    let pending = pending_session_retirement::owned_pending_slots(state)?
        .into_iter()
        .map(|slot| DisconnectCredentialSlot {
            namespace: DisconnectCredentialNamespace::PendingCandidate,
            account_key: slot.account_key,
        });
    let agent = crate::application::desktop_agent::scoped_device_cleanup_slot(state)?.into_iter();
    let mut slots = canonical.chain(pending).chain(agent).collect::<Vec<_>>();
    slots.sort();
    slots.dedup();
    Ok(slots)
}

/// Save progress only after the exact local side effect succeeded. The working
/// state is cloned first, so a failed save leaves the in-memory retry journal
/// intact as well as the durable one.
fn save_cleanup_progress(
    store: &StateStore,
    state: &mut DesktopState,
    advance: impl FnOnce(&mut DisconnectCleanupIntent) -> CoreResult<()>,
) -> CoreResult<()> {
    let mut next = state.clone();
    advance(next.pending_disconnect_cleanup_mut().ok_or_else(|| {
        DesktopError::InvalidState("disconnect cleanup was not pending".to_string())
    })?)?;
    store.save(&next)?;
    *state = next;
    Ok(())
}

/// Remove what the app made in a folder that is no longer used, and its marker only
/// from the exact folder it was written to. Whatever is in the folder, this ends.
pub(crate) fn clean_disconnected_folder(marker: &DisconnectMarkerCleanup) {
    // Nobody looks for a file of the person beside it any more after that.
    if let Ok(Some(_held)) =
        pair_root_identity::guard_disconnected_pair_root(&marker.local_root, &marker.marker)
    {
        replacement::put_back_in(&marker.local_root);
        remove_interrupted_transfers(&marker.local_root);
    }
    shellx_drive_desktop_core::remove_location(marker, || {
        let root_guard =
            pair_root_identity::guard_disconnected_pair_root(&marker.local_root, &marker.marker)?;
        if root_guard.is_some() {
            pair_marker::remove(&marker.local_root, &marker.marker)?;
        }
        // Its handles end here. They would keep the folder from being removed.
        Ok(root_guard.is_some())
    });
}

/// Delete exact local items with independently persisted acknowledgements.
pub(crate) fn complete_pending_local_cleanup(
    store: &StateStore,
    state: &mut DesktopState,
) -> CoreResult<()> {
    complete_local_cleanup_with_finalizer(store, state, DesktopState::finish_disconnect_cleanup)
}

pub(crate) fn complete_local_cleanup_with_finalizer(
    store: &StateStore,
    state: &mut DesktopState,
    finalize: impl FnOnce(&mut DesktopState) -> CoreResult<()>,
) -> CoreResult<()> {
    if !state
        .pending_disconnect_cleanup()
        .is_some_and(DisconnectCleanupIntent::remote_retirement_confirmed)
    {
        return Err(DesktopError::InvalidState(
            "disconnect local cleanup cannot run before remote retirement is confirmed".to_string(),
        ));
    }
    while let Some(marker) = state
        .pending_disconnect_cleanup()
        .and_then(|cleanup| cleanup.marker.clone())
    {
        clean_disconnected_folder(&marker);
        save_cleanup_progress(store, state, |cleanup| {
            cleanup.acknowledge_marker();
            Ok(())
        })?;
    }

    while let Some(slot) = state
        .pending_disconnect_cleanup()
        .and_then(|cleanup| cleanup.next_credential_slot().cloned())
    {
        WindowsCredentialStore::delete_and_verify_disconnect_credential_slot(&slot)?;
        save_cleanup_progress(store, state, |cleanup| {
            cleanup.acknowledge_credential_slot(&slot)
        })?;
    }

    if state.has_pending_disconnect_cleanup() {
        shellx_drive_desktop_core::forget_open_uploads(store)?;
        let mut next = state.clone();
        finalize(&mut next)?;
        if next.last_error.as_deref() == Some(DISCONNECT_CLEANUP_PENDING_ERROR) {
            next.last_error = None;
        }
        store.save(&next)?;
        *state = next;
    }
    Ok(())
}
