use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{ErrorKind, Seek},
    path::{Path, PathBuf},
};

use walkdir::WalkDir;

use crate::{
    hash_reader_bounded_with_cancellation,
    known_files::Next,
    mirror::{LocalEntry, LocalIssueKind, LocalPathIssue, LocalTreeInspection, UNUSUAL_FORM},
    paths::{exact_path, place_key},
    validate_local_relative, DesktopError, ReadBudget, Result,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalScanLimits {
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_total_file_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalTreeUsage {
    pub logical_bytes: u64,
    pub file_count: usize,
    pub folder_count: usize,
}

impl Default for LocalScanLimits {
    fn default() -> Self {
        Self {
            max_entries: 10_000,
            max_file_bytes: 2 * 1024 * 1024 * 1024,
            max_total_file_bytes: 20 * 1024 * 1024 * 1024,
        }
    }
}

/// Inspect one local tree under an aggregate entry/byte budget. Every file is
/// size-checked on its opened handle before hashing and the reader itself is
/// bounded, so a growing file cannot turn one scan into unbounded work.
pub fn inspect_local_tree(root: &Path) -> Result<LocalTreeInspection> {
    inspect_local_tree_with_limits(root, LocalScanLimits::default())
}

pub fn inspect_local_tree_with_cancellation(
    root: &Path,
    mut check: impl FnMut() -> Result<()>,
) -> Result<LocalTreeInspection> {
    let limits = LocalScanLimits::default();
    let mut read_budget = ReadBudget::new(limits.max_total_file_bytes);
    inspect_local_tree_with_limits_and_budget(root, limits, &mut read_budget, &mut check)
}

pub fn inspect_local_tree_with_budget(
    root: &Path,
    read_budget: &mut ReadBudget,
) -> Result<LocalTreeInspection> {
    inspect_local_tree_with_limits_and_budget(
        root,
        LocalScanLimits::default(),
        read_budget,
        &mut || Ok(()),
    )
}

pub fn inspect_local_tree_with_budget_and_cancellation(
    root: &Path,
    read_budget: &mut ReadBudget,
    mut check: impl FnMut() -> Result<()>,
) -> Result<LocalTreeInspection> {
    inspect_local_tree_with_limits_and_budget(
        root,
        LocalScanLimits::default(),
        read_budget,
        &mut check,
    )
}

/// The same for one item of the location and everything in it, however much that is.
/// The paths begin at the location. What is elsewhere in it is not looked at.
pub fn inspect_local_subtree(
    root: &Path,
    item: &Path,
    read_budget: &mut ReadBudget,
) -> Result<LocalTreeInspection> {
    let limits = LocalScanLimits {
        max_total_file_bytes: u64::MAX,
        ..LocalScanLimits::default()
    };
    inspect_below(root, item, limits, read_budget, &mut || Ok(()))
}

/// Measure the logical file size of one configured sync root without reading
/// file bodies. It follows no link, and what this account may not look into is not
/// counted. A sync looks at so many items and no more, and neither does this, so a
/// status projection cannot turn into an unbounded filesystem walk.
pub fn measure_local_tree_usage(root: &Path) -> Result<LocalTreeUsage> {
    let limits = LocalScanLimits::default();
    crate::paths::ensure_not_link(root)?;
    let mut usage = LocalTreeUsage {
        logical_bytes: 0,
        file_count: 0,
        folder_count: 0,
    };
    let mut visited = 0usize;
    let walker = WalkDir::new(root)
        .follow_links(false)
        .min_depth(1)
        .into_iter();
    for entry in walker {
        visited += 1;
        if visited > limits.max_entries {
            return Err(DesktopError::InvalidState(format!(
                "local tree exceeds the {}-entry usage limit",
                limits.max_entries
            )));
        }
        // Nobody may look at it, or it has just gone.
        let Ok(entry) = entry else {
            continue;
        };
        if relative_path(root, entry.path())? == Path::new(crate::paths::PAIR_MARKER_FILE) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            usage.folder_count += 1;
        } else if metadata.is_file() {
            usage.file_count += 1;
            usage.logical_bytes = usage.logical_bytes.saturating_add(metadata.len());
        }
    }
    Ok(usage)
}

pub(crate) fn inspect_local_tree_with_limits(
    root: &Path,
    limits: LocalScanLimits,
) -> Result<LocalTreeInspection> {
    let mut read_budget = ReadBudget::new(limits.max_total_file_bytes);
    inspect_local_tree_with_limits_and_budget(root, limits, &mut read_budget, &mut || Ok(()))
}

fn inspect_local_tree_with_limits_and_budget(
    root: &Path,
    limits: LocalScanLimits,
    read_budget: &mut ReadBudget,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<LocalTreeInspection> {
    let found = inspect_below(root, Path::new(""), limits, read_budget, check);
    read_budget.end_look(found.is_ok());
    found
}

fn inspect_below(
    root: &Path,
    item: &Path,
    limits: LocalScanLimits,
    read_budget: &mut ReadBudget,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<LocalTreeInspection> {
    crate::paths::ensure_not_link(root)?;
    let is_root = item.as_os_str().is_empty();
    let mut inspection = LocalTreeInspection::default();
    // Items of which only the name is known.
    let mut unseen = HashSet::new();
    let mut visited = 0usize;
    let mut total_file_bytes = 0u64;
    let mut walker = WalkDir::new(if is_root {
        root.into()
    } else {
        root.join(item)
    })
    .follow_links(false)
    .follow_root_links(false)
    .min_depth(usize::from(is_root))
    .into_iter();
    while let Some(entry) = walker.next() {
        check()?;
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                // A folder that this account may not open. It is not the root,
                // which has to be readable, and it may have been listed itself.
                let path = error.path().filter(|path| *path != root);
                let place = |path: &Path| -> Result<PathBuf> {
                    let found = relative_path(root, path)?;
                    Ok(as_text(composed_place(root, &found)?.unwrap_or(found)))
                };
                match (error.io_error().map(std::io::Error::kind), path) {
                    (Some(ErrorKind::PermissionDenied), Some(path)) => {
                        let path = place(path)?;
                        let mut listed = inspection.entries.iter().rev();
                        if !listed.any(|entry| entry.relative_path == path) {
                            unseen.insert(path.clone());
                        }
                        inspection.issues.push(LocalPathIssue::no_access(path));
                        continue;
                    }
                    // Windows lets a program hold a folder like a file.
                    (Some(_), Some(path)) if error.io_error().is_some_and(is_open_elsewhere) => {
                        inspection.issues.push(LocalPathIssue {
                            kind: LocalIssueKind::Open,
                            reason: "it is open in another program".to_string(),
                            ..LocalPathIssue::no_access(place(path)?)
                        });
                        continue;
                    }
                    // Renamed or moved while the scan ran, like any other item.
                    (Some(ErrorKind::NotFound | ErrorKind::NotADirectory), Some(path)) => {
                        return Err(DesktopError::WentAway(relative_path(root, path)?));
                    }
                    _ => return Err(DesktopError::UnsafePath(error.to_string())),
                }
            }
        };
        visited = visited.checked_add(1).ok_or_else(|| {
            DesktopError::InvalidState("local scan entry count overflowed".to_string())
        })?;
        if visited > limits.max_entries {
            return Err(DesktopError::InvalidState(format!(
                "local tree exceeds the {}-entry scan limit",
                limits.max_entries
            )));
        }
        let found = relative_path(root, entry.path())?;
        // Neither side has them, so nothing about them matters here.
        if crate::paths::is_unsynced_path(&found) {
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            continue;
        }
        let (relative_path, refused) = match composed_place(root, &found) {
            Ok(Some(path)) => {
                let refused = validate_local_relative(&path).err();
                (as_text(path), refused.map(|issue| issue.reason))
            }
            Ok(None) => (found.clone(), Some(unusual_form(&found))),
            Err(error) => return Err(error.while_reading(&found)),
        };
        let at = match refused {
            Some(_) => exact_path(root, &found)?,
            None => entry.path().to_path_buf(),
        };
        let seen = inspect_item(
            &at,
            &relative_path,
            refused,
            limits,
            &mut total_file_bytes,
            read_budget,
            check,
        );
        let seen = match seen {
            Err(DesktopError::Io(error)) if is_deleted_but_open(&at, &error) => {
                Err(LocalPathIssue {
                    kind: LocalIssueKind::Open,
                    reason: "it is open in another program".to_string(),
                    is_file: entry.file_type().is_file(),
                    ..LocalPathIssue::no_access(relative_path)
                })
            }
            // A folder can give its names away and nothing else.
            Err(DesktopError::Io(error)) if error.kind() == ErrorKind::PermissionDenied => {
                unseen.insert(relative_path.clone());
                Err(LocalPathIssue {
                    is_file: entry.file_type().is_file(),
                    ..LocalPathIssue::no_access(relative_path)
                })
            }
            Err(error) => return Err(error.while_reading(&relative_path)),
            Ok(seen) => seen,
        };
        match seen {
            Ok(entry) => inspection.entries.push(entry),
            Err(issue) => {
                inspection.issues.push(issue);
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
            }
        }
    }
    // When that is so for everything in a folder, it is one question, about the
    // folder.
    let listed = inspection.entries.iter().map(|entry| &entry.relative_path);
    let issues = inspection.issues.iter().map(|issue| &issue.path);
    let seen = listed.chain(issues.filter(|path| !unseen.contains(*path)));
    let open = seen.filter_map(|path| path.parent().map(Path::to_path_buf));
    let open = open.collect::<HashSet<_>>();
    let closed = unseen.iter().filter_map(|path| path.parent());
    let closed = closed.filter(|at| !at.as_os_str().is_empty() && !open.contains(*at));
    let closed = closed.map(Path::to_path_buf).collect::<HashSet<_>>();
    let closed = closed.into_iter().map(LocalPathIssue::no_access);
    inspection.issues.extend(closed);
    remove_case_collisions(&mut inspection);
    // Below an item that is not listed nothing is known, so nothing may be listed
    // there either: it would look like an item without its folder.
    let issues = inspection.issues.iter().map(|issue| issue.path.clone());
    let issues = issues.collect::<HashSet<_>>();
    let is_below = |path: &Path| path.ancestors().skip(1).any(|at| issues.contains(at));
    inspection
        .entries
        .retain(|entry| !issues.contains(&entry.relative_path) && !is_below(&entry.relative_path));
    inspection.issues.retain(|issue| !is_below(&issue.path));
    inspection
        .entries
        .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    inspection
        .issues
        .sort_by(|left, right| (&left.path, &left.reason).cmp(&(&right.path, &right.reason)));
    Ok(inspection)
}

/// One item, or why it is not listed. An error ends the scan: it says something
/// about the whole location, or that the tree changed while it was read.
///
/// A file that is `refused` for its name is read all the same. Its content tells whether
/// a known file that is missing may be this one, see `LocalPathIssue::may_be_file`.
fn inspect_item(
    path: &Path,
    relative_path: &Path,
    refused: Option<String>,
    limits: LocalScanLimits,
    total_file_bytes: &mut u64,
    read_budget: &mut ReadBudget,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<std::result::Result<LocalEntry, LocalPathIssue>> {
    let read = read_item(
        path,
        relative_path,
        limits,
        total_file_bytes,
        read_budget,
        check,
    )?;
    let Some(reason) = refused else {
        return Ok(read);
    };
    let is_name = |issue| LocalPathIssue {
        reason,
        kind: LocalIssueKind::Name,
        ..issue
    };
    Ok(Err(match read {
        Ok(entry) => is_name(LocalPathIssue {
            is_file: !entry.is_directory,
            size_bytes: (!entry.is_directory).then_some(entry.size_bytes),
            content_hash: entry.content_hash,
            ..LocalPathIssue::no_access(entry.relative_path)
        }),
        // A link has no better name, and what is being written is read soon.
        Err(issue) if !issue.is_file || issue.kind == LocalIssueKind::Changing => issue,
        Err(issue) => is_name(issue),
    }))
}

fn read_item(
    path: &Path,
    relative_path: &Path,
    limits: LocalScanLimits,
    total_file_bytes: &mut u64,
    read_budget: &mut ReadBudget,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<std::result::Result<LocalEntry, LocalPathIssue>> {
    let issue = |kind, reason: &str| LocalPathIssue {
        reason: reason.to_string(),
        kind,
        ..LocalPathIssue::no_access(relative_path.to_path_buf())
    };
    if let Err(error) = crate::paths::ensure_not_link(path) {
        return match error {
            DesktopError::UnsafeLink(_) => Ok(Err(issue(LocalIssueKind::NotAFile, "it is a link"))),
            error => Err(error),
        };
    }
    let metadata = fs::symlink_metadata(path)?;
    let is_file = metadata.is_file();
    let issue = |kind, reason: &str| LocalPathIssue {
        is_file,
        size_bytes: is_file.then_some(metadata.len()),
        ..issue(kind, reason)
    };
    if metadata.is_dir() {
        return Ok(Ok(LocalEntry {
            relative_path: relative_path.to_path_buf(),
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
            directory_identity: None,
        }));
    }
    if !metadata.is_file() {
        return Ok(Err(issue(
            LocalIssueKind::NotAFile,
            "it is no ordinary file or folder",
        )));
    }
    // What another program or the rights of this account do to one file says
    // nothing about the others.
    let unread = |error: std::io::Error| {
        if is_open_elsewhere(&error) || is_deleted_but_open(path, &error) {
            Ok(Err(issue(
                LocalIssueKind::Open,
                "it is open in another program",
            )))
        } else if error.kind() == ErrorKind::PermissionDenied {
            Ok(Err(issue(
                LocalIssueKind::NoAccess,
                "this account may not read it",
            )))
        } else if let Some(reason) = blocked_by_windows(&error) {
            Ok(Err(issue(LocalIssueKind::Blocked, reason)))
        } else {
            Err(DesktopError::Io(error))
        }
    };
    let mut file = match crate::paths::open_local_regular_file(path) {
        Ok(file) => file,
        Err(DesktopError::Io(error)) => return unread(error),
        Err(error) => return Err(error),
    };
    match crate::paths::ensure_single_linked_regular_file(&file, path) {
        Ok(()) => {}
        Err(DesktopError::UnsafeLink(_)) => {
            return Ok(Err(issue(
                LocalIssueKind::NotAFile,
                "it is a hard link, so this file has another name too",
            )));
        }
        Err(error) => return Err(error),
    }
    let opened = file.metadata()?;
    if opened.len() > limits.max_file_bytes {
        let gibibytes = limits.max_file_bytes >> 30;
        return Ok(Err(issue(
            LocalIssueKind::TooLarge,
            &format!("it is larger than {gibibytes} GiB"),
        )));
    }
    let entry = |content_hash, size_bytes| LocalEntry {
        relative_path: relative_path.to_path_buf(),
        content_hash: Some(content_hash),
        size_bytes,
        is_directory: false,
        directory_identity: None,
    };
    let later = || Ok(Err(issue(LocalIssueKind::NotRead, "it is not read yet")));
    let reading = match read_budget.next(&file) {
        Some(Next::Known(hash, size)) => return Ok(Ok(entry(hash, size))),
        Some(Next::Later) => return later(),
        Some(Next::Read(reading)) => Some(reading),
        // It is read in every look, so the whole location must not be more than one
        // look can read.
        None => {
            let remaining_scan_bytes = limits
                .max_total_file_bytes
                .saturating_sub(*total_file_bytes);
            if opened.len() > remaining_scan_bytes {
                return Err(DesktopError::InvalidState(format!(
                    "local tree exceeds the {}-byte aggregate scan limit",
                    limits.max_total_file_bytes
                )));
            }
            // Reserve the opened length from the pass-wide budget before any
            // hashing. A file that grows after admission is given up after at
            // most one boundary byte instead of consuming another scan's
            // allowance.
            read_budget.charge(opened.len())?;
            None
        }
    };
    let hashed = hash_reader_bounded_with_cancellation(&mut file, opened.len(), &mut *check);
    if let (Err(DesktopError::SyncCycleBudgetExceeded(_)), Some(reading)) = (&hashed, &reading) {
        if read_budget.leave(reading) {
            return later();
        }
    }
    let whole = matches!(&hashed, Ok((_, bytes)) if *bytes == opened.len());
    if let (false, Some(reading)) = (whole, &reading) {
        read_budget.failed(reading, file.stream_position().unwrap_or(u64::MAX));
    }
    let (content_hash, actual_bytes) = match hashed {
        Ok(hashed) if whole => hashed,
        Ok(_) | Err(DesktopError::ChangedDuringSync) => {
            return Ok(Err(issue(LocalIssueKind::Changing, "it is being written")));
        }
        Err(DesktopError::Io(error)) => return unread(error),
        Err(error) => return Err(error),
    };
    match reading {
        Some(reading) => read_budget.end_reading(reading, &content_hash, actual_bytes),
        None => {
            *total_file_bytes =
                charge_scan_bytes(*total_file_bytes, actual_bytes, limits.max_total_file_bytes)?;
        }
    }
    Ok(Ok(entry(content_hash, actual_bytes)))
}

/// Windows refuses to open, read, rename or replace a file that another program
/// has open without sharing it. Linux and macOS do not care who has it open.
pub fn is_open_elsewhere(error: &std::io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(SHARING_VIOLATION | LOCK_VIOLATION)
        )
}

/// The reason, when it is about this one file and not about the disk: a virus scanner
/// blocks it, or another program such as OneDrive keeps it online and does not bring it.
pub(crate) fn blocked_by_windows(error: &std::io::Error) -> Option<&'static str> {
    match error.raw_os_error().filter(|_| cfg!(windows))? {
        225 | 226 => Some("Windows blocks it as dangerous"),
        // ERROR_CLOUD_FILE_...
        358 | 362..=366 | 374 | 375 | 377..=383 | 386..=398 | 404 | 426 | 434 | 475 => {
            Some("another program keeps it online and does not bring it now")
        }
        _ => None,
    }
}

/// Windows keeps the name of a deleted file until the last program has closed it. To
/// everybody else it says "access denied" until then, as for a missing right.
#[cfg(windows)]
fn is_deleted_but_open(path: &Path, error: &std::io::Error) -> bool {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetLastNtStatus() -> i32;
    }
    const STATUS_DELETE_PENDING: i32 = 0xC000_0056_u32 as i32;
    error.kind() == ErrorKind::PermissionDenied
        && fs::File::open(path).is_err()
        && unsafe { RtlGetLastNtStatus() } == STATUS_DELETE_PENDING
}

#[cfg(not(windows))]
fn is_deleted_but_open(_: &Path, _: &std::io::Error) -> bool {
    false
}

fn relative_path(root: &Path, path: &Path) -> Result<PathBuf> {
    path.strip_prefix(root)
        .map(Path::to_path_buf)
        .map_err(|error| DesktopError::UnsafePath(error.to_string()))
}

/// The path of an item as Drive and everything here has it, see `composed`. macOS keeps
/// a name as a program wrote it, often in parts, and finds the item by either form. It
/// is the disk that says so: where it does not find this item, two names that look the
/// same can be two items, and this one waits.
fn composed_place(root: &Path, found: &Path) -> Result<Option<PathBuf>> {
    let place = found.to_str().map(crate::paths::composed);
    let place = match place.filter(|place| Path::new(&**place) != found) {
        // `validate_local_relative` says it when the name is no text at all.
        None => return Ok(Some(found.to_path_buf())),
        Some(place) => PathBuf::from(place.into_owned()),
    };
    let item = match fs::symlink_metadata(exact_path(root, found)?) {
        // Whoever reads it finds that out too. It is no other item then.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(Some(place)),
        item => item?,
    };
    match fs::symlink_metadata(exact_path(root, &place)?) {
        Ok(other) => Ok(is_one_item(&item, &other).then_some(place)),
        // Not when it went away in between.
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::symlink_metadata(exact_path(root, found)?)?;
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// The state file is text, so a question can only name an item as text.
fn as_text(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(_) => path,
        None => path.to_string_lossy().into_owned().into(),
    }
}

#[cfg(unix)]
fn is_one_item(one: &fs::Metadata, other: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (one.dev(), one.ino()) == (other.dev(), other.ino())
}

/// Windows always keeps both forms apart.
#[cfg(not(unix))]
fn is_one_item(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

/// Which letter it is about.
fn unusual_form(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let usual = crate::paths::composed(&name);
    let letters = usual.chars().filter(|letter| !name.contains(*letter));
    let letters = letters.map(String::from).collect::<Vec<_>>().join(" ");
    format!("{letters} in its name is stored {UNUSUAL_FORM}")
}

fn remove_case_collisions(inspection: &mut LocalTreeInspection) {
    let mut places = HashMap::<_, Vec<_>>::new();
    for entry in &inspection.entries {
        let path = &entry.relative_path;
        places.entry(place_key(path)).or_default().push(path);
    }
    let shared = places.into_values().filter(|items| items.len() > 1);
    let colliding = shared.flatten().cloned().collect::<HashSet<PathBuf>>();
    let entries = std::mem::take(&mut inspection.entries).into_iter();
    let (taken, free) = entries.partition(|entry| colliding.contains(&entry.relative_path));
    inspection.entries = free;
    let taken: Vec<LocalEntry> = taken;
    let issues = taken.into_iter().map(|entry| LocalPathIssue {
        reason:
            "another item here has nearly the same name, and Windows or macOS takes both for one"
                .to_string(),
        kind: LocalIssueKind::Name,
        is_file: !entry.is_directory,
        size_bytes: (!entry.is_directory).then_some(entry.size_bytes),
        content_hash: entry.content_hash,
        ..LocalPathIssue::no_access(entry.relative_path)
    });
    inspection.issues.extend(issues);
}

fn charge_scan_bytes(current: u64, actual: u64, maximum: u64) -> Result<u64> {
    let total = current.checked_add(actual).ok_or_else(|| {
        DesktopError::InvalidState("local scan byte count overflowed".to_string())
    })?;
    if total > maximum {
        return Err(DesktopError::InvalidState(format!(
            "local tree exceeds the {maximum}-byte aggregate scan limit"
        )));
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash_reader_bounded;

    /// One item that does not sync hides no number.
    #[cfg(unix)]
    #[test]
    fn usage_counts_what_it_can_see() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        fs::create_dir(at("closed")).unwrap();
        fs::write(at("closed/inside"), b"12").unwrap();
        fs::write(at("file"), b"1234").unwrap();
        fs::write(at("bad?"), b"1").unwrap();
        symlink("/etc", at("link")).unwrap();
        std::os::unix::net::UnixListener::bind(at("socket")).unwrap();
        let rights = |mode| fs::set_permissions(at("closed"), fs::Permissions::from_mode(mode));
        rights(0o000).unwrap();
        let is_root = fs::read_dir(at("closed")).is_ok();
        let usage = measure_local_tree_usage(root.path());
        rights(0o700).unwrap();
        if is_root {
            return;
        }
        let usage = usage.unwrap();
        let counted = (usage.logical_bytes, usage.file_count, usage.folder_count);
        assert_eq!(counted, (5, 2, 1));
    }

    #[test]
    fn usage_counts_logical_file_bytes_without_counting_the_pair_marker() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("Folder")).unwrap();
        fs::write(root.path().join("Folder").join("one.bin"), b"1234").unwrap();
        fs::write(root.path().join("two.bin"), b"12").unwrap();
        fs::write(root.path().join(crate::paths::PAIR_MARKER_FILE), b"marker").unwrap();

        assert_eq!(
            measure_local_tree_usage(root.path()).unwrap(),
            LocalTreeUsage {
                logical_bytes: 6,
                file_count: 2,
                folder_count: 1,
            }
        );
    }
    use crate::bounded_io::BUFFER_BYTES;
    use std::io::Read;
    use tempfile::tempdir;

    #[test]
    fn aggregate_bytes_are_rejected_using_the_hashed_file_size() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("one.bin"), b"123").unwrap();
        fs::write(root.path().join("two.bin"), b"456").unwrap();
        let limits = LocalScanLimits {
            max_entries: 10,
            max_file_bytes: 4,
            max_total_file_bytes: 5,
        };
        assert!(inspect_local_tree_with_limits(root.path(), limits).is_err());
    }

    #[test]
    fn repeated_tree_scans_share_one_read_budget() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("payload.bin"), b"123").unwrap();
        let mut budget = ReadBudget::new(5);
        inspect_local_tree_with_budget(root.path(), &mut budget).unwrap();
        assert!(inspect_local_tree_with_budget(root.path(), &mut budget).is_err());
    }

    #[test]
    fn multiply_linked_regular_file_becomes_a_non_uploadable_issue() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("pair");
        fs::create_dir(&root).unwrap();
        let outside = directory.path().join("outside.txt");
        fs::write(&outside, b"outside bytes").unwrap();
        fs::hard_link(&outside, root.join("inside.txt")).unwrap();

        let inspection = inspect_local_tree(&root).unwrap();
        assert!(inspection.entries.is_empty());
        assert_eq!(inspection.issues.len(), 1);
        assert_eq!(inspection.issues[0].path, PathBuf::from("inside.txt"));
        assert!(inspection.issues[0].reason.contains("a hard link"));
    }

    fn subtree(root: &Path, item: &str) -> Result<LocalTreeInspection> {
        inspect_local_subtree(root, Path::new(item), &mut ReadBudget::new(u64::MAX))
    }

    fn names(items: impl Iterator<Item = PathBuf>) -> Vec<String> {
        items
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    /// One item that cannot be listed is told by its name, with what is in it. The
    /// others are listed.
    #[cfg(unix)]
    #[test]
    fn an_item_that_cannot_be_listed_hides_no_other_one() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let outside = tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"1").unwrap();
        let root = tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        fs::write(at("good"), b"1").unwrap();
        fs::write(at("large"), b"12345").unwrap();
        symlink(outside.path().join("secret"), at("link to a file")).unwrap();
        symlink(outside.path(), at("link to a folder")).unwrap();
        symlink("nowhere", at("link to nothing")).unwrap();
        std::os::unix::net::UnixListener::bind(at("socket")).unwrap();
        for folder in ["closed", "bad?", "open", "names only"] {
            fs::create_dir(at(folder)).unwrap();
            fs::write(at(folder).join("inside"), b"1").unwrap();
        }
        fs::create_dir(at("names only/sub")).unwrap();
        fs::write(at("open/no rights"), b"12").unwrap();
        let rights = |name: &str, mode| {
            fs::set_permissions(at(name), fs::Permissions::from_mode(mode)).unwrap();
        };
        rights("open/no rights", 0o000);
        rights("closed", 0o000);
        rights("names only", 0o400);
        // Nothing keeps the administrator out.
        let is_root = fs::read_dir(at("closed")).is_ok();

        let limits = LocalScanLimits {
            max_file_bytes: 4,
            ..LocalScanLimits::default()
        };
        let scan = inspect_local_tree_with_limits(root.path(), limits);
        rights("closed", 0o700);
        rights("names only", 0o700);
        let scan = scan.unwrap();
        if is_root {
            return;
        }
        let listed = scan.entries.into_iter().map(|entry| entry.relative_path);
        assert_eq!(names(listed), ["good", "open", "open/inside"]);
        let issues = scan.issues.iter().map(|issue| {
            assert!(issue.needs_a_person(), "{issue:?}");
            (issue.path.to_str().unwrap(), issue.kind, issue.is_file)
        });
        use LocalIssueKind::{Name, NoAccess, NotAFile, TooLarge};
        assert_eq!(
            issues.collect::<Vec<_>>(),
            [
                ("bad?", Name, false),
                ("closed", NoAccess, false),
                ("large", TooLarge, true),
                ("link to a file", NotAFile, false),
                ("link to a folder", NotAFile, false),
                ("link to nothing", NotAFile, false),
                ("names only", NoAccess, false),
                ("open/no rights", NoAccess, true),
                ("socket", NotAFile, false),
            ]
        );
    }

    #[test]
    fn a_file_that_grows_while_it_is_read_waits_for_the_next_scan() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("a"), b"1").unwrap();
        fs::write(root.path().join("video"), b"1").unwrap();
        let scan = inspect_local_tree_with_cancellation(root.path(), || {
            use std::io::Write;
            let video = root.path().join("video");
            let mut video = fs::OpenOptions::new().append(true).open(video)?;
            Ok(video.write_all(b"more")?)
        });
        let scan = scan.unwrap();
        let listed = scan.entries.into_iter().map(|entry| entry.relative_path);
        assert_eq!(names(listed), ["a"]);
        assert_eq!(scan.issues[0].path, Path::new("video"));
        assert_eq!(scan.issues[0].kind, LocalIssueKind::Changing);
        assert!(!scan.issues[0].needs_a_person());
    }

    #[test]
    fn one_item_is_looked_at_with_all_that_is_in_it_and_nothing_else() {
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("a/sub")).unwrap();
        fs::write(root.path().join("a/sub/file"), b"1").unwrap();
        // Neither syncs: it is one file with two names.
        fs::write(root.path().join("a/twice"), b"1").unwrap();
        fs::hard_link(root.path().join("a/twice"), root.path().join("other")).unwrap();
        let see = |item: &str| {
            let scan = subtree(root.path(), item).unwrap();
            let listed = scan.entries.into_iter().map(|entry| entry.relative_path);
            let issues = scan.issues.into_iter().map(|issue| issue.path);
            (names(listed), names(issues))
        };
        let all = |paths: &[&str]| paths.iter().map(|path| path.to_string()).collect();
        assert_eq!(
            see("a"),
            (all(&["a", "a/sub", "a/sub/file"]), all(&["a/twice"]))
        );
        assert_eq!(see("a/sub/file"), (all(&["a/sub/file"]), all(&[])));
        subtree(root.path(), "gone").unwrap_err();
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_that_another_program_holds_hides_no_other_one() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("held")).unwrap();
        fs::write(root.path().join("held").join("inside"), b"1").unwrap();
        fs::write(root.path().join("other"), b"1").unwrap();
        let mut options = fs::OpenOptions::new();
        options.read(true).share_mode(0);
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        let held = options.open(root.path().join("held")).unwrap();
        let scan = inspect_local_tree(root.path()).unwrap();
        drop(held);
        let listed = scan.entries.into_iter().map(|entry| entry.relative_path);
        assert_eq!(names(listed), ["other"]);
        assert_eq!(scan.issues.len(), 1);
        assert_eq!(scan.issues[0].path, Path::new("held"));
        assert_eq!(scan.issues[0].kind, LocalIssueKind::Open);
        assert!(!scan.issues[0].is_file);
    }

    /// Windows lets no program make such a name in the ordinary way, but Linux, git and
    /// archives do. One of them kept the whole location from syncing, because Windows
    /// looked for another name and did not find it.
    #[cfg(windows)]
    #[test]
    fn a_name_that_windows_does_not_allow_hides_no_other_one() {
        let root = tempdir().unwrap();
        let at = |item: &str| exact_path(root.path(), Path::new(item)).unwrap();
        fs::write(at("a.txt"), b"1").unwrap();
        let wrong = [
            "a.txt.",
            "aux.txt",
            "e\u{301} dot.",
            "nul",
            "only dot.",
            "space ",
        ];
        for name in wrong {
            fs::write(at(name), name).unwrap();
        }
        for folder in ["folder", "folder."] {
            fs::create_dir(at(folder)).unwrap();
        }
        fs::write(at(r"folder.\inside"), b"1").unwrap();
        let scan = inspect_local_tree(root.path()).unwrap();
        let listed = scan.entries.into_iter().map(|entry| entry.relative_path);
        assert_eq!(names(listed), ["a.txt", "folder"]);
        assert!(scan
            .issues
            .iter()
            .all(|issue| issue.kind == LocalIssueKind::Name));
        for name in wrong {
            let issue = scan
                .issues
                .iter()
                .find(|issue| issue.path == Path::new(name));
            let issue = issue.unwrap_or_else(|| panic!("{name}: {:?}", scan.issues));
            // Its own content, not that of the item that Windows would have found.
            assert_eq!(issue.size_bytes, Some(name.len() as u64), "{name}");
            assert!(issue.is_file, "{name}");
        }
        let folder = scan.issues.iter().find(|issue| !issue.is_file).unwrap();
        assert_eq!(folder.path, Path::new("folder."));
        assert_eq!(scan.issues.len(), wrong.len() + 1);
    }

    /// A link in the place of the folder is not opened.
    #[cfg(unix)]
    #[test]
    fn a_link_in_the_place_of_the_item_is_not_followed() {
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"1").unwrap();
        let root = tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("a")).unwrap();
        let scan = subtree(root.path(), "a").unwrap();
        assert!(scan.entries.is_empty(), "{:?}", scan.entries);
        assert_eq!(scan.issues[0].kind, LocalIssueKind::NotAFile);
    }

    /// Only Windows keeps a program from reading what another one has open.
    #[test]
    fn a_sharing_violation_is_an_open_file() {
        let is_open = |code| is_open_elsewhere(&std::io::Error::from_raw_os_error(code));
        assert_eq!(is_open(32), cfg!(windows));
        assert_eq!(is_open(33), cfg!(windows));
        assert!(!is_open(5));
    }

    /// At any moment of the scan. The next pass reads again, see `record_refused_item`.
    /// Windows refuses the rename itself while something in the folder is open.
    #[test]
    fn a_folder_renamed_during_the_scan_went_away_and_nothing_else() {
        let mut went_away = 0;
        for moment in 1.. {
            let root = tempdir().unwrap();
            let folder = root.path().join("k");
            for sub in ["1", "2", "3"] {
                std::fs::create_dir_all(folder.join(sub)).unwrap();
                std::fs::write(folder.join(sub).join("file"), sub).unwrap();
            }
            let mut checks = 0;
            let result = inspect_local_tree_with_cancellation(root.path(), || {
                checks += 1;
                if checks == moment {
                    let renamed = std::fs::rename(&folder, root.path().join("mine"));
                    assert!(renamed.is_ok() || cfg!(windows));
                }
                Ok(())
            });
            match result {
                Ok(_) => {}
                Err(DesktopError::WentAway(item)) if item.starts_with("k") => went_away += 1,
                Err(error) => panic!("{moment}: {error}"),
            }
            if checks < moment {
                break;
            }
        }
        assert!(went_away > 0 || cfg!(windows));
    }

    #[test]
    fn hashing_uses_a_fixed_size_streaming_buffer() {
        struct LargeReader {
            remaining: usize,
            maximum_requested: usize,
        }
        impl Read for LargeReader {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                self.maximum_requested = self.maximum_requested.max(buffer.len());
                let count = self.remaining.min(buffer.len());
                buffer[..count].fill(b'x');
                self.remaining -= count;
                Ok(count)
            }
        }
        let total = BUFFER_BYTES * 3 + 7;
        let mut reader = LargeReader {
            remaining: total,
            maximum_requested: 0,
        };
        let (_, hashed_bytes) = hash_reader_bounded(&mut reader, total as u64).unwrap();
        assert_eq!(hashed_bytes, total as u64);
        assert_eq!(reader.maximum_requested, BUFFER_BYTES);

        let mut reader = LargeReader {
            remaining: 3,
            maximum_requested: 0,
        };
        assert!(hash_reader_bounded(&mut reader, 1).is_err());
        assert_eq!(reader.maximum_requested, 2);
    }

    #[test]
    fn scanned_bytes_are_counted_up_to_their_limit() {
        assert_eq!(charge_scan_bytes(5, 5, 10).unwrap(), 10);
        assert!(charge_scan_bytes(5, 6, 10).is_err());
    }
}
