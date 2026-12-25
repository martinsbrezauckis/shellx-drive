//! Deterministic keep-both paths and pending conflict-review continuity.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::{
    mirror::{ReconcilePlan, SyncAction},
    model::{ReviewItem, ReviewKind},
};

pub(crate) fn content_conflict_review_id(local_path: &Path) -> String {
    format!("{:?}:{}", ReviewKind::ContentConflict, local_path.display())
}

/// The place of the item that a review is about. A conflict is shown at its copy,
/// but it belongs to the file with the original name.
pub(crate) fn item_of(review: &ReviewItem) -> PathBuf {
    let conflict = format!("{:?}:", ReviewKind::ContentConflict);
    match review.id.strip_prefix(&conflict) {
        Some(local_path) => PathBuf::from(local_path),
        None => review.relative_path.clone(),
    }
}

/// The same question about the same item at another place.
pub(crate) fn moved_review(review: &ReviewItem, to: &Path) -> ReviewItem {
    let from = item_of(review);
    let mut moved = review.clone();
    if let Some(kind) = review.id.strip_suffix(&from.display().to_string()) {
        moved.id = format!("{kind}{}", to.display());
    }
    moved.relative_path = match review.relative_path.file_name() {
        Some(copy) if review.relative_path != from => to.with_file_name(copy),
        _ => to.to_path_buf(),
    };
    moved
}

/// An open conflict keeps its question and its one copy. The copy is written
/// again only when it is not here any more, so that the question stays true. A
/// copy that somebody edited is theirs and stays as it is.
pub(crate) fn stabilize_pending_content_conflicts(
    plan: &mut ReconcilePlan,
    pending: &[ReviewItem],
    is_here: impl Fn(&Path) -> bool,
) {
    let mut written = Vec::new();
    for action in &mut plan.actions {
        let SyncAction::WriteRemoteConflictCopy {
            local_path,
            conflict_path,
            ..
        } = action
        else {
            continue;
        };
        let id = content_conflict_review_id(local_path);
        let Some(existing) = pending.iter().find(|item| {
            item.kind == ReviewKind::ContentConflict
                && item.id == id
                && is_conflict_copy_path_for(local_path, &item.relative_path)
        }) else {
            continue;
        };
        let generated_path = conflict_path.clone();
        *conflict_path = existing.relative_path.clone();
        if let Some(review) = plan.reviews.iter_mut().find(|item| {
            item.kind == ReviewKind::ContentConflict
                && item.id == id
                && item.relative_path == generated_path
        }) {
            *review = existing.clone();
        }
        if is_here(conflict_path) {
            written.push(conflict_path.clone());
        }
    }
    plan.actions.retain(|action| {
        !matches!(action, SyncAction::WriteRemoteConflictCopy { conflict_path, .. }
            if written.contains(conflict_path))
    });
}

fn is_conflict_copy_path_for(local_path: &Path, candidate: &Path) -> bool {
    if candidate.parent() != local_path.parent() {
        return false;
    }
    let names = [local_path, candidate].map(|path| path.file_name().and_then(|it| it.to_str()));
    let [Some(local_name), Some(candidate_name)] = names else {
        return false;
    };
    let (stem, extension) = stem_and_extension(local_name);
    let Some((start, rest)) = candidate_name.rsplit_once(CONFLICT) else {
        return false;
    };
    // The start of a long name is cut, see `conflict_copy_path`.
    let cut = start.strip_suffix(&mark_of(local_name));
    let timestamp = rest.strip_suffix(&format!("){extension}"));
    (start == stem || cut.is_some_and(|cut| stem.starts_with(cut)))
        && timestamp.is_some_and(|timestamp| {
            chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H%M%S").is_ok()
        })
}

const CONFLICT: &str = " (Drive conflict ";

/// Four letters that tell two long names with the same beginning apart.
fn mark_of(name: &str) -> String {
    let digest = crate::hex_digest(&Sha256::digest(name.as_bytes()));
    format!("~{}", &digest[..4])
}

/// The extension has its dot, or is empty.
fn stem_and_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => name.split_at(dot),
        _ => (name, ""),
    }
}

/// Nextcloud-style keep-both conflict label: `report (Drive conflict
/// 2026-08-12 173045).pdf`, preserving a final extension when there is one. A name that
/// would be too long with that loses its last letters, and gets four of its own.
pub fn conflict_copy_path(path: &Path, now: DateTime<Utc>) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Drive file");
    let (stem, extension) = stem_and_extension(file_name);
    let end = format!("{CONFLICT}{}){extension}", now.format("%Y-%m-%d %H%M%S"));
    let copy = |start: &str| parent.join(format!("{start}{end}"));
    let fits = |copy: &PathBuf| crate::validate_local_relative(copy).is_ok();
    let whole = copy(stem);
    if fits(&whole) {
        return whole;
    }
    let mark = mark_of(file_name);
    let starts = stem.char_indices().rev().map(|(at, _)| &stem[..at]);
    let mut starts = starts.filter(|start| !start.is_empty());
    let shorter = starts.find_map(|start| Some(copy(&format!("{start}{mark}"))).filter(fits));
    shorter.unwrap_or(whole)
}

#[cfg(test)]
#[test]
fn the_copy_of_a_long_name_is_not_too_long() {
    let now = "2026-08-12T17:30:45Z".parse().unwrap();
    let copy = |path: &str| {
        let copy = conflict_copy_path(Path::new(path), now);
        crate::validate_local_relative(&copy).unwrap();
        assert!(is_conflict_copy_path_for(Path::new(path), &copy), "{path}");
        copy.to_str().unwrap().replace('\\', "/")
    };
    let end = " (Drive conflict 2026-08-12 173045)";
    assert_eq!(copy("docs/a.b.pdf"), format!("docs/a.b{end}.pdf"));
    assert_eq!(copy("docs/none"), format!("docs/none{end}"));
    // 120 letters of two bytes, and 80 of three.
    let start = "ж".repeat((255 - end.len() - 5 - 4) / 2);
    let shortened = copy(&format!("{}.txt", "ж".repeat(120)));
    assert!(shortened.starts_with(&format!("{start}~")), "{shortened}");
    assert!(shortened.ends_with(&format!("{end}.txt")), "{shortened}");
    assert_eq!(
        shortened.chars().count(),
        start.chars().count() + 5 + end.len() + 4
    );
    let start = "报".repeat((255 - end.len() - 5 - 5) / 3);
    let shortened = copy(&format!("{}.docx", "报".repeat(80)));
    assert!(shortened.starts_with(&format!("{start}~")), "{shortened}");
    // The path as a whole has a limit too.
    let folder = "f".repeat(150);
    let long = |last: &str| format!("{folder}/{}{last}.txt", "a".repeat(80));
    let copies = ["X", "Y"].map(|last| copy(&long(last)));
    let start = "a".repeat(240 - 151 - end.len() - 5 - 4);
    assert!(copies[0].starts_with(&format!("{folder}/{start}~")));
    // Both can be in one pass. Each question has to name its own copy.
    assert_ne!(copies[0], copies[1]);
    let of_other = is_conflict_copy_path_for(Path::new(&long("X")), Path::new(&copies[1]));
    assert!(!of_other);
    let other = Path::new("docs/b (Drive conflict 2026-08-12 173045).pdf");
    assert!(!is_conflict_copy_path_for(Path::new("docs/a.pdf"), other));
}
