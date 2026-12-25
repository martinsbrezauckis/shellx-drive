//! Names, with the real server and the real disk. See also `paths/names_tests.rs` in the
//! core. Finder and TextEdit write a letter and its accent as two signs, and Drive has
//! one sign for both.

use shellx_drive_desktop_core::ReviewKind;

use super::*;

const WHOLE: &str = "Līgums ģimenei.txt";
const PARTS: &str = "Li\u{304}gums g\u{327}imenei.txt";

impl Story {
    /// What Drive has at the top, with the revision of each.
    fn revisions(&mut self) -> BTreeMap<String, i64> {
        let files = self.listing().into_iter();
        files.map(|file| (file.name, file.revision)).collect()
    }

    /// The names at the top as the disk has them.
    fn on_disk(&self) -> BTreeSet<String> {
        let entries = fs::read_dir(&self.pair.local_root).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name());
        let names = names.map(|name| name.to_string_lossy().into_owned());
        names.filter(|name| !name.starts_with('.')).collect()
    }

    /// Nothing is left to do: neither side changes any more.
    fn rests(&mut self) {
        // The account of another test can end a pass before its first step.
        for _ in 0..3 {
            if self.state().work_left {
                self.done();
            }
        }
        let before = (self.revisions(), self.on_disk());
        for _ in 0..2 {
            self.done();
        }
        assert_eq!((self.revisions(), self.on_disk()), before);
        assert_eq!(self.state().reviews, []);
        assert!(!self.state().work_left, "{}", self.log.join("\n"));
    }

    fn rename(&self, from: &str, to: &str) {
        fs::rename(self.at(Path::new(from)), self.at(Path::new(to))).unwrap();
    }

    fn reason(&self, path: &str) -> String {
        let item = self.question(path).expect("a question");
        assert_eq!(item.kind, ReviewKind::UnsafePath);
        item.summary
    }
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_name_that_finder_writes_is_an_ordinary_one() {
    let mut it = Story::new(8);
    it.write(PARTS);
    fs::create_dir(it.at(Path::new("U\u{308}ber"))).unwrap();
    it.write(&format!("U\u{308}ber/{PARTS}"));
    it.done();
    if !it.finds_both_forms {
        // Here two such names can be two files. A person types it again.
        assert_eq!(it.revisions(), BTreeMap::new());
        let reason = it.reason(PARTS);
        assert!(reason.ends_with("ī ģ in its name is stored in an unusual form, although it looks right. Type its name again. Everything else keeps syncing."), "{reason}");
        it.rename(PARTS, WHOLE);
        it.rename("U\u{308}ber", "Über");
        it.rename(&format!("Über/{PARTS}"), &format!("Über/{WHOLE}"));
        it.done();
    }
    it.done();
    let first = [(WHOLE, 1), ("Über", 1)].map(|(name, revision)| (name.to_string(), revision));
    assert_eq!(it.revisions(), BTreeMap::from(first));
    assert!(it.id_there(&format!("Über/{WHOLE}")).is_some());
    it.rests();
    if !it.finds_both_forms {
        return;
    }
    assert_eq!(
        it.on_disk(),
        [PARTS, "U\u{308}ber"].map(str::to_string).into()
    );

    // A rename in Finder is one rename.
    let id = it.id_there(WHOLE).unwrap();
    it.rename(PARTS, "Re\u{304}k\u{327}ins.txt");
    it.done();
    assert_eq!(it.id_there("Rēķins.txt"), Some(id.clone()));
    assert_eq!(it.revisions()["Rēķins.txt"], 2);
    it.rests();

    // TextEdit writes another file and puts it in the place.
    it.write("aside");
    let changed = fs::read(it.at(Path::new("aside"))).unwrap();
    it.rename("aside", "Re\u{304}k\u{327}ins.txt");
    it.done();
    assert_eq!(it.id_there("Rēķins.txt"), Some(id.clone()));
    assert_eq!(it.revisions()["Rēķins.txt"], 3);
    it.rests();

    // And what others do comes to the same file.
    it.edit_there("Rēķins.txt");
    it.edit_there(&format!("Über/{WHOLE}"));
    it.done();
    it.rests();
    assert_eq!(it.on_disk().len(), 2);
    assert_ne!(fs::read(it.at(Path::new("Rēķins.txt"))).unwrap(), changed);
    let folder = it.id_there("Über").unwrap();
    for (item, name) in [(&id, "Ēka.txt"), (&folder, "Ģeogrāfija")] {
        let file = it.in_drive[item].clone();
        assert!(it.move_in_drive(&file, None, name));
    }
    it.done();
    it.rests();
    assert_eq!(
        it.on_disk(),
        ["Ēka.txt", "Ģeogrāfija"].map(str::to_string).into()
    );
    assert_eq!(it.here(), it.there());

    // Only the case, and then the file goes.
    it.rename("Ēka.txt", "aside");
    it.rename("aside", "e\u{304}ka.txt");
    it.done();
    assert_eq!(it.id_there("ēka.txt"), Some(id));
    it.rests();
    fs::remove_file(it.at(Path::new("ēka.txt"))).unwrap();
    it.done();
    let item = it.question("ēka.txt").expect("a question");
    assert_eq!(item.kind, ReviewKind::LocalDeletion);
    assert_eq!(it.press(&item, ReviewAction::RestoreLocalCopy), None);
    it.rests();
    assert!(it.at(Path::new("ēka.txt")).exists());
}

/// From the browser of a Mac.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_name_in_parts_in_drive_is_an_ordinary_one_here() {
    let mut it = Story::new(8);
    it.write_there("", PARTS);
    it.folder_there("", "U\u{308}ber");
    it.write_there("U\u{308}ber", "a");
    it.done();
    it.rests();
    assert_eq!(it.on_disk(), [WHOLE, "Über"].map(str::to_string).into());
    let id = it.id_there(PARTS).unwrap();
    it.write(WHOLE);
    it.write("Über/new");
    it.done();
    it.rests();
    assert_eq!(it.in_drive[&id].revision, 2);
    it.edit_there(PARTS);
    it.done();
    it.rests();
    it.rename(WHOLE, "Līgums.txt");
    it.done();
    assert_eq!(it.id_there("Līgums.txt"), Some(id));
    it.rests();

    // Both forms are one name for the app, and nobody can see which is which.
    it.write_there("", "g\u{327}");
    it.write_there("", "ģ");
    it.done();
    assert!(!it.at(Path::new("ģ")).exists());
    let reviews = it.state().reviews;
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    it.settle();
    assert_eq!(it.here(), it.there());
}

/// Drive cuts the white space off. That was another name, so this file came back beside
/// itself, and Drive refused it in every pass from then on.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_name_that_drive_would_change_is_not_sent() {
    let mut it = Story::new(8);
    let names = [
        " first.txt",
        "\u{3000}wide.txt",
        "\u{a0}.hidden",
        "folder/ inside",
    ];
    fs::create_dir(it.at(Path::new("folder"))).unwrap();
    for name in names {
        it.write(name);
    }
    it.write("gone.txt");
    // Drive and Linux count bytes, and these have two each.
    let long = format!("{}.txt", "ģ".repeat(126));
    if !cfg!(target_os = "linux") {
        it.write(&long);
        it.done();
        assert!(it.reason(&long).contains("its name is too long. Rename it"));
        fs::remove_file(it.at(Path::new(&long))).unwrap();
    }
    it.done();
    it.done();
    assert_eq!(it.on_disk().len(), 5);
    let there = it.revisions().into_keys().collect::<Vec<_>>();
    assert_eq!(there, ["folder", "gone.txt"]);
    let reason = it.reason(names[0]);
    assert_eq!(reason, "“ first.txt” is not synced: its name begins or ends with a space, which Drive does not keep. Rename it. Everything else keeps syncing.");

    // They are no reason to keep the buttons for a file that was deleted.
    fs::remove_file(it.at(Path::new("gone.txt"))).unwrap();
    it.done();
    let item = it.question("gone.txt").expect("a question");
    assert_eq!(it.press(&item, ReviewAction::DeleteFromDrive), None);
    assert_eq!(it.id_there("gone.txt"), None);
    for name in names {
        it.rename(name, &name.replace([' ', '\u{3000}', '\u{a0}', '.'], "x"));
    }
    it.done();
    it.rests();
    assert_eq!(it.here(), it.there());
}

/// 0.1.17 asked about it and did nothing else. Meanwhile it may have come to Drive in
/// another way.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_question_of_an_older_version_about_such_a_name_ends_by_itself() {
    let mut it = Story::new(8);
    let names = ["Привет.txt", "报告.txt", "Report – final.txt"];
    let mut state = it.state();
    for name in names {
        it.write(name);
        state.reviews.push(ReviewItem {
            id: format!("local-path:{name}"),
            kind: ReviewKind::UnsafePath,
            relative_path: name.into(),
            descendant_count: 0,
            is_directory: false,
            summary: format!("“{name}” is not synced: contains Unicode whose Windows normalization or case mapping is not safely supported in v0.1. Rename it. Everything else keeps syncing."),
            actions: Vec::new(),
        });
    }
    it.store().save(&state).unwrap();
    // One is only here, one is equal in Drive, and one is another one there.
    let same = fs::read(it.at(Path::new(names[1]))).unwrap();
    it.make_in_drive(None, names[1], &same).unwrap();
    it.write_there("", names[2]);
    it.done();
    let reviews = it.state().reviews;
    let [conflict] = &reviews[..] else {
        panic!("{reviews:?}");
    };
    assert_eq!(conflict.relative_path, Path::new(names[2]));
    assert_eq!(conflict.kind, ReviewKind::PathConflict);
    let mut there = it.revisions();
    assert_eq!(there.remove(names[0]), Some(1));
    assert_eq!(there.remove(names[1]), Some(1));
    assert_eq!(there.remove(names[2]), Some(1));
    assert_eq!(there, BTreeMap::new());
    it.settle();
    it.check();
}

/// Out of an old archive. The state has to be saved with the question about it.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_name_that_is_no_text_stops_nothing_else() {
    use std::os::unix::ffi::OsStrExt;
    let mut it = Story::new(8);
    let damaged = it.at(Path::new(std::ffi::OsStr::from_bytes(b"R\xe9sum\xe9.txt")));
    fs::write(&damaged, text(1)).unwrap();
    it.versions = 1;
    it.write("other");
    it.done();
    assert!(it.id_there("other").is_some());
    let reason = it.reason("R\u{fffd}sum\u{fffd}.txt");
    assert!(reason.contains("part of its name is damaged"), "{reason}");
    fs::rename(damaged, it.at(Path::new("Résumé.txt"))).unwrap();
    it.done();
    it.rests();
    assert_eq!(it.here(), it.there());
}
