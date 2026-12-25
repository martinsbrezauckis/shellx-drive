//! The questions of a plan, in words for the person.

use super::*;

/// The questions about a file that may be one that cannot be read. As soon as
/// something is at its place again they are settled, even if that is open.
pub(crate) const MISSING: &str = "missing:";

/// An item by its place, the way the app shows it.
pub(super) fn shown(path: &Path) -> String {
    format!("\u{201c}{}\u{201d}", path.display())
}

/// `here` has the name that Drive has for this item now. It can be written in another
/// way, see `is_same_place`, so the person has to know which one it is.
pub(super) fn name_is_taken(there: &Path, here: &Path) -> String {
    let (there, taken) = (shown(there), shown(here));
    if there == taken {
        format!("Drive renamed or moved this item to {there}, but another item here has that name. Rename that item here, then choose Sync now.")
    } else {
        format!("Drive renamed or moved this item to {there}, but {taken} here has nearly the same name, and Windows or macOS takes both for one. Rename {taken}, then choose Sync now.")
    }
}

/// The same for an item that is new in Drive.
pub(super) fn new_name_is_taken(there: &Path, here: &Path) -> String {
    let one = if there == here {
        "Drive has another item with this name. Rename the one here".to_string()
    } else {
        let taken = shown(here);
        format!("Drive has another item with nearly the same name as {taken}, and Windows or macOS takes both for one. Rename {taken} here")
    };
    format!("{one}, then choose Sync now. The one from Drive then comes beside it.")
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

pub(super) fn local_deletion_review(
    path: &Path,
    descendant_count: usize,
    is_directory: bool,
) -> ReviewItem {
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
            "This folder was deleted here. A whole folder is not deleted in Drive automatically. To delete it there too, move it to the trash in Drive on the web, then choose Sync now. To keep it, choose Restore local copy."
        } else {
            "Deleted locally. Choose whether to move the Drive file to trash or restore the local copy."
        },
        actions,
    );
    item.descendant_count = descendant_count;
    item.is_directory = is_directory;
    item
}

pub(super) fn remote_deletion_review(
    path: &Path,
    descendant_count: usize,
    is_directory: bool,
) -> ReviewItem {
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

/// Every way out starts with the person's own file, so it works whatever became
/// of the copy: once the original name is free, Drive's version comes to it.
pub(super) fn content_conflict_review(local_path: &Path, conflict_path: &Path) -> ReviewItem {
    let name = |path: &Path| shown(Path::new(path.file_name().unwrap_or_default()));
    let (mine, copy) = (name(local_path), name(conflict_path));
    let summary = format!(
        "This file was changed here and in Drive. {mine} is your version, {copy} beside it is the one from Drive. To keep both, rename {mine}. To keep only the one from Drive, delete {mine}. Either way the version from Drive then comes back as {mine}, and you can delete the copy. To keep only yours, move {mine} out of the Drive folder, wait until the version from Drive is there, and copy yours over it."
    );
    let mut item = review(
        ReviewKind::ContentConflict,
        conflict_path,
        &summary,
        vec![ReviewAction::OpenConflictCopies],
    );
    // Bind the stable review identity to the tracked file, not the
    // timestamped keep-both copy. A planning-only recheck can then retain the
    // original conflict-copy path instead of pointing the UI at a new file
    // that was never written.
    item.id = content_conflict_review_id(local_path);
    item
}

pub(super) fn path_conflict_review(path: &Path, summary: String) -> ReviewItem {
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
            "{now} may be this folder, renamed or moved here. If it is, give it its old name and place again. If it is another one, move its files into a new folder and delete {now}. Then choose Sync now.",
            now = shown(now)
        ),
    );
    item.is_directory = true;
    item
}

pub(super) fn new_remote_collision_review(path: &Path, here: &Path) -> ReviewItem {
    review(
        ReviewKind::PathConflict,
        path,
        &new_name_is_taken(path, here),
        vec![
            ReviewAction::RenameLocalCopy,
            ReviewAction::OpenConflictCopies,
        ],
    )
}

pub(super) fn remote_path_review(issue: &RemotePathIssue) -> ReviewItem {
    ReviewItem {
        // Not its path: the same question stays when a folder around it is renamed.
        id: format!("remote-path:{}", issue.remote_id),
        ..review(
            ReviewKind::UnsafePath,
            &issue.path,
            &format!(
                "{} is in Drive and cannot be on this computer: {}. Rename it in Drive. Everything else keeps syncing.",
                shown(&issue.path),
                issue.reason
            ),
            Vec::new(),
        )
    }
}

pub(super) fn local_path_review(issue: &LocalPathIssue) -> ReviewItem {
    ReviewItem {
        id: format!("local-path:{}", issue.path.display()),
        ..review(
            ReviewKind::UnsafePath,
            &issue.path,
            &format!(
                "{} is not synced: {} Everything else keeps syncing.",
                shown(&issue.path),
                issue.told()
            ),
            Vec::new(),
        )
    }
}
