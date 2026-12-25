use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    composed, place_key, why_not, MAX_PATH_DEPTH, MAX_WINDOWS_PATH_CHARS, TOO_LONG_TOGETHER,
};
use crate::{error::Result, mirror::RemoteEntry, DesktopError};

const MAX_REMOTE_PARENT_WALK: usize = 256;
const MAX_REMOTE_PATH_OUTPUT_BYTES: usize = 12 * 1024 * 1024;

/// A Drive item that cannot be on this computer under its name. Unlike a local
/// filesystem error, this is manifest data: the person is asked about it, and
/// only this item and what is in it wait.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemotePathIssue {
    pub remote_id: String,
    pub path: PathBuf,
    pub reason: String,
    collision: bool,
}

/// Compatible paths plus stable review data for incompatible remote items.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct RemotePathMapping {
    pub paths: BTreeMap<String, PathBuf>,
    /// One for each item that has no usable name, and none for what is in it.
    pub issues: Vec<RemotePathIssue>,
    /// Those items and everything in them. They are in Drive, although they have
    /// no path here, so nobody may take them for deleted.
    pub left_out: BTreeSet<String>,
}

impl RemotePathMapping {
    /// Whether another item than `own` has this name in Drive, also in another
    /// case.
    pub fn is_taken(&self, path: &Path, own: Option<&str>) -> bool {
        let issues = self.issues.iter();
        self.paths
            .iter()
            .chain(issues.map(|issue| (&issue.remote_id, &issue.path)))
            .any(|(id, other)| Some(id.as_str()) != own && super::is_same_place(other, path))
    }
}

#[derive(Clone)]
enum RemoteProjection {
    OutsideSelection,
    Compatible {
        path: PathBuf,
        depth: usize,
        utf16_len: usize,
    },
    Incompatible {
        path: PathBuf,
        reason: String,
        /// This item is in one that has no usable name itself.
        inside: bool,
    },
}

/// Inspect every live descendant before local publication. Parent projections
/// are memoized, and retained paths/issues share one hard output budget.
pub fn inspect_remote_paths(
    entries: &[RemoteEntry],
    selected_root: Option<&str>,
) -> Result<RemotePathMapping> {
    let mut index = HashMap::new();
    for entry in entries {
        if index.insert(entry.id.as_str(), entry).is_some() {
            return Err(DesktopError::InvalidState(format!(
                "remote manifest contains duplicate item id: {}",
                entry.id
            )));
        }
    }
    if let Some(root) = selected_root {
        if !index.contains_key(root) {
            return Err(DesktopError::UnknownRemoteRoot(root.to_string()));
        }
    }

    let mut mapping = RemotePathMapping::default();
    let mut projections = HashMap::new();
    let mut candidates = Vec::new();
    let mut output_bytes = 0_usize;
    for entry in entries.iter().filter(|entry| !entry.trashed) {
        match project_remote_entry(entry, &index, selected_root, &mut projections)? {
            RemoteProjection::OutsideSelection => continue,
            RemoteProjection::Compatible { .. }
                if selected_root.is_some_and(|root| root == entry.id) =>
            {
                continue;
            }
            RemoteProjection::Compatible { path, .. }
            | RemoteProjection::Incompatible { path, .. }
                if super::is_unsynced_path(&path.join(&entry.name)) =>
            {
                continue;
            }
            RemoteProjection::Compatible { path, .. } => {
                reserve_remote_output(&mut output_bytes, &entry.id, &path, "")?;
                candidates.push((entry.id.clone(), path));
            }
            RemoteProjection::Incompatible {
                path,
                reason,
                inside,
            } => {
                reserve_remote_output(&mut output_bytes, &entry.id, &path, &reason)?;
                mapping.left_out.insert(entry.id.clone());
                if inside {
                    continue;
                }
                mapping.issues.push(RemotePathIssue {
                    remote_id: entry.id.clone(),
                    path,
                    reason,
                    collision: false,
                });
            }
        }
    }

    let mut exact_counts: HashMap<PathBuf, usize> = HashMap::new();
    for (_, path) in &candidates {
        *exact_counts.entry(path.clone()).or_default() += 1;
    }
    let mut places = HashMap::<_, Vec<_>>::new();
    for (at, (_, path)) in candidates.iter().enumerate() {
        places.entry(place_key(path)).or_default().push(at);
    }
    let shared = places.into_values().filter(|items| items.len() > 1);
    let colliding = shared.flatten().collect::<HashSet<_>>();
    // Each folder comes before what is in it.
    let mut candidates = candidates.into_iter().enumerate().collect::<Vec<_>>();
    candidates.sort_by_key(|(_, (_, path))| path.components().count());
    for (at, (remote_id, path)) in candidates {
        let parent = index[remote_id.as_str()].parent_id.as_ref();
        if parent.is_some_and(|parent| mapping.left_out.contains(parent)) {
            mapping.left_out.insert(remote_id);
        } else if colliding.contains(&at) {
            let exact_collision = exact_counts.get(&path).copied().unwrap_or(0) > 1;
            let reason = if exact_collision {
                "two items in Drive have this name".to_string()
            } else {
                "another item in Drive has nearly the same name, and Windows or macOS takes both for one"
                    .to_string()
            };
            reserve_remote_output(&mut output_bytes, &remote_id, &path, &reason)?;
            mapping.left_out.insert(remote_id.clone());
            mapping.issues.push(RemotePathIssue {
                remote_id,
                path,
                reason,
                collision: true,
            });
        } else {
            mapping.paths.insert(remote_id, path);
        }
    }
    mapping.issues.sort_by(|left, right| {
        (&left.path, &left.reason, &left.remote_id).cmp(&(
            &right.path,
            &right.reason,
            &right.remote_id,
        ))
    });
    Ok(mapping)
}

/// Strict callers retain the historical all-or-error surface.
pub fn map_remote_paths(
    entries: &[RemoteEntry],
    selected_root: Option<&str>,
) -> Result<BTreeMap<String, PathBuf>> {
    let mapping = inspect_remote_paths(entries, selected_root)?;
    let Some(issue) = mapping.issues.first() else {
        return Ok(mapping.paths);
    };
    Err(if issue.collision {
        DesktopError::CaseCollision(issue.path.display().to_string())
    } else {
        DesktopError::UnsafePath(format!(
            "\u{201c}{}\u{201d}: {}",
            issue.path.display(),
            issue.reason
        ))
    })
}

fn project_remote_entry<'a>(
    entry: &'a RemoteEntry,
    index: &HashMap<&'a str, &'a RemoteEntry>,
    selected_root: Option<&str>,
    cache: &mut HashMap<String, RemoteProjection>,
) -> Result<RemoteProjection> {
    if let Some(cached) = cache.get(&entry.id) {
        return Ok(cached.clone());
    }

    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut current = Some(entry);
    let base = loop {
        let Some(node) = current else {
            break if selected_root.is_some() {
                RemoteProjection::OutsideSelection
            } else {
                empty_remote_projection()
            };
        };
        if selected_root.is_some_and(|root| root == node.id) {
            break empty_remote_projection();
        }
        if let Some(cached) = cache.get(&node.id) {
            break cached.clone();
        }
        if !seen.insert(node.id.as_str()) {
            return Err(DesktopError::RemoteParentCycle(node.id.clone()));
        }
        if chain.len() >= MAX_REMOTE_PARENT_WALK {
            break RemoteProjection::Incompatible {
                path: PathBuf::from(short_name(&node.name)),
                reason: format!("it is more than {MAX_REMOTE_PARENT_WALK} folders deep"),
                inside: false,
            };
        }
        chain.push(node);
        current = node
            .parent_id
            .as_deref()
            .and_then(|parent| index.get(parent).copied());
    };

    let mut projection = base;
    while let Some(node) = chain.pop() {
        projection = extend_remote_projection(projection, &node.name);
        cache.insert(node.id.clone(), projection.clone());
    }
    Ok(cache.get(&entry.id).cloned().unwrap_or(projection))
}

fn empty_remote_projection() -> RemoteProjection {
    RemoteProjection::Compatible {
        path: PathBuf::new(),
        depth: 0,
        utf16_len: 0,
    }
}

fn extend_remote_projection(parent: RemoteProjection, name: &str) -> RemoteProjection {
    let (mut path, depth, utf16_len) = match parent {
        RemoteProjection::Compatible {
            path,
            depth,
            utf16_len,
        } => (path, depth, utf16_len),
        RemoteProjection::Incompatible { path, reason, .. } => {
            return RemoteProjection::Incompatible {
                path,
                reason,
                inside: true,
            }
        }
        outside => return outside,
    };
    // Only this item waits, so its place is never the folder that it is in.
    if depth >= MAX_PATH_DEPTH {
        return RemoteProjection::Incompatible {
            path: path.join(short_name(name)),
            reason: format!("it is more than {MAX_PATH_DEPTH} folders deep"),
            inside: false,
        };
    }
    // A file that a Mac sent from its browser can have a name in parts, see `composed`.
    let name = &*composed(name);
    let length = name.encode_utf16().count();
    let length = utf16_len.saturating_add(length + usize::from(depth > 0));
    let is_too_long = length > MAX_WINDOWS_PATH_CHARS;
    let reason = why_not(name).or_else(|| is_too_long.then(|| TOO_LONG_TOGETHER.to_string()));
    if let Some(reason) = reason {
        let shown = if is_too_long {
            short_name(name)
        } else {
            one_name(name)
        };
        return RemoteProjection::Incompatible {
            path: path.join(shown),
            reason,
            inside: false,
        };
    }
    path.push(name);
    RemoteProjection::Compatible {
        path,
        depth: depth + 1,
        utf16_len: length,
    }
}

/// A name that cannot be used, as one part of a path: it must not look like
/// another item, or like the folder that it is in.
fn one_name(name: &str) -> String {
    if name.chars().all(|character| character == '.') {
        return "(no name)".to_string();
    }
    name.replace(['/', '\\'], "\u{2044}")
}

/// The beginning of a name that is too long to be shown, or that is in too many
/// folders.
fn short_name(name: &str) -> String {
    const SHOWN: usize = 40;
    let mut short = one_name(&name.chars().take(SHOWN).collect::<String>());
    if name.chars().nth(SHOWN).is_some() {
        short.push('\u{2026}');
    }
    short
}

fn reserve_remote_output(
    retained: &mut usize,
    remote_id: &str,
    path: &Path,
    reason: &str,
) -> Result<()> {
    let additional = remote_id
        .len()
        .saturating_add(path.to_string_lossy().len())
        .saturating_add(reason.len());
    *retained = retained.saturating_add(additional);
    if *retained > MAX_REMOTE_PATH_OUTPUT_BYTES {
        return Err(DesktopError::InvalidState(format!(
            "remote path metadata exceeds the {MAX_REMOTE_PATH_OUTPUT_BYTES}-byte desktop limit"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mirror::{RemoteEntry, RemoteEntryKind};
    use crate::validate_local_relative;

    fn remote(id: &str, parent_id: Option<&str>, name: &str) -> RemoteEntry {
        RemoteEntry {
            id: id.into(),
            parent_id: parent_id.map(str::to_owned),
            name: name.into(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some(id.into()),
            size_bytes: Some(1),
            trashed: false,
        }
    }

    #[test]
    fn rejects_windows_reserved_names_and_case_collisions() {
        assert!(validate_local_relative(Path::new("AUX.txt")).is_err());
        let entries = vec![
            remote("a", None, "Report.txt"),
            remote("b", None, "report.txt"),
        ];
        assert!(matches!(
            map_remote_paths(&entries, None),
            Err(DesktopError::CaseCollision(_))
        ));
        let unicode_entries = vec![
            remote("upper", None, "Ä.txt"),
            remote("lower", None, "ä.txt"),
        ];
        assert!(matches!(
            map_remote_paths(&unicode_entries, None),
            Err(DesktopError::CaseCollision(_))
        ));
        let exact_duplicate_entries = vec![
            remote("first", None, "same.txt"),
            remote("second", None, "same.txt"),
        ];
        assert!(matches!(
            map_remote_paths(&exact_duplicate_entries, None),
            Err(DesktopError::CaseCollision(_))
        ));
    }

    #[test]
    fn accepts_ordinary_precomposed_latin_and_latvian_names() {
        let entries = vec![
            RemoteEntry {
                id: "folder".into(),
                parent_id: None,
                name: "Rīga".into(),
                kind: RemoteEntryKind::Folder,
                revision: 1,
                content_hash: None,
                size_bytes: None,
                trashed: false,
            },
            remote("file", Some("folder"), "Ābols un Žanis - résumé.txt"),
        ];
        let mapping = inspect_remote_paths(&entries, None).unwrap();
        assert!(mapping.issues.is_empty());
        assert_eq!(
            mapping.paths["file"],
            PathBuf::from("Rīga/Ābols un Žanis - résumé.txt")
        );
        assert_eq!(map_remote_paths(&entries, None).unwrap(), mapping.paths);
    }

    #[test]
    fn returns_stable_manifest_issues_for_incompatible_windows_paths() {
        let long_component = "x".repeat(256);
        let long_prefix = "p".repeat(130);
        let long_leaf = "q".repeat(110);
        let entries = vec![
            remote("reserved", None, "AUX.txt"),
            remote("trailing", None, "draft. "),
            remote("component", None, &long_component),
            RemoteEntry {
                id: "long-parent".into(),
                parent_id: None,
                name: long_prefix,
                kind: RemoteEntryKind::Folder,
                revision: 1,
                content_hash: None,
                size_bytes: None,
                trashed: false,
            },
            remote("long-path", Some("long-parent"), &long_leaf),
            remote("exact-a", None, "same.txt"),
            remote("exact-b", None, "same.txt"),
            remote("case-a", None, "Report.txt"),
            remote("case-b", None, "report.txt"),
        ];

        let first = inspect_remote_paths(&entries, None).unwrap();
        let mut reversed = entries.clone();
        reversed.reverse();
        let second = inspect_remote_paths(&reversed, None).unwrap();
        assert_eq!(first.issues, second.issues);
        assert_eq!(first.paths.len(), 1);
        assert_eq!(first.paths["long-parent"], PathBuf::from("p".repeat(130)));
        assert_eq!(first.issues.len(), 8);
        assert!(first.issues.iter().any(|issue| {
            issue.path == Path::new("AUX.txt") && issue.reason.starts_with("AUX is a name")
        }));
        assert!(first.issues.iter().any(|issue| {
            issue.path == Path::new("draft. ") && issue.reason.contains("ends with a space")
        }));
        assert!(first
            .issues
            .iter()
            .any(|issue| issue.remote_id == "component"
                && issue.path == Path::new(&format!("{}\u{2026}", "x".repeat(40)))
                && issue.reason == "its name is too long"));
        assert!(first
            .issues
            .iter()
            .any(|issue| issue.remote_id == "long-path"
                && issue.path.starts_with("p".repeat(130))
                && issue.reason == TOO_LONG_TOGETHER));
        assert_eq!(
            first
                .issues
                .iter()
                .filter(|issue| issue.reason == "two items in Drive have this name")
                .count(),
            2
        );
        assert_eq!(
            first
                .issues
                .iter()
                .filter(|issue| issue.reason.contains("nearly the same name"))
                .count(),
            2
        );
        assert!(matches!(
            map_remote_paths(&entries, None),
            Err(DesktopError::UnsafePath(_)) | Err(DesktopError::CaseCollision(_))
        ));
    }

    #[test]
    fn rejects_duplicate_remote_ids_without_silently_rebinding_a_path() {
        let entries = vec![
            remote("same-id", None, "first.txt"),
            remote("same-id", None, "second.txt"),
        ];
        assert!(matches!(
            inspect_remote_paths(&entries, None),
            Err(DesktopError::InvalidState(message)) if message.contains("duplicate item id: same-id")
        ));
    }

    #[test]
    fn selected_folder_is_the_local_root() {
        let entries = vec![
            RemoteEntry {
                id: "folder".into(),
                parent_id: None,
                name: "Product".into(),
                kind: RemoteEntryKind::Folder,
                revision: 1,
                content_hash: None,
                size_bytes: None,
                trashed: false,
            },
            remote("child", Some("folder"), "readme.md"),
        ];
        let paths = map_remote_paths(&entries, Some("folder")).unwrap();
        assert_eq!(paths["child"], PathBuf::from("readme.md"));
        assert!(!paths.contains_key("folder"));
    }

    #[test]
    fn hostile_remote_path_expansion_is_rejected_before_retaining_large_paths() {
        let oversized_name = "x".repeat(2 * 1024 * 1024);
        let entries = vec![remote("oversized", None, &oversized_name)];
        let mapping = inspect_remote_paths(&entries, None).unwrap();
        assert!(mapping.paths.is_empty());
        assert_eq!(mapping.issues.len(), 1);
        assert_eq!(mapping.issues[0].remote_id, "oversized");
        assert!(mapping.issues[0].path.as_os_str().len() < 60);
        assert!(mapping.issues[0].reason == "its name is too long");

        let mut deep = Vec::new();
        let mut parent = None;
        for index in 0..(MAX_PATH_DEPTH + 4) {
            let id = format!("deep-{index}");
            deep.push(RemoteEntry {
                id: id.clone(),
                parent_id: parent,
                name: "n".to_string(),
                kind: RemoteEntryKind::Folder,
                revision: 1,
                content_hash: None,
                size_bytes: None,
                trashed: false,
            });
            parent = Some(id);
        }
        let mapping = inspect_remote_paths(&deep, None).unwrap();
        // One question, although more items are too deep.
        let [issue] = mapping.issues.as_slice() else {
            panic!("{:?}", mapping.issues)
        };
        assert!(issue.reason.contains("too long") || issue.reason.contains("folders deep"));
        assert!(mapping.left_out.len() > 1);
        assert!(mapping.issues.iter().all(|issue| {
            issue.path.to_string_lossy().encode_utf16().count() <= MAX_WINDOWS_PATH_CHARS + 50
        }));
    }
}
