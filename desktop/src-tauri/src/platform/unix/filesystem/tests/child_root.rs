use super::*;

#[test]
fn initial_child_root_binding_rejects_a_replaced_directory() {
    let directory = test_fixture_directory();
    let base = directory.path().join("Drive");
    fs::create_dir(&base).unwrap();
    let guard = UnixRootGuard::acquire(&base, None).unwrap();
    let child = base.join("My files");
    let displaced = base.join("displaced");

    let result = super::super::descriptor::ensure_child_root_with_hook(
        &guard,
        Path::new("My files"),
        || {
            fs::rename(&child, &displaced).unwrap();
            fs::create_dir(&child).unwrap();
            fs::write(child.join("keep.txt"), b"unrelated local data").unwrap();
        },
    );

    assert!(result.is_err());
    assert_eq!(
        fs::read(child.join("keep.txt")).unwrap(),
        b"unrelated local data"
    );
    assert!(!child.join(PAIR_MARKER_FILE).exists());
    assert!(!displaced.join(PAIR_MARKER_FILE).exists());
}

#[test]
fn initial_child_root_stays_bound_to_selected_base_and_preserves_empty_rule() {
    let directory = test_fixture_directory();
    let base = directory.path().join("Drive");
    fs::create_dir(&base).unwrap();
    let guard = UnixRootGuard::acquire(&base, None).unwrap();
    let child = guard
        .ensure_child_root(Path::new("Shared with me/Avery"))
        .unwrap();
    child.ensure_empty_root().unwrap();
    // A root is saved without its birth time.
    let as_folder = guard.local_directory_identity(Path::new("Shared with me/Avery"));
    assert_eq!(child.identity(), &as_folder.unwrap().born(0));
    let marker = PairMarker {
        schema_version: 2,
        workspace_id: "workspace".to_string(),
        remote_root_id: Some("shared-root".to_string()),
        server_url: "https://drive.example.test".to_string(),
        local_root_identity: Some(child.identity().clone()),
    };
    assert_eq!(
        child.write_or_recognize_pair_marker(&marker).unwrap(),
        PairMarkerDisposition::Created
    );
    child.ensure_empty_root().unwrap();
    assert!(!base.join(PAIR_MARKER_FILE).exists());
    fs::write(base.join("Shared with me/Avery/keep.txt"), b"user data").unwrap();
    assert!(child.ensure_empty_root().is_err());
}

#[test]
fn initial_pair_marker_is_removed_if_child_moves_during_publication() {
    let directory = test_fixture_directory();
    let base = directory.path().join("Drive");
    fs::create_dir(&base).unwrap();
    let guard = UnixRootGuard::acquire(&base, None).unwrap();
    let relative = Path::new("My files");
    let child = guard.ensure_child_root(relative).unwrap();
    let configured = base.join(relative);
    let displaced = base.join("displaced");
    let marker = PairMarker {
        schema_version: 2,
        workspace_id: "workspace".to_string(),
        remote_root_id: None,
        server_url: "https://drive.example.test".to_string(),
        local_root_identity: Some(child.identity().clone()),
    };

    let result = super::super::descriptor::write_or_recognize_child_pair_marker_with_hook(
        &guard,
        relative,
        &child,
        &marker,
        || {
            fs::rename(&configured, &displaced).unwrap();
            fs::create_dir(&configured).unwrap();
            fs::write(configured.join("keep.txt"), b"replacement").unwrap();
        },
    );

    assert!(result.is_err());
    assert!(!displaced.join(PAIR_MARKER_FILE).exists());
    assert!(!configured.join(PAIR_MARKER_FILE).exists());
    assert_eq!(
        fs::read(configured.join("keep.txt")).unwrap(),
        b"replacement"
    );
}

const FIRST: &str = "My files";
const SHARED: &str = "Shared with me/Avery/Reports";

fn add(base: &Path, location: &str) -> Result<UnixRootGuard, String> {
    let base = UnixRootGuard::acquire(base, None).unwrap();
    base.ensure_child_root(Path::new(location))
        .map_err(|error| error.to_string())
}

fn refused(base: &Path, location: &str, folder: &str) {
    let text = add(base, location).err().expect("the folder was taken");
    assert!(
        text.contains(&format!("a folder \u{201c}{folder}\u{201d}")) && text.contains("Rename"),
        "{text}"
    );
}

fn mode(folder: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_new_location_never_takes_over_the_folder_of_another_user() {
    let directory = test_fixture_directory();
    // Only root can give a folder away. Everybody else tries one of the system.
    if unsafe { libc::geteuid() } == 0 {
        for (location, folder) in [
            (FIRST, FIRST),
            (SHARED, "Shared with me"),
            (SHARED, "Avery"),
        ] {
            let base = directory
                .path()
                .join(format!("{location} {folder}").replace('/', " "));
            let theirs = base.join(&location[..location.find(folder).unwrap() + folder.len()]);
            fs::create_dir_all(&theirs).unwrap();
            for path in theirs.ancestors().take_while(|path| *path != base) {
                mode(path, 0o700);
            }
            std::os::unix::fs::chown(&theirs, Some(1), None).unwrap();
            refused(&base, location, folder);
            assert_eq!(fs::read_dir(&theirs).unwrap().count(), 0);
        }
        return;
    }
    let root = fs::File::open("/usr").unwrap();
    let identity = super::super::descriptor::directory_identity(&root).unwrap();
    let guard = UnixRootGuard {
        root,
        disk: identity.volume_serial,
        identity,
        path: "/usr".into(),
        known_files: Default::default(),
    };
    let text = guard.ensure_child_root(Path::new("share")).err().unwrap();
    assert!(text.to_string().contains("belongs to another user"));
}

/// Another user can move a folder of the person that they can write in to the name
/// of the next location, or of a folder above it.
#[test]
fn a_new_location_never_uses_a_folder_that_others_can_write_in() {
    let directory = test_fixture_directory();
    let mut number = 0;
    let mut prepared = |location: &str, folder: &str, prepare: &dyn Fn(&Path)| {
        number += 1;
        let base = directory.path().join(number.to_string());
        let theirs = base.join(&location[..location.find(folder).unwrap() + folder.len()]);
        fs::create_dir_all(&theirs).unwrap();
        for path in theirs.ancestors().take_while(|path| *path != base) {
            mode(path, 0o700);
        }
        prepare(&theirs);
        base
    };
    for (location, folder) in [
        (FIRST, FIRST),
        (SHARED, "Shared with me"),
        (SHARED, "Reports"),
    ] {
        for others in [0o770, 0o775, 0o720, 0o707, 0o1777] {
            let base = prepared(location, folder, &|theirs| mode(theirs, others));
            refused(&base, location, folder);
        }
        // Reading is not writing.
        let base = prepared(location, folder, &|theirs| mode(theirs, 0o755));
        add(&base, location).unwrap();

        #[cfg(target_os = "macos")]
        {
            let write = "everyone allow list,search,add_file,delete_child";
            let base = prepared(location, folder, &|theirs| allow(theirs, write));
            refused(&base, location, folder);
            let read = "everyone allow list,search,readattr,readextattr,readsecurity";
            let base = prepared(location, folder, &|theirs| allow(theirs, read));
            add(&base, location).unwrap();
        }
        // Rights of one other user: in the folder, or in everything new in it.
        #[cfg(target_os = "linux")]
        for new_items in [false, true] {
            let base = prepared(location, folder, &|theirs| {
                user_rights(theirs, 7, new_items)
            });
            refused(&base, location, folder);
        }
    }
}

#[cfg(target_os = "macos")]
fn allow(folder: &Path, entry: &str) {
    let mut change = std::process::Command::new("/bin/chmod");
    let change = change.args(["+a", entry]).arg(folder).status().unwrap();
    assert!(change.success(), "{entry}");
}

/// The first location, the next ones in the folders that the app made for an
/// earlier one, and what an interrupted attempt left, in a folder that a group
/// can write in.
#[test]
fn a_new_location_uses_the_folders_that_the_app_made() {
    let directory = test_fixture_directory();
    let base = directory.path().join("Drive");
    fs::create_dir(&base).unwrap();
    mode(&base, 0o775);
    for location in [
        FIRST,
        SHARED,
        "Shared with me/Avery/Plans",
        "Shared with me/Kim/Plans",
    ] {
        let folder = add(&base, location).unwrap();
        folder.ensure_empty_root().unwrap();
        fs::write(base.join(location).join("file.txt"), b"synced").unwrap();
    }

    let relative = Path::new("Shared with me/Kim/Notes");
    let left = add(&base, "Shared with me/Kim/Notes").unwrap();
    let marker = PairMarker {
        schema_version: 2,
        workspace_id: "workspace".to_string(),
        remote_root_id: Some("notes".to_string()),
        server_url: "https://drive.example.test".to_string(),
        local_root_identity: Some(left.identity().clone()),
    };
    let base = UnixRootGuard::acquire(&base, None).unwrap();
    for expected in [
        PairMarkerDisposition::Created,
        PairMarkerDisposition::ExistingIdentical,
    ] {
        let again = base.ensure_child_root(relative).unwrap();
        again.ensure_empty_root().unwrap();
        let marked = base.write_or_recognize_child_pair_marker(relative, &again, &marker);
        assert_eq!(marked.unwrap(), expected);
    }
}

/// The person let others write in the local Drive folder and in everything new
/// in it. That stays possible, and it is not a way to get more than that.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_folder_that_is_shared_through_a_list_still_takes_new_locations() {
    let directory = test_fixture_directory();
    let base = directory.path().join("Drive");
    fs::create_dir(&base).unwrap();
    let everything_new = "file_inherit,directory_inherit";
    allow(
        &base,
        &format!("everyone allow list,search,add_file,{everything_new}"),
    );
    for location in [FIRST, SHARED, "Shared with me/Avery/Plans", FIRST] {
        add(&base, location).unwrap();
    }

    fs::create_dir(base.join("Team")).unwrap();
    mode(&base.join("Team"), 0o700);
    allow(&base.join("Team"), "everyone allow writesecurity");
    refused(&base, "Team", "Team");
    // One user is kept out of what all others may do. The first entry decides.
    let but_one = directory.path().join("All but one");
    fs::create_dir(&but_one).unwrap();
    let all = format!("everyone allow list,search,add_file,{everything_new}");
    let one = format!("user:daemon deny add_file,{everything_new}");
    for entry in [&all, &one] {
        allow(&but_one, entry);
    }
    for location in [FIRST, SHARED, FIRST, SHARED] {
        add(&but_one, location).unwrap();
    }
    for (name, entries, fine) in [
        ("Without", vec![&all], false),
        ("After", vec![&one, &all], false),
        ("Before", vec![&all, &one], true),
    ] {
        let theirs = but_one.join(name);
        fs::create_dir(&theirs).unwrap();
        mode(&theirs, 0o700);
        let mut change = std::process::Command::new("/bin/chmod");
        assert!(change.arg("-N").arg(&theirs).status().unwrap().success());
        for entry in entries {
            // At the very front, whatever its kind.
            let mut change = std::process::Command::new("/bin/chmod");
            let change = change.args(["+a#", "0", entry]).arg(&theirs).status();
            assert!(change.unwrap().success(), "{entry}");
        }
        match fine {
            true => drop(add(&but_one, name).unwrap()),
            false => refused(&but_one, name, name),
        }
    }
    // What is given for the folder itself is not passed on.
    let only_here = directory.path().join("Only here");
    fs::create_dir_all(only_here.join(FIRST)).unwrap();
    mode(&only_here.join(FIRST), 0o700);
    allow(&only_here, "everyone allow list,search,add_file");
    allow(
        &only_here.join(FIRST),
        "everyone allow list,search,add_file",
    );
    refused(&only_here, FIRST, FIRST);
}

/// Sets what the user with the number 1 may do in the folder itself, or in
/// everything new in it, as `setfacl` does. The group may only read.
#[cfg(target_os = "linux")]
fn user_rights(folder: &Path, rights: u16, new_items: bool) {
    use std::os::fd::AsRawFd;
    const NOBODY: u32 = u32::MAX;
    let entries: [(u16, u16, u32); 5] = [
        (0x01, 7, NOBODY), // the owner
        (0x02, rights, 1),
        (0x04, 5, NOBODY),          // the group
        (0x10, 5 | rights, NOBODY), // the most for all but the owner
        (0x20, 0, NOBODY),          // everybody else
    ];
    let mut list = 2_u32.to_le_bytes().to_vec();
    for (kind, rights, who) in entries {
        list.extend(kind.to_le_bytes());
        list.extend(rights.to_le_bytes());
        list.extend(who.to_le_bytes());
    }
    let name = match new_items {
        true => c"system.posix_acl_default",
        false => c"system.posix_acl_access",
    };
    let folder = fs::File::open(folder).unwrap();
    let (list, length) = (list.as_ptr().cast(), list.len());
    let set = unsafe { libc::fsetxattr(folder.as_raw_fd(), name.as_ptr(), list, length, 0) };
    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
}

/// The person decided what others may do in everything new in the local Drive
/// folder. The app makes its folders in it, and takes them again.
#[cfg(target_os = "linux")]
#[test]
fn a_linux_folder_that_passes_on_a_list_still_takes_new_locations() {
    let directory = test_fixture_directory();
    for rights in [7, 0] {
        let base = directory.path().join(rights.to_string());
        fs::create_dir(&base).unwrap();
        user_rights(&base, rights, true);
        for location in [FIRST, SHARED, "Shared with me/Avery/Plans", FIRST, SHARED] {
            add(&base, location).unwrap();
        }
        // The other user still cannot get into what the app made.
        use std::os::unix::fs::PermissionsExt;
        let made = fs::metadata(base.join(SHARED)).unwrap().permissions();
        assert_eq!(made.mode() & 0o777, 0o700);

        // Without the list, the group could write in what the person adds.
        let moved = directory.path().join("moved");
        fs::create_dir(&moved).unwrap();
        mode(&moved, 0o755);
        fs::rename(&moved, base.join("Moved")).unwrap();
        refused(&base, "Moved", "Moved");
    }
}
