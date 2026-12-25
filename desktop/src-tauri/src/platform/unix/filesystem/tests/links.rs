//! A link that takes the place of an item, or of a folder around it, after the
//! plan was made. Nothing outside the location is read, written or moved, and the
//! link itself stays.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use shellx_drive_desktop_core::{
    ensure_private_staging_directory, DesktopError, LocalEntry, ReadBudget, Result as CoreResult,
};

use super::super::PreparedReplacement;
use super::{
    super::{ReplacingPublication, TestFixtureDirectory},
    test_fixture_directory, UnixRootGuard,
};

/// A location with `a/file`, `a/sub/file` and `free`, and the same tree outside.
struct Places {
    _directory: TestFixtureDirectory,
    guard: UnixRootGuard,
    root: PathBuf,
    outside: PathBuf,
    private: PathBuf,
}

fn tree(at: &Path) {
    fs::create_dir_all(at.join("a/sub")).unwrap();
    for file in ["a/file", "a/sub/file"] {
        fs::write(at.join(file), b"body").unwrap();
    }
}

fn places() -> Places {
    let directory = test_fixture_directory();
    let at = |name: &str| directory.path().join(name);
    let (root, outside, private) = (at("Drive"), at("outside"), at("private"));
    tree(&root);
    tree(&outside);
    fs::create_dir(root.join("free")).unwrap();
    ensure_private_staging_directory(&private).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    Places {
        _directory: directory,
        guard,
        root,
        outside,
        private,
    }
}

/// Every name below this folder, with the body of a file or the target of a link.
fn everything(at: &Path) -> BTreeMap<PathBuf, String> {
    let mut all = BTreeMap::new();
    let mut folders = vec![at.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let kind = fs::symlink_metadata(&path).unwrap().file_type();
            let what = if kind.is_symlink() {
                format!("link to {}", fs::read_link(&path).unwrap().display())
            } else if kind.is_dir() {
                folders.push(path.clone());
                "folder".to_string()
            } else {
                String::from_utf8(fs::read(&path).unwrap()).unwrap()
            };
            all.insert(path, what);
        }
    }
    all
}

impl Places {
    fn staged(&self, name: &str) -> PathBuf {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let path = self.private.join(name);
        let mut options = fs::OpenOptions::new();
        let options = options.write(true).create_new(true).mode(0o600);
        options.open(&path).unwrap().write_all(b"new").unwrap();
        path
    }

    /// The old file has the body "body".
    fn replacement(&self, staged: &Path, place: &Path) -> CoreResult<PreparedReplacement> {
        let hash = shellx_drive_desktop_core::hash_reader_bounded(&b"body"[..], 9)?.0;
        let planned = LocalEntry {
            relative_path: place.into(),
            content_hash: Some(hash),
            size_bytes: 4,
            is_directory: false,
            directory_identity: None,
        };
        let guard = &self.guard;
        let ready = guard.prepare_staged_file_replacement(staged, place, &planned)?;
        Ok(ready.expect("the planned file"))
    }

    /// The item goes to another place, and a link to the outer one takes its own.
    fn replace_by_link(&self, item: &str) {
        fs::rename(self.root.join(item), self.root.join("free/aside")).unwrap();
        std::os::unix::fs::symlink(self.outside.join(item), self.root.join(item)).unwrap();
    }
}

type Step = fn(&Places) -> CoreResult<()>;

/// Every step that takes a path in the location.
const STEPS: &[(&str, Step)] = &[
    ("look at a file", |it| {
        it.guard
            .local_regular_entry(Path::new("a/sub/file"))
            .map(drop)
    }),
    ("open a file for the upload", |it| {
        it.guard
            .open_regular_file(Path::new("a/sub/file"))
            .map(drop)
    }),
    ("look at a folder", |it| {
        it.guard
            .local_directory_identity(Path::new("a/sub"))
            .map(drop)
    }),
    ("look at all in a folder", |it| {
        let tree = it
            .guard
            .local_subtree(Path::new("a/sub"), &mut ReadBudget::new(u64::MAX))?;
        // A link is told as what it is, and what it leads to is not listed.
        match tree.issues.first() {
            Some(_) if tree.entries.is_empty() => Err(DesktopError::ChangedDuringSync),
            _ => Ok(()),
        }
    }),
    ("make a folder", |it| {
        it.guard.create_directory(Path::new("a/sub/new"))
    }),
    ("bring a new file", |it| {
        let staged = it.staged("payload");
        let place = Path::new("a/sub/new");
        it.guard.publish_staged_file(&staged, place, false)
    }),
    ("replace a file", |it| {
        let staged = it.staged("payload");
        let ready = it.replacement(&staged, Path::new("a/sub/file"))?;
        ready.publish(&it.guard, || Ok(()))?;
        Ok(())
    }),
    ("bring back a deleted item", |it| {
        let staged = it.staged("payload");
        let place = Path::new("a/sub/new");
        let guard = &it.guard;
        guard.publish_staged_entry_noreplace(&staged, place, false, || Ok(()))
    }),
    ("move a file", |it| {
        let (from, to) = (Path::new("a/sub/file"), Path::new("free/moved"));
        it.guard.move_entry_noreplace(from, to, false, || Ok(()))
    }),
    ("move a folder", |it| {
        let (from, to) = (Path::new("a/sub"), Path::new("free/moved"));
        it.guard.move_entry_noreplace(from, to, true, || Ok(()))
    }),
    ("move something into a folder", |it| {
        fs::write(it.root.join("mine"), b"mine").unwrap();
        let (from, to) = (Path::new("mine"), Path::new("a/sub/moved"));
        let moved = it.guard.move_entry_noreplace(from, to, false, || Ok(()));
        fs::remove_file(it.root.join("mine")).ok();
        moved
    }),
    ("move a file to recovery", |it| {
        let (from, to) = (Path::new("a/sub/file"), it.private.join("kept"));
        it.guard.move_entry_to_recovery(from, &to, false, || Ok(()))
    }),
    ("is this name free", |it| {
        let free = it.guard.name_in_the_way(Path::new("a/sub/new"), None);
        free.map(drop)
    }),
];

/// The item is not there. The rest of the pass goes on.
fn is_about_this_item(error: &DesktopError) -> bool {
    match error {
        DesktopError::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
        error => matches!(error, DesktopError::ChangedDuringSync),
    }
}

#[test]
fn no_step_goes_through_a_link_that_took_the_place_of_a_folder() {
    for (name, step) in STEPS {
        // Without a link each of them works.
        step(&places()).unwrap_or_else(|error| panic!("{name}: {error}"));
        for folder in ["a", "a/sub"] {
            let it = places();
            it.replace_by_link(folder);
            let (here, outside) = (everything(&it.root), everything(&it.outside));
            let error = step(&it).expect_err(name);
            assert_eq!(everything(&it.root), here, "{name}: {error}");
            assert_eq!(everything(&it.outside), outside, "{name}: {error}");
            assert!(is_about_this_item(&error), "{name}, {folder}: {error}");
        }
    }
}

#[test]
fn no_step_takes_a_link_for_the_file_whose_place_it_took() {
    let steps = STEPS.iter().filter(|(name, _)| {
        let on_the_file = ["look at a file", "open a file for the upload"];
        on_the_file.contains(name) || name.contains("a file") && name.contains("move")
    });
    let replace = STEPS.iter().filter(|(name, _)| *name == "replace a file");
    let mut seen = 0;
    for (name, step) in steps.chain(replace) {
        let it = places();
        it.replace_by_link("a/sub/file");
        let (here, outside) = (everything(&it.root), everything(&it.outside));
        let error = step(&it).expect_err(name);
        assert!(is_about_this_item(&error), "{name}: {error}");
        assert_eq!(everything(&it.root), here, "{name}");
        assert_eq!(everything(&it.outside), outside, "{name}");
        seen += 1;
    }
    assert_eq!(seen, 5);
}

/// Neither a new file nor a moved one replaces a link in its place.
#[test]
fn a_link_in_the_place_of_a_new_item_stays() {
    let it = places();
    let place = Path::new("free/new");
    std::os::unix::fs::symlink(it.outside.join("a/file"), it.root.join(place)).unwrap();
    let outside = everything(&it.outside);
    let staged = it.staged("payload");
    let guard = &it.guard;
    guard
        .publish_staged_file(&staged, place, false)
        .unwrap_err();
    guard
        .publish_staged_entry_noreplace(&staged, place, false, || Ok(()))
        .unwrap_err();
    guard
        .move_entry_noreplace(Path::new("a/file"), place, false, || Ok(()))
        .unwrap_err();
    guard.create_directory(place).ok();
    assert!(guard.local_directory_identity(place).is_err());
    assert!(guard.name_in_the_way(place, None).unwrap().is_some());
    assert!(fs::read_link(it.root.join(place)).is_ok());
    assert_eq!(everything(&it.outside), outside);
    assert!(it.root.join("a/file").exists());
}

type LastStep = fn(&Places, &dyn Fn()) -> CoreResult<()>;

/// The steps that rename, with what happens right before that.
const RENAMES: &[(&str, LastStep)] = &[
    ("replace a file", |it, then| {
        let staged = it.staged("payload");
        let place = Path::new("a/sub/file");
        let ready = it.replacement(&staged, place)?;
        let published = ready.publish(&it.guard, || {
            then();
            Ok(())
        })?;
        match published {
            ReplacingPublication::Published => Ok(()),
            ReplacingPublication::NeedsReview { .. } => Err(DesktopError::ChangedDuringSync),
        }
    }),
    ("bring back a deleted item", |it, then| {
        let staged = it.staged("payload");
        let place = Path::new("a/sub/new");
        let guard = &it.guard;
        guard.publish_staged_entry_noreplace(&staged, place, false, || {
            then();
            Ok(())
        })
    }),
    ("move a file out of a folder", |it, then| {
        let (from, to) = (Path::new("a/sub/file"), Path::new("free/moved"));
        it.guard.move_entry_noreplace(from, to, false, || {
            then();
            Ok(())
        })
    }),
    ("move a file into a folder", |it, then| {
        let (from, to) = (Path::new("free/mine"), Path::new("a/sub/moved"));
        it.guard.move_entry_noreplace(from, to, false, || {
            then();
            Ok(())
        })
    }),
    ("move a file to recovery", |it, then| {
        let (from, to) = (Path::new("a/sub/file"), it.private.join("kept"));
        it.guard.move_entry_to_recovery(from, &to, false, || {
            then();
            Ok(())
        })
    }),
];

/// The open folder is no longer in the location, and another one has its path.
/// Neither of them is touched.
#[test]
fn no_rename_goes_into_a_folder_that_was_moved_out_meanwhile() {
    for (name, step) in RENAMES {
        for folder in ["a", "a/sub"] {
            let it = places();
            fs::write(it.root.join("free/mine"), b"mine").unwrap();
            step(&it, &|| {}).unwrap_or_else(|error| panic!("{name}: {error}"));

            let it = places();
            fs::write(it.root.join("free/mine"), b"mine").unwrap();
            let away = it.outside.join("away");
            let after = std::cell::RefCell::new(BTreeMap::new());
            let error = step(&it, &|| {
                fs::rename(it.root.join(folder), &away).unwrap();
                fs::create_dir_all(it.root.join("a/sub")).unwrap();
                fs::write(it.root.join("a/sub/file"), b"body").unwrap();
                *after.borrow_mut() = [everything(&it.root), everything(&it.outside)]
                    .into_iter()
                    .flatten()
                    .collect();
            });
            let error = error.expect_err(name);
            let now = [everything(&it.root), everything(&it.outside)];
            let now = now.into_iter().flatten().collect::<BTreeMap<_, _>>();
            assert_eq!(now, after.into_inner(), "{name}, {folder}: {error}");
            assert!(is_about_this_item(&error), "{name}, {folder}: {error}");
        }
    }
}
