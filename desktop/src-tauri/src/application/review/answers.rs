//! A button of a question, from the confirmed click to the saved result.

use std::path::{Path, PathBuf};

use chrono::Utc;
use shellx_drive_desktop_core::{
    resolve_review_decision, review_confirmation_fingerprint, sync_pair_id, ActivityEntry,
    DesktopError, Result as CoreResult, ReviewAction, ReviewDecision, SyncPair, SyncRun,
};

use super::{take_review_confirmation, HAS_CHANGED, NOT_OPEN, OTHER_LOCATION_OPEN};
#[cfg(unix)]
use crate::application::unix_sync::{execute_review, rollback_retained_root};
#[cfg(windows)]
use crate::application::windows::{execute_review, rollback_retained_root};
use crate::application::{
    commands::present_error, connections::ConnectionManager, invalidate_pending_confirmation,
    stop_sync, sync_terminal::is_transient_server_unavailable, Runtime,
};

/// What `execute_review` has done.
pub(in crate::application) enum ReviewExecution {
    /// The answer is in the state of the run, and the next pass compares both sides.
    Recheck,
    RetainedRootMoved {
        pair: Box<SyncPair>,
        recovery: PathBuf,
    },
}

/// The inner result ends like a pass: the session or the server may be gone. Any other
/// reason not to do it is told once, and the question stays.
pub(in crate::application) async fn answer_review(
    runtime: &Runtime,
    manager: &ConnectionManager,
    review_id: &str,
    action: ReviewAction,
    confirmation_id: &str,
    refresh_roots: impl std::future::Future<Output = CoreResult<()>>,
) -> Result<CoreResult<()>, String> {
    let ready = || {
        runtime
            .require_candidate_recovery_complete()
            .and_then(|()| runtime.ensure_disconnect_cleanup_complete())
            .map_err(present_error)
    };
    // A large upload can take hours, and the answer does not wait for it. The pass after
    // it goes on where this one was.
    let stop = async || stop_sync(runtime).await.map(drop).map_err(present_error);
    ready()?;
    stop().await?;
    manager
        .validate_connection_folders(runtime)
        .await
        .map_err(present_error)?;
    let _permit = manager
        .acquire_sync_permit_for(runtime)
        .await
        .map_err(present_error)?;
    ready()?;
    let confirmation = take_review_confirmation(runtime, review_id, action, confirmation_id)?;
    let find = |state: &shellx_drive_desktop_core::DesktopState| {
        let item = state.reviews.iter().find(|item| item.id == review_id);
        item.cloned().ok_or_else(|| NOT_OPEN.to_string())
    };
    // Who has no access to a location any more may have no session either, and can
    // still put it away. That needs nothing from Drive.
    let item = find(&runtime.coordinator.snapshot())?;
    let decision = resolve_review_decision(&item, action).map_err(present_error)?;
    // The next pass may have begun while this waited for its turn.
    stop().await?;
    if decision != ReviewDecision::RemoveRetainedRoot {
        match refresh_roots.await {
            Err(error @ DesktopError::NeedsReconnect) => return Ok(Err(error)),
            refreshed => refreshed.map_err(present_error)?,
        }
    }
    let mut run = runtime.coordinator.begin_run().map_err(present_error)?;
    let state = run.state().clone();
    if state.pair.as_ref().map(sync_pair_id).as_deref() != Some(&confirmation.pair_id) {
        return Err(OTHER_LOCATION_OPEN.to_string());
    }
    let item = find(&state)?;
    let fingerprint = review_confirmation_fingerprint(&state, &item).map_err(present_error)?;
    if fingerprint != confirmation.fingerprint {
        return Err(HAS_CHANGED.to_string());
    }
    let decision = resolve_review_decision(&item, action).map_err(present_error)?;
    let mut done = ActivityEntry {
        at: Utc::now(),
        direction: "Review".to_string(),
        relative_path: item.relative_path.clone(),
        result: what_was_done(decision).to_string(),
    };
    // The app was stopped after it had moved the folder, or somebody has deleted it, or
    // its disk is not connected. Then the files stay on that disk.
    let is_over = state.pair.as_ref().is_some_and(|pair| state.is_over(pair));
    if is_over && decision == ReviewDecision::RemoveRetainedRoot {
        done.result = "The location was removed from this app. Its folder was not there, and nothing was deleted."
            .to_string();
        end_location(runtime, &mut run, &confirmation.pair_id, done).map_err(present_error)?;
        return Ok(Ok(()));
    }
    match execute_review(runtime, &mut run, &item, decision).await {
        Ok(ReviewExecution::Recheck) => {
            drop(run);
            runtime.coordinator.append_activity(done);
            invalidate_pending_confirmation(runtime);
            runtime.save().map_err(present_error)?;
            Ok(Ok(()))
        }
        Ok(ReviewExecution::RetainedRootMoved { pair, recovery }) => {
            end_location(runtime, &mut run, &confirmation.pair_id, done)
                .map_err(|error| moved_back(&pair, &recovery, error))?;
            Ok(Ok(()))
        }
        Err(error)
            if matches!(error, DesktopError::NeedsReconnect)
                || is_transient_server_unavailable(&error) =>
        {
            Ok(Err(error))
        }
        Err(error) => Err(present_error(error)),
    }
}

/// The app goes on without it only when that is saved.
fn end_location(
    runtime: &Runtime,
    run: &mut SyncRun,
    pair_id: &str,
    done: ActivityEntry,
) -> CoreResult<()> {
    let mut next = run.state().clone();
    next.remove_pair(pair_id)?;
    next.append_activity(done);
    runtime.store.save(&next)?;
    run.finish_state(next);
    invalidate_pending_confirmation(runtime);
    Ok(())
}

fn what_was_done(decision: ReviewDecision) -> &'static str {
    match decision {
        ReviewDecision::TrashRemote => "Moved the Drive item to trash; verifying the mirror.",
        ReviewDecision::RestoreLocal => "Restored the Drive copy locally; verifying the mirror.",
        ReviewDecision::RecoverLocal => {
            "Moved the local copy to the recovery area; verifying the mirror."
        }
        ReviewDecision::RestoreRemote => {
            "Restored the Drive item from trash; verifying the mirror."
        }
        ReviewDecision::RemoveRetainedRoot => {
            "Moved the retained local Drive root to recovery; Drive was not contacted."
        }
    }
}

/// The folder of the location is in recovery, and nobody could save that.
fn moved_back(pair: &SyncPair, recovery: &Path, error: DesktopError) -> String {
    let Err(rollback_error) = rollback_retained_root(pair, recovery) else {
        return present_error(error);
    };
    eprintln!("ShellX Drive: the moved folder could not be saved ({error}) or moved back ({rollback_error})");
    format!(
        "The folder was moved to \u{201c}{}\u{201d}, but this could not be saved, and it could not be moved back. Nothing was deleted. Move it back yourself, then choose Sync now.",
        recovery.display()
    )
}

#[cfg(test)]
#[path = "answers_tests.rs"]
mod tests;
