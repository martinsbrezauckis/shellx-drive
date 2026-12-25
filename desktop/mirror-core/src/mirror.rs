use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

mod actions;
mod entries;
mod files;
mod folder_witness;
mod folders;
mod questions;
mod reviewed;
mod waiting;

use actions::transfer_rank;
pub use actions::{
    download_precondition_matches, download_publication_disposition, upload_precondition_matches,
    DownloadPrecondition, DownloadPublicationDisposition, ReconcilePlan, SyncAction,
};
pub(crate) use entries::UNUSUAL_FORM;
pub use entries::{
    LocalEntry, LocalIssueKind, LocalPathIssue, LocalTreeInspection, RemoteEntry, RemoteEntryKind,
};
use files::{find_files, move_files, unchanged_here, unique_file_rename_candidates};
pub use folder_witness::{
    capture_folder_remote_witness, folder_remote_witness_matches,
    folder_subtree_matches_precondition, FolderMoveEntry, FolderMovePrecondition,
    FolderRemoteWitness, FolderRemoteWitnessEntry, FolderRemoteWitnessNode,
};
use folder_witness::{folder_move_entries, folder_remote_witness};
use folders::Sides;
use questions::{
    content_conflict_review, local_deletion_review, local_path_review, name_is_taken,
    new_name_is_taken, new_remote_collision_review, path_conflict_review, remote_deletion_review,
    remote_path_review, shown,
};
pub(crate) use questions::{folder_may_be_another, MISSING};
pub use reviewed::{
    ensure_reviewed_item_is_restorable, reviewed_items, reviewed_local_subtree_matches_baseline,
    reviewed_remote_subtree_matches_baseline, scan_local_tree,
};
use waiting::Name;
pub use waiting::Waiting;

use crate::{
    conflicts::{conflict_copy_path, content_conflict_review_id},
    inspect_local_tree, inspect_remote_paths, BaselineEntry, DesktopError, RemotePathIssue, Result,
    ReviewAction, ReviewItem, ReviewKind,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Bodies at or below this size may use the existing server's bounded
/// `PUT /files/{id}/content` contract. Larger replacement bodies are not sent
/// until Drive provides a resumable existing-file-update endpoint.
pub const SIMPLE_EXISTING_REPLACEMENT_LIMIT: u64 = 1024 * 1024;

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
    let (mut plan, shared) =
        plan_from_shared(baseline, selected_remote_root, remote_entries, &local, now)?;
    plan.leave_out_what_waits(&shared);
    Ok(plan)
}

/// The plan, and the baseline it starts from: what both sides already share is
/// taken over first, whoever made it equal. An item that is gone here and comes
/// again from Drive is not in it, because a folder is then another one on the
/// disk.
///
/// An item without a usable name in Drive, or one that the scan could not list,
/// is there all the same. It waits with everything that is in it.
pub(crate) fn plan_from_shared(
    baseline: &BTreeMap<String, BaselineEntry>,
    selected_remote_root: Option<&str>,
    remote_entries: &[RemoteEntry],
    local: &LocalTreeInspection,
    now: DateTime<Utc>,
) -> Result<(ReconcilePlan, BTreeMap<String, BaselineEntry>)> {
    let mapping = inspect_remote_paths(remote_entries, selected_remote_root)?;
    let all_live = remote_entries.iter().filter(|entry| !entry.trashed);
    let all_live = all_live.map(|entry| (entry.id.as_str(), entry));
    let all_live = all_live.collect::<BTreeMap<_, _>>();
    // The plan is user-visible, so its order must not depend on a hash map.
    let rows = all_live
        .iter()
        .filter(|(id, _)| mapping.paths.contains_key(**id))
        .map(|(id, entry)| (*id, *entry))
        .collect::<BTreeMap<_, _>>();
    let mut shared =
        crate::coordinator::already_shared(baseline, selected_remote_root, remote_entries, local)?;

    let mut plan = ReconcilePlan::default();
    let mut sides = Sides::new(&rows, &mapping, shared.clone(), local);
    let witness = |id: &str, ids: &[String], paths: &BTreeMap<String, PathBuf>| {
        let ids = ids.iter().map(String::as_str);
        folder_remote_witness(id, ids, selected_remote_root, &rows, &all_live, paths)
    };
    sides.settle_folders(witness, &mut plan);
    let gone = find_files(&rows, &mut sides);
    move_files(&rows, &mut sides);

    plan.actions = std::mem::take(&mut sides.steps);
    let mut transfers = plan_items(&rows, &mut sides, &gone, &mut plan, now);
    // Folders and moves came first, in the order they depend on each other.
    transfers.sort_by_key(|action| (transfer_rank(action), action.item().components().count()));
    plan.actions.extend(transfers);
    plan.folders = sides.placed_folders();
    plan.remote_paths = sides.there;
    for place in sides.waits {
        plan.waiting.add(place);
    }
    let without_name = mapping.issues.iter().map(remote_path_review);
    plan.reviews.extend(without_name);
    for issue in &local.issues {
        plan.waiting.add(issue.path.clone());
        let mut reviews = plan.reviews.iter().filter(|review| review.is_directory);
        let covered = reviews.any(|review| issue.path.starts_with(&review.relative_path));
        if issue.needs_a_person() && !covered {
            plan.reviews.push(local_path_review(issue));
        }
    }
    // Two items can wait for the same change of one file here. That is one question.
    let mut asked = BTreeSet::new();
    plan.reviews
        .retain(|review| asked.insert(review.id.clone()));
    for id in &sides.forgotten {
        shared.remove(id);
    }
    for (id, entry) in &mut shared {
        if let Some(known) = sides.known.get(id) {
            entry.directory_identity = known.directory_identity.clone();
        }
    }
    let known = sides.known.into_iter();
    plan.places = known.map(|(id, now)| (id, now.relative_path)).collect();
    Ok((plan, shared))
}

/// Everything that is at its place: new items, bodies, deletions. `gone` are
/// known items that are not here, although another one may have their name now.
///
/// What is left as it is without a question of its own is noted as waiting.
/// Anything else that stays different is a fault, and `finish_pass` reports it.
fn plan_items(
    rows: &BTreeMap<&str, &RemoteEntry>,
    sides: &mut Sides,
    gone: &HashSet<String>,
    plan: &mut ReconcilePlan,
    now: DateTime<Utc>,
) -> Vec<SyncAction> {
    let mut actions = Vec::new();
    let mut claimed = std::mem::take(&mut sides.claimed);
    let sides = &*sides;
    let local_entries = sides.here.values().cloned().collect::<Vec<_>>();
    // A decision about an item in a folder that moves waits until it is there.
    let put_off = |plan: &mut ReconcilePlan, id: &str, path: &Path, kind: ReviewKind| {
        plan.waiting.add(path.to_path_buf());
        plan.asked_later.push((id.to_string(), kind));
    };
    let ask = |plan: &mut ReconcilePlan, id: &str, path: &Path, review: ReviewItem| {
        if sides.is_moving(path) {
            put_off(plan, id, path, review.kind);
        } else {
            if review.kind == ReviewKind::PathConflict {
                let name = sides.there.get(id).cloned();
                let taken = plan.taken_names.entry(review.id.clone());
                taken.or_insert((id.to_string(), name.into_iter().collect()));
            }
            plan.reviews.push(review);
        }
    };

    claimed.extend(unchanged_here(rows, sides));

    for (id, remote) in rows {
        if sides.held.contains(*id) || sides.is_placed(id) {
            continue;
        }
        let path = &sides.there[*id];
        if !sides.parent_placed(id) {
            let known = sides.known.get(*id).map(|saved| &saved.relative_path);
            for place in std::iter::once(path).chain(known) {
                plan.waiting.add(place.clone());
            }
            continue;
        }
        let bring = |claimed: &mut HashSet<PathBuf>,
                     actions: &mut Vec<SyncAction>,
                     plan: &mut ReconcilePlan| {
            // Drive has an item that is not here. Never publish it over another
            // local one.
            claimed.insert(path.clone());
            if let Some(at) = sides.name_here(path) {
                let Some(existing) = sides.here.get(at) else {
                    // The scan could not list the one that has the name here.
                    plan.waiting.add(path.clone());
                    return;
                };
                // An unchanged file that Drive no longer has here is asked about
                // for itself.
                let known = sides.known.values().any(|saved| {
                    saved.relative_path == at && same_baseline_and_local(saved, existing)
                });
                let equal = at == path && same_remote_and_local(remote, existing);
                if known {
                    plan.waiting.add(path.clone());
                } else if !equal {
                    ask(plan, id, path, new_remote_collision_review(path, at));
                }
                return;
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
        };
        let Some(saved) = sides.known.get(*id) else {
            bring(&mut claimed, &mut actions, plan);
            continue;
        };
        let at = &saved.relative_path;
        if !gone.contains(*id) {
            claimed.insert(at.clone());
        }
        let body_changed = remote.content_hash != saved.content_hash;

        let Some(local) = sides.here.get(at).filter(|_| !gone.contains(*id)) else {
            let candidates =
                unique_file_rename_candidates(saved, &local_entries, &claimed, &sides.known, rows);
            let changed = body_changed || path != at || remote.revision != saved.revision;
            let goes_in = |renamed: &LocalEntry| {
                let folder = renamed.relative_path.parent();
                folder.is_some_and(|folder| sides.takes_new_items(folder))
            };
            // With another item of that name in Drive it is no rename.
            let may_follow = |renamed: &LocalEntry| {
                !goes_in(renamed) || sides.free_there(&renamed.relative_path, id)
            };
            match candidates.as_slice() {
                [renamed] if path == at && may_follow(renamed) => {
                    let to = renamed.relative_path.clone();
                    claimed.insert(to.clone());
                    if !goes_in(renamed) {
                        // The folder is new, and Drive cannot have it yet. When a folder
                        // here has nearly the name of this very file, the two may wait
                        // for each other. Not when the name in
                        // the way becomes free in this pass.
                        let folder = sides.name_here(at).filter(|here| {
                            let here = sides.here.get(*here);
                            here.is_some_and(|here| here.is_directory)
                        });
                        if let Some(folder) = folder {
                            let review = path_conflict_review(at, format!(
                                "The folder {} here has nearly the name of this file now, and Windows or macOS takes both for one. Rename the folder, then choose Sync now.",
                                shown(folder)
                            ));
                            let above = to.ancestors().skip(1).map(Path::to_path_buf);
                            plan.taken_names
                                .insert(review.id.clone(), (id.to_string(), above.collect()));
                            ask(plan, id, at, review);
                        }
                        plan.waiting.add(at.clone());
                        plan.waiting.add(to);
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
                _ => match sides.may_be_unread(id) {
                    // It can be read again soon, and nobody has to do anything.
                    Some(None) => {
                        plan.waiting.add(at.clone());
                        plan.waiting.add(path.clone());
                        if !changed {
                            put_off(plan, id, at, ReviewKind::LocalDeletion);
                        }
                    }
                    Some(Some(question)) => {
                        plan.waiting.add(at.clone());
                        plan.waiting.add(path.clone());
                        let mut review = path_conflict_review(at, question);
                        review.id = format!("{MISSING}{id}");
                        ask(plan, id, at, review);
                    }
                    // Gone here and changed in Drive: Drive's version comes back.
                    // Nothing is lost on either side.
                    None if changed => bring(&mut claimed, &mut actions, plan),
                    // Unchanged in Drive. Several files with this content are no
                    // rename that could be followed either.
                    None => ask(plan, id, at, local_deletion_review(at, 0, false)),
                },
            }
            continue;
        };

        let local_changed = !same_baseline_and_local(saved, local);
        if local.is_directory {
            let text = "A folder here has the name of this file now. Rename the folder, then choose Sync now.";
            plan.waiting.add(at.clone());
            plan.waiting.add(path.clone());
            ask(plan, id, at, path_conflict_review(at, text.to_string()));
        } else if path != at {
            let taken = sides.name_here(path).unwrap_or(path);
            let edited_twice = local_changed && body_changed;
            let reason = if edited_twice {
                format!("This file was changed here and in Drive, where it is now {}. Rename the file here, then choose Sync now. The version in Drive then comes back beside it.", shown(path))
            } else {
                name_is_taken(path, taken)
            };
            plan.waiting.add(at.clone());
            plan.waiting.add(path.clone());
            if !edited_twice && sides.is_open(taken) {
                // The one that has the name may leave it as soon as it is closed.
            } else if sides.is_moving(path) {
                put_off(plan, id, at, ReviewKind::PathConflict);
            } else {
                ask(plan, id, at, path_conflict_review(at, reason));
            }
        } else if local_changed && body_changed {
            if local.content_hash != remote.content_hash {
                let conflict_path = conflict_copy_path(at, now);
                if !sides.is_moving(at) {
                    actions.push(SyncAction::WriteRemoteConflictCopy {
                        remote_id: id.to_string(),
                        local_path: at.clone(),
                        conflict_path: conflict_path.clone(),
                    });
                }
                ask(plan, id, at, content_conflict_review(at, &conflict_path));
            }
        } else if local_changed {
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
            let review = remote_deletion_review(at, below, local.is_directory);
            ask(plan, id, at, review);
        }
    }

    // Anything ordinary in the local folder which was not part of a persisted
    // baseline is a local create. It is planned for upload, not silently
    // discarded or treated as a delete.
    let in_drive = sides.there.values().collect::<HashSet<_>>();
    for local in local_entries {
        let path = &local.relative_path;
        let folder = path.parent().unwrap_or(Path::new(""));
        // While Drive has something with this name, there is no room for it. What
        // moves away in this pass makes room for the next one.
        if claimed.contains(path) || in_drive.contains(path) || !sides.free_there(path, "") {
            continue;
        }
        if !sides.takes_new_items(folder) {
            plan.waiting.add(path.clone());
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

fn same_remote_and_local(remote: &RemoteEntry, local: &LocalEntry) -> bool {
    matches!(
        (&remote.kind, local.is_directory),
        (RemoteEntryKind::Folder, true) | (RemoteEntryKind::File, false)
    ) && (local.is_directory || local.content_hash == remote.content_hash)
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
    let Ok(mapping) = inspect_remote_paths(current, selected_root) else {
        return false;
    };
    let has_body = current.iter().any(|row| {
        row.id == planned.id
            && !row.trashed
            && mapping.paths.contains_key(&row.id)
            && row.kind == planned.kind
            && row.content_hash == planned.content_hash
            && row.size_bytes == planned.size_bytes
    });
    has_body && !mapping.is_taken(planned_path, Some(&planned.id))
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

#[cfg(test)]
#[path = "mirror_tests.rs"]
mod tests;
