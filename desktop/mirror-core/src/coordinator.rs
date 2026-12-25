//! Serialized lifecycle and sync-run coordination around the pure mirror planner.

mod disconnect;
mod exchange;
mod finish_pass;
mod items;
mod pair_management;
mod share;
mod sync_run;
mod target_folder;
mod uploads;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};

use crate::{
    conflicts::item_of, known_files::KnownLocations, sync_pair_id, ActivityEntry,
    DesktopAgentControlState, DesktopError, DesktopState, KeptListing, Result, StateStore,
    SyncAction, SyncStatus,
};
pub(crate) use finish_pass::already_shared;
use finish_pass::Unfinished;
use items::Items;

pub use disconnect::DisconnectRequest;
pub use target_folder::TargetFolder;

pub(super) struct CoordinatorInner {
    state: DesktopState,
    active_run: bool,
    active_sync_generation: Option<u64>,
    next_sync_generation: u64,
    disconnect_request: Option<u64>,
    next_disconnect_request: u64,
    sync_cancellation: Option<(u64, u64)>,
    offline: bool,
    notified: BTreeMap<OpenItem, PathBuf>,
    unfinished: BTreeMap<String, Unfinished>,
    /// Files that the last pass of each location found open in another program.
    open_files: BTreeMap<String, Vec<PathBuf>>,
    /// The last cycle had no room for everything, and the next one can begin at once.
    goes_on: bool,
    /// See `KnownFiles`.
    known_files: KnownLocations,
    /// By location. See `KeptListing`.
    kept_listings: BTreeMap<String, KeptListing>,
}

impl CoordinatorInner {
    /// A location that was removed takes along what the app knows of its files.
    fn forget_files_of_removed_locations(&mut self) {
        let there = self.state.pairs().map(sync_pair_id);
        let there = there.collect::<BTreeSet<_>>();
        self.known_files.keep_only(|id| there.contains(id));
        self.kept_listings.retain(|id, _| there.contains(id));
    }
}

/// A location and one of its reviews, or its error when there is no review ID.
type OpenItem = (String, Option<String>);

/// Each with the place of the item it is about.
fn open_items(state: &DesktopState) -> BTreeMap<OpenItem, PathBuf> {
    let selected = (state.pair.as_ref(), &state.reviews, &state.last_error);
    let others = state
        .inactive_pairs
        .iter()
        .map(|profile| (Some(&profile.pair), &profile.reviews, &profile.last_error));
    std::iter::once(selected)
        .chain(others)
        .flat_map(|(pair, reviews, error)| {
            let location = pair.map(sync_pair_id).unwrap_or_default();
            let reviews = reviews.iter();
            let reviews = reviews.map(|review| (Some(review.id.clone()), item_of(review)));
            reviews
                .chain(error.iter().map(|_| (None, PathBuf::new())))
                .map(move |(item, place)| ((location.clone(), item), place))
        })
        .collect()
}

/// One coherent coordinator image for a browser-facing runtime projection.
/// Credential availability is deliberately resolved after this image is cloned,
/// so platform credential I/O never occurs while holding the coordinator lock.
#[derive(Clone)]
pub struct CoordinatorViewSnapshot {
    pub state: DesktopState,
    pub active_run: bool,
    pub disconnect_requested: bool,
    pub offline: bool,
    /// By location. They wait until the other program closes them, and nobody has
    /// to do anything.
    pub open_files: BTreeMap<String, Vec<PathBuf>>,
}

/// Small serialized control plane around the pure reconciliation planner. A
/// filesystem watcher and Drive poller must both acquire this guard, so they
/// cannot race one pair into two concurrent passes.
#[derive(Clone)]
pub struct MirrorCoordinator {
    pub(super) inner: Arc<Mutex<CoordinatorInner>>,
}

impl MirrorCoordinator {
    pub fn new(state: DesktopState) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CoordinatorInner {
                state,
                active_run: false,
                active_sync_generation: None,
                next_sync_generation: 0,
                disconnect_request: None,
                next_disconnect_request: 0,
                sync_cancellation: None,
                offline: false,
                notified: BTreeMap::new(),
                unfinished: BTreeMap::new(),
                open_files: BTreeMap::new(),
                goes_on: false,
                known_files: KnownLocations::default(),
                kept_listings: BTreeMap::new(),
            })),
        }
    }

    pub fn snapshot(&self) -> DesktopState {
        self.view_snapshot().state
    }

    pub fn view_snapshot(&self) -> CoordinatorViewSnapshot {
        let inner = self.inner.lock().expect("mirror coordinator lock");
        CoordinatorViewSnapshot {
            state: inner.state.clone(),
            active_run: inner.active_run,
            disconnect_requested: inner.disconnect_request.is_some(),
            offline: inner.offline,
            open_files: inner.open_files.clone(),
        }
    }

    pub fn status(&self, credential_available: bool) -> SyncStatus {
        let inner = self.inner.lock().expect("mirror coordinator lock");
        inner
            .state
            .status(inner.active_run, inner.offline, credential_available)
    }

    pub fn begin_run(&self) -> Result<SyncRun> {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        if inner.active_run || inner.disconnect_request.is_some() {
            return Err(DesktopError::SyncAlreadyRunning);
        }
        if inner.state.has_pending_disconnect_cleanup() {
            return Err(DesktopError::InvalidState(
                "disconnect local cleanup is pending; sync remains disabled".to_string(),
            ));
        }
        if inner.state.pair.is_none() {
            return Err(DesktopError::NeedsSetup);
        }
        if inner.state.paused {
            return Err(DesktopError::SyncPaused);
        }
        inner.forget_files_of_removed_locations();
        let state = inner.state.clone();
        // Display selection and per-root activation reshuffle the detached
        // state. Fairness must use the same order across runs and restarts.
        let mut cycle_order: Vec<String> = state.pairs().map(sync_pair_id).collect();
        cycle_order.sort_unstable();
        inner.next_sync_generation =
            inner.next_sync_generation.checked_add(1).ok_or_else(|| {
                DesktopError::InvalidState("sync-run generation overflowed".to_string())
            })?;
        let generation = inner.next_sync_generation;
        inner.active_run = true;
        inner.active_sync_generation = Some(generation);
        inner.goes_on = false;
        Ok(SyncRun {
            coordinator: self.clone(),
            state,
            cycle_order,
            active: true,
            generation,
            cut_short: false,
            current_item: None,
            items: Items::default(),
            cut: share::Cut::default(),
            progress: None,
            #[cfg(test)]
            saved_at_once: None,
        })
    }

    /// Work is left that only had no room in the last cycle.
    pub fn goes_on_at_once(&self) -> bool {
        let inner = self.inner.lock().expect("mirror coordinator lock");
        // Without a line it would only ask again every second.
        inner.goes_on && !inner.state.paused && !inner.offline
    }

    pub fn set_launch_at_login(&self, enabled: bool) {
        self.inner
            .lock()
            .expect("mirror coordinator lock")
            .state
            .launch_at_login = enabled;
    }

    pub fn append_activity(&self, entry: ActivityEntry) {
        self.inner
            .lock()
            .expect("mirror coordinator lock")
            .state
            .append_activity(entry);
    }

    pub fn disconnect(&self) -> Result<()> {
        let mut operation = self.begin_lifecycle_operation()?;
        operation.finish_disconnect();
        Ok(())
    }

    /// Reserve a lifecycle operation such as disconnect or role discovery so
    /// it cannot race an active sync, selection, or re-pair.
    pub fn begin_lifecycle_operation(&self) -> Result<LifecycleOperation> {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        if inner.active_run || inner.disconnect_request.is_some() {
            return Err(DesktopError::SyncAlreadyRunning);
        }
        inner.active_run = true;
        Ok(LifecycleOperation {
            coordinator: self.clone(),
            active: true,
        })
    }

    /// Update only the durable desktop-agent journal while a detached sync
    /// snapshot is active. Persistence completes before the live image changes;
    /// sync terminal publication preserves this field instead of overwriting it.
    pub fn update_desktop_agent_control<T>(
        &self,
        update: impl FnOnce(&mut DesktopAgentControlState) -> Result<T>,
        persist: impl FnOnce(&DesktopState) -> Result<()>,
    ) -> Result<T> {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        if inner.active_run && inner.active_sync_generation.is_none() {
            return Err(DesktopError::SyncAlreadyRunning);
        }
        let mut next = inner.state.clone();
        let value = update(&mut next.desktop_agent_control)?;
        persist(&next)?;
        inner.state = next;
        Ok(value)
    }

    pub fn set_offline(&self, offline: bool) {
        self.inner.lock().expect("mirror coordinator lock").offline = offline;
        if offline {
            // Somebody may put an older copy of its data in place while it is stopped.
            self.forget_listings();
        }
    }

    /// The next pass of every location lists what Drive has, as somebody expects who
    /// presses "Sync now".
    pub fn forget_listings(&self) {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        inner.kept_listings.clear();
    }

    pub fn record_error(&self, message: impl Into<String>) {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        inner.state.last_error = Some(redact_error(&message.into()));
    }

    pub fn clear_missing_local_folder(&self) {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        inner.state.clear_missing_local_folder();
    }

    pub fn record_pending_remote_revocation(
        &self,
        record: crate::RemoteSessionRecord,
        now: DateTime<Utc>,
    ) {
        self.inner
            .lock()
            .expect("mirror coordinator lock")
            .state
            .record_pending_remote_revocation(record, now);
    }

    /// See `DesktopState::forget_rejected_session`. A sync that is still running
    /// keeps this change when it publishes its own result.
    pub fn forget_rejected_session(&self, server_url: &str, email: &str, bearer: &str) {
        self.inner
            .lock()
            .expect("mirror coordinator lock")
            .state
            .forget_rejected_session(server_url, email, bearer);
    }

    pub fn record_pending_candidate_session(
        &self,
        record: crate::RemoteSessionRecord,
        now: DateTime<Utc>,
    ) {
        self.inner
            .lock()
            .expect("mirror coordinator lock")
            .state
            .record_pending_candidate_session(record, now);
    }

    /// True when something needs the person that no earlier notification
    /// covered. Every check asks this, so an open item must not repeat; once
    /// it is solved it is forgotten and notifies again if it comes back. A question
    /// can get another ID when its reason changes, and is the same one all the same.
    pub fn should_notify(&self, error_is_persistent: bool) -> bool {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        let open = open_items(&inner.state);
        let told = std::mem::take(&mut inner.notified);
        let is_question = |item: &OpenItem| item.1.is_some();
        let gone = told.iter().filter(|(item, _)| !open.contains_key(*item));
        let gone = gone.filter(|(item, _)| is_question(item));
        let gone = gone.map(|((location, _), place)| (location, place));
        let gone = gone.collect::<BTreeSet<_>>();
        let mut is_new = false;
        for (item, place) in open {
            let same = is_question(&item) && gone.contains(&(&item.0, &place));
            let known = same || told.contains_key(&item);
            if known || is_question(&item) || error_is_persistent {
                is_new |= !known;
                inner.notified.insert(item, place);
            }
        }
        is_new
    }
}

pub struct SyncRun {
    coordinator: MirrorCoordinator,
    state: DesktopState,
    cycle_order: Vec<String>,
    active: bool,
    generation: u64,
    cut_short: bool,
    current_item: Option<SyncAction>,
    items: Items,
    cut: share::Cut,
    /// Where to save, and when the last save ended and how long it took.
    progress: Option<(StateStore, Option<(Instant, Duration)>)>,
    /// What a run without a store had to save so far.
    #[cfg(test)]
    pub(crate) saved_at_once: Option<DesktopState>,
}

/// Exclusive guard for lifecycle work that must not race a sync or setup.
pub struct LifecycleOperation {
    coordinator: MirrorCoordinator,
    active: bool,
}

impl LifecycleOperation {
    /// Publish an already-durable intermediate image without releasing the
    /// reservation, so a crash-recovery journal cannot be overwritten.
    pub fn publish_persisted_state(&mut self, state: DesktopState) -> Result<()> {
        if !self.active {
            return Err(DesktopError::InvalidState(
                "lifecycle operation is no longer active".to_string(),
            ));
        }
        let mut inner = self
            .coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock");
        inner.state = state;
        inner.offline = false;
        inner.forget_files_of_removed_locations();
        Ok(())
    }

    pub fn finish_state(&mut self, state: DesktopState) {
        let mut inner = self
            .coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock");
        inner.state = state;
        inner.offline = false;
        inner.forget_files_of_removed_locations();
        Self::release(&mut inner, &mut self.active);
    }

    pub fn finish_disconnect(&mut self) {
        let mut inner = self
            .coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock");
        inner.state = inner.state.clone().into_disconnected(Utc::now());
        inner.offline = false;
        inner.forget_files_of_removed_locations();
        Self::release(&mut inner, &mut self.active);
    }

    fn release(inner: &mut CoordinatorInner, active: &mut bool) {
        if *active {
            inner.active_run = false;
            inner.active_sync_generation = None;
            inner.sync_cancellation = None;
            *active = false;
        }
    }
}

impl Drop for LifecycleOperation {
    fn drop(&mut self) {
        if self.active {
            let mut inner = self
                .coordinator
                .inner
                .lock()
                .expect("mirror coordinator lock");
            inner.active_run = false;
            inner.active_sync_generation = None;
            inner.sync_cancellation = None;
        }
    }
}

fn redact_error(message: &str) -> String {
    let lower = crate::error::text_to_search_for_secrets(message).to_ascii_lowercase();
    if lower.contains("authorization")
        || lower.contains("bearer ")
        || lower.contains("password")
        || lower.contains("totp")
        || lower.contains("cookie")
    {
        "The server rejected a protected request. Sign in again or check the server address."
            .to_string()
    } else {
        // What to do stands at the end, and a long path can stand before it.
        message.chars().take(1_000).collect()
    }
}

#[cfg(test)]
#[path = "coordinator_tests.rs"]
mod tests;
