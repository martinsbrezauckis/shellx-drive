//! One pass over one location, or one answer in it.

use super::*;
use crate::{
    apply_sync_root_policy, sync_pair_id, ActivityEntry, ReadBudget, ReconcilePlan, ReviewDecision,
    SyncCycleBudget, SyncRootAccessRemovalReason,
};

/// Bring both sides of the active location together. `here` is its folder.
pub async fn sync_location<L: LocalSide>(
    run: &mut SyncRun,
    here: &L,
    server_url: &str,
    token: &str,
    cycle_budget: &mut SyncCycleBudget,
    local_reads: &mut ReadBudget,
    recheck_only: bool,
) -> Result<()> {
    run.ensure_not_cancelled()?;
    let pair = run.state().pair.clone().ok_or(DesktopError::NeedsSetup)?;
    // What came of an open upload, and whether it goes on, only a new listing can tell.
    let may_be_kept = !recheck_only && !run.has_open_uploads();
    let listed = scoped_listing(run, server_url, token, cycle_budget, may_be_kept).await?;
    run.ensure_not_cancelled()?;
    // Also when the access has ended, because no later pass does it then. The copy of a
    // large file would stay on the disk.
    if !recheck_only {
        here.clean_up();
    }
    let Some((client, mut remote, is_kept)) = listed else {
        finish_stopped(run, &pair);
        return Ok(());
    };
    local_reads.begin_pass(here.known_files());
    let local = here.everything(local_reads, || run.ensure_not_cancelled())?;
    let sync_root = run.sync_root_for_active_pair()?.root.clone();
    let kept = run.kept_listing();
    let list = || async {
        let listing = fresh_listing(&client, token, &sync_root).await?;
        kept.keep(token, &listing);
        Ok(listing.rows)
    };
    let mut plan = run
        .plan_and_settle(&client, token, &mut remote, &local, list)
        .await?;
    // No change and no new question ever comes from a kept listing.
    if is_kept && !run.is_known_already(&plan) {
        remote = list().await?;
        plan = run
            .plan_and_settle(&client, token, &mut remote, &local, list)
            .await?;
    }
    cycle_budget.admit(&remote, &[])?;
    if recheck_only {
        if run.record_recheck_plan(plan, Utc::now()) {
            return finish(run, here, local_reads, &remote, &remote);
        }
        return Ok(());
    }
    run.begin_actions(&plan);
    here.tell_what_has_no_place(|item, kept| run.ask_at_once(kept_review(item, kept)));
    run.keep_to_budget(&plan, &remote, cycle_budget)?;
    let pass = Pass {
        client: &client,
        token,
        pair: &pair,
        here,
        sync_root: &sync_root,
        remote: &remote,
        last_listing: Default::default(),
    };
    execute_actions(run, &pass, &plan.actions).await?;
    if plan.actions.is_empty() {
        return finish(run, here, local_reads, &remote, &remote);
    }
    let refreshed = Listing::of(client.sync_root_manifest(token, &sync_root).await?)?;
    run.ensure_not_cancelled()?;
    run.refresh_active_sync_root(refreshed.root.clone(), Utc::now())?;
    kept.keep(token, &refreshed);
    finish(run, here, local_reads, &remote, &refreshed.rows)
}

/// See `execute_answer`.
pub async fn answer_question<L: LocalSide>(
    run: &mut SyncRun,
    here: &L,
    server_url: &str,
    token: &str,
    item: &ReviewItem,
    decision: ReviewDecision,
) -> Result<()> {
    let pair = run.state().pair.clone().ok_or(DesktopError::NeedsSetup)?;
    let mut budget = SyncCycleBudget::new(Default::default());
    let listed = scoped_listing(run, server_url, token, &budget, false).await?;
    let Some((client, remote, _)) = listed else {
        return Err(DesktopError::InvalidState(
            "Drive access was removed; this review was left pending.".to_string(),
        ));
    };
    let sync_root = run.sync_root_for_active_pair()?.root.clone();
    let pass = Pass {
        client: &client,
        token,
        pair: &pair,
        here,
        sync_root: &sync_root,
        remote: &remote,
        last_listing: Default::default(),
    };
    execute_answer(run, &pass, item, decision, &mut budget).await
}

/// See `SyncRun::finish_pass`.
fn finish<L: LocalSide>(
    run: &mut SyncRun,
    here: &L,
    local_reads: &mut ReadBudget,
    planned: &[RemoteEntry],
    current: &[RemoteEntry],
) -> Result<()> {
    run.ensure_not_cancelled()?;
    here.require_location()?;
    local_reads.begin_last_look();
    let local = here.everything(local_reads, || run.ensure_not_cancelled())?;
    here.require_location()?;
    run.ensure_not_cancelled()?;
    let was_complete = run.is_complete();
    // The history has room for a few hundred lines, and a pass runs every few seconds.
    if run.finish_pass(planned, current, &local, Utc::now())? && run.did_more_than(was_complete) {
        run.append_active_activity(ActivityEntry {
            at: Utc::now(),
            direction: "Sync".to_string(),
            relative_path: PathBuf::new(),
            result: "Mirror completed safely.".to_string(),
        });
    }
    run.note_unread(local_reads)
}

/// What Drive has in the active location, and whether that is the listing of an earlier
/// pass. None when there is no such location any more.
async fn scoped_listing(
    run: &mut SyncRun,
    server_url: &str,
    token: &str,
    cycle_budget: &SyncCycleBudget,
    may_be_kept: bool,
) -> Result<Option<(DriveHttpClient, Vec<RemoteEntry>, bool)>> {
    let metadata = match run.sync_root_for_active_pair() {
        Ok(metadata) => metadata.clone(),
        Err(_) => return Ok(None),
    };
    if !metadata.is_available_at(Utc::now()) {
        return Ok(None);
    }
    let client = DriveHttpClient::new(server_url)?.with_cycle_budget(cycle_budget);
    let kept = run.kept_listing();
    if may_be_kept {
        if let Some(rows) = kept.unchanged(&client, token, &metadata.root).await {
            return Ok(Some((client, rows, true)));
        }
    }
    let manifest = match client.sync_root_manifest(token, &metadata.root).await {
        Ok(manifest) => manifest,
        Err(error) if root_access_was_removed(&error) => {
            run.mark_active_root_removed(
                SyncRootAccessRemovalReason::RevokedOrRemoved,
                Utc::now(),
            )?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    run.refresh_active_sync_root(manifest.root.clone(), Utc::now())?;
    let listing = Listing::of(manifest)?;
    kept.keep(token, &listing);
    Ok(Some((client, listing.rows, false)))
}

fn finish_stopped(run: &mut SyncRun, pair: &SyncPair) {
    let review = run
        .sync_root_for_active_pair()
        .ok()
        .map(|metadata| apply_sync_root_policy(metadata, ReconcilePlan::default(), Utc::now()).reviews)
        .unwrap_or_else(|| {
            vec![ReviewItem {
                id: format!("access-authority-missing:{}", sync_pair_id(pair)),
                kind: ReviewKind::AccessRemoved,
                relative_path: PathBuf::new(),
                descendant_count: 0,
                is_directory: true,
                summary: "You have no access to this location any more, so it no longer syncs. Your files stay on this computer until you choose Move local copy to recovery.".to_string(),
                actions: vec![ReviewAction::RemoveLocalCopy],
            }]
        });
    run.record_reviews(review);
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
