//! Conservative macOS reconciliation with descriptor-rooted, fail-closed local mutations.

use std::path::PathBuf;

use chrono::Utc;
use shellx_drive_desktop_core::{
    apply_local_path_compatibility_reviews, apply_sync_root_policy, inspect_local_tree,
    inspect_local_tree_with_cancellation, remove_interrupted_transfers, ActivityEntry,
    DesktopError, DriveHttpClient, ReconcilePlan, RemoteEntry, SyncCycleBudget,
    SyncRootAccessRemovalReason, SyncRun,
};
use tauri::{Manager, State};

use super::*;

mod all_roots;
mod baseline;
#[cfg(test)]
mod baseline_tests;
#[cfg(test)]
mod conflict_tests;
mod conflicts;
mod executor;
mod lifecycle;
mod polling;
mod result;
mod staging;
#[cfg(test)]
mod tests;

use all_roots::sync_all_roots;
use conflicts::materialize_conflict_copies as materialize_conflicts;
pub(crate) use polling::start_polling;
pub(super) use polling::stop_polling;
use result::{settle_result, settle_root_refresh_failure};
pub(super) use staging::remote_entry_for_review;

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

/// Recheck plans only; ordinary transfers stay blocked while a review is pending.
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
    if let Err(error) = pairing::refresh_authorized_roots(runtime).await {
        return settle_root_refresh_failure(app, runtime, error);
    }
    let mut run = runtime.coordinator.begin_run().map_err(macos_error)?;
    if recheck_only && !run.has_any_reviews() {
        return Err("There is no pending review to recheck.".to_string());
    }
    let result = sync_all_roots(runtime, &mut run, recheck_only).await;
    settle_result(app, runtime, result)
}

async fn sync_run(
    run: &mut shellx_drive_desktop_core::SyncRun,
    recheck_only: bool,
    session: &crate::session_identity::SessionIdentity,
    captured_bearer: &str,
    budget: &mut SyncCycleBudget,
) -> CoreResult<()> {
    run.ensure_not_cancelled()?;
    let state = run.state().clone();
    let pair = state.pair.clone().ok_or(DesktopError::NeedsSetup)?;
    let expected = pair.local_root_identity.as_ref().ok_or_else(|| {
        DesktopError::InvalidState(
            "the selected Drive folder has no macOS identity; pair it again".to_string(),
        )
    })?;
    let guard = crate::platform::unix::filesystem::UnixRootGuard::acquire(
        &pair.local_root,
        Some(expected),
    )?;
    guard.require_exact_pair_marker(&shellx_drive_desktop_core::PairMarker::from(&pair))?;
    if !recheck_only {
        remove_interrupted_transfers(&pair.local_root);
    }
    let root = run.sync_root_for_active_pair()?.clone();
    if !root.is_available_at(Utc::now()) {
        return lifecycle::finish_stopped_root(run, &pair);
    }
    let client = DriveHttpClient::new(&session.server_url)?.with_cycle_budget(budget);
    let manifest = match client.sync_root_manifest(captured_bearer, &root.root).await {
        Ok(manifest) => manifest,
        Err(error) if root_access_was_removed(&error) => {
            run.mark_active_root_removed(
                SyncRootAccessRemovalReason::RevokedOrRemoved,
                Utc::now(),
            )?;
            return lifecycle::finish_stopped_root(run, &pair);
        }
        Err(error) => return Err(error),
    };
    run.ensure_not_cancelled()?;
    run.refresh_active_sync_root(manifest.root, Utc::now())?;
    let root = run.sync_root_for_active_pair()?.clone();
    if !root.is_available_at(Utc::now()) {
        return lifecycle::finish_stopped_root(run, &pair);
    }
    let remote = manifest
        .files
        .into_iter()
        .map(remote_entry_for_review)
        .collect::<CoreResult<Vec<_>>>()?;
    let mut local =
        inspect_local_tree_with_cancellation(&pair.local_root, || run.ensure_not_cancelled())?;
    guard.observe_directory_identities(&mut local, || run.ensure_not_cancelled())?;
    let mut plan = apply_sync_root_policy(
        &root,
        apply_local_path_compatibility_reviews(
            run.plan(&remote, &local, Utc::now())?,
            &local.issues,
        ),
        Utc::now(),
    );
    // Only conflict copies execute while reviews are pending. Rechecks charge
    // their complete proposed plan even though they do not transfer bytes.
    let conflict_actions = if !recheck_only && !plan.reviews.is_empty() {
        Some(conflicts::content_conflict_copy_actions(&plan)?)
    } else {
        None
    };
    budget.admit(
        &remote,
        conflict_actions.as_deref().unwrap_or(&plan.actions),
    )?;
    if recheck_only {
        if run.record_recheck_plan(plan, Utc::now()) {
            return baseline::finish(run, &pair, &guard, &remote, &remote);
        }
        return Ok(());
    }
    if !plan.reviews.is_empty() {
        materialize_conflicts(
            run,
            &guard,
            &client,
            captured_bearer,
            &pair,
            &root.root,
            &remote,
            &mut plan,
        )
        .await?;
        run.ensure_not_cancelled()?;
        if plan.reviews.is_empty() {
            return Ok(());
        }
        return lifecycle::persist_reviews(run, plan.reviews);
    }
    let result = executor::execute_actions(
        run,
        &guard,
        &client,
        captured_bearer,
        &pair,
        &root.root,
        &remote,
        &plan.actions,
    )
    .await;
    let reviews = match result {
        Err(error) if run.record_refused_item(&error, &remote, Utc::now()) => Vec::new(),
        result => result?,
    };
    run.ensure_not_cancelled()?;
    if !reviews.is_empty() {
        return lifecycle::persist_reviews(run, reviews);
    }
    let refreshed = client
        .sync_root_manifest(captured_bearer, &root.root)
        .await?;
    run.ensure_not_cancelled()?;
    run.refresh_active_sync_root(refreshed.root, Utc::now())?;
    let current = refreshed
        .files
        .into_iter()
        .map(remote_entry_for_review)
        .collect::<CoreResult<Vec<_>>>()?;
    baseline::finish(run, &pair, &guard, &remote, &current)
}

fn root_access_was_removed(error: &DesktopError) -> bool {
    matches!(
        error,
        DesktopError::Server {
            status: 403 | 404 | 410,
            ..
        }
    )
}
