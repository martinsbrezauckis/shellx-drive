use std::time::Duration;

use shellx_drive_desktop_core::{DesktopError, DisconnectRequest, Result as CoreResult};

use super::Runtime;

const SYNC_CANCELLATION_POLL: Duration = Duration::from_millis(20);
/// Longer than one request to Drive may take.
const STOP_LIMIT: Duration = Duration::from_secs(60);

/// Request cooperative sync cancellation and wait without holding either the
/// coordinator or authentication-publication mutex. The pending request keeps
/// new sync and lifecycle work fenced until its caller promotes it after
/// acquiring the publication mutex.
pub(crate) async fn request_disconnect_after_sync(
    runtime: &Runtime,
) -> CoreResult<DisconnectRequest> {
    let request = runtime.coordinator.request_disconnect()?;
    while !request.is_ready()? {
        tokio::time::sleep(SYNC_CANCELLATION_POLL).await;
    }
    Ok(request)
}

/// Stop a running pass for something that takes a moment, such as Pause. A large
/// upload takes hours: it ends after its current piece and goes on from there
/// later. A large download ends at once and begins anew. What cannot end in time is
/// left alone.
pub(crate) async fn stop_sync(runtime: &Runtime) -> CoreResult<DisconnectRequest> {
    let stopped = tokio::time::timeout(STOP_LIMIT, request_disconnect_after_sync(runtime)).await;
    stopped.unwrap_or(Err(DesktopError::SyncAlreadyRunning))
}
