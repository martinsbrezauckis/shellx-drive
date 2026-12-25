//! Files that were moved or renamed.

use super::*;

/// Known items that are not here. A file that was moved on both sides is found
/// by its content, and goes from there to its place in Drive.
pub(super) fn find_files(
    rows: &BTreeMap<&str, &RemoteEntry>,
    sides: &mut Sides,
) -> HashSet<String> {
    let gone = sides.known.iter().filter(|(_, saved)| sides.is_gone(saved));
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
pub(super) fn unchanged_here(
    rows: &BTreeMap<&str, &RemoteEntry>,
    sides: &Sides,
) -> HashSet<PathBuf> {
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
pub(super) fn move_files(rows: &BTreeMap<&str, &RemoteEntry>, sides: &mut Sides) {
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

pub(super) fn unique_file_rename_candidates<'a>(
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
    // The body here is one of another file, so this one does not go along with it.
    if common.revision == 0 {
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
