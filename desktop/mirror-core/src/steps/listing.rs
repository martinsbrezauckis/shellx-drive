//! What Drive has right now.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use super::*;
use crate::{SyncCycleBudget, SyncRootManifest};

#[derive(Clone)]
pub(super) struct Listing {
    pub root: SyncRoot,
    pub rows: Vec<RemoteEntry>,
    /// See `KeptListing`.
    pub cursor: i64,
}

impl Listing {
    pub(super) fn of(manifest: SyncRootManifest) -> Result<Self> {
        let rows = manifest.files.into_iter().map(remote_entry);
        Ok(Self {
            root: manifest.root,
            rows: rows.collect::<Result<Vec<_>>>()?,
            cursor: manifest.next_cursor,
        })
    }
}

/// The newest listing that the steps of a pass have read.
///
/// With a listing for every step, a pass reads the square of what is in a location,
/// and a first sync of 10,000 files never ends. So a step may use one again that is
/// younger than twenty times the time that reading it took: reading then takes at most
/// a twentieth of a pass. Such a listing may only say yes. When it would refuse a step,
/// a new one decides, see `Pass::ask_drive`.
///
/// Somebody may change Drive in that time. This is what the server checks itself, in
/// the transaction of the request (the same code in 0.1.16, 0.1.17 and 0.1.18):
/// - new file or folder: the right to write there, every folder above it is there and
///   not in the trash, the name is free;
/// - new version of a file: the right to write, not in the trash, the revision. When
///   Drive has a newer version by then, that one stays, and this one becomes a file
///   beside it, with "conflict" in its name;
/// - rename or move: the right to write, the revision, the folders above the new place,
///   the name is free;
/// - download: the right to read. The hash tells that it is the planned version. If
///   Drive has a newer one by then, the next pass brings it.
///
/// Names are the same there only when they are written the same. What differs in capital
/// letters alone is a question of the next pass, as it has always been. So no version is
/// lost, and nobody gets access through an old listing.
#[derive(Default)]
pub(super) struct LastListing(Mutex<Option<(Listing, Instant)>>);

const LONGEST_USE: Duration = Duration::from_secs(20);

impl LastListing {
    /// `began` is when it was asked for.
    fn keep(&self, listing: Listing, began: Instant) {
        let use_for = (began.elapsed() * 20).min(LONGEST_USE);
        *self.0.lock().expect("last listing lock") = Some((listing, began + use_for));
    }

    pub(super) fn forget(&self) {
        *self.0.lock().expect("last listing lock") = None;
    }

    fn look<T>(&self, look: impl Fn(&Listing) -> Result<T>) -> Option<T> {
        let last = self.0.lock().expect("last listing lock");
        let (listing, until) = last.as_ref()?;
        let ended = Instant::now() >= *until || !listing.root.is_available_at(Utc::now());
        look(listing).ok().filter(|_| !ended)
    }

    /// What Drive has answered to a change of this pass. The next steps may need it,
    /// such as the files in a new folder.
    pub(super) fn note(&self, row: &RemoteEntry) {
        if let Some((listing, _)) = &mut *self.0.lock().expect("last listing lock") {
            listing.rows.retain(|other| other.id != row.id);
            listing.rows.push(row.clone());
        }
    }
}

impl<L: LocalSide> Pass<'_, L> {
    /// Whether Drive is as this step needs it. What `look` finds may be a few seconds
    /// old, what it refuses never is. See `LastListing`.
    pub(super) async fn ask_drive<T>(&self, look: impl Fn(&Listing) -> Result<T>) -> Result<T> {
        match self.last_listing.look(&look) {
            Some(found) => Ok(found),
            None => self.ask_drive_now(look).await,
        }
    }

    pub(super) async fn ask_drive_now<T>(&self, look: impl Fn(&Listing) -> Result<T>) -> Result<T> {
        // Their number is limited by their age, so they do not use up what the pass
        // may read.
        let own = SyncCycleBudget::new(Default::default());
        let client = self.client.clone().with_cycle_budget(&own);
        let began = Instant::now();
        let listing = fresh_listing(&client, self.token, self.sync_root).await?;
        let answer = look(&listing);
        self.last_listing.keep(listing, began);
        answer
    }
}

/// Before something is changed in Drive. A right that ended since the listing is a
/// change like any other: the next plan knows it.
pub(super) fn to_write<T>(
    look: impl Fn(&[RemoteEntry]) -> Result<T>,
) -> impl Fn(&Listing) -> Result<T> {
    move |listing| match may_write(&listing.root) {
        true => look(&listing.rows),
        false => Err(DesktopError::ChangedDuringSync),
    }
}

pub(super) async fn fresh_listing(
    client: &DriveHttpClient,
    token: &str,
    sync_root: &SyncRoot,
) -> Result<Listing> {
    let manifest = client.sync_root_manifest(token, sync_root).await?;
    if !manifest.root.same_manifest_subject(sync_root) || !manifest.root.is_available_at(Utc::now())
    {
        return Err(DesktopError::InvalidState(
            "Drive root authority changed before the terminal sync operation".to_string(),
        ));
    }
    Listing::of(manifest)
}

pub(super) fn may_write(sync_root: &SyncRoot) -> bool {
    sync_root.is_available_at(Utc::now()) && sync_root.role.may_write()
}

pub fn remote_entry(file: RemoteFile) -> Result<RemoteEntry> {
    Ok(RemoteEntry {
        id: file.id,
        parent_id: file.parent_id,
        name: file.name,
        kind: match file.kind {
            RemoteFileKind::File => RemoteEntryKind::File,
            RemoteFileKind::Folder => RemoteEntryKind::Folder,
        },
        revision: file.revision,
        content_hash: file.content_hash,
        size_bytes: file
            .size_bytes
            .map(u64::try_from)
            .transpose()
            .map_err(|_| {
                DesktopError::InvalidState("Drive returned a negative file size".to_string())
            })?,
        trashed: file.trashed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SyncRootKind, SyncRootRole};

    fn listing(names: &[&str]) -> Listing {
        let rows = names.iter().map(|name| RemoteEntry {
            id: name.to_string(),
            parent_id: None,
            name: name.to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 1,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        });
        let root = SyncRoot {
            id: "workspace:one".to_string(),
            kind: SyncRootKind::Workspace,
            workspace_id: "one".to_string(),
            root_file_id: None,
            grant_id: None,
            owner_label: "Owner".to_string(),
            role: SyncRootRole::Owner,
            access_generation: 1,
            expires_at: None,
            label: "One".to_string(),
        };
        Listing {
            root,
            rows: rows.collect(),
            cursor: 0,
        }
    }

    fn has(name: &'static str) -> impl Fn(&Listing) -> Result<()> {
        to_write(move |rows| match rows.iter().any(|row| row.id == name) {
            true => Ok(()),
            false => Err(DesktopError::ChangedDuringSync),
        })
    }

    fn read_in(time: Duration) -> LastListing {
        let last = LastListing::default();
        last.keep(listing(&["a"]), Instant::now() - time);
        last
    }

    #[test]
    fn a_listing_says_only_yes_and_not_for_long() {
        assert!(LastListing::default().look(has("a")).is_none());
        let last = read_in(Duration::from_millis(500));
        assert!(last.look(has("a")).is_some());
        assert!(last.look(has("b")).is_none(), "a new one decides");
        // What Drive has answered to a change of this pass is known at once.
        let made = listing(&["b"]).rows.remove(0);
        last.note(&made);
        assert!(last.look(has("b")).is_some());
        last.forget();
        assert!(last.look(has("a")).is_none());

        let age_of = |last: &LastListing| {
            let last = last.0.lock().unwrap();
            last.as_ref().unwrap().1 - Instant::now()
        };
        // Half a second for reading: ten seconds, and half of one is over.
        let left = age_of(&read_in(Duration::from_millis(500)));
        assert!((9..=10).contains(&left.as_secs()), "{left:?}");
        // However slow the server is, never longer than this.
        let left = age_of(&read_in(Duration::from_secs(8)));
        assert!((11..=12).contains(&left.as_secs()), "{left:?}");
        let slow = read_in(LONGEST_USE);
        assert!(slow.look(has("a")).is_none());
    }

    #[test]
    fn a_share_that_ends_meanwhile_says_nothing() {
        let last = LastListing::default();
        let mut listing = listing(&["a"]);
        listing.root.expires_at = Some(Utc::now() + chrono::Duration::milliseconds(200));
        last.keep(listing, Instant::now() - Duration::from_millis(500));
        let anything = |_: &Listing| Ok(());
        assert!(last.look(anything).is_some());
        std::thread::sleep(Duration::from_millis(250));
        assert!(last.look(anything).is_none());
    }
}
