//! An item that was deleted here comes back from Drive. It is built beside the
//! location, and gets its place when it is complete.

use super::*;
use crate::{reviewed_items, SyncPassLimits};

pub(super) async fn restore_here<L: LocalSide>(
    run: &SyncRun,
    pass: &Pass<'_, L>,
    item: &ReviewItem,
    known: &BTreeMap<String, BaselineEntry>,
    budget: &mut SyncCycleBudget,
) -> Result<()> {
    let place = item.relative_path.as_path();
    let (saved, is_directory) = reviewed_saved_tree(known, item, pass.pair, pass.remote)?;
    require_folder_of_item(pass.here, item, known)?;
    require_free_name(pass.here, place)?;
    let (folders, files, expected, bytes) = download_plan(&saved, pass.pair, pass.remote)?;
    budget.admit_extra(folders.len() + files.len(), files.len(), bytes, files.len())?;
    let mut build = pass.here.build(bytes)?;
    let ready = async {
        for folder in folders {
            build.make_folder(inside(place, &folder)?)?;
        }
        for (path, file) in files {
            let mut body = build.begin_file(inside(place, &path)?, size_of(&file)?)?;
            receive_body(run, pass, &file, &mut body).await?;
        }
        let current = fresh_listing(pass.client, pass.token, pass.sync_root).await?;
        terminal_tree_matches(pass.pair, known, item, &expected, &current.rows)
    }
    .await;
    if let Err(error) = ready {
        build.give_up();
        return Err(error);
    }
    build.publish(place, is_directory, || {
        pass.require_marker()?;
        require_folder_of_item(pass.here, item, known)?;
        require_free_name(pass.here, place)
    })
}

fn require_free_name(here: &impl LocalSide, place: &Path) -> Result<()> {
    let Some(taken) = here.name_in_the_way(place, None)? else {
        return Ok(());
    };
    Err(DesktopError::InvalidState(format!(
        "\u{201c}{}\u{201d} has this name here now, so nothing was restored. Rename it, then choose \u{201c}Restore local copy\u{201d} again.",
        taken.display()
    )))
}

/// The path of something in the item, seen from the item.
fn inside<'a>(item: &Path, path: &'a Path) -> Result<&'a Path> {
    path.strip_prefix(item).map_err(|_| {
        DesktopError::InvalidState(
            "the reviewed restore tree has an invalid descendant".to_string(),
        )
    })
}

fn reviewed_saved_tree<'a>(
    known: &'a BTreeMap<String, BaselineEntry>,
    item: &ReviewItem,
    pair: &SyncPair,
    remote: &[RemoteEntry],
) -> Result<(Vec<&'a BaselineEntry>, bool)> {
    let mut saved = reviewed_items(item, known);
    if saved.is_empty() || saved.len().saturating_sub(1) != item.descendant_count {
        return Err(DesktopError::InvalidState(
            "the saved local restore tree no longer matches the reviewed descendant impact"
                .to_string(),
        ));
    }
    let is_directory = restore_kind(&saved, item)?;
    reviewed_remote_subtree_matches_baseline(item, known, pair.remote_root_id.as_deref(), remote)?;
    // Every folder before what is in it.
    saved.sort_by_key(|entry| {
        (
            !entry.kind.eq_ignore_ascii_case("folder"),
            entry.relative_path.components().count(),
        )
    });
    Ok((saved, is_directory))
}

fn restore_kind(saved: &[&BaselineEntry], item: &ReviewItem) -> Result<bool> {
    let directory = saved
        .iter()
        .find(|entry| entry.relative_path == item.relative_path)
        .map(|entry| entry.kind.eq_ignore_ascii_case("folder"))
        .ok_or_else(|| {
            DesktopError::InvalidState("the saved restore root is missing".to_string())
        })?;
    if directory != item.is_directory || (!directory && saved.len() != 1) {
        return Err(DesktopError::InvalidState(
            "the reviewed local restore root changed kind; no bytes were written".to_string(),
        ));
    }
    Ok(directory)
}

type DownloadPlan = (
    Vec<PathBuf>,
    Vec<(PathBuf, RemoteEntry)>,
    Vec<RemoteEntry>,
    u64,
);

fn download_plan(
    saved: &[&BaselineEntry],
    pair: &SyncPair,
    remote: &[RemoteEntry],
) -> Result<DownloadPlan> {
    let paths = inspect_remote_paths(remote, pair.remote_root_id.as_deref())?.paths;
    let mut folders = Vec::new();
    let mut files = Vec::new();
    let mut expected = Vec::new();
    let mut bytes = 0_u64;
    for entry in saved {
        let current = remote
            .iter()
            .find(|current| {
                current.id == entry.remote_id
                    && !current.trashed
                    && paths.get(&current.id) == Some(&entry.relative_path)
            })
            .ok_or_else(|| {
                DesktopError::InvalidState("Drive changed this restore tree".to_string())
            })?;
        expected.push(current.clone());
        if current.kind == RemoteEntryKind::Folder {
            folders.push(entry.relative_path.clone());
        } else {
            let size = current.size_bytes.ok_or_else(|| {
                DesktopError::InvalidState("Drive omitted a restore file size".to_string())
            })?;
            if current.content_hash.is_none() {
                return Err(DesktopError::InvalidState(
                    "Drive omitted a restore file hash".to_string(),
                ));
            }
            bytes = bytes.checked_add(size).ok_or_else(|| {
                DesktopError::InvalidState("local restore bytes overflowed".to_string())
            })?;
            files.push((entry.relative_path.clone(), current.clone()));
        }
    }
    let limits = SyncPassLimits::default();
    if files.len() > limits.max_downloads || bytes > limits.max_download_bytes {
        return Err(DesktopError::InvalidState(
            "the saved local restore tree exceeds the desktop sync pass limit".to_string(),
        ));
    }
    Ok((folders, files, expected, bytes))
}

fn terminal_tree_matches(
    pair: &SyncPair,
    known: &BTreeMap<String, BaselineEntry>,
    item: &ReviewItem,
    expected: &[RemoteEntry],
    current: &[RemoteEntry],
) -> Result<()> {
    reviewed_remote_subtree_matches_baseline(item, known, pair.remote_root_id.as_deref(), current)?;
    if expected.iter().any(|entry| !current.contains(entry)) {
        return Err(DesktopError::InvalidState(
            "Drive changed this restore tree before local publication".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
