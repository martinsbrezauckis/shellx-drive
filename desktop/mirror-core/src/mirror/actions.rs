//! What a plan does, and what has to be true right before an action does it.

use super::*;

/// The exact local row observed when a remote file download was planned.
/// Publication rechecks this after the network await; a changed row never
/// authorizes an overwrite.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DownloadPrecondition {
    Absent,
    ExactLocal {
        content_hash: Option<String>,
        size_bytes: u64,
        is_directory: bool,
    },
}

impl DownloadPrecondition {
    pub fn observed(local: Option<&LocalEntry>) -> Self {
        match local {
            None => Self::Absent,
            Some(local) => Self::ExactLocal {
                content_hash: local.content_hash.clone(),
                size_bytes: local.size_bytes,
                is_directory: local.is_directory,
            },
        }
    }
}

/// Pure comparison seam used both by the executor and race regressions. The
/// path itself is carried by the caller; this binds the item kind, bytes, and
/// size that were present at plan time.
pub fn download_precondition_matches(
    expected: &DownloadPrecondition,
    current: Option<&LocalEntry>,
) -> bool {
    match (expected, current) {
        (DownloadPrecondition::Absent, None) => true,
        (
            DownloadPrecondition::ExactLocal {
                content_hash,
                size_bytes,
                is_directory,
            },
            Some(current),
        ) => {
            current.content_hash == *content_hash
                && current.size_bytes == *size_bytes
                && current.is_directory == *is_directory
        }
        _ => false,
    }
}

/// An upload can only use the immutable snapshot made by the native shell if
/// it is still the exact regular-file row that reconciliation planned. This
/// binds the body snapshot to its planned path, hash, size, and kind before
/// any remote mutation begins.
pub fn upload_precondition_matches(planned: &LocalEntry, snapshot: &LocalEntry) -> bool {
    planned.relative_path == snapshot.relative_path
        && planned.content_hash == snapshot.content_hash
        && planned.size_bytes == snapshot.size_bytes
        && planned.is_directory == snapshot.is_directory
}

/// The executor selects a native publication primitive only after its
/// planned local entry still exactly matches. New files use a non-replacing
/// move; an unchanged tracked file uses `ReplaceFileW` without a backup name.
/// Any failed boundary check or native call becomes a review instead of a
/// best-effort retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownloadPublicationDisposition {
    PublishNonReplacing,
    PublishReplacing,
    NeedsReviewWithoutMutation,
}

/// Decide whether it is safe to publish a verified Drive body. This is kept
/// pure so planning/execution tests can prove that an exact baseline body gets
/// a replace-in-place publication without an app-owned recovery backup.
pub fn download_publication_disposition(
    expected: &DownloadPrecondition,
    current: Option<&LocalEntry>,
) -> DownloadPublicationDisposition {
    if !download_precondition_matches(expected, current) {
        return DownloadPublicationDisposition::NeedsReviewWithoutMutation;
    }
    match expected {
        DownloadPrecondition::Absent => DownloadPublicationDisposition::PublishNonReplacing,
        DownloadPrecondition::ExactLocal { .. } => DownloadPublicationDisposition::PublishReplacing,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncAction {
    EnsureLocalDirectory {
        remote_id: String,
        relative_path: PathBuf,
    },
    Download {
        remote_id: String,
        relative_path: PathBuf,
        revision: i64,
        precondition: DownloadPrecondition,
    },
    UploadNew {
        relative_path: PathBuf,
        is_directory: bool,
        local: LocalEntry,
    },
    UploadExisting {
        remote_id: String,
        relative_path: PathBuf,
        base_revision: i64,
        local: LocalEntry,
    },
    MoveLocal {
        remote_id: String,
        from: PathBuf,
        to: PathBuf,
        precondition: DownloadPrecondition,
        folder_precondition: Option<FolderMovePrecondition>,
    },
    MoveRemote {
        remote_id: String,
        from: PathBuf,
        to: PathBuf,
        base_revision: i64,
        folder_precondition: Option<FolderMovePrecondition>,
    },
    WriteRemoteConflictCopy {
        remote_id: String,
        local_path: PathBuf,
        conflict_path: PathBuf,
    },
}

impl SyncAction {
    /// The item by the name a person knows. A conflict copy gets a new name in
    /// every pass, so that action is about the file it belongs to.
    pub fn item(&self) -> &Path {
        match self {
            Self::EnsureLocalDirectory { relative_path, .. }
            | Self::Download { relative_path, .. }
            | Self::UploadNew { relative_path, .. }
            | Self::UploadExisting { relative_path, .. } => relative_path,
            Self::MoveLocal { to, .. } | Self::MoveRemote { to, .. } => to,
            Self::WriteRemoteConflictCopy { local_path, .. } => local_path,
        }
    }

    /// The place that this action writes to, on either side.
    pub fn goes_to(&self) -> &Path {
        match self {
            Self::WriteRemoteConflictCopy { conflict_path, .. } => conflict_path,
            _ => self.item(),
        }
    }

    pub(crate) fn remote_id(&self) -> Option<&str> {
        match self {
            Self::UploadNew { .. } => None,
            Self::EnsureLocalDirectory { remote_id, .. }
            | Self::Download { remote_id, .. }
            | Self::UploadExisting { remote_id, .. }
            | Self::MoveLocal { remote_id, .. }
            | Self::MoveRemote { remote_id, .. }
            | Self::WriteRemoteConflictCopy { remote_id, .. } => Some(remote_id),
        }
    }

    /// The Drive revision this action was planned from.
    pub(crate) fn planned_revision(&self, listing: &[RemoteEntry]) -> Option<i64> {
        let id = self.remote_id()?;
        let row = listing.iter().find(|entry| entry.id == id)?;
        Some(row.revision)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ReconcilePlan {
    pub actions: Vec<SyncAction>,
    pub reviews: Vec<ReviewItem>,
    pub remote_paths: BTreeMap<String, PathBuf>,
    /// What this plan leaves as it is, on either side.
    pub waiting: Waiting,
    /// Questions about items in a folder that moves, by the ID of the item. The
    /// next plan asks them at the new place.
    pub asked_later: Vec<(String, ReviewKind)>,
    /// Where each known item is here after the actions of this plan.
    pub places: BTreeMap<String, PathBuf>,
    /// The folders that have the same place on both sides then, with their IDs.
    pub folders: BTreeMap<PathBuf, String>,
    /// The items of the questions about a taken name, by the ID of the question,
    /// and the names they are about.
    pub taken_names: BTreeMap<String, (String, Vec<PathBuf>)>,
}

impl ReconcilePlan {
    /// Drive changed or refused this conflict copy, so nothing was written that
    /// its review could name. The next pass plans the conflict again.
    pub fn drop_unwritten_conflict(&mut self, copy: &SyncAction) {
        if let SyncAction::WriteRemoteConflictCopy { conflict_path, .. } = copy {
            self.reviews
                .retain(|review| review.relative_path != *conflict_path);
        }
    }

    pub fn requires_transfer(&self) -> bool {
        !self.actions.is_empty()
    }

    /// The items of the questions wait.
    pub(crate) fn wait_for_answers(&mut self) {
        for review in &self.reviews {
            self.waiting.add(review.relative_path.clone());
            self.waiting.add(crate::conflicts::item_of(review));
        }
    }

    /// Keep only the actions that are right however the questions end.
    pub(crate) fn leave_out_what_waits(&mut self, known: &BTreeMap<String, BaselineEntry>) {
        self.wait_for_answers();
        let Self {
            actions,
            reviews,
            waiting,
            asked_later,
            taken_names,
            ..
        } = self;
        actions.retain(|action| !waiting.leaves_out(action, known));
        // The item that has the name goes elsewhere in this very pass.
        let freed = actions.iter().filter_map(|action| match action {
            SyncAction::MoveLocal { from, .. } | SyncAction::MoveRemote { from, .. } => {
                Some(Name::of(from))
            }
            _ => None,
        });
        let freed = freed.collect::<BTreeSet<_>>();
        reviews.retain(|review| {
            let taken = taken_names.get(&review.id);
            let ends = taken.filter(|(_, names)| {
                let mut names = names.iter();
                names.any(|name| freed.contains(&Name::of(name)))
            });
            asked_later.extend(ends.map(|(id, _)| (id.clone(), review.kind.clone())));
            ends.is_none()
        });
    }
}

pub(super) fn transfer_rank(action: &SyncAction) -> u8 {
    match action {
        SyncAction::EnsureLocalDirectory { .. } => 0,
        SyncAction::Download { .. } => 1,
        SyncAction::UploadNew {
            is_directory: true, ..
        } => 2,
        SyncAction::UploadNew { .. } => 3,
        _ => 4,
    }
}
