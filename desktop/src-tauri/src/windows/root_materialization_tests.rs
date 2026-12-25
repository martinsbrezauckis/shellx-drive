use std::process::Command;

use super::*;

const FIRST: &str = "My files";
const SHARED: &str = r"Shared with me\Avery\Reports";
const ADMINISTRATORS: &str = "*S-1-5-32-544";
const AUTHENTICATED: &str = "*S-1-5-11";
const CREATOR_GROUP: &str = "*S-1-3-1";
const GUESTS: &str = "*S-1-5-32-546";
const SYSTEM: &str = "*S-1-5-18";
const USERS: &str = "*S-1-5-32-545";

fn icacls(folder: &Path, arguments: &[&str]) -> bool {
    let icacls = Command::new("icacls.exe")
        .arg(folder)
        .args(arguments)
        .output();
    icacls.unwrap().status.success()
}

fn grant(folder: &Path, who: &str, rights: &str) {
    assert!(icacls(folder, &["/grant", &format!("{who}:{rights}")]));
}

fn add(base: &Path, location: &str) -> Result<(), String> {
    let pins = ensure_local_directory_pinned(base, Path::new(location));
    pins.map(|_| ()).map_err(|error| error.to_string())
}

fn refused(base: &Path, location: &str, folder: &str) {
    let text = add(base, location).expect_err("the folder was taken");
    assert!(
        text.contains(&format!("a folder \u{201c}{folder}\u{201d}")) && text.contains("Rename"),
        "{text}"
    );
}

/// The permissions of a new data disk: everybody who is signed in may change
/// everything in it.
fn data_disk(base: &Path) {
    assert!(icacls(base, &["/inheritance:r"]));
    for (who, rights) in [
        (ADMINISTRATORS, "(OI)(CI)F"),
        (SYSTEM, "(OI)(CI)F"),
        (AUTHENTICATED, "M"),
        (AUTHENTICATED, "(OI)(CI)(IO)M"),
        (USERS, "RX"),
        (USERS, "(OI)(CI)(IO)(GR,GE)"),
    ] {
        grant(base, who, rights);
    }
}

/// The folder at the name of the location, or of one above it, after `prepare`.
fn prepared(base: &Path, location: &str, folder: &str, prepare: impl Fn(&Path)) {
    let theirs = base.join(&location[..location.find(folder).unwrap() + folder.len()]);
    fs::create_dir_all(&theirs).unwrap();
    prepare(&theirs);
}

#[test]
fn a_new_location_uses_the_folders_that_the_app_made() {
    let fixture = tempfile::tempdir().unwrap();
    let bases = ["private", "data disk", "group"].map(|name| fixture.path().join(name));
    for base in &bases {
        fs::create_dir(base).unwrap();
    }
    data_disk(&bases[1]);
    // Every new folder names the primary group of its creator instead.
    grant(&bases[2], CREATOR_GROUP, "(OI)(CI)(IO)M");
    for base in bases {
        // The second time is what an interrupted attempt left.
        for location in [FIRST, SHARED, r"Shared with me\Avery\Plans", FIRST, SHARED] {
            add(&base, location).unwrap();
        }
        fs::write(base.join(SHARED).join(pair_marker::MARKER_FILE), b"{}").unwrap();
        add(&base, SHARED).unwrap();
        // An administrator is no other ordinary user.
        if icacls(&base.join("Shared with me"), &["/setowner", ADMINISTRATORS]) {
            add(&base, r"Shared with me\Kim\Plans").unwrap();
        }
    }
}

#[test]
fn a_new_location_never_takes_over_the_folder_of_another_user() {
    let fixture = tempfile::tempdir().unwrap();
    for (location, folder) in [
        (FIRST, FIRST),
        (SHARED, "Shared with me"),
        (SHARED, "Reports"),
    ] {
        let base = fixture.path().join(folder);
        let given = std::cell::Cell::new(false);
        prepared(&base, location, folder, |theirs| {
            given.set(icacls(theirs, &["/setowner", GUESTS]));
        });
        if given.get() {
            refused(&base, location, folder);
        } else {
            // Only an administrator can give a folder away. This one belongs to
            // the installer of Windows.
            refused(Path::new(r"C:\"), "Windows", "Windows");
        }
    }
}

/// One user is kept out of what all others may do in everything new.
#[test]
fn a_new_location_keeps_out_whom_the_base_keeps_out() {
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path();
    let deny = |folder: &Path| {
        assert!(icacls(
            folder,
            &["/deny", &format!("{GUESTS}:(OI)(CI)(WD,AD)")]
        ));
    };
    grant(base, USERS, "(OI)(CI)M");
    deny(base);
    for location in [FIRST, SHARED, FIRST, SHARED] {
        add(base, location).unwrap();
    }
    for name in ["With", "Without"] {
        prepared(base, name, name, |theirs| {
            grant(theirs, USERS, "(OI)(CI)M");
            assert!(icacls(theirs, &["/inheritance:r"]));
            if name == "With" {
                deny(theirs);
            }
        });
    }
    add(base, "With").unwrap();
    refused(base, "Without", "Without");
}

/// The base denies something to the group of whoever makes a folder in it.
#[test]
fn a_new_location_keeps_out_the_group_that_the_base_keeps_out() {
    let fixture = tempfile::tempdir().unwrap();
    for (name, further) in [("everything new", ""), ("only the next folder", "(NP)")] {
        let base = fixture.path().join(name);
        fs::create_dir(&base).unwrap();
        let denial = format!("{CREATOR_GROUP}:(OI)(CI){further}(IO)(WO)");
        assert!(icacls(&base, &["/deny", &denial]));
        for location in [FIRST, SHARED, FIRST, SHARED] {
            add(&base, location).unwrap();
        }
    }
}

/// Another user can move a folder of the person that they can write in to the name
/// of the next location, or of a folder above it.
#[test]
fn a_new_location_never_uses_a_folder_that_others_can_write_in() {
    let fixture = tempfile::tempdir().unwrap();
    let mut number = 0;
    let mut base = |disk: bool| {
        number += 1;
        let base = fixture.path().join(number.to_string());
        fs::create_dir(&base).unwrap();
        if disk {
            data_disk(&base);
        }
        base
    };
    for (location, folder) in [
        (FIRST, FIRST),
        (SHARED, "Shared with me"),
        (SHARED, "Reports"),
    ] {
        for (disk, who, rights) in [
            (false, USERS, "(OI)(CI)M"),
            (false, USERS, "(AD)"),
            (false, USERS, "(OI)(IO)(GW)"),
            (false, GUESTS, "(WDAC)"),
            // More than the disk gives, and to somebody it gives nothing.
            (true, AUTHENTICATED, "F"),
            (true, GUESTS, "(OI)(CI)M"),
        ] {
            let base = base(disk);
            prepared(&base, location, folder, |theirs| grant(theirs, who, rights));
            refused(&base, location, folder);
        }
        // Reading is not writing.
        let base = base(false);
        prepared(&base, location, folder, |theirs| {
            grant(theirs, USERS, "(OI)(CI)RX")
        });
        add(&base, location).unwrap();
    }
}

/// An empty folder with the name of a location is a leftover of the app only when
/// nobody else could have prepared it.
#[test]
fn a_folder_that_others_can_change_is_no_leftover() {
    let fixture = tempfile::tempdir().unwrap();
    for folder in [FIRST, "Shared with me"] {
        let base = fixture.path().join(folder);
        prepared(&base, folder, folder, |_| {});
        remove_leftovers(&base).unwrap();
        assert_eq!(fs::read_dir(&base).unwrap().count(), 0);
        prepared(&base, folder, folder, |theirs| {
            grant(theirs, USERS, "(OI)(CI)M");
        });
        let refused = remove_leftovers(&base).unwrap_err().to_string();
        assert!(refused.contains("other users can change"), "{refused}");
        assert!(base.join(folder).is_dir());
    }
}
