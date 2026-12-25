//! macOS may slow the timers and the disk of an app without a visible window.

use objc2_foundation::{ns_string, NSActivityOptions, NSProcessInfo};

/// The app syncs also without its window, so it is not slowed as long as the
/// value lives. The Mac still goes to sleep as always.
pub(crate) fn keep_away() -> impl Sized {
    NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        ns_string!("ShellX Drive keeps files in sync"),
    )
}
