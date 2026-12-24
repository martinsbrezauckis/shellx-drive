//! Ordered terminal action dispatch for macOS reconciliation.

use shellx_drive_desktop_core::{
    DesktopError, DriveHttpClient, LocalEntry, RemoteEntry, Result as CoreResult, ReviewItem,
    SyncAction, SyncPair, SyncRoot, SyncRun,
};

use super::{inbound, outbound};

pub(super) enum ActionOutcome {
    Continue,
    /// Both sides now have this state.
    Synced(RemoteEntry, LocalEntry),
    Review(ReviewItem),
    Stop(ReviewItem),
}

// Keep cancellation and filesystem authority explicit at the dispatch boundary.
#[allow(clippy::too_many_arguments)]
pub(in crate::application::macos::sync) async fn execute_actions(
    run: &mut SyncRun,
    guard: &crate::platform::unix::filesystem::UnixRootGuard,
    client: &DriveHttpClient,
    token: &str,
    pair: &SyncPair,
    sync_root: &SyncRoot,
    remote: &[RemoteEntry],
    actions: &[SyncAction],
) -> CoreResult<Vec<ReviewItem>> {
    let mut reviews = Vec::new();
    for action in actions {
        run.begin_item(action)?;
        let outcome = match action {
            SyncAction::EnsureLocalDirectory { .. }
            | SyncAction::Download { .. }
            | SyncAction::MoveLocal { .. }
            | SyncAction::WriteRemoteConflictCopy { .. } => {
                inbound::execute(run, guard, client, token, pair, sync_root, remote, action).await?
            }
            SyncAction::UploadNew { .. }
            | SyncAction::UploadExisting { .. }
            | SyncAction::MoveRemote { .. } => {
                outbound::execute(guard, client, token, pair, sync_root, action).await?
            }
        };
        match outcome {
            ActionOutcome::Continue => {}
            ActionOutcome::Synced(row, here) => run.record_synced(&row, &here),
            ActionOutcome::Review(review) => reviews.push(review),
            ActionOutcome::Stop(review) => {
                reviews.push(review);
                break;
            }
        }
        run.ensure_not_cancelled()?;
    }
    Ok(reviews)
}
