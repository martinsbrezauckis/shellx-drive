use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use super::*;
use crate::{DisconnectMarkerCleanup, PairMarker};

const OWN: &str = "My files";
const PLANS: &str = "Shared with me/Avery/Plans";
const REPORTS: &str = "Shared with me/Avery/Reports";

struct Fixture {
    _directory: tempfile::TempDir,
    /// Beside the folder that the person chose.
    outside: PathBuf,
    base: PathBuf,
}

/// The app makes its folders for the person alone.
fn make(folder: &Path) {
    for path in folder.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !path.exists() {
            fs::create_dir(path).unwrap();
            #[cfg(unix)]
            mode(path, 0o700);
        }
    }
}

#[cfg(unix)]
fn mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A folder that a server used with these locations, each with its transfer folders.
/// The files of the person and the markers are gone.
fn used(locations: &[&str]) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let outside = directory.path().to_path_buf();
    // On a Mac the folder for temporary files is reached through a link.
    #[cfg(unix)]
    let outside = outside.canonicalize().unwrap();
    let base = outside.join("Drive");
    make(&base);
    for location in locations {
        make(&base.join(location));
        for kind in ["download", "upload", "restore"] {
            area(&base.join(location), kind);
        }
    }
    Fixture {
        _directory: directory,
        outside,
        base,
    }
}

fn area(location: &Path, kind: &str) -> OwnedStagingRoot {
    let root = match kind {
        "download" => download_staging_root(location),
        "upload" => upload_staging_root(location),
        _ => restore_staging_root(location),
    };
    initialize_owned_staging_root(location, &root.unwrap(), kind).unwrap()
}

/// Everything below a folder: the files with what is in them.
fn all(folder: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let items = WalkDir::new(folder).min_depth(1).into_iter();
    let items = items.map(|item| item.unwrap().into_path());
    items
        .map(|path| (path.clone(), fs::read(path).ok()))
        .collect()
}

fn is_empty(folder: &Path) -> bool {
    all(folder).is_empty()
}

fn cleanup(base: Option<&Path>, location: &Path) -> DisconnectMarkerCleanup {
    DisconnectMarkerCleanup {
        local_root: location.to_path_buf(),
        marker: PairMarker {
            schema_version: 2,
            workspace_id: "workspace".to_string(),
            remote_root_id: None,
            server_url: "https://drive.example.test".to_string(),
            local_root_identity: None,
        },
        base: base.map(Path::to_path_buf),
    }
}

#[test]
fn what_the_app_left_is_no_obstacle_and_goes_away() {
    for locations in [&[][..], &[OWN], &[PLANS], &[OWN, PLANS, REPORTS]] {
        let Fixture {
            _directory, base, ..
        } = &used(locations);
        let before = all(base);
        ensure_only_leftovers(base).unwrap();
        assert_eq!(all(base), before);
        remove_leftovers(base).unwrap();
        assert!(is_empty(base), "{:?}", all(base));
        assert!(base.is_dir());
    }
}

/// The app or the computer stopped while the marker of a transfer folder was written.
#[test]
fn a_transfer_folder_with_any_part_of_its_marker_is_no_obstacle() {
    let used = used(&[]);
    let location = used.base.join(OWN);
    make(&location);
    let marker = area(&location, "download").root().join(STAGING_ROOT_MARKER);
    let whole = fs::read(&marker).unwrap();
    for cut in staging_tests::cut_at_every_length(&marker) {
        for remove in [true, false] {
            make(&location);
            area(&location, "download");
            staging_tests::set(&marker, cut.as_deref());
            ensure_only_leftovers(&used.base).unwrap();
            if remove {
                remove_location(&cleanup(Some(&used.base), &location), || Ok(true));
            } else {
                remove_leftovers(&used.base).unwrap();
            }
            assert!(is_empty(&used.base), "{cut:?}");
        }
    }
    // Not a part of it: something else, or more than all of it.
    let mut other = whole.clone();
    *other.last_mut().unwrap() = b'x';
    let mut more = whole.clone();
    more.push(b'a');
    let mut elsewhere = whole[..whole.len() - 40].to_vec();
    elsewhere.push(b'g');
    for text in [other, more, elsewhere, b"mine".to_vec()] {
        make(&location);
        area(&location, "download");
        fs::write(&marker, &text).unwrap();
        for refused in [
            ensure_only_leftovers(&used.base),
            remove_leftovers(&used.base),
        ] {
            assert!(refused.is_err());
        }
        assert_eq!(fs::read(&marker).unwrap(), text);
        fs::write(&marker, &whole).unwrap();
    }
}

/// 0.1.17 did not write down which folder was chosen, so a removal that it began
/// leaves the empty folders. Nothing else is left to say who made them.
#[test]
fn the_empty_folders_of_shared_locations_are_no_obstacle() {
    let used = used(&[OWN, PLANS, REPORTS]);
    for location in [OWN, PLANS, REPORTS] {
        remove_location(&cleanup(None, &used.base.join(location)), || Ok(true));
    }
    let left = [
        OWN,
        "Shared with me",
        "Shared with me/Avery",
        PLANS,
        REPORTS,
    ];
    assert!(all(&used.base)
        .keys()
        .eq(&left.map(|folder| used.base.join(folder))));
    make(&used.base.join("Shared with me/Kim"));
    ensure_only_leftovers(&used.base).unwrap();
    remove_leftovers(&used.base).unwrap();
    assert!(is_empty(&used.base));
}

/// Where the person could see something, or nobody can say who made it, nothing at
/// all is touched.
#[test]
fn a_folder_with_anything_else_in_it_is_refused_and_stays_as_it_was() {
    let staging = |base: &Path| download_staging_root(&base.join(OWN)).unwrap();
    let write = |path: PathBuf| fs::write(path, b"mine").unwrap();
    type Add<'a> = (&'a str, &'a dyn Fn(&Path));
    let cases: &[Add] = &[
        ("a file", &|base| write(base.join("notes.txt"))),
        ("a hidden file", &|base| write(base.join(".notes"))),
        ("a folder", &|base| make(&base.join("Docs"))),
        ("a synced file", &|base| write(base.join(OWN).join("a.txt"))),
        ("a synced folder", &|base| {
            make(&base.join(OWN).join("Docs"))
        }),
        ("a shared file", &|base| {
            write(base.join(PLANS).join("a.txt"))
        }),
        ("a file beside the owners", &|base| {
            write(base.join("Shared with me/a.txt"));
        }),
        ("a file beside the locations", &|base| {
            write(base.join("Shared with me/Avery/a.txt"));
        }),
        ("a folder in a shared folder", &|base| {
            make(&base.join("Shared with me/Kim/Plans/Docs"));
        }),
        ("a file for a folder", &|base| {
            fs::remove_dir(base.join(OWN)).unwrap();
            write(base.join(OWN));
        }),
        ("a file among the transfers", &|base| {
            write(staging(base).join("a.txt"));
        }),
        ("a marker of something else", &|base| {
            write(staging(base).join(STAGING_ROOT_MARKER));
        }),
        ("a transfer folder that is not private", &|base| {
            let name = format!("{UPLOAD_STAGING_DIR}-{}", "0".repeat(32));
            fs::create_dir(base.join(&name)).unwrap();
            #[cfg(unix)]
            mode(&base.join(name), 0o750);
        }),
        ("a recovery folder that is not private", &|base| {
            fs::create_dir(base.join(".shellx-drive-recovery")).unwrap();
            #[cfg(unix)]
            mode(&base.join(".shellx-drive-recovery"), 0o750);
        }),
    ];
    for (case, add) in cases {
        let Fixture {
            _directory, base, ..
        } = &used(&[OWN, PLANS]);
        add(base);
        let before = all(base);
        for refused in [ensure_only_leftovers(base), remove_leftovers(base)] {
            assert!(
                matches!(refused, Err(DesktopError::LocalFolderNotEmpty(_))),
                "{case}: {refused:?}"
            );
            assert_eq!(all(base), before, "{case}");
        }
    }
}

/// Another user of the computer may have prepared it. The rule for new locations
/// says so, and the folder is neither used nor removed.
#[cfg(unix)]
#[test]
fn a_folder_that_others_can_change_is_no_leftover() {
    let folders = [OWN, "Shared with me", "Shared with me/Avery", PLANS];
    for (folder, with_transfers) in folders.iter().flat_map(|it| [(it, true), (it, false)]) {
        let used = used(if with_transfers { &[OWN, PLANS] } else { &[] });
        make(&used.base.join(OWN));
        make(&used.base.join(PLANS));
        mode(&used.base.join(folder), 0o777);
        let before = all(&used.base);
        let refused = remove_leftovers(&used.base).unwrap_err().to_string();
        let name = Path::new(folder).file_name().unwrap().to_str().unwrap();
        assert!(
            refused.contains(&format!("\u{201c}{name}\u{201d}")),
            "{refused}"
        );
        assert!(refused.contains("other users can change"), "{refused}");
        assert_eq!(all(&used.base), before);
    }
}

#[test]
fn a_folder_with_the_marker_of_another_connection_is_refused_and_named() {
    let used = used(&[OWN]);
    let location = used.base.join(OWN);
    fs::write(location.join(PAIR_MARKER_FILE), b"{}").unwrap();
    fs::write(location.join("a.txt"), b"theirs").unwrap();
    let before = all(&used.base);
    let refused = remove_leftovers(&used.base).unwrap_err().to_string();
    assert!(refused.contains("another Drive location"), "{refused}");
    assert!(refused.contains(location.to_str().unwrap()), "{refused}");
    assert_eq!(all(&used.base), before);
}

/// One interrupted transfer of each kind, and what a review moved away.
fn interrupted(base: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let location = base.join(OWN);
    let batch = |kind: &str, number: u64, files: &[&str]| {
        let area = area(&location, kind);
        let batch = area.create_batch(number).unwrap();
        for file in files {
            make(batch.join(file).parent().unwrap());
            fs::write(batch.join(file), format!("{kind} {file}")).unwrap();
        }
        (area, batch)
    };
    let from_drive = vec![
        batch("download", 1, &["payload"]).1,
        batch("download", 2, &[]).1,
        batch("restore", 1, &["payload"]).1,
        batch("upload", 1, &[]).1,
    ];
    let (area, retained) = batch("download", 3, &["payload"]);
    area.retain_batch(&retained).unwrap();
    let recovery = base.join(".shellx-drive-recovery");
    ensure_private_staging_directory(&recovery).unwrap();
    make(&recovery.join("review"));
    fs::write(recovery.join("review/report.txt"), b"moved away").unwrap();
    let kept = vec![
        retained,
        batch("download", 4, &["payload", "local-recovery"]).1,
        batch("download", 5, &["payload", "unknown"]).1,
        batch("upload", 2, &["payload"]).1,
        batch("restore", 2, &["payload/folder/file.txt"]).1,
        recovery,
    ];
    // Stopped after the folder was made, before its marker was written, and while.
    fs::remove_file(from_drive[1].join(STAGING_BATCH_MARKER)).unwrap();
    fs::write(from_drive[3].join(STAGING_BATCH_MARKER), b"").unwrap();
    // The same with a body: nobody can say whose it is.
    fs::write(kept[4].join(STAGING_BATCH_MARKER), b"").unwrap();
    (from_drive, kept)
}

#[test]
fn an_interrupted_transfer_goes_only_when_drive_has_all_of_it() {
    // Choosing the folder again, and Remove server.
    let again: &dyn Fn(&Path) = &|base| remove_leftovers(base).unwrap();
    let removal: &dyn Fn(&Path) = &|base| {
        remove_location(&cleanup(Some(base), &base.join(OWN)), || Ok(true));
    };
    for go in [again, removal] {
        let used = used(&[OWN]);
        let (from_drive, kept) = interrupted(&used.base);
        let before = kept.iter().map(|path| all(path)).collect::<Vec<_>>();
        go(&used.base);
        for path in from_drive {
            assert!(!path.exists(), "{}", path.display());
        }
        for (path, before) in kept.iter().zip(before) {
            assert!(!before.is_empty());
            assert_eq!(all(path), before, "{}", path.display());
        }
        assert!(!used.base.join(OWN).exists());
        // What is kept is hidden and does not stand in the way of a new server, whose
        // location uses the same transfer folders again.
        ensure_only_leftovers(&used.base).unwrap();
        make(&used.base.join(OWN));
        for kind in ["download", "upload", "restore"] {
            let area = area(&used.base.join(OWN), kind);
            let batch = area.create_batch(9).unwrap();
            area.remove_batch(&batch).unwrap();
        }
    }
}

/// The transfer folders are gone, and the recovery folder says who made the folder
/// that it is in.
#[test]
fn a_recovery_copy_of_a_shared_location_stays_and_is_no_obstacle() {
    let used = used(&[PLANS]);
    let recovery = used
        .base
        .join("Shared with me/Avery/.shellx-drive-recovery");
    ensure_private_staging_directory(&recovery).unwrap();
    let copy = recovery.join("report.txt");
    fs::write(&copy, b"moved away").unwrap();
    let plans = cleanup(Some(&used.base), &used.base.join(PLANS));
    remove_location(&plans, || Ok(true));
    assert!(!used.base.join(PLANS).exists());
    let left = [recovery.parent().unwrap(), &recovery, &copy];
    for again in [ensure_only_leftovers, remove_leftovers] {
        again(&used.base).unwrap();
        assert!(
            all(&used.base).keys().skip(1).eq(left),
            "{:?}",
            all(&used.base)
        );
        assert_eq!(fs::read(&copy).unwrap(), b"moved away");
    }
}

#[test]
fn a_removed_location_takes_only_its_own_empty_folders_with_it() {
    let used = used(&[OWN, PLANS, REPORTS]);
    let base = Some(used.base.as_path());
    let remove = |location: &str, base: Option<&Path>| {
        remove_location(&cleanup(base, &used.base.join(location)), || Ok(true));
    };
    fs::write(used.base.join(OWN).join("mine.txt"), b"mine").unwrap();
    remove(OWN, base);
    assert_eq!(
        fs::read(used.base.join(OWN).join("mine.txt")).unwrap(),
        b"mine"
    );
    remove(PLANS, base);
    assert!(!used.base.join(PLANS).exists());
    assert!(used.base.join(REPORTS).is_dir());
    let rest = |names: &[&str]| {
        let left = fs::read_dir(&used.base).unwrap();
        let left = left.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut left = left.collect::<Vec<_>>();
        left.sort();
        assert_eq!(left, names);
    };
    rest(&[OWN, "Shared with me"]);
    remove(REPORTS, base);
    rest(&[OWN]);
    assert!(used.base.join(OWN).is_dir());

    // A removal that 0.1.17 began does not say which folder the person chose.
    fs::remove_file(used.base.join(OWN).join("mine.txt")).unwrap();
    remove(OWN, None);
    rest(&[OWN]);
    // Below another folder, or the chosen folder itself: neither is the app's.
    remove(OWN, Some(&used.outside.join("Other")));
    remove(OWN, Some(&used.base.join(OWN)));
    rest(&[OWN]);
    remove(OWN, base);
    rest(&[]);
    assert!(used.base.is_dir());
}

#[test]
fn a_removed_location_that_was_moved_or_replaced_is_left_alone() {
    let first = used(&[OWN]);
    let location = first.base.join(OWN);
    // Gone: the marker cannot be looked for. The rest still goes.
    fs::rename(&location, first.outside.join("moved")).unwrap();
    let cleanup_first = cleanup(Some(&first.base), &location);
    remove_location(&cleanup_first, || Ok(false));
    assert!(is_empty(&first.base));
    assert!(first.outside.join("moved").is_dir());

    // Another folder has its name now, though it is empty.
    let used = used(&[OWN]);
    let location = used.base.join(OWN);
    let cleanup = cleanup(Some(&used.base), &location);
    remove_location(&cleanup, || Ok(false));
    assert_eq!(all(&used.base).keys().collect::<Vec<_>>(), [&location]);

    // The marker could not be removed. Nothing says whose folder this is.
    let failed = || Err(DesktopError::InvalidState("marker".to_string()));
    remove_location(&cleanup, failed);
    assert!(location.is_dir());
}

/// 0.1.17 was stopped while it gave a finished download its place: the file has its
/// name in the location and still the one in the transfer folder.
#[cfg(unix)]
#[test]
fn a_published_file_keeps_only_its_name_in_the_removed_location() {
    let used = used(&[OWN]);
    let location = used.base.join(OWN);
    let batch = area(&location, "download").create_batch(1).unwrap();
    fs::write(batch.join("payload"), b"from Drive").unwrap();
    fs::hard_link(batch.join("payload"), location.join("report.txt")).unwrap();
    remove_location(&cleanup(Some(&used.base), &location), || Ok(true));
    let left = all(&used.base);
    assert_eq!(left.len(), 2, "{left:?}");
    let report = &left[&location.join("report.txt")];
    assert_eq!(report.as_deref(), Some(&b"from Drive"[..]));
}

#[cfg(unix)]
#[test]
fn nothing_behind_a_link_is_removed() {
    use std::os::unix::fs::symlink;
    let used = used(&[OWN, PLANS]);
    // The same folders elsewhere, and links to them where the app had its own.
    let elsewhere = used.outside.join("elsewhere");
    fs::rename(&used.base, &elsewhere).unwrap();
    make(&used.base);
    let before = all(&elsewhere);
    for item in fs::read_dir(&elsewhere).unwrap() {
        let item = item.unwrap();
        symlink(item.path(), used.base.join(item.file_name())).unwrap();
    }
    for location in [OWN, PLANS] {
        let cleanup = cleanup(Some(&used.base), &used.base.join(location));
        remove_location(&cleanup, || Ok(true));
    }
    assert!(matches!(
        remove_leftovers(&used.base),
        Err(DesktopError::LocalFolderNotEmpty(_))
    ));
    symlink(&elsewhere, used.outside.join("link")).unwrap();
    assert!(remove_leftovers(&used.outside.join("link")).is_err());
    assert!(remove_leftovers(&used.outside.join("link").join("Shared with me")).is_err());
    assert_eq!(all(&elsewhere), before);
    assert_eq!(fs::read_dir(&used.base).unwrap().count(), 5);
}

/// Finder leaves a file in every folder that the person looked into.
#[cfg(target_os = "macos")]
#[test]
fn a_file_of_finder_does_not_count_and_is_not_removed() {
    let used = used(&[OWN, PLANS]);
    let folders = [OWN, "Shared with me", "Shared with me/Avery", PLANS];
    let folders = folders.map(|folder| used.base.join(folder));
    let looked_into = folders.iter().chain([&used.base]);
    let files = looked_into.map(|folder| folder.join(".DS_Store"));
    let files = files.collect::<Vec<_>>();
    for file in &files {
        fs::write(file, b"Finder").unwrap();
    }
    let plans = cleanup(Some(&used.base), &used.base.join(PLANS));
    remove_location(&plans, || Ok(true));
    remove_leftovers(&used.base).unwrap();
    let left = all(&used.base)
        .into_keys()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(left, folders.into_iter().chain(files).collect());
    fs::write(used.base.join(OWN).join("a.txt"), b"mine").unwrap();
    assert!(remove_leftovers(&used.base).is_err());
}
