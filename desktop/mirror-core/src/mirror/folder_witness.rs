//! What a folder had in it before it moves, here and in Drive.

use super::*;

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

pub fn folder_subtree_matches_precondition(
    precondition: &FolderMovePrecondition,
    root: &Path,
    local_entries: &[LocalEntry],
) -> bool {
    folder_move_entries(root, local_entries) == precondition.entries
}

pub(super) fn folder_move_entries(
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
pub(super) fn folder_remote_witness<'a>(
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
    let paths = inspect_remote_paths(remote_entries, selected_remote_root).ok()?;
    let paths = paths.paths;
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
