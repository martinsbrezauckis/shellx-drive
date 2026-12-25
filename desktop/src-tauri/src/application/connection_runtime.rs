//! Per-connection credential ownership, state availability and sync deadlines.

use std::time::{Duration, Instant};

use shellx_drive_desktop_core::SyncStatus;

use super::{CoreResult, DesktopError, Runtime, SessionIdentity};

/// The person chose how often the app looks for changes. What is not finished yet, or did
/// not reach Drive, does not wait for that.
const TRY_AGAIN: Duration = Duration::from_secs(60);

/// A schedule never sleeps longer, so that another interval or a sync by hand counts soon.
const SCHEDULE_RECHECK: Duration = Duration::from_secs(20);

impl Runtime {
    pub(crate) fn ensure_state_available(&self) -> CoreResult<()> {
        if self.state_load_unavailable {
            return Err(DesktopError::InvalidState(
                "Restore the retained connection state before saving changes.".into(),
            ));
        }
        Ok(())
    }

    /// A schedule begins. What the person chose is the time from one pass to the next, so a
    /// new server, or one with work left, does not wait for it.
    pub(crate) fn begin_schedule(&self) {
        let is_new = self.coordinator.snapshot().has_work_left();
        *self
            .last_sync_check_finished
            .lock()
            .expect("sync check deadline lock") = (!is_new).then(Instant::now);
    }

    pub(crate) fn mark_sync_check_finished(&self) {
        *self
            .last_sync_check_finished
            .lock()
            .expect("sync check deadline lock") = Some(Instant::now());
    }

    /// How long until the next pass. It begins at once after one that had no room for
    /// everything, and soon after one that left work: the status says Syncing until then.
    pub(crate) fn sync_check_delay(&self, interval: Duration) -> Duration {
        if self.coordinator.goes_on_at_once() {
            return Duration::ZERO;
        }
        let now = self.coordinator.view_snapshot();
        let interval = if now.offline {
            TRY_AGAIN
        } else if now.state.has_work_left() {
            interval.min(TRY_AGAIN)
        } else {
            interval
        };
        self.last_sync_check_finished
            .lock()
            .expect("sync check deadline lock")
            .map_or(Duration::ZERO, |last| {
                interval.saturating_sub(last.elapsed())
            })
    }

    /// How long the schedule sleeps before it looks again whether a pass is due.
    pub(crate) fn schedule_sleep(&self, interval: Duration) -> Duration {
        let remaining = self.sync_check_delay(interval);
        let last = *self
            .last_sync_check_finished
            .lock()
            .expect("sync check deadline lock");
        let is_first = last.is_none() && self.may_start_scheduled_check();
        if is_first || self.coordinator.goes_on_at_once() {
            Duration::from_secs(1)
        } else if remaining.is_zero() {
            // It is due but may not begin, for example because the server is paused.
            interval.min(SCHEDULE_RECHECK)
        } else {
            remaining.min(SCHEDULE_RECHECK)
        }
    }

    /// The status is Syncing between two passes as well while work is left, so
    /// only a pass that runs right now keeps the next check waiting.
    pub(crate) fn may_start_scheduled_check(&self) -> bool {
        let now = self.coordinator.view_snapshot();
        let status = self.status_for_view_snapshot(&now);
        !now.active_run
            && !matches!(
                status,
                SyncStatus::NeedsSetup | SyncStatus::NeedsReconnect | SyncStatus::Paused
            )
    }

    pub(crate) fn set_owned_session_identity(&self, identity: SessionIdentity) {
        *self
            .owned_session_identity
            .lock()
            .expect("owned identity lock") = Some(identity);
    }

    pub(crate) fn owns_session_identity(&self, identity: &SessionIdentity) -> bool {
        self.owns_credential_key(&identity.credential_key())
    }

    pub(crate) fn owns_credential_key(&self, key: &str) -> bool {
        if self
            .owned_session_identity
            .lock()
            .expect("owned identity lock")
            .as_ref()
            .is_some_and(|identity| identity.credential_key() == key)
            || self
                .session
                .lock()
                .expect("session lock")
                .as_ref()
                .is_some_and(|identity| identity.credential_key() == key)
        {
            return true;
        }
        let state = self.coordinator.snapshot();
        state
            .pair
            .as_ref()
            .is_some_and(|pair| Self::credential_key(&pair.server_url, &pair.account_email) == key)
            || state.active_remote_session.as_ref().is_some_and(|record| {
                Self::credential_key(&record.server_url, &record.account_email) == key
            })
    }
}
