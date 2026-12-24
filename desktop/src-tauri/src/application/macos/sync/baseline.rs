//! End a macOS pass under the pair's marker. See `SyncRun::finish_pass`.

use std::path::PathBuf;

use chrono::Utc;
use shellx_drive_desktop_core::{
    inspect_local_tree_with_cancellation, ActivityEntry, PairMarker, RemoteEntry,
    Result as CoreResult, SyncPair, SyncRun,
};

use crate::platform::unix::filesystem::UnixRootGuard;

pub(super) fn finish(
    run: &mut SyncRun,
    pair: &SyncPair,
    guard: &UnixRootGuard,
    planned: &[RemoteEntry],
    current: &[RemoteEntry],
) -> CoreResult<()> {
    guard.require_exact_pair_marker(&PairMarker::from(pair))?;
    let mut local =
        inspect_local_tree_with_cancellation(&pair.local_root, || run.ensure_not_cancelled())?;
    guard.observe_directory_identities(&mut local, || run.ensure_not_cancelled())?;
    guard.require_exact_pair_marker(&PairMarker::from(pair))?;
    if run.finish_pass(planned, current, &local, Utc::now())? {
        run.append_active_activity(ActivityEntry {
            at: Utc::now(),
            direction: "Sync".to_string(),
            relative_path: PathBuf::new(),
            result: "macOS Drive reconciliation completed.".to_string(),
        });
    }
    Ok(())
}
