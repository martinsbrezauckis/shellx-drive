//! What a person has chosen for a question.
//!
//! Every answer looks at its own item, with everything in it, right before it changes
//! something. What happens elsewhere in the location does not matter for it.

use super::*;
use crate::{
    ensure_reviewed_item_is_restorable, reviewed_local_subtree_matches_baseline,
    reviewed_remote_subtree_matches_baseline, trashed_remote_response_matches, BaselineEntry,
    ReadBudget, ReviewDecision, SyncCycleBudget,
};

mod restore;

use restore::restore_here;

/// Do it, and take the question away. The next pass compares both sides.
pub(super) async fn execute_answer<L: LocalSide>(
    run: &mut SyncRun,
    pass: &Pass<'_, L>,
    item: &ReviewItem,
    decision: ReviewDecision,
    budget: &mut SyncCycleBudget,
) -> Result<()> {
    budget.admit(pass.remote, &[])?;
    let known = &run.state().baseline;
    let saved = known
        .values()
        .find(|entry| entry.relative_path == item.relative_path);
    let saved = saved.ok_or_else(|| {
        DesktopError::InvalidState("This review has no exact saved Drive item.".to_string())
    })?;
    let root = pass.pair.remote_root_id.as_deref();
    match decision {
        ReviewDecision::TrashRemote => {
            budget.admit_extra(1, 0, 0, 1)?;
            require_right_to_write(pass.sync_root)?;
            trash_in_drive(pass, item, saved, known).await?;
        }
        ReviewDecision::RestoreLocal => {
            restore_here(run, pass, item, known, budget).await?;
            run.record_restored(item, |path| pass.here.folder_identity(path).ok());
        }
        ReviewDecision::RestoreRemote => {
            budget.admit_extra(1, 0, 0, 1)?;
            require_right_to_write(pass.sync_root)?;
            ensure_reviewed_item_is_restorable(saved, root, pass.remote)?;
            pass.require_marker()?;
            pass.client
                .restore_reviewed_item(pass.token, &pass.pair.workspace_id, saved)
                .await?;
        }
        ReviewDecision::RecoverLocal => {
            let mut live = pass.remote.iter().filter(|row| !row.trashed);
            if live.any(|row| row.id == saved.remote_id) {
                return Err(DesktopError::InvalidState(
                    "Drive restored this reviewed item after confirmation; local bytes were left in place"
                        .to_string(),
                ));
            }
            pass.here.move_to_recovery(item, || {
                pass.require_marker()?;
                is_as_it_was_saved(pass.here, item, known)
            })?;
        }
        ReviewDecision::RemoveRetainedRoot => {
            return Err(DesktopError::InvalidState(
                "the folder of a location is no item in it".to_string(),
            ));
        }
    }
    let mut next = run.state().clone();
    next.reviews.retain(|review| review.id != item.id);
    run.finish_state(next);
    Ok(())
}

async fn trash_in_drive<L: LocalSide>(
    pass: &Pass<'_, L>,
    item: &ReviewItem,
    saved: &BaselineEntry,
    known: &BTreeMap<String, BaselineEntry>,
) -> Result<()> {
    let mut live = pass.remote.iter().filter(|row| !row.trashed);
    let current = live.find(|row| row.id == saved.remote_id).ok_or_else(|| {
        DesktopError::InvalidState(
            "Drive item changed before trash could be confirmed.".to_string(),
        )
    })?;
    if item.is_directory
        || current.revision != saved.revision
        || current.content_hash != saved.content_hash
    {
        return Err(DesktopError::InvalidState(
            "Drive item changed before trash; nothing was removed.".to_string(),
        ));
    }
    let root = pass.pair.remote_root_id.as_deref();
    reviewed_remote_subtree_matches_baseline(item, known, root, pass.remote)?;
    pass.require_marker()?;
    let trashed = pass.client.trash_file(pass.token, &current.id).await?;
    let workspace = &pass.pair.workspace_id;
    match trashed_remote_response_matches(
        &trashed,
        &saved.remote_id,
        workspace,
        current.revision,
        current,
    ) {
        true => Ok(()),
        false => Err(DesktopError::InvalidState(
            "Drive did not confirm the exact trashed file; the review remains pending".to_string(),
        )),
    }
}

/// The item is as it was saved, with everything in it.
fn is_as_it_was_saved(
    here: &impl LocalSide,
    item: &ReviewItem,
    known: &BTreeMap<String, BaselineEntry>,
) -> Result<()> {
    require_folder_of_item(here, item, known)?;
    let mut reads = ReadBudget::for_everything(here.known_files());
    let local = here.everything_in(&item.relative_path, &mut reads)?;
    let mut issues = local.issues.iter();
    if let Some(open) = issues.find(|issue| issue.kind == LocalIssueKind::Open) {
        return Err(DesktopError::InUse(open.path.clone()));
    }
    if let Some(issue) = local.issues.first() {
        return Err(DesktopError::UnsafePath(format!(
            "\u{201c}{}\u{201d}: {}",
            issue.path.display(),
            issue.reason
        )));
    }
    reviewed_local_subtree_matches_baseline(item, known, &local.entries)
}

/// The folder around the item is the one that it was synced in. See `TargetFolder`.
fn require_folder_of_item(
    here: &impl LocalSide,
    item: &ReviewItem,
    known: &BTreeMap<String, BaselineEntry>,
) -> Result<()> {
    let folder = TargetFolder::of_reviewed(item, known)?;
    folder.require_here(&item.relative_path, |folder| here.folder_identity(folder))
}

fn require_right_to_write(sync_root: &SyncRoot) -> Result<()> {
    match may_write(sync_root) {
        true => Ok(()),
        false => Err(DesktopError::InvalidState(
            "Drive access is no longer allowed to change this root".to_string(),
        )),
    }
}
