//! One pass over every location, and the answers to its questions, for Linux and
//! macOS. What a step does is in the core, `steps`; here is how it does that on the
//! disk. Both systems hold the folder of a location the same way, see
//! `platform::unix`.

mod all_roots;
mod local_side;
mod recovery;
mod review_execution;
#[cfg(test)]
pub(super) mod story_tests;

use shellx_drive_desktop_core::{DesktopError, Result as CoreResult, ReviewDecision, ReviewItem};

use super::Runtime;

pub(super) use all_roots::reconcile_all_roots;
use local_side::HeldLocation;
pub(super) use recovery::rollback_retained_root;
pub(super) use review_execution::execute_review;
