//! When a pass runs on macOS, and what its end shows. The pass is the one of Linux.

use shellx_drive_desktop_core::DesktopError;
use tauri::{Manager, State};

use super::*;
use crate::application::unix_sync::reconcile_all_roots;

mod polling;
mod result;

pub(crate) use polling::start_polling;
pub(super) use polling::stop_polling;
pub(super) use result::settle_result;
use result::settle_root_refresh_failure;

#[tauri::command]
pub(super) async fn sync_now(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(macos_error)?;
    sync_now_impl(&app, &runtime).await
}

#[tauri::command]
pub(super) async fn recheck_reviews(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(macos_error)?;
    recheck_reviews_impl(&app, &runtime).await
}

pub(crate) async fn sync_now_impl(
    app: &tauri::AppHandle,
    runtime: &Runtime,
) -> Result<DesktopView, String> {
    sync_roots_impl(app, runtime, false).await
}

/// Only plans. Nothing is transferred.
pub(crate) async fn recheck_reviews_impl(
    app: &tauri::AppHandle,
    runtime: &Runtime,
) -> Result<DesktopView, String> {
    sync_roots_impl(app, runtime, true).await
}

async fn sync_roots_impl(
    app: &tauri::AppHandle,
    runtime: &Runtime,
    recheck_only: bool,
) -> Result<DesktopView, String> {
    let result = sync_roots_pass(app, runtime, recheck_only, None).await;
    runtime.mark_sync_check_finished();
    result
}

async fn sync_roots_pass(
    app: &tauri::AppHandle,
    runtime: &Runtime,
    recheck_only: bool,
    poll_generation: Option<u64>,
) -> Result<DesktopView, String> {
    runtime
        .require_candidate_recovery_complete()
        .map_err(macos_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(macos_error)?;
    let manager = app.state::<ConnectionManager>();
    if let Err(error) = manager.validate_connection_folders(runtime).await {
        return settle_result(app, runtime, Err(error));
    }
    let _permit = manager
        .acquire_sync_permit_for(runtime)
        .await
        .map_err(macos_error)?;
    if !polling::scheduled_check_is_due(&manager, runtime, poll_generation)? {
        return Ok(runtime.view());
    }
    runtime
        .require_candidate_recovery_complete()
        .and_then(|()| runtime.ensure_disconnect_cleanup_complete())
        .map_err(macos_error)?;
    if poll_generation.is_none() {
        runtime.coordinator.forget_listings();
    }
    if let Err(error) = pairing::refresh_authorized_roots(runtime).await {
        return settle_root_refresh_failure(app, runtime, error);
    }
    let mut run = runtime.coordinator.begin_run().map_err(macos_error)?;
    if recheck_only && !run.has_any_reviews() {
        return Err("There is no pending review to recheck.".to_string());
    }
    let result = reconcile_all_roots(runtime, &mut run, recheck_only).await;
    settle_result(app, runtime, result)
}
