//! Scoped-root state and terminal projections for one serialized sync run.

use std::{collections::BTreeMap, path::PathBuf};

use chrono::{DateTime, Utc};

use crate::{
    conflicts::stabilize_pending_content_conflicts,
    mirror::{
        folder_may_be_another, plan_from_shared, LocalTreeInspection, ReconcilePlan, RemoteEntry,
    },
    sync_pair_id, ActivityEntry, BaselineEntry, DesktopError, DesktopState, Result, ReviewItem,
    ReviewKind, SyncRoot, SyncRootAccessRemovalReason, SyncRootMetadata, SyncRootReconciliation,
};

use super::SyncRun;

impl SyncRun {
    pub fn state(&self) -> &DesktopState {
        &self.state
    }

    /// Stop at a safe boundary after an exact Disconnect request targets this
    /// run generation. The guard remains held until the caller unwinds.
    pub fn ensure_not_cancelled(&self) -> Result<()> {
        let inner = self
            .coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock");
        if inner.sync_cancellation.is_some_and(|(sync_generation, _)| {
            sync_generation == self.generation
                && inner.active_sync_generation == Some(self.generation)
        }) {
            return Err(DesktopError::SyncCancelledForDisconnect);
        }
        Ok(())
    }

    /// Return every materialized root in a stable order for one server/account
    /// reconciliation cycle. The first entry is the root selected for display;
    /// callers must restore that selection before publishing the final state.
    ///
    /// The list intentionally includes unavailable roots. Their individual
    /// reconciliation turns turn them into retained local-review state without
    /// touching their local bytes.
    pub fn configured_pair_ids(&self) -> Result<Vec<String>> {
        if self.state.pair.is_none() {
            return Err(DesktopError::NeedsSetup);
        }
        Ok(self.state.pairs().map(sync_pair_id).collect())
    }

    /// Resume after the last root that exhausted a cycle, including after restart.
    pub fn cycle_pair_ids(&self) -> Result<Vec<String>> {
        let mut ids = self.cycle_order.clone();
        if ids.is_empty() {
            return Err(DesktopError::NeedsSetup);
        }
        if let Some(offset) = ids
            .iter()
            .position(|id| self.state.sync_cycle_resume_pair_id.as_deref() == Some(id.as_str()))
        {
            ids.rotate_left(offset);
        }
        Ok(ids)
    }

    pub fn defer_cycle_after(&mut self, pair_id: &str) -> Result<()> {
        let ids = &self.cycle_order;
        let offset = ids.iter().position(|id| id == pair_id).ok_or_else(|| {
            DesktopError::InvalidState("deferred sync pair is no longer configured".to_string())
        })?;
        self.state.sync_cycle_resume_pair_id = Some(ids[(offset + 1) % ids.len()].clone());
        Ok(())
    }

    /// The profile selected by the person in the UI. Background reconciliation
    /// may temporarily activate other roots, but this selection is restored
    /// before state is published.
    pub fn selected_pair_id(&self) -> Result<String> {
        self.state
            .pair
            .as_ref()
            .map(sync_pair_id)
            .ok_or(DesktopError::NeedsSetup)
    }

    /// Switch the detached run snapshot to one already configured root. This
    /// does not affect the coordinator's live display state until `finish_*`.
    pub fn activate_configured_pair(&mut self, pair_id: &str) -> Result<()> {
        self.state.activate_pair(pair_id)?;
        self.begin_location();
        Ok(())
    }

    pub fn has_active_reviews(&self) -> bool {
        !self.state.reviews.is_empty()
    }

    pub fn has_any_reviews(&self) -> bool {
        self.state.has_any_reviews()
    }

    /// Up to 0.1.15 a folder on Linux was saved with its number only, and Linux
    /// gives the number of a deleted folder to a new one. So the first plan after
    /// the update settles which folder each saved one is. At its own path it is
    /// the same one, and a number that no folder has any more is gone: nothing
    /// was made at that birth time. At another path nothing proves it, also not
    /// the clock, so a person has to tell. Returns what to ask before any plan.
    fn complete_identities(&mut self, local: &LocalTreeInspection) -> Vec<ReviewItem> {
        let mut numbers = BTreeMap::<_, Vec<_>>::new();
        for entry in &local.entries {
            let identity = entry.directory_identity.as_ref();
            if let Some(whole) = identity.filter(|identity| **identity != identity.number()) {
                let same = numbers.entry(whole.number()).or_default();
                same.push((&entry.relative_path, whole));
            }
        }
        let mut unclear = BTreeMap::new();
        for entry in self.state.baseline.values_mut() {
            let saved = entry.directory_identity.as_mut();
            let Some(saved) = saved.filter(|saved| **saved == saved.number()) else {
                continue;
            };
            let found = numbers.get(saved).map_or(&[][..], Vec::as_slice);
            let own = found.iter().find(|(path, _)| **path == entry.relative_path);
            match (own, found.first()) {
                (Some((_, whole)), _) => *saved = (*whole).clone(),
                (None, Some((path, _))) => {
                    unclear.insert(entry.relative_path.as_path(), path.as_path());
                }
                (None, None) if numbers.is_empty() => {}
                (None, None) => *saved = saved.clone().born(1),
            }
        }
        // What only came along with its folder is no question of its own.
        let alone = unclear.iter().filter(|(saved, now)| {
            let above = saved.parent().and_then(|above| unclear.get(above));
            above.is_none_or(|above| Some(*above) != now.parent())
        });
        alone
            .map(|(saved, now)| folder_may_be_another(saved, now))
            .collect()
    }

    /// Take over what both sides already share, and plan the rest. A pass that
    /// ends early then still knows these files, and does not take them for new
    /// ones when Drive has renamed or trashed them by the next pass.
    pub fn plan(
        &mut self,
        remote: &[RemoteEntry],
        local: &LocalTreeInspection,
        now: DateTime<Utc>,
    ) -> Result<ReconcilePlan> {
        let reviews = self.complete_identities(local);
        if !reviews.is_empty() {
            return Ok(ReconcilePlan {
                reviews,
                ..ReconcilePlan::default()
            });
        }
        let pair = self.state.pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
        let (mut plan, baseline) = plan_from_shared(
            &self.state.baseline,
            pair.remote_root_id.as_deref(),
            remote,
            local,
            now,
        )?;
        self.state.baseline = baseline;
        stabilize_pending_content_conflicts(&mut plan, &self.state.reviews);
        Ok(plan)
    }

    pub fn reconcile_sync_roots(
        &mut self,
        discovered: &[SyncRoot],
        now: DateTime<Utc>,
    ) -> Result<SyncRootReconciliation> {
        self.state.reconcile_sync_roots(discovered, now)
    }

    pub fn sync_root_for_active_pair(&self) -> Result<&SyncRootMetadata> {
        let pair = self.state.pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
        self.state.sync_root_for_pair(pair).ok_or_else(|| {
            DesktopError::InvalidState(
                "this Drive location has no current root authority; syncing remains stopped"
                    .to_string(),
            )
        })
    }

    /// Only an authority response for the active pair's original opaque
    /// manifest subject can refresh its saved role/generation.
    pub fn refresh_active_sync_root(&mut self, root: SyncRoot, now: DateTime<Utc>) -> Result<()> {
        let pair = self.state.pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
        crate::validate_root_pair_binding(pair, &root)?;
        let metadata = self
            .state
            .sync_roots
            .get_mut(&crate::sync_pair_id(pair))
            .ok_or_else(|| {
                DesktopError::InvalidState(
                    "this Drive location has no root authority to refresh".to_string(),
                )
            })?;
        if !metadata.root.same_manifest_subject(&root) {
            return Err(DesktopError::InvalidState(
                "scoped Drive manifest returned a different root subject".to_string(),
            ));
        }
        metadata.root = root;
        if metadata.root.is_available_at(now) {
            metadata.access_removed = None;
        } else {
            metadata.mark_access_removed(SyncRootAccessRemovalReason::Expired, now);
        }
        Ok(())
    }

    /// Record a successful root result without releasing the cycle-wide
    /// reservation. A later root cannot overwrite this baseline because a
    /// temporary profile switch captures it into that root's own state.
    pub fn record_success(
        &mut self,
        baseline: BTreeMap<String, BaselineEntry>,
        now: DateTime<Utc>,
    ) {
        self.forget_unfinished();
        self.state.baseline = baseline;
        self.state.reviews.clear();
        self.state.work_left = false;
        self.state.last_successful_sync = Some(now);
        self.state.last_error = None;
    }

    /// Retain root-scoped reviews while continuing the same serialized cycle
    /// with other accessible roots.
    pub fn record_reviews(&mut self, reviews: Vec<ReviewItem>) {
        self.forget_unfinished();
        self.state.work_left = true;
        self.state.reviews = reviews;
        self.state.last_error = None;
    }

    /// Adopt a planning-only recheck. The fresh plan decides: reviews it no
    /// longer contains are settled, the ones it still contains stay. Returns
    /// true when nothing is left to decide or to transfer, so the caller may
    /// finish the baseline; pending transfers wait for the next sync.
    pub fn record_recheck_plan(&mut self, mut plan: ReconcilePlan, now: DateTime<Utc>) -> bool {
        // Recheck writes no conflict copy, so a conflict it is first to see
        // stays out until the next sync writes the Drive copy it names.
        plan.reviews.retain(|review| {
            review.kind != ReviewKind::ContentConflict || self.state.reviews.contains(review)
        });
        let transfers_pending = plan.requires_transfer();
        let settled = plan.reviews.is_empty();
        self.record_reviews(plan.reviews);
        if !settled || transfers_pending {
            self.append_active_activity(ActivityEntry {
                at: now,
                direction: "Review".to_string(),
                relative_path: PathBuf::new(),
                result: if settled {
                    "Nothing is left to decide. Recheck changed no files; the next sync applies the planned work."
                } else {
                    "Rechecked current Drive and local state; a decision is still needed."
                }
                .to_string(),
            });
        }
        settled && !transfers_pending
    }

    /// A root-local failure must not discard or corrupt the independently
    /// persisted results of other roots in this same run.
    pub fn record_active_error(&mut self, message: impl AsRef<str>) {
        self.state.last_error = Some(super::redact_error(message.as_ref()));
    }

    /// Restore the displayed root after one every-root cycle. Root-local
    /// reviews and failures remain on their owning profile; the aggregate
    /// projection derives its own status from all configured profiles.
    pub fn finalize_all_roots_state(&mut self, selected_pair_id: &str) -> Result<DesktopState> {
        self.activate_configured_pair(selected_pair_id)?;
        Ok(self.state.clone())
    }

    pub fn append_active_activity(&mut self, entry: ActivityEntry) {
        self.state.append_activity(entry);
    }

    pub fn mark_active_root_removed(
        &mut self,
        reason: SyncRootAccessRemovalReason,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let pair = self.state.pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
        let metadata = self
            .state
            .sync_roots
            .get_mut(&crate::sync_pair_id(pair))
            .ok_or_else(|| {
                DesktopError::InvalidState(
                    "this Drive location has no root authority to revoke".to_string(),
                )
            })?;
        metadata.mark_access_removed(reason, now);
        Ok(())
    }

    pub fn finish_state(&mut self, mut state: DesktopState) {
        let mut inner = self
            .coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock");
        keep_fields_of_others(&mut state, &inner.state);
        inner.state = state;
        inner.offline = false;
        Self::release(&mut inner, &mut self.active, self.generation);
    }

    /// Persist and publish a terminal sync image while retaining exclusivity.
    pub fn finish_persisted_state(
        &mut self,
        mut state: DesktopState,
        persist: impl FnOnce(&DesktopState) -> Result<()>,
    ) -> Result<()> {
        let mut inner = self
            .coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock");
        keep_fields_of_others(&mut state, &inner.state);
        persist(&state)?;
        inner.state = state;
        inner.offline = false;
        Self::release(&mut inner, &mut self.active, self.generation);
        Ok(())
    }

    pub fn finish_success(
        &mut self,
        baseline: BTreeMap<String, BaselineEntry>,
        now: DateTime<Utc>,
    ) {
        self.record_success(baseline, now);
        self.finish_state(self.state.clone());
    }

    pub fn finish_with_reviews(&mut self, reviews: Vec<ReviewItem>) {
        self.record_reviews(reviews);
        self.finish_state(self.state.clone());
    }

    fn release(inner: &mut super::CoordinatorInner, active: &mut bool, generation: u64) {
        if *active {
            if inner.active_sync_generation == Some(generation) {
                inner.active_run = false;
                inner.active_sync_generation = None;
                inner.sync_cancellation = None;
            }
            *active = false;
        }
    }
}

/// The agent journal and the session locator belong to other operations, which
/// go on during a sync, so what a sync publishes keeps their current values.
pub(super) fn keep_fields_of_others(state: &mut DesktopState, published: &DesktopState) {
    state.desktop_agent_control = published.desktop_agent_control.clone();
    state.active_remote_session = published.active_remote_session.clone();
}

impl Drop for SyncRun {
    fn drop(&mut self) {
        if self.active {
            let mut inner = self
                .coordinator
                .inner
                .lock()
                .expect("mirror coordinator lock");
            if inner.active_sync_generation == Some(self.generation) {
                inner.active_run = false;
                inner.active_sync_generation = None;
                inner.sync_cancellation = None;
            }
        }
    }
}
