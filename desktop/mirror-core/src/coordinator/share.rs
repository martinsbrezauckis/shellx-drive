//! What one cycle has room for.
//!
//! A cycle transfers only so much, for all locations together. A plan with more than
//! that is cut: what does not fit is left for the next pass, which begins at once.
//! Nobody has to do anything, so nothing is asked and nothing is an error.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
};

use crate::{ReadBudget, ReconcilePlan, RemoteEntry, Result, SyncAction, SyncCycleBudget};

use super::SyncRun;

/// An action of a plan: its place, and whether it is a transfer. A move and the
/// download of the same item have one place.
type Share = (PathBuf, bool);

/// What the cycle has left out so far.
#[derive(Default)]
pub(super) struct Cut {
    /// The locations, in the order of their turns.
    locations: Vec<String>,
    /// One of them has done something, so the next cycle gets further.
    pub goes_on: bool,
}

impl SyncRun {
    /// Leave out what does not fit into this cycle any more. To be called after
    /// `begin_actions`; `begin_item` then says that these wait.
    pub fn keep_to_budget(
        &mut self,
        plan: &ReconcilePlan,
        listing: &[RemoteEntry],
        budget: &mut SyncCycleBudget,
    ) -> Result<()> {
        let location = self.selected_pair_id()?;
        let rows = listing.iter().map(|row| (row.id.as_str(), row));
        let rows = rows.collect::<HashMap<_, _>>();
        let inner = self.coordinator.inner.clone();
        let mut inner = inner.lock().expect("mirror coordinator lock");
        let before = inner.unfinished.get(&location);
        let before = before.map(|before| before.left_out.clone());
        let before = before.unwrap_or_default();
        // What has no body comes first, because other steps count on it. Then what
        // had no room in the last pass: otherwise a big file could wait for ever
        // behind small new ones.
        let turn = |action: &SyncAction| match share(action) {
            (_, false) => 0,
            waited if before.contains(&waited) => 1,
            _ => 2,
        };
        let actions = plan.actions.iter();
        let actions = actions.filter(|action| !self.items.set_aside.contains(action.item()));
        let mut actions = actions.collect::<Vec<_>>();
        actions.sort_by_key(|action| turn(action));
        let mut left_out = BTreeSet::new();
        for action in actions {
            if !budget.admit_action(action, &rows)? {
                left_out.insert(share(action));
            }
        }
        if !left_out.is_empty() {
            self.cut.locations.push(location.clone());
            self.items.retry = true;
        }
        inner.unfinished.entry(location).or_default().left_out = left_out.clone();
        self.items.left_out = left_out;
        Ok(())
    }

    /// What the pass had no room to read. With `pass_the_turn_on`, a location that had to
    /// wait for the others comes before them at some time.
    pub(crate) fn note_unread(&mut self, reads: &ReadBudget) -> Result<()> {
        self.cut.goes_on |= reads.goes_on();
        let location = self.selected_pair_id()?;
        if self.known_files().some_wait() && !self.cut.locations.contains(&location) {
            self.cut.locations.push(location);
        }
        Ok(())
    }

    pub(super) fn has_no_room(&self, action: &SyncAction) -> bool {
        !self.items.left_out.is_empty() && self.items.left_out.contains(&share(action))
    }

    /// Something did not fit in, so another location begins the next cycle: the
    /// first one that this cycle had less for than for the one before it.
    pub(super) fn pass_the_turn_on(&mut self) -> Result<()> {
        let order = self.cycle_pair_ids()?;
        let mut cut = std::mem::take(&mut self.cut.locations).into_iter();
        let Some(first) = cut.next() else {
            return Ok(());
        };
        let after_it = &order[1 % order.len()];
        let next = match first == order[0] {
            true => cut.next().unwrap_or_else(|| after_it.clone()),
            false => first,
        };
        self.state.sync_cycle_resume_pair_id = Some(next);
        Ok(())
    }
}

fn share(action: &SyncAction) -> Share {
    let has_a_body = match action {
        SyncAction::UploadNew { is_directory, .. } => !is_directory,
        SyncAction::Download { .. }
        | SyncAction::UploadExisting { .. }
        | SyncAction::WriteRemoteConflictCopy { .. } => true,
        SyncAction::EnsureLocalDirectory { .. }
        | SyncAction::MoveLocal { .. }
        | SyncAction::MoveRemote { .. } => false,
    };
    (action.item().to_path_buf(), has_a_body)
}
