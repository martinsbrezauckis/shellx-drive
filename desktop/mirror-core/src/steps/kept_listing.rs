//! The last listing of a location, from one pass to the next.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use super::*;
use crate::SyncRootKind;

/// Only while the app runs. Without it, a pass that has nothing to do fetched the whole
/// listing twice, every twenty seconds: 0.7 GB an hour for 5,000 files.
///
/// It still is what Drive has when these two are the same:
/// - the rights to the location. The app asks for them before every run, with
///   `POST /sync/roots/revalidate`. Their number goes up as well when any item on the
///   server is moved, trashed or restored. That is needed: `POST /files/bulk`, which the
///   web app uses for ticked items, writes nothing into the list of changes;
/// - the list of changes of the workspace. A listing says how far that list was before
///   its files were read, so everything later is in the list.
///
/// First the rights, then the changes. Both are compared with what came with the listing,
/// and no answer takes its place. So a change between the two questions is seen by the
/// second one, or by the first one of the next pass.
///
/// This holds for the servers 0.1.16, 0.1.17 and 0.1.18, and `tests/listing_signs.rs` of
/// the server goes through everything that changes a listing. For what was overlooked
/// there is `LONGEST_USE`.
///
/// Such a listing may only say that there is nothing to do, see `sync_location`.
#[derive(Clone, Default)]
pub struct KeptListing(Arc<Mutex<Option<Arc<Kept>>>>);

struct Kept {
    /// Another sign-in may be another person.
    session: Vec<u8>,
    listing: Listing,
    until: Instant,
}

const LONGEST_USE: Duration = Duration::from_secs(30 * 60);

fn session_of(token: &str) -> Vec<u8> {
    Sha256::digest(token).to_vec()
}

impl KeptListing {
    /// Somebody who is only invited to a folder may not read the list of changes, so
    /// there is nothing to compare that listing with.
    pub(super) fn keep(&self, token: &str, listing: &Listing) {
        let kept = (listing.root.kind == SyncRootKind::Workspace).then(|| {
            Arc::new(Kept {
                session: session_of(token),
                listing: listing.clone(),
                until: Instant::now() + LONGEST_USE,
            })
        });
        *self.0.lock().expect("kept listing lock") = kept;
    }

    /// What Drive has, when that is known without a new listing. `root` is what Drive
    /// has answered about the rights at the beginning of this run.
    pub(super) async fn unchanged(
        &self,
        client: &DriveHttpClient,
        token: &str,
        root: &SyncRoot,
    ) -> Option<Vec<RemoteEntry>> {
        let kept = self.0.lock().expect("kept listing lock").clone()?;
        let Listing {
            root: then,
            rows,
            cursor,
        } = &kept.listing;
        if then != root || kept.session != session_of(token) || Instant::now() >= kept.until {
            return None;
        }
        // Drive refuses when its list does not reach back so far. Whatever is wrong, the
        // listing tells it.
        let changed = client.workspace_changed_since(token, &root.workspace_id, *cursor);
        matches!(changed.await, Ok(false)).then(|| rows.clone())
    }
}

#[cfg(test)]
#[path = "kept_listing_tests.rs"]
mod tests;
