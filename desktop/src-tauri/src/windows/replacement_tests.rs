//! A newer version from Drive takes the place of a file on a real NTFS disk.

use std::{collections::BTreeMap, process::Command};

use shellx_drive_desktop_core::{
    Arrival, Body, LocalIssueKind, LocalPathIssue, LocalSide, ReadBudget,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_SHARE_WRITE,
};

use super::{
    local_side::tests::{hold, link, Location, EVERYTHING},
    *,
};

const FILE: &str = "k/report.txt";

/// "k/report.txt" with the synced text, and a new version for it on its way.
struct Download {
    it: Location,
    planned: DownloadPrecondition,
}

impl Download {
    fn new() -> Self {
        let it = Location::new();
        it.write(FILE, "synced");
        let planned = it.planned(FILE);
        assert_ne!(planned, DownloadPrecondition::Absent);
        Self { it, planned }
    }

    fn publish(
        &self,
        text: &str,
        check: impl FnOnce() -> CoreResult<()>,
    ) -> CoreResult<Option<PathBuf>> {
        let here = self.it.here();
        let size = text.len() as u64;
        let mut new = here.receive(Path::new(FILE), &self.planned, size)?;
        new.write(text.as_bytes())?;
        new.complete()?;
        new.prepare()?;
        new.publish(check)
    }

    /// As if the program had been stopped in the middle, by a check that never
    /// returns: the old file is aside, and nobody has cleaned up.
    fn stopped_in_the_middle(&self) -> PathBuf {
        let root = &self.it.pair.local_root;
        let staging = download_staging_root(root).unwrap();
        let (_, batch) = create_owned_staging_batch(root, &staging, "download").unwrap();
        let folder = open_checked_rename_directory(&self.it.at("k")).unwrap();
        note_place(&batch, Path::new(FILE), &folder).unwrap();
        fs::write(batch.join(PAYLOAD), "new").unwrap();
        fs::rename(self.it.at(FILE), batch.join(OLD)).unwrap();
        batch
    }
}

fn nothing() -> [PathBuf; 0] {
    []
}

#[test]
fn a_new_version_takes_the_place_and_nothing_is_left() {
    let mut it = Download::new();
    for text in ["one", "two", "three"] {
        assert_eq!(it.publish(text, || Ok(())).unwrap(), None);
        assert_eq!(it.it.read(FILE), text);
        it.planned = it.it.planned(FILE);
    }
    assert_eq!(it.it.left_beside(), nothing());
    let names = fs::read_dir(it.it.at("k")).unwrap();
    assert_eq!(names.count(), 1);
}

/// From the check to the end nobody can write, rename or delete the old file.
#[test]
fn nobody_changes_the_old_file_while_it_is_replaced() {
    let it = Download::new();
    let at = it.it.at(FILE);
    it.publish("new", || {
        let writer = fs::OpenOptions::new()
            .write(true)
            .share_mode(EVERYTHING)
            .open(&at);
        assert!(writer.is_err());
        assert!(fs::rename(&at, it.it.at("elsewhere")).is_err());
        assert!(fs::remove_file(&at).is_err());
        assert!(fs::rename(it.it.at("k"), it.it.at("elsewhere")).is_err());
        Ok(())
    })
    .unwrap();
    assert_eq!(it.it.read(FILE), "new");
}

#[test]
fn an_edit_that_no_plan_has_seen_is_never_replaced() {
    let it = Download::new();
    let here = it.it.here();
    let mut new = here.receive(Path::new(FILE), &it.planned, 3).unwrap();
    new.write(b"new").unwrap();
    it.it.write(FILE, "edited meanwhile");
    let refused = new.publish(|| Ok(())).unwrap_err();
    assert!(matches!(refused, DesktopError::ChangedDuringSync));
    assert_eq!(it.it.read(FILE), "edited meanwhile");

    // A folder, a link or nothing at all has the name now.
    let new = |it: &Download| {
        let mut new = here.receive(Path::new(FILE), &it.planned, 3).unwrap();
        new.write(b"new").unwrap();
        new
    };
    it.it.write(FILE, "synced");
    let first = new(&it);
    fs::remove_file(it.it.at(FILE)).unwrap();
    assert!(first.publish(|| Ok(())).is_err());
    assert!(!it.it.at(FILE).exists());
    it.it.write(FILE, "synced");
    let second = new(&it);
    fs::remove_file(it.it.at(FILE)).unwrap();
    fs::write(it.it.beside("outside"), "synced").unwrap();
    let (outside, at) = (it.it.beside("outside"), it.it.at(FILE));
    if !link(&outside, &at) {
        fs::hard_link(outside, at).unwrap();
    }
    let refused = second.publish(|| Ok(())).unwrap_err();
    assert!(matches!(refused, DesktopError::UnsafeLink(_)), "{refused}");
    assert_eq!(fs::read(it.it.beside("outside")).unwrap(), b"synced");
    assert_eq!(it.it.left_beside(), nothing());
}

/// It would be downloaded in every pass and replaced in none.
#[test]
fn an_open_file_is_found_out_before_its_download() {
    let it = Download::new();
    let here = it.it.here();
    for others_may in [0, FILE_SHARE_READ, FILE_SHARE_READ | FILE_SHARE_WRITE] {
        let open = hold(&it.it.at(FILE), others_may);
        let refused = here.receive(Path::new(FILE), &it.planned, 3).err();
        assert!(
            matches!(&refused, Some(DesktopError::InUse(path)) if path == Path::new(FILE)),
            "{others_may}: {refused:?}"
        );
        drop(open);
    }
    assert_eq!(it.it.left_beside(), nothing());
    // Opened only after the download has begun.
    let mut new = here.receive(Path::new(FILE), &it.planned, 3).unwrap();
    new.write(b"new").unwrap();
    let open = hold(&it.it.at(FILE), FILE_SHARE_READ);
    let refused = new.publish(|| Ok(())).unwrap_err();
    assert!(matches!(refused, DesktopError::InUse(_)), "{refused}");
    drop(open);
    // A program that permits all this, as a virus scanner does, is not in the way.
    let _open = hold(&it.it.at(FILE), EVERYTHING);
    assert_eq!(it.publish("new", || Ok(())).unwrap(), None);
    assert_eq!(it.it.read(FILE), "new");
}

/// How a file looks to Windows and to other people, without its content.
fn looks(path: &Path) -> BTreeMap<&'static str, String> {
    let show = |name, command: &str| {
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", command])
            .env("ITEM", path)
            // The modules of another version, when that one has started this.
            .env_remove("PSModulePath")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        (name, text.trim().to_string())
    };
    BTreeMap::from([
        show("rights", "(Get-Acl -LiteralPath $env:ITEM).Sddl"),
        show(
            "attributes",
            "(Get-Item -Force -LiteralPath $env:ITEM).Attributes",
        ),
        show(
            "streams",
            "Get-Item -Force -LiteralPath $env:ITEM -Stream * | Where-Object Stream -ne ':$DATA' | ForEach-Object { $_.Stream + '=' + (Get-Content -LiteralPath $env:ITEM -Stream $_.Stream) }",
        ),
    ])
}

/// Read-only, hidden, compressed, with rights of its own and the mark of a download.
fn dress(path: &Path) {
    let run = |program: &str, arguments: &[&str]| {
        let output = Command::new(program)
            .args(arguments)
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    run("compact.exe", &["/C"]);
    let everybody = format!("{}", path.display());
    let output = Command::new("icacls.exe")
        .args([everybody.as_str(), "/grant", "*S-1-1-0:(R)"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stream = format!("{}:Zone.Identifier", path.display());
    fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    run("attrib.exe", &["+R", "+H"]);
}

/// The new version is a new file, as it has always been, whatever the old one was.
#[test]
fn a_new_version_looks_like_any_other_new_file_from_drive() {
    let it = Download::new();
    let here = it.it.here();
    let mut new = here
        .receive(Path::new("k/new"), &DownloadPrecondition::Absent, 3)
        .unwrap();
    new.write(b"new").unwrap();
    new.publish(|| Ok(())).unwrap();
    let expected = looks(&it.it.at("k/new"));
    dress(&it.it.at(FILE));
    assert_eq!(it.publish("new", || Ok(())).unwrap(), None);
    assert_eq!(it.it.read(FILE), "new");
    assert_eq!(looks(&it.it.at(FILE)), expected);
    assert_eq!(it.it.left_beside(), nothing());
}

/// Whatever keeps the new one out: the old one is as it was, in every respect.
#[test]
fn an_old_file_that_goes_back_is_the_same_as_before() {
    let it = Download::new();
    let at = it.it.at(FILE);
    dress(&at);
    let before = looks(&at);
    let attributes = fs::metadata(&at).unwrap().file_attributes();
    let expected = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN;
    assert_eq!(attributes & expected, expected);
    let batch = it.stopped_in_the_middle();
    assert!(!at.exists());
    put_back(&it.it.state);
    assert_eq!(it.it.read(FILE), "synced");
    assert_eq!(looks(&at), before);
    assert!(!batch.join(OLD).exists());
}

#[test]
fn an_interrupted_exchange_gives_the_place_back_and_takes_no_other() {
    // Somebody has made a new file there.
    let it = Download::new();
    let batch = it.stopped_in_the_middle();
    it.it.write(FILE, "new here");
    put_back(&it.it.state);
    assert_eq!(it.it.read(FILE), "new here");
    assert_eq!(fs::read(batch.join(OLD)).unwrap(), b"synced");
    // Drive has answered, and has the old text among its versions.
    it.it.here().clean_up();
    assert_eq!(it.it.left_beside(), nothing());

    // Its folder has another name now, and another folder has the old one.
    let it = Download::new();
    it.stopped_in_the_middle();
    fs::create_dir(it.it.at("above")).unwrap();
    fs::rename(it.it.at("k"), it.it.at("above/renamed")).unwrap();
    fs::create_dir(it.it.at("k")).unwrap();
    put_back(&it.it.state);
    assert_eq!(it.it.read("above/renamed/report.txt"), "synced");
    assert!(!it.it.at(FILE).exists());
    it.it.here().clean_up();
    assert_eq!(it.it.left_beside(), nothing());

    // Another folder is at the path of the location.
    let it = Download::new();
    let batch = it.stopped_in_the_middle();
    let root = &it.it.pair.local_root;
    fs::rename(root, it.it.beside("was here")).unwrap();
    fs::create_dir_all(root.join("k")).unwrap();
    put_back(&it.it.state);
    assert!(batch.join(OLD).exists() && !it.it.at(FILE).exists());

    // A link has the place of its folder.
    let it = Download::new();
    let batch = it.stopped_in_the_middle();
    fs::create_dir(it.it.beside("outside")).unwrap();
    fs::remove_dir(it.it.at("k")).unwrap();
    if !link(&it.it.beside("outside"), &it.it.at("k")) {
        return;
    }
    put_back(&it.it.state);
    assert!(batch.join(OLD).exists());
    assert_eq!(fs::read_dir(it.it.beside("outside")).unwrap().count(), 0);
}

/// A virus scanner or a backup looks at the old file at the wrong moment.
#[test]
fn an_old_file_that_is_held_waits_and_goes_back_later() {
    let it = Download::new();
    let batch = it.stopped_in_the_middle();
    let held = hold(&batch.join(OLD), FILE_SHARE_READ);
    put_back(&it.it.state);
    assert!(!it.it.at(FILE).exists());
    let here = it.it.here();
    let looks = || here.everything(&mut ReadBudget::new(1 << 20), || Ok(()));
    // Nobody may take it for deleted.
    let issues = looks().unwrap().issues;
    let waits = |issue: &LocalPathIssue| {
        issue.path == Path::new(FILE) && issue.kind == LocalIssueKind::Open && issue.is_file
    };
    assert!(issues.len() == 1 && waits(&issues[0]), "{issues:?}");
    drop(held);
    here.clean_up();
    assert_eq!(fs::read(batch.join(OLD)).unwrap(), b"synced");
    let found = looks().unwrap();
    assert_eq!(found.issues, []);
    assert!(found
        .entries
        .iter()
        .any(|entry| entry.relative_path == Path::new(FILE)));
    assert_eq!(it.it.read(FILE), "synced");
    here.clean_up();
    assert_eq!(it.it.left_beside(), nothing());
}

/// The person hears where it is, and only when that is saved it is nobody's work any
/// more.
#[test]
fn an_old_file_without_a_place_is_kept_and_told() {
    type Change = fn(&Location);
    let changes: [(&str, Change); 2] = [
        ("its folder has gone", |it| {
            fs::remove_dir(it.at("k")).unwrap()
        }),
        ("a folder has its name", |it| {
            fs::create_dir(it.at(FILE)).unwrap()
        }),
    ];
    for (what, change) in changes {
        let it = Download::new();
        let batch = it.stopped_in_the_middle();
        change(&it.it);
        put_back(&it.it.state);
        let here = it.it.here();
        let ask = |saved: bool| {
            here.clean_up();
            let mut asked = Vec::new();
            here.tell_what_has_no_place(|item, kept| {
                asked.push((item.to_path_buf(), kept.to_path_buf()));
                saved
            });
            assert_eq!(fs::read(batch.join(OLD)).unwrap(), b"synced", "{what}");
            asked
        };
        let expected = [(PathBuf::from(FILE), batch.clone())];
        assert_eq!(ask(false), expected, "{what}");
        assert_eq!(ask(true), expected, "{what}");
        assert_eq!(ask(true), [], "{what}");
    }
}

/// Remove server, or the answer for a location without access, right after such a stop.
#[test]
fn an_old_file_goes_back_before_its_location_ends() {
    let it = Download::new();
    let batch = it.stopped_in_the_middle();
    let held = hold(&batch.join(OLD), FILE_SHARE_READ);
    let refused = recovery::move_retained_root(&it.it.pair).unwrap_err();
    assert!(matches!(refused, DesktopError::InUse(path) if path == Path::new(FILE)));
    drop(held);
    let place = recovery::move_retained_root(&it.it.pair).unwrap();
    assert_eq!(fs::read(place.join(FILE)).unwrap(), b"synced");

    let it = Download::new();
    it.stopped_in_the_middle();
    disconnect_cleanup::clean_disconnected_folder(&(&it.it.pair).into());
    assert_eq!(it.it.read(FILE), "synced");
    assert_eq!(it.it.left_beside(), nothing());
}

/// The replacement was done, and something kept the old file from being removed. When
/// the person then deletes or moves the new one, the old one does not come instead: it
/// would go up as an edit of the new one.
#[test]
fn after_a_finished_replacement_the_old_file_never_comes_back() {
    let it = Download::new();
    let batch = it.stopped_in_the_middle();
    fs::rename(batch.join(PAYLOAD), it.it.at(FILE)).unwrap();
    fs::remove_file(it.it.at(FILE)).unwrap();
    put_back(&it.it.state);
    assert!(!it.it.at(FILE).exists());
    it.it.here().clean_up();
    assert_eq!(it.it.left_beside(), nothing());
}

/// What the note says is no path in the location.
#[test]
fn a_note_that_leads_out_of_the_location_is_not_followed() {
    for place in ["..\\outside", "C:\\outside", "k\\..\\..\\outside", ""] {
        let it = Download::new();
        let batch = it.stopped_in_the_middle();
        let note = fs::read_to_string(batch.join(PLACE)).unwrap();
        let mut note: Place = serde_json::from_str(&note).unwrap();
        note.item = PathBuf::from(place);
        fs::write(batch.join(PLACE), serde_json::to_vec(&note).unwrap()).unwrap();
        put_back(&it.it.state);
        it.it.here().clean_up();
        assert!(batch.join(OLD).exists(), "{place}");
        assert!(!it.it.beside("outside").exists());
    }
}

/// Only the app's own private folder is looked into.
#[test]
fn a_kept_or_foreign_folder_beside_the_location_is_left_alone() {
    let it = Download::new();
    let batch = it.stopped_in_the_middle();
    let root = &it.it.pair.local_root;
    let staging = download_staging_root(root).unwrap();
    let area = initialize_owned_staging_root(root, &staging, "download").unwrap();
    area.retain_batch(&batch).unwrap();
    put_back(&it.it.state);
    it.it.here().clean_up();
    assert!(batch.join(OLD).exists() && !it.it.at(FILE).exists());
}
