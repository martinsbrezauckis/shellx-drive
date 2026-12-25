//! Linux polling and reconciliation command admission.

mod polling;
pub(crate) mod reviews;

pub(crate) use polling::start_polling;
pub(super) use polling::stop_polling;

use shellx_drive_desktop_core::{DesktopError, Result as CoreResult};
use tauri::{AppHandle, Manager, State};

pub(super) use crate::application::commands::present_error;
use crate::application::{
    connections::ConnectionManager,
    sync_terminal::failure::{persist_terminal_failure, TerminalFailure},
    unix_sync::reconcile_all_roots,
    DesktopView, Runtime,
};

use super::{
    roots,
    shell::{notify_actionable, update_tray},
};

#[tauri::command]
pub(super) async fn sync_now(
    app: AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(present_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(present_error)?;
    sync_or_recheck(&app, &runtime, false).await
}

#[tauri::command]
pub(super) async fn recheck_reviews(
    app: AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(present_error)?;
    sync_or_recheck(&app, &runtime, true).await
}

#[tauri::command]
pub(super) async fn set_paused(
    app: AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    paused: bool,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(present_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(present_error)?;
    crate::application::lifecycle::persist_paused_state(&runtime, paused)
        .await
        .map_err(present_error)?;
    super::shell::update_tray(&app, &runtime);
    Ok(runtime.view())
}

pub(crate) async fn sync_or_recheck(
    app: &AppHandle,
    runtime: &Runtime,
    recheck: bool,
) -> Result<DesktopView, String> {
    sync_with_schedule(app, runtime, recheck, false).await
}

async fn sync_with_schedule(
    app: &AppHandle,
    runtime: &Runtime,
    recheck: bool,
    scheduled: bool,
) -> Result<DesktopView, String> {
    let result = run_sync_or_recheck(app, runtime, recheck, scheduled).await;
    runtime.mark_sync_check_finished();
    result
}

async fn run_sync_or_recheck(
    app: &AppHandle,
    runtime: &Runtime,
    recheck: bool,
    scheduled: bool,
) -> Result<DesktopView, String> {
    runtime
        .require_candidate_recovery_complete()
        .map_err(present_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(present_error)?;
    let manager = app.state::<ConnectionManager>();
    if let Err(error) = manager.validate_connection_folders(runtime).await {
        return settle(app, runtime, Err(error));
    }
    let _permit = manager
        .acquire_sync_permit_for(runtime)
        .await
        .map_err(present_error)?;
    if scheduled
        && !runtime
            .sync_check_delay(manager.effective_interval(runtime))
            .is_zero()
    {
        return Ok(runtime.view());
    }
    // A connection may have been removed or offboarded while queued fairly.
    runtime
        .require_candidate_recovery_complete()
        .and_then(|()| runtime.ensure_disconnect_cleanup_complete())
        .map_err(present_error)?;
    if !scheduled {
        runtime.coordinator.forget_listings();
    }
    if let Err(error) = roots::refresh_authorized_roots(runtime).await {
        if matches!(error, DesktopError::SyncAlreadyRunning) {
            return Err(present_error(error));
        }
        return settle(app, runtime, Err(error));
    }
    let mut run = runtime.coordinator.begin_run().map_err(present_error)?;
    if recheck && !run.has_any_reviews() {
        return Err("There is no pending review to recheck.".to_string());
    }
    runtime.require_pair_credential().map_err(present_error)?;
    update_tray(app, runtime);
    let result = reconcile_all_roots(runtime, &mut run, recheck).await;
    settle(app, runtime, result)
}

fn settle(
    app: &AppHandle,
    runtime: &Runtime,
    result: CoreResult<()>,
) -> Result<DesktopView, String> {
    runtime.local_usage_cache.invalidate();
    if let Err(error) = result {
        match persist_terminal_failure(runtime, error).map_err(present_error)? {
            TerminalFailure::Admission(DesktopError::NeedsReconnect) => {
                update_tray(app, runtime);
                return Ok(runtime.view());
            }
            TerminalFailure::Admission(error) => return Err(present_error(error)),
            TerminalFailure::Offline => {
                update_tray(app, runtime);
                return Ok(runtime.view());
            }
            TerminalFailure::Persistent(error) => {
                update_tray(app, runtime);
                notify_actionable(app, runtime, true);
                return Err(present_error(error));
            }
        }
    }
    runtime.save().map_err(present_error)?;
    update_tray(app, runtime);
    notify_actionable(app, runtime, true);
    Ok(runtime.view())
}
