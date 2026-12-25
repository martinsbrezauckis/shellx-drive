//! What a step does on a real NTFS disk: what it holds, what it refuses, and what it
//! says when another program is in the way.

use std::{
    collections::BTreeMap,
    os::windows::{fs::symlink_file, io::AsRawHandle},
    process::Command,
};

use shellx_drive_desktop_core::{
    BaselineEntry, KnownFiles, LocalIssueKind, RemoteEntry, RemoteEntryKind, ReviewKind,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES,
};

use super::*;

pub(in crate::application::windows) const EVERYTHING: u32 =
    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// A paired folder of its own.
pub(in crate::application::windows) struct Location {
    folder: tempfile::TempDir,
    pub(in crate::application::windows) pair: SyncPair,
    pub(in crate::application::windows) state: DesktopState,
}

impl Location {
    pub(in crate::application::windows) fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("Drive");
        fs::create_dir(&root).unwrap();
        let chain = pair_root_identity::open_identity_chain(&root).unwrap();
        let pair = SyncPair {
            server_url: "https://drive.example.test".to_string(),
            account_email: "owner@example.test".to_string(),
            workspace_id: "workspace".to_string(),
            workspace_name: "Workspace".to_string(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: root.clone(),
            local_root_identity: chain.identities.last().cloned(),
        };
        pair_marker::write_or_recognize(&root, &PairMarker::from(&pair)).unwrap();
        let mut state = DesktopState::default();
        state.configure_pair(pair.clone()).unwrap();
        Self {
            folder,
            pair,
            state,
        }
    }

    pub(in crate::application::windows) fn here(&self) -> HeldLocation<'_> {
        HeldLocation::hold(&self.state, &self.pair, KnownFiles::default()).unwrap()
    }

    pub(in crate::application::windows) fn at(&self, path: &str) -> PathBuf {
        self.pair.local_root.join(path)
    }

    pub(in crate::application::windows) fn beside(&self, path: &str) -> PathBuf {
        self.folder.path().join(path)
    }

    /// A file with this text, and every folder above it.
    pub(in crate::application::windows) fn write(&self, path: &str, text: &str) {
        fs::create_dir_all(self.at(path).parent().unwrap()).unwrap();
        fs::write(self.at(path), text).unwrap();
    }

    pub(in crate::application::windows) fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap()
    }

    pub(in crate::application::windows) fn planned(&self, path: &str) -> DownloadPrecondition {
        DownloadPrecondition::observed(self.here().file(Path::new(path)).ok().as_ref())
    }

    /// Everything beside the folder of the location that is no empty private folder.
    pub(in crate::application::windows) fn left_beside(&self) -> Vec<PathBuf> {
        let areas = fs::read_dir(self.folder.path()).unwrap();
        let areas = areas.map(|entry| entry.unwrap().path());
        let areas = areas.filter(|path| *path != self.pair.local_root && path.is_dir());
        let inside = areas.flat_map(|area| fs::read_dir(area).unwrap());
        let inside = inside.map(|entry| entry.unwrap().path());
        inside.filter(|path| path.is_dir()).collect()
    }
}

pub(in crate::application::windows) fn hold(path: &Path, others_may: u32) -> fs::File {
    let mut open = fs::OpenOptions::new();
    open.read(true).share_mode(others_may);
    open.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    open.open(path).unwrap()
}

/// Windows lets everybody make a junction to a folder, but only some accounts a link to
/// a file. On a network drive there is neither. Returns false where it cannot be made.
pub(in crate::application::windows) fn link(target: &Path, at: &Path) -> bool {
    if target.is_dir() {
        let made = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .args([at, target])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&made.stderr).into_owned();
        let elsewhere = text.contains("Local NTFS volumes are required");
        assert!(made.status.success() || elsewhere, "{made:?}");
        if elsewhere {
            eprintln!("NOT TESTED: a junction on a network drive");
        }
        return !elsewhere;
    }
    match symlink_file(target, at) {
        Ok(()) => true,
        Err(error) if matches!(error.raw_os_error(), Some(5 | 1314)) => {
            eprintln!("NOT TESTED: this account may not make a link to a file");
            false
        }
        Err(error) => panic!("{error}"),
    }
}

fn is_open(error: &DesktopError, path: &str) -> bool {
    matches!(error, DesktopError::InUse(open) if open == Path::new(path))
}

fn move_item(here: &HeldLocation<'_>, from: &str, to: &str) -> CoreResult<()> {
    here.move_item(Path::new(from), Path::new(to), false, || Ok(()))
}

/// Before each change the marker is looked at once more. The folder itself is held.
#[test]
fn a_held_location_whose_marker_has_gone_is_no_location() {
    let it = Location::new();
    let here = it.here();
    here.require_location().unwrap();
    assert!(fs::rename(&it.pair.local_root, it.beside("elsewhere")).is_err());
    fs::remove_file(it.at(pair_marker::MARKER_FILE)).unwrap();
    assert!(here.require_location().is_err());
}

#[test]
fn what_is_sent_is_a_private_copy_of_the_planned_file() {
    let it = Location::new();
    it.write("report.txt", "synced");
    let here = it.here();
    let planned = here.file(Path::new("report.txt")).unwrap();
    let copy = here
        .copy_to_send(Path::new("report.txt"), &planned)
        .unwrap();
    // The person goes on writing.
    it.write("report.txt", "edited");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut &copy.file, &mut text).unwrap();
    assert_eq!((text.as_str(), copy.size_bytes), ("synced", 6));
    drop(copy.file);
    copy.area.remove_batch(&copy.batch).unwrap();
    let refused = here.copy_to_send(Path::new("report.txt"), &planned);
    let refused = refused.err().unwrap();
    assert!(matches!(refused, DesktopError::ChangedDuringSync));
    assert_eq!(it.left_beside(), [] as [PathBuf; 0]);
}

#[test]
fn a_file_that_a_program_has_open_for_writing_is_sent_when_it_is_closed() {
    let it = Location::new();
    it.write("report.txt", "synced");
    let here = it.here();
    let path = Path::new("report.txt");
    let planned = here.file(path).unwrap();
    let mut open = fs::OpenOptions::new();
    let writer = open.append(true).share_mode(EVERYTHING);
    let writer = writer.open(it.at("report.txt")).unwrap();
    // It can be read, so the plan knows it as it is now.
    assert_eq!(here.file(path).unwrap(), planned);
    let refused = here.copy_to_send(path, &planned).err().unwrap();
    assert!(is_open(&refused, "report.txt"), "{refused}");
    drop(writer);
    here.copy_to_send(path, &planned).unwrap();
}

#[test]
fn a_second_name_or_a_link_is_neither_read_nor_sent_nor_replaced_nor_moved() {
    let it = Location::new();
    fs::write(it.beside("outside"), "secret").unwrap();
    fs::hard_link(it.beside("outside"), it.at("second name")).unwrap();
    let mut names = vec!["second name"];
    if link(&it.beside("outside"), &it.at("link")) {
        names.push("link");
    }
    let here = it.here();
    for name in names {
        let path = Path::new(name);
        let refused = [
            here.file(path).err(),
            here.copy_to_send(path, &LocalEntry::directory(path, any_identity()))
                .err(),
            replacement::FrozenFile::open(&it.pair.local_root, path).err(),
            move_item(&here, name, "moved").err(),
        ];
        for refused in refused {
            let refused = refused.expect(name);
            let named = matches!(&refused, DesktopError::UnsafeLink(item) if item == path);
            assert!(named, "{refused}");
        }
    }
    assert_eq!(fs::read(it.beside("outside")).unwrap(), b"secret");
}

fn any_identity() -> WindowsDirectoryIdentity {
    WindowsDirectoryIdentity::windows(1, [1; 16])
}

/// Between the plan and the step the folder around an item becomes a link.
#[test]
fn nothing_is_done_through_a_link_in_the_place_of_a_folder() {
    let it = Location::new();
    fs::create_dir(it.beside("outside")).unwrap();
    fs::write(it.beside("outside").join("file"), "secret").unwrap();
    fs::create_dir(it.beside("outside").join("folder")).unwrap();
    it.write("mine", "mine");
    if !link(&it.beside("outside"), &it.at("k")) {
        return;
    }
    let here = it.here();
    let (file, new) = (Path::new("k/file"), Path::new("k/new"));
    let refused = [
        here.file(file).err(),
        here.copy_to_send(file, &here.file(Path::new("mine")).unwrap())
            .err(),
        here.everything_in(Path::new("k/folder"), &mut ReadBudget::new(u64::MAX))
            .err(),
        here.folder_identity(Path::new("k/folder")).err(),
        here.make_folder(new).err(),
        here.name_in_the_way(new, None).err(),
        here.receive(new, &DownloadPrecondition::Absent, 1).err(),
        move_item(&here, "k/file", "moved").err(),
        move_item(&here, "mine", "k/new").err(),
    ];
    for (step, refused) in refused.into_iter().enumerate() {
        let refused = refused.unwrap_or_else(|| panic!("step {step} followed the link"));
        assert!(
            matches!(refused, DesktopError::UnsafeLink(_)),
            "{step}: {refused}"
        );
    }
    let outside = fs::read_dir(it.beside("outside")).unwrap();
    assert_eq!(outside.count(), 2);
    assert_eq!(it.read("mine"), "mine");
}

/// Nobody can exchange a folder around the item between the check and the rename.
#[test]
fn the_folders_of_a_step_stay_where_they_are_until_it_is_done() {
    let it = Location::new();
    it.write("from/sub/file", "text");
    fs::create_dir_all(it.at("to/sub")).unwrap();
    let nobody_renames = |paths: &[&str]| {
        for path in paths {
            let renamed = fs::rename(it.at(path), it.at("elsewhere"));
            assert!(renamed.is_err(), "{path}");
        }
    };
    let here = it.here();
    let (from, to) = (Path::new("from/sub/file"), Path::new("to/sub/file"));
    here.move_item(from, to, false, || {
        nobody_renames(&["from/sub/file", "from/sub", "from", "to/sub", "to"]);
        Ok(())
    })
    .unwrap();
    let mut new = here
        .receive(Path::new("to/sub/new"), &DownloadPrecondition::Absent, 3)
        .unwrap();
    new.write(b"new").unwrap();
    new.publish(|| {
        nobody_renames(&["to/sub", "to"]);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        (it.read("to/sub/file"), it.read("to/sub/new")),
        ("text".into(), "new".into())
    );
}

#[test]
fn nothing_takes_the_place_of_another_item() {
    let it = Location::new();
    it.write("mine", "mine");
    it.write("folder/inside", "inside");
    it.write("taken", "taken");
    let here = it.here();
    for from in ["mine", "folder"] {
        for to in ["taken", "TAKEN"] {
            let refused = move_item(&here, from, to).unwrap_err();
            assert!(
                matches!(&refused, DesktopError::Io(error) if error.kind() == std::io::ErrorKind::AlreadyExists),
                "{refused}"
            );
        }
    }
    let mut new = here
        .receive(Path::new("Taken"), &DownloadPrecondition::Absent, 3)
        .unwrap();
    new.write(b"new").unwrap();
    assert!(new.publish(|| Ok(())).is_err());
    let taken = here.name_in_the_way(Path::new("TAKEN"), None).unwrap();
    assert_eq!(taken.as_deref(), Some(Path::new("taken")));
    assert_eq!(
        (it.read("mine"), it.read("taken")),
        ("mine".into(), "taken".into())
    );
    assert_eq!(it.left_beside(), [] as [PathBuf; 0]);
}

/// It is one item, and Windows finds it under both names.
#[test]
fn a_name_can_change_only_its_capital_letters() {
    let it = Location::new();
    it.write("Report/one", "one");
    it.write("file.txt", "file");
    let here = it.here();
    for (from, to) in [("Report", "REPORT"), ("file.txt", "File.TXT")] {
        let taken = here.name_in_the_way(Path::new(to), Some(Path::new(from)));
        assert_eq!(taken.unwrap(), None);
        move_item(&here, from, to).unwrap();
    }
    let names = fs::read_dir(&it.pair.local_root).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names = names
        .filter(|name| !name.starts_with('.'))
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["File.TXT", "REPORT"]);
}

#[test]
fn an_item_goes_only_into_a_folder_that_is_there() {
    let it = Location::new();
    it.write("mine", "mine");
    let here = it.here();
    let new = Path::new("gone/new");
    for refused in [
        move_item(&here, "mine", "gone/new").err(),
        here.make_folder(new).err(),
        here.receive(new, &DownloadPrecondition::Absent, 1).err(),
    ] {
        let refused = refused.unwrap();
        assert!(
            matches!(&refused, DesktopError::Io(error) if error.kind() == std::io::ErrorKind::NotFound),
            "{refused}"
        );
    }
    assert!(!it.at("gone").exists());
}

/// Windows answers "access denied" to all of these, whatever the program permits.
#[test]
fn a_folder_with_something_open_in_it_stays_and_the_open_item_is_named() {
    let it = Location::new();
    it.write("folder/sub/open", "text");
    it.write("folder/other", "text");
    let here = it.here();
    for others_may in [
        0,
        FILE_SHARE_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        EVERYTHING,
    ] {
        for name in ["folder/sub/open", "folder/sub"] {
            let open = hold(&it.at(name), others_may);
            let refused = move_item(&here, "folder", "moved").unwrap_err();
            assert!(is_open(&refused, name), "{name} {others_may}: {refused}");
            drop(open);
        }
    }
    for others_may in [0, FILE_SHARE_READ, FILE_SHARE_READ | FILE_SHARE_WRITE] {
        for name in ["folder", "folder/other"] {
            let open = hold(&it.at(name), others_may);
            let refused = move_item(&here, name, "moved").unwrap_err();
            assert!(is_open(&refused, name), "{name} {others_may}: {refused}");
            drop(open);
        }
    }
    move_item(&here, "folder", "moved").unwrap();
    assert_eq!(it.read("moved/sub/open"), "text");
}

/// As a terminal does.
#[test]
fn a_folder_that_a_program_works_in_stays_and_is_named() {
    let it = Location::new();
    fs::create_dir_all(it.at("folder/sub")).unwrap();
    let mut command = Command::new("ping.exe");
    command.args(["-n", "60", "127.0.0.1"]);
    command.current_dir(it.at("folder/sub"));
    let quiet = command.stdout(std::process::Stdio::null());
    let mut running = quiet.spawn().unwrap();
    let here = it.here();
    let refused = move_item(&here, "folder", "moved").unwrap_err();
    running.kill().unwrap();
    running.wait().unwrap();
    assert!(is_open(&refused, "folder/sub"), "{refused}");
    move_item(&here, "folder", "moved").unwrap();
}

/// The name of a file that was deleted while it is open stays until it is closed, and
/// Windows says "access denied" to everybody else.
#[test]
fn a_deleted_file_that_is_still_open_asks_nobody_for_rights() {
    use windows_sys::Win32::Storage::FileSystem::DELETE;
    let it = Location::new();
    it.write("gone", "text");
    it.write("other", "text");
    let mut open = fs::OpenOptions::new();
    let deleting = open.access_mode(DELETE).share_mode(EVERYTHING);
    let deleting = deleting.open(it.at("gone")).unwrap();
    let _reader = hold(&it.at("gone"), EVERYTHING);
    handle_relative_file::delete_open_file(&deleting).unwrap();
    drop(deleting);
    let mut reads = ReadBudget::new(1_000);
    let found = it.here().everything(&mut reads, || Ok(())).unwrap();
    let kinds = found.issues.iter().map(|issue| issue.kind);
    assert_eq!(kinds.collect::<Vec<_>>(), [LocalIssueKind::Open]);
    assert_eq!(found.entries.len(), 1);
}

/// The test file of the makers of virus scanners is harmless, and every scanner blocks
/// it. It is backwards here, or the scanner would block this source as well.
#[test]
fn a_file_that_a_virus_scanner_blocks_does_not_stop_the_location() {
    let it = Location::new();
    it.write("other", "text");
    let backwards = r"*H+H$!ELIF-TSET-SURIVITNA-DRADNATS-RACIE$}7)CC7)^P(45XZP\4[PA@%P!O5X";
    let text = backwards.chars().rev().collect::<String>();
    fs::write(it.at("blocked"), text).unwrap();
    let blocked = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        let read = fs::read(it.at("blocked"));
        read.is_err_and(|error| error.raw_os_error() == Some(225))
    });
    if !blocked {
        eprintln!("NOT TESTED: no virus scanner here");
        return;
    }
    let mut reads = ReadBudget::new(1_000);
    let found = it.here().everything(&mut reads, || Ok(())).unwrap();
    let issues = found.issues.iter().map(|issue| (&issue.path, issue.kind));
    let expected = (&PathBuf::from("blocked"), LocalIssueKind::Blocked);
    assert_eq!(issues.collect::<Vec<_>>(), [expected]);
    assert_eq!(found.entries.len(), 1);
}

#[test]
fn a_folder_that_holds_an_open_file_is_listed_with_that_reason() {
    let it = Location::new();
    it.write("folder/open", "text");
    it.write("folder/other", "text");
    let _open = hold(&it.at("folder/open"), 0);
    let found = it
        .here()
        .everything_in(Path::new("folder"), &mut ReadBudget::new(u64::MAX))
        .unwrap();
    let issues = found.issues.iter().map(|issue| (&*issue.path, issue.kind));
    let open = Path::new("folder").join("open");
    assert_eq!(
        issues.collect::<Vec<_>>(),
        [(open.as_path(), LocalIssueKind::Open)]
    );
    assert_eq!(found.entries.len(), 2);
}

#[test]
fn an_item_is_built_beside_the_location_and_appears_complete() {
    let it = Location::new();
    let here = it.here();
    let build = |text: &[u8]| {
        let mut build = here.build(10).unwrap();
        build.make_folder(Path::new("")).unwrap();
        build.make_folder(Path::new("sub")).unwrap();
        let mut file = build.begin_file(Path::new("sub/file"), 4).unwrap();
        file.write(text).unwrap();
        file.complete().unwrap();
        build
    };
    let place = Path::new("folder");
    let first = build(b"text");
    assert!(!it.at("folder").exists());
    first.publish(place, true, || Ok(())).unwrap();
    assert_eq!(it.read("folder/sub/file"), "text");
    assert!(build(b"more").publish(place, true, || Ok(())).is_err());
    assert_eq!(it.read("folder/sub/file"), "text");
    let refused = build(b"more").publish(Path::new("other"), true, || {
        Err(DesktopError::ChangedDuringSync)
    });
    assert!(refused.is_err() && !it.at("other").exists());

    let mut build = here.build(4).unwrap();
    let mut file = build.begin_file(Path::new(""), 4).unwrap();
    file.write(b"file").unwrap();
    drop(file);
    build.publish(Path::new("file"), false, || Ok(())).unwrap();
    assert_eq!(it.read("file"), "file");
    assert_eq!(it.left_beside(), [] as [PathBuf; 0]);
}

fn question(path: &str) -> ReviewItem {
    ReviewItem {
        id: format!("RemoteDeletion:{path}"),
        kind: ReviewKind::RemoteDeletion,
        relative_path: path.into(),
        descendant_count: 0,
        is_directory: true,
        summary: String::new(),
        actions: Vec::new(),
    }
}

#[test]
fn what_a_person_takes_out_is_found_beside_the_location() {
    let it = Location::new();
    it.write("a/folder/file", "first");
    let here = it.here();
    let item = question("a/folder");
    // A link of an earlier answer lies there, and is no reason to refuse this one.
    here.move_to_recovery(&item, || Ok(())).unwrap();
    let [first] = &it.left_beside()[..] else {
        panic!("one place");
    };
    let file = first.join("a").join("folder").join("file");
    assert_eq!(fs::read_to_string(&file).unwrap(), "first");
    link(&it.pair.local_root, &first.join("link"));

    it.write("a/folder/file", "second");
    let refused = here.move_to_recovery(&item, || Err(DesktopError::ChangedDuringSync));
    assert!(refused.is_err());
    let open = hold(&it.at("a/folder/file"), EVERYTHING);
    let refused = here.move_to_recovery(&item, || Ok(())).unwrap_err();
    assert_eq!(
        refused.for_person(),
        format!(
            "\u{201c}{}\u{201d} is open in another program. Close it there, then try again.",
            Path::new("a/folder").join("file").display()
        )
    );
    drop(open);
    assert_eq!(it.read("a/folder/file"), "second");
    assert_eq!(
        it.left_beside().len(),
        1,
        "an empty folder for each refusal"
    );
    here.move_to_recovery(&item, || Ok(())).unwrap();
    assert!(!it.at("a/folder").exists() && it.at("a").exists());
}

#[test]
fn recovery_refuses_a_folder_that_others_may_read() {
    let it = Location::new();
    it.write("folder/file", "text");
    fs::create_dir(it.beside(".shellx-drive-recovery")).unwrap();
    assert!(it
        .here()
        .move_to_recovery(&question("folder"), || Ok(()))
        .is_err());
    assert_eq!(it.read("folder/file"), "text");
}

/// The whole folder goes, with a link in it that is not followed, and comes back when
/// the app could not save that.
#[test]
fn the_folder_of_a_location_goes_as_a_whole_and_can_come_back() {
    let it = Location::new();
    it.write("folder/file", "text");
    fs::create_dir(it.beside("outside")).unwrap();
    fs::write(it.beside("outside").join("secret"), "secret").unwrap();
    link(&it.beside("outside"), &it.at("link"));
    let open = hold(&it.at("folder/file"), EVERYTHING);
    let refused = recovery::move_retained_root(&it.pair).unwrap_err();
    assert!(matches!(&refused, DesktopError::InUse(path) if path.ends_with("file")));
    drop(open);
    let place = recovery::move_retained_root(&it.pair).unwrap();
    assert!(!it.pair.local_root.exists());
    assert!(place.join("folder").join("file").exists());
    recovery::rollback_retained_root(&it.pair, &place).unwrap();
    assert_eq!(it.read("folder/file"), "text");
    assert_eq!(
        fs::read(it.beside("outside").join("secret")).unwrap(),
        b"secret"
    );

    pair_marker::remove(&it.pair.local_root, &PairMarker::from(&it.pair)).unwrap();
    assert!(recovery::move_retained_root(&it.pair).is_err());
    assert_eq!(it.read("folder/file"), "text");
}

/// Make a junction of an empty folder that others may have open, as `mklink` does with a
/// new one.
fn turn_into_a_junction(folder: &Path, target: &Path) {
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let name = format!("\\??\\{}", target.display());
    let name = name.encode_utf16().collect::<Vec<_>>();
    let length = 2 * name.len() as u16;
    // Where the two names are: the target, and one to show, which is empty.
    let mut data = [0, length, length + 2, 0].map(u16::to_le_bytes).concat();
    data.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
    data.extend([0; 4]);
    let mut buffer = IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes().to_vec();
    buffer.extend((data.len() as u32).to_le_bytes());
    buffer.extend(data);
    let mut open = fs::OpenOptions::new();
    open.access_mode(FILE_WRITE_ATTRIBUTES)
        .share_mode(EVERYTHING);
    open.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    let folder = open.open(folder).unwrap();
    let (none, mut returned) = (std::ptr::null_mut(), 0);
    let done = unsafe {
        DeviceIoControl(
            folder.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            none,
            0,
            &mut returned,
            none.cast(),
        )
    };
    assert!(done != 0, "{}", std::io::Error::last_os_error());
}

/// An empty folder can become a junction while it is held.
#[test]
fn nothing_is_made_behind_a_junction() {
    let it = Location::new();
    fs::create_dir(it.at("empty")).unwrap();
    let outside = it.beside("outside");
    fs::create_dir(&outside).unwrap();
    if !link(&outside, &it.beside("junctions work here")) {
        return;
    }
    let made = create_directory_after(&it.pair.local_root, Path::new("empty/new"), || {
        turn_into_a_junction(&it.at("empty"), &outside);
    });
    assert!(fs::read_dir(it.at("empty")).is_ok(), "no junction");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert!(made.is_err());
}

/// Somebody has put another folder in its place, and the marker of the location in it.
#[test]
fn another_folder_with_the_marker_is_not_taken_for_the_location() {
    let it = Location::new();
    let root = &it.pair.local_root;
    fs::rename(root, it.beside("was here")).unwrap();
    fs::create_dir(root).unwrap();
    let marker = |folder: &Path| folder.join(pair_marker::MARKER_FILE);
    fs::copy(marker(&it.beside("was here")), marker(root)).unwrap();
    it.write("somebody's", "text");
    let refused = recovery::move_retained_root(&it.pair);
    assert!(
        matches!(refused, Err(DesktopError::UnsafePath(_))),
        "{refused:?}"
    );
    assert_eq!(it.read("somebody's"), "text");
    assert_eq!(it.left_beside(), [] as [PathBuf; 0]);
}

/// A folder keeps its identity when it is renamed. A copy, or a new one with its
/// name, has another one, and is not the folder of the plan.
#[test]
fn the_identity_of_a_folder_goes_along_with_it() {
    let it = Location::new();
    fs::create_dir(it.at("Projects")).unwrap();
    let here = it.here();
    let identity = |name: &str| here.folder_identity(Path::new(name)).unwrap();
    let original = identity("Projects");
    move_item(&here, "Projects", "Renamed").unwrap();
    assert_eq!(identity("Renamed"), original);
    fs::create_dir(it.at("Copy")).unwrap();
    assert_ne!(identity("Copy"), original);
    fs::remove_dir(it.at("Renamed")).unwrap();
    fs::create_dir(it.at("Renamed")).unwrap();
    assert_ne!(identity("Renamed"), original);
}

/// A pass over a folder that is as it is on the disk, with these rows in Drive.
fn end_pass(
    it: &Location,
    planned: &[RemoteEntry],
    current: &[RemoteEntry],
    known: &BTreeMap<String, BaselineEntry>,
) -> (bool, BTreeMap<String, BaselineEntry>) {
    let coordinator = shellx_drive_desktop_core::MirrorCoordinator::new(DesktopState {
        baseline: known.clone(),
        ..it.state.clone()
    });
    let mut reads = ReadBudget::new(1_000_000);
    let local = it.here().everything(&mut reads, || Ok(())).unwrap();
    let mut run = coordinator.begin_run().unwrap();
    let complete = run.finish_pass(planned, current, &local, Utc::now());
    let complete = complete.expect("a change during a pass is no failure");
    assert!(run.state().reviews.is_empty() && run.state().last_error.is_none());
    (complete, run.state().baseline.clone())
}

fn folder_in_drive(name: &str, revision: i64) -> [RemoteEntry; 1] {
    [RemoteEntry {
        id: "folder".to_string(),
        parent_id: None,
        name: name.to_string(),
        kind: RemoteEntryKind::Folder,
        revision,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }]
}

#[test]
fn the_end_of_a_pass_knows_a_folder_by_its_identity() {
    let it = Location::new();
    fs::create_dir(it.at("P")).unwrap();
    let identity = it.here().folder_identity(Path::new("P")).unwrap();
    let listing = folder_in_drive("P", 1);
    let (complete, known) = end_pass(&it, &listing, &listing, &BTreeMap::new());
    assert!(complete);
    assert_eq!(known["folder"].directory_identity, Some(identity.clone()));

    // Another folder has its name now. The next plan asks about it.
    fs::rename(it.at("P"), it.at("Q")).unwrap();
    fs::create_dir(it.at("P")).unwrap();
    let (complete, same) = end_pass(&it, &listing, &listing, &known);
    assert!(!complete);
    assert_eq!(same, known);
    fs::remove_dir(it.at("P")).unwrap();

    // The pass has moved it from P to Q, as planned, and Drive moves it to R, a name
    // that is taken here.
    it.write("R", "different local item");
    let (planned, current) = (folder_in_drive("Q", 2), folder_in_drive("R", 3));
    let (complete, moved) = end_pass(&it, &planned, &current, &known);
    assert!(!complete);
    assert_eq!(moved["folder"].relative_path, Path::new("Q"));
    assert_eq!(moved["folder"].revision, 2);
    assert_eq!(moved["folder"].directory_identity, Some(identity));
    assert!(it.at("Q").is_dir());
    assert_eq!(it.read("R"), "different local item");
}

/// Write into a file through memory, and let go of it. The times of the file stay as they
/// are, and the number in the journal too until Windows writes it to the disk.
fn write_without_a_trace(path: &Path, text: &str) {
    use std::{ffi::c_void, os::windows::io::AsRawHandle, ptr::null_mut};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            rights: *mut c_void,
            protect: u32,
            size_high: u32,
            size_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            mapping: *mut c_void,
            access: u32,
            from_high: u32,
            from_low: u32,
            size: usize,
        ) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn UnmapViewOfFile(at: *mut u8) -> i32;
    }
    const PAGE_READWRITE: u32 = 4;
    const FILE_MAP_WRITE: u32 = 2;
    assert_eq!(fs::metadata(path).unwrap().len(), text.len() as u64);
    let mut file = fs::OpenOptions::new();
    let file = file.read(true).write(true).open(path).unwrap();
    let (handle, none) = (file.as_raw_handle(), null_mut());
    let mapping = unsafe { CreateFileMappingW(handle, none, PAGE_READWRITE, 0, 0, null_mut()) };
    assert!(!mapping.is_null());
    let at = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 0) }.cast::<u8>();
    assert!(!at.is_null());
    unsafe {
        CloseHandle(mapping);
        std::ptr::copy_nonoverlapping(text.as_ptr(), at, text.len());
        UnmapViewOfFile(at);
    }
}

/// Nothing on the disk tells that a file has changed, so the plan is wrong. The step
/// reads the file and is not done, and what it has found is known from then on. If not,
/// the next pass would plan the same step again.
#[test]
fn what_a_step_finds_in_a_file_is_known_from_then_on() {
    type Step = fn(&HeldLocation<'_>, &LocalEntry);
    let steps: [Step; 3] = [
        |here, planned| assert_ne!(here.file(Path::new("file")).unwrap(), *planned),
        |here, planned| {
            let refused = here.copy_to_send(Path::new("file"), planned).err();
            let refused = refused.expect("the file is not as planned");
            assert!(
                matches!(refused, DesktopError::ChangedDuringSync),
                "{refused}"
            );
        },
        |here, planned| {
            let place = Path::new("file");
            let planned = DownloadPrecondition::observed(Some(planned));
            let mut arrival = here.receive(place, &planned, 1).unwrap();
            arrival.write(b"d").unwrap();
            arrival.complete().unwrap();
            arrival.prepare().unwrap();
            let refused = arrival.publish(|| Ok(()));
            assert!(matches!(refused, Err(DesktopError::ChangedDuringSync)));
        },
    ];
    for step in steps {
        let it = Location::new();
        it.write("file", "of the person");
        let known = KnownFiles::default();
        known.count_without_rest();
        let here = HeldLocation::hold(&it.state, &it.pair, known).unwrap();
        let look = || {
            let mut reads = ReadBudget::new(100);
            reads.begin_pass(here.known_files());
            let found = here.everything(&mut reads, || Ok(())).unwrap();
            found.entries.into_iter().next().unwrap()
        };
        let planned = look();
        write_without_a_trace(&it.at("file"), "OF THE PERSON");
        if look() != planned {
            eprintln!("NOT TESTED: this disk always tells that a file was written");
            return;
        }
        step(&here, &planned);
        assert_eq!(look(), here.file(Path::new("file")).unwrap());
        assert_ne!(look(), planned);
    }
}
