//! Whether an item is still as the question about it said.

use super::*;

/// Strict local scan for recovery and final mutation preconditions.  The
/// planning surface calls `inspect_local_tree` instead so local incompatibility
/// can persist as Needs review rather than a generic desktop Error.
pub fn scan_local_tree(root: &Path) -> Result<Vec<LocalEntry>> {
    let inspection = inspect_local_tree(root)?;
    let Some(issue) = inspection.issues.first() else {
        return Ok(inspection.entries);
    };
    Err(DesktopError::UnsafePath(format!(
        "\u{201c}{}\u{201d}: {}",
        issue.path.display(),
        issue.reason
    )))
}

/// What to do when the item to move to recovery is not as it was synced. The question
/// about a folder stays. A changed file is a new one for the next sync, and that can be
/// over already when the answer comes, so the text has to be true before and after it.
fn changed_here(item: &ReviewItem, what: &str) -> DesktopError {
    let next = match item.is_directory {
        true => "To keep the change, choose Restore to Drive. To let it go, delete the item here yourself, then choose Sync now.",
        false => "The changed file stays here and syncs to Drive as a new file. If you do not want it, delete it here, then choose Sync now.",
    };
    DesktopError::InvalidState(format!(
        "{what} since the last sync, so nothing was moved. {next}"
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
    let expected = reviewed_items(item, baseline)
        .into_iter()
        .map(|entry| (entry.relative_path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    if expected.is_empty() {
        return Err(DesktopError::InvalidState(
            "the recovery review has no saved local baseline".to_string(),
        ));
    }
    // The question counts what is here.
    if expected.len().saturating_sub(1) != item.descendant_count {
        return Err(changed_here(item, "Items were added or removed here"));
    }

    let actual = local
        .iter()
        .filter(|entry| {
            entry.relative_path == item.relative_path
                || entry.relative_path.starts_with(&item.relative_path)
        })
        .map(|entry| (entry.relative_path.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut files = actual.values().filter(|entry| !entry.is_directory);
    if !item.is_directory && !files.any(|entry| entry.relative_path == item.relative_path) {
        return Err(DesktopError::InvalidState(format!(
            "{} is not here any more, so nothing was moved. Choose Sync now.",
            shown(&item.relative_path)
        )));
    }
    if actual.len() != expected.len() {
        return Err(changed_here(item, "Items were added or removed here"));
    }

    for (path, saved) in expected {
        let current = actual
            .get(&path)
            .ok_or_else(|| changed_here(item, "Items were added or removed here"))?;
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
            return Err(changed_here(
                item,
                &format!("{} was changed here", shown(&path)),
            ));
        }
    }
    Ok(())
}

/// The saved item that a review is about, and everything in it, each folder before
/// what is in it. An item of another folder can be saved below this path, because
/// that folder had the name before.
pub fn reviewed_items<'a>(
    item: &ReviewItem,
    baseline: &'a BTreeMap<String, BaselineEntry>,
) -> Vec<&'a BaselineEntry> {
    let at = &item.relative_path;
    let below = baseline.values();
    let mut below = below
        .filter(|entry| entry.relative_path.starts_with(at))
        .collect::<Vec<_>>();
    below.sort_by_key(|entry| entry.relative_path.components().count());
    let mut folders = HashMap::new();
    below.retain(|entry| {
        let path = &entry.relative_path;
        let inside = match &entry.parent_id {
            _ if path == at => true,
            Some(parent) => folders.contains_key(parent.as_str()),
            // Saved by an old version.
            None => folders
                .values()
                .any(|folder| path.parent() == Some(*folder)),
        };
        if inside && entry.kind.eq_ignore_ascii_case("folder") {
            folders.insert(entry.remote_id.as_str(), path.as_path());
        }
        inside
    });
    below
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
    let mapping = inspect_remote_paths(remote, selected_remote_root)?;
    let paths = &mapping.paths;
    let expected = reviewed_items(item, baseline)
        .into_iter()
        .map(|entry| (entry.remote_id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    // One of these items may have a name now that it cannot have here. Another
    // item with such a name waits for itself.
    let mut reviewed = remote
        .iter()
        .filter(|entry| expected.contains_key(entry.id.as_str()));
    let without_name = reviewed.find(|entry| mapping.left_out.contains(&entry.id));
    if let Some(entry) = without_name {
        return Err(DesktopError::InvalidState(format!(
            "{} in Drive has a name that cannot be on this computer, so nothing was changed. Rename it in Drive first.",
            shown(Path::new(&entry.name))
        )));
    }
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
            "Drive already restored this item; choose Sync now to continue".to_string(),
        ));
    }
    if inspect_remote_paths(remote, selected_remote_root)?
        .is_taken(&saved.relative_path, Some(&saved.remote_id))
    {
        return Err(DesktopError::InvalidState(
            "another live Drive item now occupies this restore path; no overwrite was attempted"
                .to_string(),
        ));
    }
    Ok(())
}
