//! Serialized lifecycle and sync-run coordination around the pure mirror planner.

mod disconnect;
mod finish_pass;
mod pair_management;
mod sync_run;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};

use crate::{
    sync_pair_id, ActivityEntry, DesktopAgentControlState, DesktopError, DesktopState, Result,
    StateStore, SyncAction, SyncStatus,
};
pub(crate) use finish_pass::already_shared;
use finish_pass::Unfinished;

pub use disconnect::DisconnectRequest;

pub(super) struct CoordinatorInner {
    state: DesktopState,
    active_run: bool,
    active_sync_generation: Option<u64>,
    next_sync_generation: u64,
    disconnect_request: Option<u64>,
    next_disconnect_request: u64,
    sync_cancellation: Option<(u64, u64)>,
    offline: bool,
    notified: BTreeSet<OpenItem>,
    unfinished: BTreeMap<String, Unfinished>,
}

/// A location and one of its reviews, or its error when there is no review ID.
type OpenItem = (String, Option<String>);

fn open_items(state: &DesktopState) -> BTreeSet<OpenItem> {
    let selected = (state.pair.as_ref(), &state.reviews, &state.last_error);
    let others = state
        .inactive_pairs
        .iter()
        .map(|profile| (Some(&profile.pair), &profile.reviews, &profile.last_error));
    std::iter::once(selected)
        .chain(others)
        .flat_map(|(pair, reviews, error)| {
            let location = pair.map(sync_pair_id).unwrap_or_default();
            let reviews = reviews.iter().map(|review| Some(review.id.clone()));
            reviews
                .chain(error.iter().map(|_| None))
                .map(move |item| (location.clone(), item))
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
                notified: BTreeSet::new(),
                unfinished: BTreeMap::new(),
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
        Ok(SyncRun {
            coordinator: self.clone(),
            state,
            cycle_order,
            active: true,
            generation,
            cut_short: false,
            current_item: None,
            progress: None,
        })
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
    /// it is solved it is forgotten and notifies again if it comes back.
    pub fn should_notify(&self, error_is_persistent: bool) -> bool {
        let mut inner = self.inner.lock().expect("mirror coordinator lock");
        let open = open_items(&inner.state);
        inner.notified.retain(|item| open.contains(item));
        let before = inner.notified.len();
        let is_error = |item: &OpenItem| item.1.is_none();
        inner.notified.extend(
            open.into_iter()
                .filter(|item| error_is_persistent || !is_error(item)),
        );
        inner.notified.len() > before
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
    /// Where to save, and when the last save ended and how long it took.
    progress: Option<(StateStore, Option<(Instant, Duration)>)>,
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
    let lower = message.to_ascii_lowercase();
    if lower.contains("authorization")
        || lower.contains("bearer ")
        || lower.contains("password")
        || lower.contains("totp")
        || lower.contains("cookie")
    {
        "The server rejected a protected request. Sign in again or check the server address."
            .to_string()
    } else {
        message.chars().take(240).collect()
    }
}

#[cfg(test)]
#[path = "coordinator_tests.rs"]
mod tests;
