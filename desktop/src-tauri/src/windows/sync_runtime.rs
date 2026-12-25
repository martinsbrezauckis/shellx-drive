//! Serialized scoped-root reconciliation and polling.
//!
//! The legacy workspace manifest intentionally does not appear here: every
//! desktop pass obtains the server's current authority for the active opaque
//! root before inspecting or changing the corresponding local tree.

use super::*;

use crate::application::sync_terminal::{
    failure::{persist_terminal_failure, TerminalFailure},
    session::{admit_persisted_all_roots, is_user_session_unauthorized},
    SyncCycleTerminal,
};
use crate::session_identity::SessionIdentity;
use root_sync::refresh_authorized_roots;
use shellx_drive_desktop_core::sync_location;

/// A conservative state poller replaces a fragile filesystem watcher. It
/// invokes exactly the same scoped-root paths as the manual commands.
pub(super) fn start_polling(app: &tauri::AppHandle, runtime: &Runtime) {
    let manager = app.state::<ConnectionManager>();
    let Some(runtime) = manager
        .all_runtimes()
        .into_iter()
        .find(|candidate| std::ptr::eq(candidate.as_ref(), runtime))
    else {
        return;
    };
    if !manager.may_sync(&runtime) {
        return;
    }
    if runtime
        .coordinator
        .snapshot()
        .has_pending_disconnect_cleanup()
    {
        return;
    }
    if runtime.polling_enabled.swap(true, Ordering::AcqRel) {
        return;
    }
    let generation = runtime.poll_generation.fetch_add(1, Ordering::AcqRel) + 1;
    runtime.begin_schedule();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let manager = handle.state::<ConnectionManager>();
            let interval = manager.effective_interval(&runtime);
            tokio::time::sleep(runtime.schedule_sleep(interval)).await;
            if !runtime.polling_enabled.load(Ordering::Acquire)
                || runtime.poll_generation.load(Ordering::Acquire) != generation
            {
                break;
            }
            let interval = manager.effective_interval(&runtime);
            if !runtime.sync_check_delay(interval).is_zero() || !manager.may_sync(&runtime) {
                continue;
            }
            if !runtime.may_start_scheduled_check() {
                continue;
            }
            let result = sync_now_pass(&handle, &runtime, Some(generation)).await;
            if runtime.poll_generation.load(Ordering::Acquire) == generation {
                runtime.mark_sync_check_finished();
            }
            if let Err(error) = result {
                eprintln!("ShellX Drive automatic poll did not complete: {error}");
            }
        }
    });
}

pub(super) fn stop_polling(runtime: &Runtime) {
    runtime.polling_enabled.store(false, Ordering::Release);
    runtime.poll_generation.fetch_add(1, Ordering::AcqRel);
}

#[tauri::command]
pub(super) async fn sync_now(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(user_error)?;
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
        .map_err(user_error)?;
    recheck_reviews_impl(&app, &runtime).await
}

pub(crate) async fn sync_now_impl(
    app: &tauri::AppHandle,
    runtime: &Runtime,
) -> Result<DesktopView, String> {
    let result = sync_now_pass(app, runtime, None).await;
    runtime.mark_sync_check_finished();
    result
}

async fn sync_now_pass(
    app: &tauri::AppHandle,
    runtime: &Runtime,
    poll_generation: Option<u64>,
) -> Result<DesktopView, String> {
    runtime
        .require_candidate_recovery_complete()
        .map_err(user_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(user_error)?;
    let manager = app.state::<ConnectionManager>();
    if let Err(error) = manager.validate_connection_folders(runtime).await {
        return settle_reconciliation_result(app, runtime, Err(error));
    }
    let _permit = manager
        .acquire_sync_permit_for(runtime)
        .await
        .map_err(user_error)?;
    if poll_generation.is_some_and(|generation| {
        !runtime.polling_enabled.load(Ordering::Acquire)
            || runtime.poll_generation.load(Ordering::Acquire) != generation
    }) {
        return Err(
            "This automatic sync check was canceled by a newer connection operation.".to_string(),
        );
    }
    if poll_generation.is_some() {
        let interval = manager.effective_interval(runtime);
        // A manual check may have completed while this poll waited fairly.
        // Keep its new deadline instead of starting queued catch-up work.
        if !runtime.sync_check_delay(interval).is_zero() {
            return Ok(runtime.view());
        }
    }
    runtime
        .require_candidate_recovery_complete()
        .and_then(|()| runtime.ensure_disconnect_cleanup_complete())
        .map_err(user_error)?;
    if poll_generation.is_none() {
        runtime.coordinator.forget_listings();
    }
    // Refresh discovery before reserving a reconciliation run. This is the
    // authority revocation boundary for startup, manual, and periodic sync.
    if let Err(error) = refresh_authorized_roots(runtime).await {
        if matches!(error, DesktopError::SyncAlreadyRunning) {
            return Err(user_error(error));
        }
        return settle_reconciliation_result(app, runtime, Err(error));
    }
    let mut run = runtime.coordinator.begin_run().map_err(user_error)?;
    runtime.require_pair_credential().map_err(user_error)?;
    update_tray(app, runtime);
    let result = reconcile_all_roots(runtime, &mut run, false).await;
    settle_reconciliation_result(app, runtime, result)
}

/// Recheck after a confirmed recovery. It deliberately plans only and never
/// transfers ordinary work while a review remains pending.
pub(crate) async fn recheck_reviews_impl(
    app: &tauri::AppHandle,
    runtime: &Runtime,
) -> Result<DesktopView, String> {
    let result = recheck_reviews_pass(app, runtime).await;
    runtime.mark_sync_check_finished();
    result
}

async fn recheck_reviews_pass(
    app: &tauri::AppHandle,
    runtime: &Runtime,
) -> Result<DesktopView, String> {
    runtime
        .require_candidate_recovery_complete()
        .map_err(user_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(user_error)?;
    let manager = app.state::<ConnectionManager>();
    if let Err(error) = manager.validate_connection_folders(runtime).await {
        return settle_reconciliation_result(app, runtime, Err(error));
    }
    let _permit = manager
        .acquire_sync_permit_for(runtime)
        .await
        .map_err(user_error)?;
    runtime
        .require_candidate_recovery_complete()
        .and_then(|()| runtime.ensure_disconnect_cleanup_complete())
        .map_err(user_error)?;
    if let Err(error) = refresh_authorized_roots(runtime).await {
        if matches!(error, DesktopError::SyncAlreadyRunning) {
            return Err(user_error(error));
        }
        return settle_reconciliation_result(app, runtime, Err(error));
    }
    let mut run = runtime.coordinator.begin_run().map_err(user_error)?;
    if !run.has_any_reviews() {
        return Err("There is no pending review to recheck.".to_string());
    }
    runtime.require_pair_credential().map_err(user_error)?;
    update_tray(app, runtime);
    let result = reconcile_all_roots(runtime, &mut run, true).await;
    settle_reconciliation_result(app, runtime, result)
}

/// Reconcile every materialized root for the one signed-in server/account.
/// The UI's selected location is only a display choice: each temporary profile
/// activation happens inside this already-reserved run and is restored before
/// the complete state is published.
pub(super) async fn reconcile_all_roots(
    runtime: &Runtime,
    run: &mut SyncRun,
    recheck_only: bool,
) -> CoreResult<()> {
    let session = runtime.current_session()?;
    let captured_bearer = runtime.current_token(&session)?;
    shellx_drive_desktop_core::with_cycle_read_budget(
        shellx_drive_desktop_core::sync_cycle_local_read_limit(),
        reconcile_all_roots_with_captured_session(
            runtime,
            run,
            recheck_only,
            &session,
            &captured_bearer,
        ),
    )
    .await
}

async fn reconcile_all_roots_with_captured_session(
    runtime: &Runtime,
    run: &mut SyncRun,
    recheck_only: bool,
    session: &SessionIdentity,
    captured_bearer: &str,
) -> CoreResult<()> {
    let selected_pair_id = run.selected_pair_id()?;
    let mut terminal = SyncCycleTerminal::default();
    run.save_progress_in(&runtime.store);
    #[cfg(not(test))]
    let limits = shellx_drive_desktop_core::SyncPassLimits::default();
    #[cfg(test)]
    let limits = super::story_tests::limits();
    let mut cycle_budget = SyncCycleBudget::new(limits);
    #[cfg(not(test))]
    let reads = shellx_drive_desktop_core::sync_cycle_local_read_limit();
    #[cfg(test)]
    let reads = super::story_tests::reads();
    let mut local_reads = ReadBudget::new_cycle(reads);
    run.ensure_not_cancelled()?;
    for pair_id in run.cycle_pair_ids()? {
        run.ensure_not_cancelled()?;
        run.activate_configured_pair(&pair_id)?;
        if recheck_only && !run.has_active_reviews() {
            continue;
        }
        match reconcile_scoped_root(
            run,
            recheck_only,
            session,
            captured_bearer,
            &mut cycle_budget,
            &mut local_reads,
        )
        .await
        {
            Ok(()) => (),
            Err(DesktopError::SyncCancelledForDisconnect) => {
                return Err(DesktopError::SyncCancelledForDisconnect);
            }
            Err(error) if is_user_session_unauthorized(&error) => {
                return admit_persisted_all_roots(
                    runtime,
                    run,
                    &selected_pair_id,
                    session,
                    captured_bearer,
                    error,
                )
                .await;
            }
            Err(error @ DesktopError::SyncCycleBudgetExceeded(_)) => {
                terminal.record_budget_exhaustion(run, error);
                run.defer_cycle_after(&pair_id)?;
                break;
            }
            Err(error) => {
                terminal.record_root_failure(run, error);
            }
        }
        run.ensure_not_cancelled()?;
    }
    run.ensure_not_cancelled()?;
    let final_state = run.finalize_all_roots_state(&selected_pair_id)?;
    let result = terminal.finish(&final_state);
    run.finish_persisted_state(final_state, |state| runtime.store.save(state))?;
    result
}

async fn reconcile_scoped_root(
    run: &mut SyncRun,
    recheck_only: bool,
    session: &SessionIdentity,
    captured_bearer: &str,
    cycle_budget: &mut SyncCycleBudget,
    local_reads: &mut ReadBudget,
) -> CoreResult<()> {
    let state = run.state().clone();
    let pair = state.pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
    let here = HeldLocation::hold(&state, pair, run.known_files())?;
    sync_location(
        run,
        &here,
        &session.server_url,
        captured_bearer,
        cycle_budget,
        local_reads,
        recheck_only,
    )
    .await
}

pub(super) fn settle_reconciliation_result(
    app: &tauri::AppHandle,
    runtime: &Runtime,
    result: CoreResult<()>,
) -> Result<DesktopView, String> {
    runtime.local_usage_cache.invalidate();
    if let Err(error) = result {
        match persist_terminal_failure(runtime, error).map_err(user_error)? {
            TerminalFailure::Admission(DesktopError::NeedsReconnect) => {
                update_tray(app, runtime);
                return Ok(runtime.view());
            }
            TerminalFailure::Admission(error) => return Err(user_error(error)),
            TerminalFailure::Offline => {
                update_tray(app, runtime);
                return Ok(runtime.view());
            }
            TerminalFailure::Persistent(error) => {
                update_tray(app, runtime);
                notify_actionable(app, runtime, true);
                return Err(user_error(error));
            }
        }
    }
    runtime.save().map_err(user_error)?;
    update_tray(app, runtime);
    notify_actionable(app, runtime, true);
    Ok(runtime.view())
}
