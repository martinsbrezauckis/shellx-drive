//! Platform-neutral lifecycle state transitions.

use shellx_drive_desktop_core::{
    DesktopError, DisconnectRequest, LifecycleOperation, Result as CoreResult,
};

use super::Runtime;

/// The native shell decides how to repaint its tray after this transition;
/// persistence itself has no Windows-specific behavior.
///
/// A pass that is running ends first: whoever chooses Pause during a large upload
/// does not want to wait until it is complete.
pub(crate) async fn persist_paused_state(runtime: &Runtime, paused: bool) -> CoreResult<()> {
    let mut stopped = super::stop_sync(runtime).await?;
    let _auth_publication = runtime.auth_publication.lock().await;
    // A Disconnect journal is the exact authority for the retained local
    // tree. Do not publish any other lifecycle state while that cleanup is
    // unfinished, even a pause preference.
    runtime.ensure_disconnect_cleanup_complete()?;
    let mut operation = begin_stopped(&mut stopped)?;
    let mut candidate = runtime.coordinator.snapshot();
    candidate.set_all_pairs_paused(paused);
    runtime.store.save(&candidate)?;
    operation.finish_state(candidate);
    Ok(())
}

/// Take a server for a change that a person has asked for, such as one more location,
/// after `stop_sync`. That comes before the lock of the sign-in, because the pass may need
/// the lock to end. The next pass goes on where this one was.
pub(crate) fn begin_stopped(stopped: &mut DisconnectRequest) -> CoreResult<LifecycleOperation> {
    stopped.try_begin()?.ok_or(DesktopError::SyncAlreadyRunning)
}

#[cfg(test)]
mod tests;
