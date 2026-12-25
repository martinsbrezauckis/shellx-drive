//! What a step does on a real Linux or macOS disk: what it copies, what it refuses,
//! and what it leaves behind when it is refused.

use std::{collections::BTreeMap, io::Read, os::unix::fs::MetadataExt};

use chrono::Utc;
use shellx_drive_desktop_core::{
    remote_entry, BaselineEntry, DesktopState, RemoteEntry, RemoteEntryKind, ReviewKind, SyncRun,
};

use super::*;

mod end_of_pass;
mod names;

/// A paired folder of its own.
struct Location {
    folder: tempfile::TempDir,
    pair: SyncPair,
}

impl Location {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let pair = end_of_pass::paired_root(folder.path(), "Drive", "workspace");
        Self { folder, pair }
    }

    fn here(&self) -> HeldLocation<'_> {
        HeldLocation::hold(&self.pair, KnownFiles::default()).unwrap()
    }

    fn at(&self, path: &str) -> PathBuf {
        self.pair.local_root.join(path)
    }

    fn planned(&self, path: &str) -> LocalEntry {
        self.here().file(Path::new(path)).unwrap()
    }

    /// Private folders of the app beside the location that still hold something.
    fn left_beside(&self) -> Vec<PathBuf> {
        let folders = |path: &Path| {
            let entries = fs::read_dir(path).unwrap().map(|entry| entry.unwrap());
            let folders = entries.filter(|entry| entry.file_type().unwrap().is_dir());
            folders.map(|entry| entry.path()).collect::<Vec<_>>()
        };
        let mut beside = folders(self.folder.path());
        beside.retain(|path| *path != self.pair.local_root);
        beside.iter().flat_map(|area| folders(area)).collect()
    }

    fn assert_nothing_beside(&self) {
        let left = self.left_beside();
        assert!(left.is_empty(), "{left:?}");
    }
}

fn exact(planned: &LocalEntry) -> DownloadPrecondition {
    DownloadPrecondition::ExactLocal {
        content_hash: planned.content_hash.clone(),
        size_bytes: planned.size_bytes,
        is_directory: false,
    }
}

#[test]
fn what_is_sent_is_a_private_copy_of_the_planned_file() {
    let it = Location::new();
    fs::write(it.at("notes.txt"), "source bytes").unwrap();
    let before = fs::metadata(it.at("notes.txt")).unwrap().ino();
    let planned = it.planned("notes.txt");
    let here = it.here();
    let mut sent = here.copy_to_send(Path::new("notes.txt"), &planned).unwrap();
    // The same file is written over while its copy is sent.
    fs::write(it.at("notes.txt"), "changed data").unwrap();
    assert_eq!(fs::metadata(it.at("notes.txt")).unwrap().ino(), before);
    let mut text = String::new();
    sent.file.read_to_string(&mut text).unwrap();
    assert_eq!((text.as_str(), sent.size_bytes), ("source bytes", 12));
    sent.area.remove_batch(&sent.batch).unwrap();

    let changed = here.copy_to_send(Path::new("notes.txt"), &planned);
    assert!(matches!(changed, Err(DesktopError::ChangedDuringSync)));
    it.assert_nothing_beside();
}

/// “k” was renamed here after the plan was made. Nothing makes a second folder under
/// the old name.
#[test]
fn nothing_goes_into_a_folder_that_was_renamed_meanwhile() {
    let it = Location::new();
    fs::create_dir(it.at("k here")).unwrap();
    let here = it.here();
    here.make_folder(Path::new("k/sub")).unwrap_err();
    let absent = DownloadPrecondition::Absent;
    assert!(here.receive(Path::new("k/file"), &absent, 4).is_err());
    assert!(!it.at("k").exists());
    it.assert_nothing_beside();
}

fn arrive(here: &HeldLocation<'_>, place: &str, planned: &DownloadPrecondition) -> FromDrive {
    let mut file = here.receive(Path::new(place), planned, 10).unwrap();
    file.write(b"from ").unwrap();
    file.write(b"Drive").unwrap();
    let hash = hash_reader_bounded(b"from Drive".as_slice(), 10).unwrap().0;
    assert_eq!(file.complete().unwrap(), hash);
    file.prepare().unwrap();
    file
}

#[test]
fn a_file_from_drive_takes_only_the_place_it_was_planned_for() {
    let it = Location::new();
    let here = it.here();
    let absent = DownloadPrecondition::Absent;
    let new = arrive(&here, "new", &absent);
    assert_eq!(new.publish(|| here.require_location()).unwrap(), None);
    assert_eq!(fs::read(it.at("new")).unwrap(), b"from Drive");

    // Somebody was faster, for a new file and for a replaced one.
    let late = arrive(&here, "late", &absent);
    fs::write(it.at("late"), "of the person").unwrap();
    let late = late.publish(|| Ok(()));
    assert!(matches!(late, Err(DesktopError::ChangedDuringSync)));
    let edited = arrive(&here, "new", &exact(&it.planned("new")));
    fs::write(it.at("new"), "of the person").unwrap();
    let edited = edited.publish(|| Ok(()));
    assert!(matches!(edited, Err(DesktopError::ChangedDuringSync)));
    for file in ["late", "new"] {
        assert_eq!(fs::read(it.at(file)).unwrap(), b"of the person");
    }

    let refused = arrive(&here, "new", &exact(&it.planned("new")));
    let refused = refused.publish(|| Err(DesktopError::ChangedDuringSync));
    assert!(matches!(refused, Err(DesktopError::ChangedDuringSync)));
    assert_eq!(fs::read(it.at("new")).unwrap(), b"of the person");
    let done = arrive(&here, "new", &exact(&it.planned("new")));
    assert_eq!(done.publish(|| Ok(())).unwrap(), None);
    assert_eq!(fs::read(it.at("new")).unwrap(), b"from Drive");
    it.assert_nothing_beside();
}

#[test]
fn an_item_is_built_beside_the_location_and_appears_complete() {
    let it = Location::new();
    let here = it.here();
    let build = || {
        let mut build = here.build(4).unwrap();
        build.make_folder(Path::new("")).unwrap();
        build.make_folder(Path::new("inside")).unwrap();
        let mut file = build.begin_file(Path::new("inside/file"), 4).unwrap();
        file.write(b"back").unwrap();
        file.complete().unwrap();
        assert!(!it.at("folder/inside").exists());
        build
    };
    let refused = build().publish(Path::new("folder"), true, || {
        Err(DesktopError::ChangedDuringSync)
    });
    refused.unwrap_err();
    assert!(!it.at("folder").exists());
    fs::write(it.at("folder"), "of the person").unwrap();
    let taken = build().publish(Path::new("folder"), true, || Ok(()));
    taken.unwrap_err();
    assert_eq!(fs::read(it.at("folder")).unwrap(), b"of the person");
    fs::remove_file(it.at("folder")).unwrap();
    let done = build().publish(Path::new("folder"), true, || Ok(()));
    done.unwrap();
    assert_eq!(fs::read(it.at("folder/inside/file")).unwrap(), b"back");
    it.assert_nothing_beside();
}

/// Every refused click would leave an empty folder beside the location otherwise.
#[test]
fn a_refused_move_to_recovery_leaves_nothing_beside_the_location() {
    let it = Location::new();
    fs::create_dir_all(it.at("a/b")).unwrap();
    fs::write(it.at("a/b/file"), "of the person").unwrap();
    let item = ReviewItem {
        id: "remote-deletion:file".to_string(),
        kind: ReviewKind::RemoteDeletion,
        relative_path: "a/b/file".into(),
        descendant_count: 0,
        is_directory: false,
        summary: String::new(),
        actions: Vec::new(),
    };
    let here = it.here();
    let refused = here.move_to_recovery(&item, || Err(DesktopError::ChangedDuringSync));
    refused.unwrap_err();
    assert!(it.at("a/b/file").exists());
    it.assert_nothing_beside();
    here.move_to_recovery(&item, || Ok(())).unwrap();
    assert!(!it.at("a/b/file").exists());
    let kept = it.left_beside();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        fs::read(kept[0].join("a/b/file")).unwrap(),
        b"of the person"
    );
}

/// Nothing on the disk tells that a file has changed, so the plan is wrong. The step
/// reads the file and is not done, and what it has found is known from then on. If not,
/// the next pass would plan the same step again.
#[cfg(target_os = "linux")]
#[test]
fn what_a_step_finds_in_a_file_is_known_from_then_on() {
    type Step = fn(&HeldLocation<'_>, &LocalEntry);
    let steps: [Step; 3] = [
        |here, planned| assert_ne!(here.file(Path::new("file")).unwrap(), *planned),
        |here, planned| {
            let refused = here.copy_to_send(Path::new("file"), planned);
            assert!(matches!(refused, Err(DesktopError::ChangedDuringSync)));
        },
        |here, planned| {
            let place = Path::new("file");
            let mut arrival = here.receive(place, &exact(planned), 1).unwrap();
            arrival.write(b"d").unwrap();
            arrival.complete().unwrap();
            let refused = arrival.prepare();
            assert!(matches!(refused, Err(DesktopError::ChangedDuringSync)));
            arrival.give_up();
        },
    ];
    for step in steps {
        let it = Location::new();
        fs::write(it.at("file"), "of the person").unwrap();
        let known = KnownFiles::default();
        known.count_without_rest();
        let here = HeldLocation::hold(&it.pair, known).unwrap();
        let look = || {
            let mut reads = ReadBudget::new(100);
            reads.begin_pass(here.known_files());
            let found = here.everything(&mut reads, || Ok(())).unwrap();
            found.entries.into_iter().next().unwrap()
        };
        let letter = super::super::story_tests::known_files::FirstLetter::of(&it.at("file"));
        letter.write(b'1');
        let planned = look();
        letter.write(b'2');
        assert_eq!(look(), planned, "the trick does not work any more");
        step(&here, &planned);
        assert_eq!(look(), it.planned("file"));
        assert_ne!(look(), planned);
    }
}
