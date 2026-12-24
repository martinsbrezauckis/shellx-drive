use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

mod folders;

use folders::Sides;

use crate::{
    conflicts::{conflict_copy_path, content_conflict_review_id},
    inspect_local_tree, inspect_remote_paths, map_remote_paths, BaselineEntry, DesktopError,
    RemotePathIssue, Result, ReviewAction, ReviewItem, ReviewKind,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Bodies at or below this size may use the existing server's bounded
/// `PUT /files/{id}/content` contract. Larger replacement bodies are not sent
/// until Drive provides a resumable existing-file-update endpoint.
pub const SIMPLE_EXISTING_REPLACEMENT_LIMIT: u64 = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteEntryKind {
    File,
    Folder,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RemoteEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: RemoteEntryKind,
    pub revision: i64,
    pub content_hash: Option<String>,
    pub size_bytes: Option<u64>,
    pub trashed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalEntry {
    pub relative_path: PathBuf,
    pub content_hash: Option<String>,
    pub size_bytes: u64,
    pub is_directory: bool,
    /// Filled by the native shell for directories scanned from a checked,
    /// non-link handle. The core never guesses it from a path or contents.
    pub directory_identity: Option<crate::DirectoryIdentity>,
}

impl LocalEntry {
    /// A folder that an action created or found under this name.
    pub fn directory(path: &Path, identity: crate::DirectoryIdentity) -> Self {
        Self {
            relative_path: path.to_path_buf(),
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
            directory_identity: Some(identity),
        }
    }

    /// The published body of `row`. Every download is hashed against its row
    /// before it is published.
    pub fn downloaded(row: &RemoteEntry, path: &Path) -> Self {
        Self {
            relative_path: path.to_path_buf(),
            content_hash: row.content_hash.clone(),
            size_bytes: row.size_bytes.unwrap_or_default(),
            is_directory: false,
            directory_identity: None,
        }
    }
}

/// A local item whose name cannot safely participate in a Windows v0.1 sync.
/// The scanner records it without uploading or renaming anything so the
/// desktop shell can persist an exact Needs review item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalPathIssue {
    pub path: PathBuf,
    pub reason: String,
}

/// The non-mutating local tree inspection used by sync planning.  Strict
/// execution and recovery code may continue to call `scan_local_tree`, which
/// rejects any issue before it can alter the filesystem.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalTreeInspection {
    pub entries: Vec<LocalEntry>,
    pub issues: Vec<LocalPathIssue>,
}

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

/// The proof carried by a planned folder rename/move. The directory identity
/// is the sole proof that the directory is the saved object. The entries are
/// everything in it when the move was planned: a change since then is planned
/// anew instead of being moved unseen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderMovePrecondition {
    pub identity: crate::DirectoryIdentity,
    pub entries: BTreeMap<PathBuf, FolderMoveEntry>,
    /// Remote subtree witness for an inbound root move. The native executor
    /// refetches and compares it immediately before and after its handle-bound
    /// native rename; Drive has no server-side subtree lease in v0.1.
    pub remote_witness: Option<FolderRemoteWitness>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderMoveEntry {
    pub content_hash: Option<String>,
    pub is_directory: bool,
    pub directory_identity: Option<crate::DirectoryIdentity>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderRemoteWitness {
    /// The selected Drive root and every ancestor through the workspace root.
    /// This pins the selector's effective Drive location as well as the root
    /// folder's own ID, kind, and revision.
    pub selected_root_ancestry: Option<Vec<FolderRemoteWitnessNode>>,
    pub root_id: String,
    pub root_path: PathBuf,
    pub entries: BTreeMap<String, FolderRemoteWitnessEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderRemoteWitnessNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: RemoteEntryKind,
    pub revision: i64,
    pub content_hash: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderRemoteWitnessEntry {
    pub parent_id: Option<String>,
    pub relative_path: PathBuf,
    pub kind: RemoteEntryKind,
    pub revision: i64,
    pub content_hash: Option<String>,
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

    fn remote_id(&self) -> Option<&str> {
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
}

/// Convert locally discovered Windows-name incompatibilities into an
/// all-or-nothing compatibility plan.  Discarding any independently planned
/// action is intentional: a mixed manifest/local set must not partially sync
/// while a user-visible path review is unresolved.
pub fn apply_local_path_compatibility_reviews(
    mut plan: ReconcilePlan,
    issues: &[LocalPathIssue],
) -> ReconcilePlan {
    if issues.is_empty() {
        return plan;
    }
    let mut unsafe_folder_moves = BTreeMap::<PathBuf, (PathBuf, usize)>::new();
    for action in &plan.actions {
        let (from, to, precondition) = match action {
            SyncAction::MoveLocal {
                from,
                to,
                folder_precondition: Some(precondition),
                ..
            }
            | SyncAction::MoveRemote {
                from,
                to,
                folder_precondition: Some(precondition),
                ..
            } => (from, to, precondition),
            _ => continue,
        };
        if issues
            .iter()
            .any(|issue| issue.path.starts_with(from) || issue.path.starts_with(to))
        {
            unsafe_folder_moves.insert(
                from.clone(),
                (to.clone(), precondition.entries.len().saturating_sub(1)),
            );
        }
    }
    if !unsafe_folder_moves.is_empty() {
        // A reparse/unsafe child beneath a planned root is an unsafe boundary,
        // not an independently uploadable item. Return one persistent root
        // review and no descendant action.
        plan.actions.clear();
        plan.reviews.clear();
        plan.reviews.extend(unsafe_folder_moves.into_iter().map(
            |(from, (to, descendant_count))| ReviewItem {
                id: format!("folder-move-unsafe-path:{}:{}", from.display(), to.display()),
                kind: ReviewKind::UnsafeLink,
                relative_path: from,
                descendant_count,
                is_directory: true,
                summary: "A planned folder move contains a symbolic link, reparse point, or incompatible local path. Nothing in the subtree was moved, uploaded, downloaded, or overwritten; remove the unsafe item and recheck.".to_string(),
                actions: vec![ReviewAction::RenameLocalCopy, ReviewAction::OpenConflictCopies],
            },
        ));
        return plan;
    }
    // The planner may already have reserved a folder root because a scanner
    // excluded an unsafe descendant from its exact subtree comparison. Avoid
    // splitting that root decision into an additional child-path review.
    let covered = |issue: &LocalPathIssue| {
        plan.reviews
            .iter()
            .any(|review| review.is_directory && issue.path.starts_with(&review.relative_path))
    };
    let remaining = issues
        .iter()
        .filter(|issue| !covered(issue))
        .collect::<Vec<_>>();
    if remaining.is_empty() {
        return plan;
    }
    plan.actions.clear();
    plan.reviews.extend(remaining.into_iter().map(|issue| ReviewItem {
        id: format!("local-path:{}", issue.path.display()),
        kind: ReviewKind::UnsafePath,
        relative_path: issue.path.clone(),
        descendant_count: 0,
        is_directory: false,
        summary: format!(
            "Local path cannot be synced safely on Windows because {}. No local files were uploaded or renamed; rename or remove the incompatible local item, then recheck.",
            issue.reason
        ),
        actions: Vec::new(),
    }));
    plan.reviews.sort_by(|left, right| {
        (&left.relative_path, &left.summary, &left.id).cmp(&(
            &right.relative_path,
            &right.summary,
            &right.id,
        ))
    });
    plan
}

/// Strict local scan for recovery and final mutation preconditions.  The
/// planning surface calls `inspect_local_tree` instead so local incompatibility
/// can persist as Needs review rather than a generic desktop Error.
pub fn scan_local_tree(root: &Path) -> Result<Vec<LocalEntry>> {
    let inspection = inspect_local_tree(root)?;
    let Some(issue) = inspection.issues.first() else {
        return Ok(inspection.entries);
    };
    Err(DesktopError::UnsafePath(format!(
        "{}: {}",
        issue.path.display(),
        issue.reason
    )))
}

/// What to do when the item to move to recovery is not as it was synced.
fn changed_here(what: &str) -> DesktopError {
    DesktopError::InvalidState(format!(
        "{what} since the last sync, so nothing was moved. To keep the change, choose Restore to Drive. To let it go, delete the item here yourself, then choose Recheck review."
    ))
}

/// Ensure the on-disk subtree about to be moved to recovery is still exactly
/// the reviewed baseline. A recovery move is reversible, but it must never
/// hide a local edit made after the user first saw the deletion review.
pub fn reviewed_local_subtree_matches_baseline(
    item: &ReviewItem,
    baseline: &BTreeMap<String, BaselineEntry>,
    local: &[LocalEntry],
) -> Result<()> {
    let expected = baseline
        .values()
        .filter(|entry| {
            entry.relative_path == item.relative_path
                || entry.relative_path.starts_with(&item.relative_path)
        })
        .map(|entry| (entry.relative_path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    if expected.is_empty() {
        return Err(DesktopError::InvalidState(
            "the recovery review has no saved local baseline".to_string(),
        ));
    }
    if expected.len().saturating_sub(1) != item.descendant_count {
        return Err(DesktopError::InvalidState(
            "the saved recovery baseline no longer matches the review impact".to_string(),
        ));
    }

    let actual = local
        .iter()
        .filter(|entry| {
            entry.relative_path == item.relative_path
                || entry.relative_path.starts_with(&item.relative_path)
        })
        .map(|entry| (entry.relative_path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    if actual.len() != expected.len() {
        return Err(changed_here("Items were added or removed here"));
    }

    for (path, saved) in expected {
        let current = actual
            .get(&path)
            .ok_or_else(|| changed_here("Items were added or removed here"))?;
        let saved_is_directory = match saved.kind.as_str() {
            "folder" => true,
            "file" => false,
            _ => {
                return Err(DesktopError::InvalidState(
                    "the saved recovery baseline has an unknown item kind".to_string(),
                ));
            }
        };
        if current.is_directory != saved_is_directory || !same_baseline_and_local(saved, current) {
            return Err(changed_here(&format!("{} was changed here", shown(&path))));
        }
    }
    Ok(())
}

/// Before a reviewed whole-subtree mutation, prove that the complete current
/// subtree is still the exact saved baseline. An added, moved, or modified
/// descendant must stop the operation rather than silently carrying unrelated
/// current work into a restore or recursive trash action.
pub fn reviewed_remote_subtree_matches_baseline(
    item: &ReviewItem,
    baseline: &BTreeMap<String, BaselineEntry>,
    selected_remote_root: Option<&str>,
    remote: &[RemoteEntry],
) -> Result<()> {
    let paths = map_remote_paths(remote, selected_remote_root)?;
    let expected = baseline
        .values()
        .filter(|entry| {
            entry.relative_path == item.relative_path
                || entry.relative_path.starts_with(&item.relative_path)
        })
        .map(|entry| (entry.remote_id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    if expected.is_empty() || expected.len().saturating_sub(1) != item.descendant_count {
        return Err(DesktopError::InvalidState(
            "the saved Drive subtree no longer matches the reviewed descendant impact".to_string(),
        ));
    }

    let live =
        remote
            .iter()
            .filter(|entry| !entry.trashed)
            .filter_map(|entry| {
                paths.get(&entry.id).and_then(|path| {
                    (path == &item.relative_path || path.starts_with(&item.relative_path))
                        .then_some((entry.id.as_str(), entry, path))
                })
            })
            .collect::<Vec<_>>();
    if live.len() != expected.len() {
        return Err(DesktopError::InvalidState(
            "Drive added or removed a reviewed descendant; no reviewed subtree mutation was attempted"
                .to_string(),
        ));
    }
    for (id, entry, path) in live {
        let saved = expected.get(id).ok_or_else(|| {
            DesktopError::InvalidState(
                "Drive added a reviewed descendant; no reviewed subtree mutation was attempted"
                    .to_string(),
            )
        })?;
        let saved_kind = if saved.kind.eq_ignore_ascii_case("folder") {
            RemoteEntryKind::Folder
        } else if saved.kind.eq_ignore_ascii_case("file") {
            RemoteEntryKind::File
        } else {
            return Err(DesktopError::InvalidState(
                "the saved Drive subtree has an unknown item kind".to_string(),
            ));
        };
        if entry.parent_id.as_deref() != saved.parent_id.as_deref()
            || entry.kind != saved_kind
            || entry.revision != saved.revision
            || entry.content_hash != saved.content_hash
            || path != &saved.relative_path
        {
            return Err(DesktopError::InvalidState(format!(
                "Drive changed a reviewed descendant; no reviewed subtree mutation was attempted: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Check a confirmed Restore to Drive against the current manifest. A manifest
/// never lists trash, so the trashed item itself cannot be looked up here; the
/// saved baseline names it and Drive answers whether it can be restored.
pub fn ensure_reviewed_item_is_restorable(
    saved: &BaselineEntry,
    selected_remote_root: Option<&str>,
    remote: &[RemoteEntry],
) -> Result<()> {
    if remote
        .iter()
        .any(|entry| entry.id == saved.remote_id && !entry.trashed)
    {
        return Err(DesktopError::InvalidState(
            "Drive already restored this item; choose Recheck review to continue".to_string(),
        ));
    }
    if map_remote_paths(remote, selected_remote_root)?
        .values()
        .any(|path| path == &saved.relative_path)
    {
        return Err(DesktopError::InvalidState(
            "another live Drive item now occupies this restore path; no overwrite was attempted"
                .to_string(),
        ));
    }
    Ok(())
}

pub fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

/// Compare one local scan, one remote manifest, and the last persisted common
/// ancestor. It plans every mutation but deliberately never performs a delete.
pub fn plan_reconciliation(
    baseline: &BTreeMap<String, BaselineEntry>,
    selected_remote_root: Option<&str>,
    remote_entries: &[RemoteEntry],
    local_entries: &[LocalEntry],
    now: DateTime<Utc>,
) -> Result<ReconcilePlan> {
    let local = LocalTreeInspection {
        entries: local_entries.to_vec(),
        issues: Vec::new(),
    };
    let planned = plan_from_shared(baseline, selected_remote_root, remote_entries, &local, now)?;
    Ok(planned.0)
}

/// The plan, and the baseline it starts from: what both sides already share is
/// taken over first, whoever made it equal. An item that is gone here and comes
/// again from Drive is not in it, because a folder is then another one on the
/// disk.
pub(crate) fn plan_from_shared(
    baseline: &BTreeMap<String, BaselineEntry>,
    selected_remote_root: Option<&str>,
    remote_entries: &[RemoteEntry],
    local: &LocalTreeInspection,
    now: DateTime<Utc>,
) -> Result<(ReconcilePlan, BTreeMap<String, BaselineEntry>)> {
    let mapping = inspect_remote_paths(remote_entries, selected_remote_root)?;
    if !mapping.issues.is_empty() {
        // A manifest incompatibility is never partially applied.  Retaining
        // zero actions makes both a new sync and a review recheck pure with
        // respect to the selected local root; the caller persists only the
        // review state and waits for a compatible Drive manifest.
        let plan = ReconcilePlan {
            actions: Vec::new(),
            reviews: mapping
                .issues
                .iter()
                .map(remote_path_compatibility_review)
                .collect(),
            remote_paths: mapping.paths,
        };
        return Ok((plan, baseline.clone()));
    }
    let live_remote_paths = mapping.paths;
    let all_live = remote_entries.iter().filter(|entry| !entry.trashed);
    let all_live = all_live.map(|entry| (entry.id.as_str(), entry));
    let all_live = all_live.collect::<BTreeMap<_, _>>();
    // The plan is user-visible, so its order must not depend on a hash map.
    let rows = all_live
        .iter()
        .filter(|(id, _)| live_remote_paths.contains_key(**id))
        .map(|(id, entry)| (*id, *entry))
        .collect::<BTreeMap<_, _>>();
    let mut shared =
        crate::coordinator::already_shared(baseline, selected_remote_root, remote_entries, local)?;

    let mut reviews = Vec::new();
    let mut sides = Sides::new(
        &rows,
        live_remote_paths.clone(),
        shared.clone(),
        &local.entries,
    );
    let witness = |id: &str, ids: &[String], paths: &BTreeMap<String, PathBuf>| {
        let ids = ids.iter().map(String::as_str);
        folder_remote_witness(id, ids, selected_remote_root, &rows, &all_live, paths)
    };
    sides.settle_folders(witness, &mut reviews);
    let gone = find_files(&rows, &mut sides);
    move_files(&rows, &mut sides);

    let mut actions = std::mem::take(&mut sides.steps);
    let mut transfers = plan_items(&rows, &mut sides, &gone, &mut reviews, now);
    // Folders and moves came first, in the order they depend on each other.
    transfers.sort_by_key(|action| (transfer_rank(action), action.item().components().count()));
    actions.extend(transfers);
    let plan = ReconcilePlan {
        actions,
        reviews,
        remote_paths: sides.there,
    };
    for id in &sides.forgotten {
        shared.remove(id);
    }
    for (id, entry) in &mut shared {
        if let Some(known) = sides.known.get(id) {
            entry.directory_identity = known.directory_identity.clone();
        }
    }
    Ok((plan, shared))
}

fn transfer_rank(action: &SyncAction) -> u8 {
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

/// Known items that are not here. A file that was moved on both sides is found
/// by its content, and goes from there to its place in Drive.
fn find_files(rows: &BTreeMap<&str, &RemoteEntry>, sides: &mut Sides) -> HashSet<String> {
    let gone = sides
        .known
        .iter()
        .filter(|(_, saved)| !sides.here.contains_key(&saved.relative_path));
    let mut gone = gone.map(|(id, _)| id.clone()).collect::<HashSet<_>>();
    let unchanged = unchanged_here(rows, sides);
    let local = sides.here.values().cloned().collect::<Vec<_>>();
    let mut found = Vec::new();
    for id in &gone {
        let saved = &sides.known[id];
        if sides.held.contains(id)
            || sides
                .there
                .get(id)
                .is_none_or(|there| *there == saved.relative_path)
        {
            continue;
        }
        let files = unique_file_rename_candidates(saved, &local, &unchanged, &sides.known, rows);
        if let [file] = files.as_slice() {
            found.push((id.clone(), file.relative_path.clone()));
        }
    }
    // Two items with the same content: neither can be told from the other.
    found.retain({
        let all = found.clone();
        move |(id, at)| !all.iter().any(|(other, path)| other != id && path == at)
    });
    for (id, at) in found {
        gone.remove(&id);
        sides
            .known
            .get_mut(&id)
            .expect("a known file")
            .relative_path = at;
    }
    gone
}

/// Reserve every unchanged file before any search for a renamed one. Without
/// this, a missing A can bind to an unchanged B with the same content.
fn unchanged_here(rows: &BTreeMap<&str, &RemoteEntry>, sides: &Sides) -> HashSet<PathBuf> {
    let unchanged = sides.known.iter().filter(|(id, saved)| {
        let local = sides.here.get(&saved.relative_path);
        rows.contains_key(id.as_str())
            && local.is_some_and(|local| same_baseline_and_local(saved, local))
    });
    unchanged
        .map(|(_, saved)| saved.relative_path.clone())
        .collect()
}

/// Files that Drive renamed or moved follow here. A local edit goes along and
/// is uploaded at the new place. Only when both bodies changed as well, or when
/// something else has the name here, the file stays for `plan_items` to ask.
fn move_files(rows: &BTreeMap<&str, &RemoteEntry>, sides: &mut Sides) {
    let mut waiting = Vec::new();
    for (id, row) in rows {
        let Some(saved) = sides.known.get(*id) else {
            continue;
        };
        let local = sides.here.get(&saved.relative_path);
        let follows = row.kind == RemoteEntryKind::File
            && sides.there[*id] != saved.relative_path
            && !sides.held.contains(*id)
            && sides.parent_placed(id)
            && local.is_some_and(|local| {
                !local.is_directory
                    && (row.content_hash == saved.content_hash
                        || same_baseline_and_local(saved, local))
            });
        if follows {
            waiting.push(*id);
        }
    }
    let step = |sides: &mut Sides, id: &str| {
        let (from, to) = (
            sides.known[id].relative_path.clone(),
            sides.there[id].clone(),
        );
        let free = sides.free_here(&to, &from);
        if free {
            sides.steps.push(SyncAction::MoveLocal {
                remote_id: id.to_string(),
                from: from.clone(),
                to: to.clone(),
                precondition: DownloadPrecondition::observed(sides.here.get(&from)),
                folder_precondition: None,
            });
            sides.move_file(id, &from, &to);
        }
        free
    };
    loop {
        let before = waiting.len();
        waiting.retain(|id| !step(sides, id));
        if waiting.len() == before {
            break;
        }
    }
    // Files that took each other's names. Drive has every body, so an unchanged
    // file here can be replaced by the one that belongs there.
    let bodies = |sides: &Sides, id: &str| {
        let saved = &sides.known[id];
        let local = sides.here[&saved.relative_path].clone();
        same_baseline_and_local(saved, &local).then_some(local)
    };
    let places = waiting.iter().filter(|id| bodies(sides, id).is_some());
    let places = places.map(|id| (sides.known[*id].relative_path.clone(), *id));
    let places = places.collect::<HashMap<_, _>>();
    let circle = waiting.iter().filter(|id| {
        let mut at = **id;
        for _ in 0..places.len() {
            match places.get(&sides.there[at]) {
                Some(next) if next == *id => return true,
                Some(next) => at = next,
                None => return false,
            }
        }
        false
    });
    let circle = circle.copied().collect::<Vec<_>>();
    let mut replaced = Vec::new();
    for id in circle {
        let to = sides.there[id].clone();
        sides.steps.push(SyncAction::Download {
            remote_id: id.to_string(),
            relative_path: to.clone(),
            revision: rows[id].revision,
            precondition: DownloadPrecondition::observed(sides.here.get(&to)),
        });
        let entry = LocalEntry::downloaded(rows[id], &to);
        replaced.push((id, to, entry));
    }
    for (id, to, entry) in replaced {
        let saved = sides.known.get_mut(id).expect("a known file");
        saved.relative_path = to.clone();
        saved.content_hash = entry.content_hash.clone();
        sides.here.insert(to, entry);
    }
}

/// Everything that is at its place: new items, bodies, deletions. `gone` are
/// known items that are not here, although another one may have their name now.
fn plan_items(
    rows: &BTreeMap<&str, &RemoteEntry>,
    sides: &mut Sides,
    gone: &HashSet<String>,
    reviews: &mut Vec<ReviewItem>,
    now: DateTime<Utc>,
) -> Vec<SyncAction> {
    let mut actions = Vec::new();
    let mut claimed = std::mem::take(&mut sides.claimed);
    let sides = &*sides;
    let local_entries = sides.here.values().cloned().collect::<Vec<_>>();
    // A decision about an item in a folder that moves waits until it is there.
    let mut ask = |path: &Path, review: ReviewItem| {
        if !sides.is_moving(path) {
            reviews.push(review);
        }
    };

    claimed.extend(unchanged_here(rows, sides));

    for (id, remote) in rows {
        if sides.held.contains(*id) || sides.is_placed(id) || !sides.parent_placed(id) {
            continue;
        }
        let path = &sides.there[*id];
        let bring = |claimed: &mut HashSet<PathBuf>, actions: &mut Vec<SyncAction>| {
            // Drive has an item that is not here. Never publish it over another
            // local one.
            claimed.insert(path.clone());
            if let Some(existing) = sides.here.get(path) {
                // An unchanged file that Drive no longer has here is asked about
                // for itself.
                let known = sides.known.values().any(|saved| {
                    saved.relative_path == *path && same_baseline_and_local(saved, existing)
                });
                let equal = same_remote_and_local(remote, existing);
                return (!equal && !known).then(|| new_remote_collision_review(path));
            }
            actions.push(if remote.kind == RemoteEntryKind::Folder {
                SyncAction::EnsureLocalDirectory {
                    remote_id: id.to_string(),
                    relative_path: path.clone(),
                }
            } else {
                SyncAction::Download {
                    remote_id: id.to_string(),
                    relative_path: path.clone(),
                    revision: remote.revision,
                    precondition: DownloadPrecondition::Absent,
                }
            });
            None
        };
        let Some(saved) = sides.known.get(*id) else {
            if let Some(review) = bring(&mut claimed, &mut actions) {
                ask(path, review);
            }
            continue;
        };
        let at = &saved.relative_path;
        claimed.insert(at.clone());
        let body_changed = remote.content_hash != saved.content_hash;

        let Some(local) = sides.here.get(at).filter(|_| !gone.contains(*id)) else {
            let candidates =
                unique_file_rename_candidates(saved, &local_entries, &claimed, &sides.known, rows);
            let changed = body_changed || path != at || remote.revision != saved.revision;
            match candidates.as_slice() {
                [renamed] if path == at => {
                    let to = renamed.relative_path.clone();
                    claimed.insert(to.clone());
                    if !to
                        .parent()
                        .is_some_and(|folder| sides.takes_new_items(folder))
                    {
                        continue;
                    }
                    if body_changed {
                        actions.push(SyncAction::Download {
                            remote_id: id.to_string(),
                            relative_path: to.clone(),
                            revision: remote.revision,
                            precondition: DownloadPrecondition::observed(Some(renamed)),
                        });
                    }
                    actions.push(SyncAction::MoveRemote {
                        remote_id: id.to_string(),
                        from: at.clone(),
                        to,
                        base_revision: remote.revision,
                        folder_precondition: None,
                    });
                }
                // Gone here and changed in Drive: Drive's version comes back.
                // Nothing is lost on either side.
                _ if changed => {
                    if let Some(review) = bring(&mut claimed, &mut actions) {
                        ask(path, review);
                    }
                }
                // Unchanged in Drive. Several files with this content are no
                // rename that could be followed either.
                _ => ask(at, local_deletion_review(at, 0, false)),
            }
            continue;
        };

        let local_changed = !same_baseline_and_local(saved, local);
        if path != at {
            let reason = if local_changed && body_changed {
                format!("This file was changed here and in Drive, where it is now {}. Rename the file here, then choose Recheck review. The version in Drive then comes back beside it.", shown(path))
            } else {
                name_is_taken(path)
            };
            if !sides.is_moving(path) {
                ask(at, path_conflict_review(at, reason));
            }
        } else if local_changed && body_changed {
            if local.content_hash != remote.content_hash && !sides.is_moving(at) {
                let conflict_path = conflict_copy_path(at, now);
                actions.push(SyncAction::WriteRemoteConflictCopy {
                    remote_id: id.to_string(),
                    local_path: at.clone(),
                    conflict_path: conflict_path.clone(),
                });
                ask(at, content_conflict_review(at, &conflict_path));
            }
        } else if local_changed && !local.is_directory {
            actions.push(SyncAction::UploadExisting {
                remote_id: id.to_string(),
                relative_path: at.clone(),
                base_revision: remote.revision,
                local: local.clone(),
            });
        } else if body_changed {
            actions.push(SyncAction::Download {
                remote_id: id.to_string(),
                relative_path: at.clone(),
                revision: remote.revision,
                precondition: DownloadPrecondition::observed(Some(local)),
            });
        }
    }

    // A tracked item that disappeared from the listing was deleted in Drive. The
    // unchanged local copy goes only when the person says so. A copy that was
    // edited or renamed here is somebody's work and is uploaded as a new file.
    for (id, saved) in &sides.known {
        let at = &saved.relative_path;
        if sides.held.contains(id) || gone.contains(id) || rows.contains_key(id.as_str()) {
            continue;
        }
        let local = sides.here.get(at);
        if let Some(local) = local.filter(|local| same_baseline_and_local(saved, local)) {
            claimed.insert(at.clone());
            let below = descendants(at, &local_entries);
            ask(at, remote_deletion_review(at, below, local.is_directory));
        }
    }

    // Anything ordinary in the local folder which was not part of a persisted
    // baseline is a local create. It is planned for upload, not silently
    // discarded or treated as a delete.
    let in_drive = sides.there.values().collect::<HashSet<_>>();
    for local in local_entries {
        let path = &local.relative_path;
        let folder = path.parent().unwrap_or(Path::new(""));
        if claimed.contains(path) || in_drive.contains(path) || !sides.takes_new_items(folder) {
            continue;
        }
        actions.push(SyncAction::UploadNew {
            relative_path: local.relative_path.clone(),
            is_directory: local.is_directory,
            local,
        });
    }
    actions
}

/// An item by its place, the way the app shows it.
fn shown(path: &Path) -> String {
    format!("\u{201c}{}\u{201d}", path.display())
}

fn name_is_taken(there: &Path) -> String {
    format!("Drive renamed or moved this item to {}, but another item here has that name. Rename that item here, then choose Recheck review.", shown(there))
}

fn same_remote_and_local(remote: &RemoteEntry, local: &LocalEntry) -> bool {
    matches!(
        (&remote.kind, local.is_directory),
        (RemoteEntryKind::Folder, true) | (RemoteEntryKind::File, false)
    ) && (local.is_directory || local.content_hash == remote.content_hash)
}

pub fn folder_subtree_matches_precondition(
    precondition: &FolderMovePrecondition,
    root: &Path,
    local_entries: &[LocalEntry],
) -> bool {
    folder_move_entries(root, local_entries) == precondition.entries
}

fn folder_move_entries(
    root: &Path,
    local_entries: &[LocalEntry],
) -> BTreeMap<PathBuf, FolderMoveEntry> {
    local_entries
        .iter()
        .filter(|entry| entry.relative_path.starts_with(root))
        .map(|entry| {
            (
                entry
                    .relative_path
                    .strip_prefix(root)
                    .expect("starts_with checked")
                    .to_path_buf(),
                FolderMoveEntry {
                    content_hash: entry.content_hash.clone(),
                    is_directory: entry.is_directory,
                    directory_identity: entry.directory_identity.clone(),
                },
            )
        })
        .collect()
}

/// `ids` are the folder and what is in it.
fn folder_remote_witness<'a>(
    root_id: &str,
    ids: impl Iterator<Item = &'a str>,
    selected_remote_root: Option<&str>,
    remote_by_id: &BTreeMap<&str, &RemoteEntry>,
    all_live_remote_by_id: &BTreeMap<&str, &RemoteEntry>,
    remote_paths: &BTreeMap<String, PathBuf>,
) -> Option<FolderRemoteWitness> {
    let root_path = remote_paths.get(root_id)?.clone();
    let root = remote_by_id.get(root_id)?;
    if root.kind != RemoteEntryKind::Folder {
        return None;
    }
    let entries = ids
        .filter_map(|id| {
            let (entry, path) = (remote_by_id.get(id)?, remote_paths.get(id)?);
            let entry = FolderRemoteWitnessEntry {
                parent_id: entry.parent_id.clone(),
                relative_path: path.clone(),
                kind: entry.kind.clone(),
                revision: entry.revision,
                content_hash: entry.content_hash.clone(),
            };
            Some((id.to_string(), entry))
        })
        .collect::<BTreeMap<_, _>>();
    let selected_root_ancestry = match selected_remote_root {
        Some(selected_root) => Some(selected_remote_root_ancestry(
            selected_root,
            all_live_remote_by_id,
        )?),
        None => None,
    };
    entries
        .contains_key(root_id)
        .then_some(FolderRemoteWitness {
            selected_root_ancestry,
            root_id: root_id.to_string(),
            root_path,
            entries,
        })
}

fn selected_remote_root_ancestry(
    selected_root: &str,
    remote_by_id: &BTreeMap<&str, &RemoteEntry>,
) -> Option<Vec<FolderRemoteWitnessNode>> {
    let mut ancestry = Vec::new();
    let mut seen = BTreeSet::new();
    let mut current = Some(selected_root);
    while let Some(id) = current {
        if !seen.insert(id) {
            return None;
        }
        let entry = remote_by_id.get(id)?;
        // A selected local sync root and every ancestor that defines its
        // effective Drive location must remain directories.
        if entry.kind != RemoteEntryKind::Folder {
            return None;
        }
        ancestry.push(FolderRemoteWitnessNode {
            id: entry.id.clone(),
            parent_id: entry.parent_id.clone(),
            name: entry.name.clone(),
            kind: entry.kind.clone(),
            revision: entry.revision,
            content_hash: entry.content_hash.clone(),
        });
        current = entry.parent_id.as_deref();
    }
    Some(ancestry)
}

/// Capture the exact remote subtree and selected-root ancestry from one scoped
/// manifest. Executors use this at their terminal preflight when the planner's
/// outbound folder precondition deliberately contains only local evidence.
pub fn capture_folder_remote_witness(
    root_id: &str,
    selected_remote_root: Option<&str>,
    remote_entries: &[RemoteEntry],
) -> Option<FolderRemoteWitness> {
    let Ok(paths) = map_remote_paths(remote_entries, selected_remote_root) else {
        return None;
    };
    let remote_by_id = remote_entries
        .iter()
        .filter(|entry| !entry.trashed && paths.contains_key(&entry.id))
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let all_live_remote_by_id = remote_entries
        .iter()
        .filter(|entry| !entry.trashed)
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let root = paths.get(root_id)?;
    let ids = paths.iter().filter(|(_, path)| path.starts_with(root));
    folder_remote_witness(
        root_id,
        ids.map(|(id, _)| id.as_str()),
        selected_remote_root,
        &remote_by_id,
        &all_live_remote_by_id,
        &paths,
    )
}

/// Rebuild a remote subtree witness from a just-fetched manifest. Any changed
/// selected root, topology, metadata, body revision/hash, added descendant, or
/// removed descendant invalidates an inbound native folder move.
pub fn folder_remote_witness_matches(
    precondition: &FolderMovePrecondition,
    selected_remote_root: Option<&str>,
    remote_entries: &[RemoteEntry],
) -> bool {
    let Some(expected) = precondition.remote_witness.as_ref() else {
        return false;
    };
    capture_folder_remote_witness(&expected.root_id, selected_remote_root, remote_entries)
        == Some(expected.clone())
}

/// A verified download may be published while Drive still holds this body for
/// this item, also under another name. It is published and recorded under the
/// planned name, and the next pass renames it instead of transferring it again.
pub fn download_is_current(
    current: &[RemoteEntry],
    selected_root: Option<&str>,
    planned: &RemoteEntry,
    planned_path: &Path,
) -> bool {
    let Ok(paths) = crate::map_remote_paths(current, selected_root) else {
        return false;
    };
    let has_body = current.iter().any(|row| {
        row.id == planned.id
            && !row.trashed
            && paths.contains_key(&row.id)
            && row.kind == planned.kind
            && row.content_hash == planned.content_hash
            && row.size_bytes == planned.size_bytes
    });
    let taken = paths
        .iter()
        .any(|(id, path)| id != &planned.id && path == planned_path);
    has_body && !taken
}

fn unique_file_rename_candidates<'a>(
    common: &BaselineEntry,
    local_entries: &'a [LocalEntry],
    claimed: &HashSet<PathBuf>,
    baseline: &BTreeMap<String, BaselineEntry>,
    live_remote: &BTreeMap<&str, &RemoteEntry>,
) -> Vec<&'a LocalEntry> {
    // Folder rows all share `None` content hashes; a folder move requires a
    // subtree identity protocol, not a single row match. Leave it reviewed.
    if !common.kind.eq_ignore_ascii_case("file") {
        return Vec::new();
    }
    let mut matches = local_entries
        .iter()
        .filter(|candidate| {
            !claimed.contains(&candidate.relative_path)
                && same_baseline_and_local(common, candidate)
                && !baseline.iter().any(|(id, other)| {
                    id != &common.remote_id
                        && other.relative_path == candidate.relative_path
                        && live_remote.contains_key(id.as_str())
                })
        })
        .collect::<Vec<_>>();
    matches.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    matches
}

fn same_baseline_and_local(common: &BaselineEntry, local: &LocalEntry) -> bool {
    let baseline_is_directory = common.kind.eq_ignore_ascii_case("folder");
    if local.is_directory != baseline_is_directory {
        return false;
    }
    if baseline_is_directory {
        // Legacy v1 rows deliberately allow an unchanged observation at the
        // same path so the next successful baseline can capture an identity.
        // They are never found at another path.
        is_still_folder(common.directory_identity.as_ref(), local)
    } else {
        local.content_hash == common.content_hash
    }
}

/// Whether this local folder is the one that was saved for its path.
pub(crate) fn is_still_folder(saved: Option<&crate::DirectoryIdentity>, here: &LocalEntry) -> bool {
    let here = here.directory_identity.as_ref();
    saved.is_none_or(|saved| here.is_some_and(|here| saved.is_still(here)))
}

fn descendants(path: &Path, entries: &[LocalEntry]) -> usize {
    entries
        .iter()
        .filter(|entry| entry.relative_path.starts_with(path))
        .count()
        .saturating_sub(1)
}

fn review(kind: ReviewKind, path: &Path, summary: &str, actions: Vec<ReviewAction>) -> ReviewItem {
    ReviewItem {
        id: format!("{:?}:{}", kind, path.display()),
        kind,
        relative_path: path.to_path_buf(),
        descendant_count: 0,
        is_directory: false,
        summary: summary.to_string(),
        actions,
    }
}

fn local_deletion_review(path: &Path, descendant_count: usize, is_directory: bool) -> ReviewItem {
    let actions = if is_directory {
        vec![ReviewAction::RestoreLocalCopy]
    } else {
        vec![
            ReviewAction::DeleteFromDrive,
            ReviewAction::RestoreLocalCopy,
        ]
    };
    let mut item = review(
        ReviewKind::LocalDeletion,
        path,
        if is_directory {
            "This folder was deleted here. A whole folder is not deleted in Drive automatically. To delete it there too, move it to the trash in Drive on the web, then choose Recheck review. To keep it, choose Restore local copy."
        } else {
            "Deleted locally. Choose whether to move the Drive file to trash or restore the local copy."
        },
        actions,
    );
    item.descendant_count = descendant_count;
    item.is_directory = is_directory;
    item
}

fn remote_deletion_review(path: &Path, descendant_count: usize, is_directory: bool) -> ReviewItem {
    let mut item = review(
        ReviewKind::RemoteDeletion,
        path,
        "Deleted in Drive. Choose whether to remove the local copy or restore it to Drive.",
        vec![ReviewAction::RemoveLocalCopy, ReviewAction::RestoreToDrive],
    );
    item.descendant_count = descendant_count;
    item.is_directory = is_directory;
    item
}

fn content_conflict_review(local_path: &Path, conflict_path: &Path) -> ReviewItem {
    let mut item = review(
        ReviewKind::ContentConflict,
        conflict_path,
        "Both copies changed. The Drive copy is written beside the local copy.",
        vec![ReviewAction::OpenConflictCopies],
    );
    // Bind the stable review identity to the tracked file, not the
    // timestamped keep-both copy. A planning-only recheck can then retain the
    // original conflict-copy path instead of pointing the UI at a new file
    // that was never written.
    item.id = content_conflict_review_id(local_path);
    item
}

fn path_conflict_review(path: &Path, summary: String) -> ReviewItem {
    review(
        ReviewKind::PathConflict,
        path,
        &summary,
        vec![
            ReviewAction::RenameLocalCopy,
            ReviewAction::OpenConflictCopies,
        ],
    )
}

pub(crate) fn folder_may_be_another(saved: &Path, now: &Path) -> ReviewItem {
    let mut item = path_conflict_review(
        saved,
        format!(
            "{now} may be this folder, renamed or moved here. If it is, give it its old name and place again. If it is another one, move its files into a new folder and delete {now}. Then choose Recheck review.",
            now = shown(now)
        ),
    );
    item.is_directory = true;
    item
}

fn new_remote_collision_review(path: &Path) -> ReviewItem {
    review(
        ReviewKind::PathConflict,
        path,
        folders::NAME_TAKEN_HERE,
        vec![
            ReviewAction::RenameLocalCopy,
            ReviewAction::OpenConflictCopies,
        ],
    )
}

fn remote_path_compatibility_review(issue: &RemotePathIssue) -> ReviewItem {
    ReviewItem {
        id: format!("remote-path:{}:{}", issue.remote_id, issue.path.display()),
        kind: ReviewKind::UnsafePath,
        relative_path: issue.path.clone(),
        descendant_count: 0,
        is_directory: false,
        summary: format!(
            "Drive path cannot be mirrored on Windows because {}. No local files were changed; rename or remove the incompatible Drive item, then recheck.",
            issue.reason
        ),
        actions: Vec::new(),
    }
}

#[cfg(test)]
#[path = "mirror_tests.rs"]
mod tests;
