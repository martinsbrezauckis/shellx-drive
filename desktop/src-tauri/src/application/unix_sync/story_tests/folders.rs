//! While a pass runs, somebody puts another folder at the same path. A step is about
//! the folder that the plan meant: the other one may be shared with other people.

use shellx_drive_desktop_core::{sync_pair_id, ReviewKind};

use super::*;

type Change = fn(&mut Story);

impl Story {
    /// "private" and "shared", and a file and a folder beside them.
    fn with_two_folders() -> Self {
        let mut it = Self::new(8);
        for folder in ["private", "shared", "beside"] {
            it.folder_there("", folder);
        }
        it.write_there("", "file");
        it.done();
        it
    }

    fn names_in(&mut self, folder: &str) -> Vec<String> {
        let files = self.listing().into_iter();
        let inside = files.filter(|file| file.parent_id.as_deref() == Some(folder));
        inside.map(|file| file.name).collect()
    }

    fn sizes(&mut self, ids: &[String]) -> Vec<Option<i64>> {
        self.listing();
        let sizes = ids.iter().map(|id| self.in_drive[id].size_bytes);
        sizes.collect()
    }

    pub(super) fn rename_there(&mut self, id: &str, name: &str) {
        self.listing();
        let file = self.in_drive[id].clone();
        assert!(self.move_in_drive(&file, file.parent_id.as_deref(), name));
    }

    fn rename_here(&self, from: &str, to: &str) {
        fs::rename(self.at(Path::new(from)), self.at(Path::new(to))).unwrap();
    }

    fn ends_well(&mut self) {
        for _ in 0..4 {
            self.pass(Kill::Never);
        }
        let log = self.log.join("\n");
        assert_eq!(self.state().reviews, [], "{log}");
        assert_eq!(self.here(), self.there(), "{log}");
    }
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn nothing_goes_into_another_folder_that_took_the_path_in_drive() {
    let changes: [(&str, Change); 4] = [
        ("a new file", |it| it.write("private/new")),
        ("a new folder", |it| {
            fs::create_dir(it.at(Path::new("private/new"))).unwrap();
        }),
        ("a file moved here", |it| {
            it.rename_here("file", "private/new")
        }),
        ("a folder moved here", |it| {
            it.rename_here("beside", "private/new")
        }),
    ];
    for (what, change) in changes {
        let mut it = Story::with_two_folders();
        let ids = ["private", "shared"].map(|name| it.id_there(name).unwrap());
        change(&mut it);
        it.pass_with(|it| {
            it.rename_there(&ids[0], "was private");
            it.rename_there(&ids[1], "private");
        });
        assert_eq!(it.names_in(&ids[1]), [""; 0], "{what}");
        it.ends_well();
        assert_eq!(it.names_in(&ids[1]), [""; 0], "{what}");
        assert_eq!(it.names_in(&ids[0]), ["new"], "{what}");
    }
}

/// The same here: what came from Drive would go up again into the other folder.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn nothing_goes_into_another_folder_that_took_the_path_here() {
    let changes: [(&str, Change); 4] = [
        ("a new file", |it| it.write_there("private", "new")),
        ("a new folder", |it| it.folder_there("private", "new")),
        ("a file moved in Drive", |it| {
            let (file, to) = (it.id_there("file").unwrap(), it.id_there("private"));
            let file = it.in_drive[&file].clone();
            assert!(it.move_in_drive(&file, to.as_deref(), "new"));
        }),
        ("a folder moved in Drive", |it| {
            let (folder, to) = (it.id_there("beside").unwrap(), it.id_there("private"));
            let folder = it.in_drive[&folder].clone();
            assert!(it.move_in_drive(&folder, to.as_deref(), "new"));
        }),
    ];
    for (what, change) in changes {
        let mut it = Story::with_two_folders();
        let ids = ["private", "shared"].map(|name| it.id_there(name).unwrap());
        change(&mut it);
        it.pass_with(|it| {
            it.rename_here("private", "was private");
            it.rename_here("shared", "private");
        });
        assert!(!it.at(Path::new("private/new")).exists(), "{what}");
        it.ends_well();
        assert_eq!(it.names_in(&ids[1]), [""; 0], "{what}");
        assert_eq!(it.names_in(&ids[0]), ["new"], "{what}");
    }
}

/// The button is about an item in "private". The folder that has this path now is
/// another one, even when a file with the same name and content is in it.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn an_answer_does_nothing_in_another_folder_that_took_the_path() {
    for (action, here) in [
        (ReviewAction::RestoreLocalCopy, true),
        (ReviewAction::RemoveLocalCopy, false),
    ] {
        let mut it = Story::with_two_folders();
        it.write_there("private", "mine");
        it.done();
        let [mine, twin, was] =
            ["private/mine", "shared/mine", "was private/mine"].map(|path| it.at(Path::new(path)));
        if here {
            fs::remove_file(&mine).unwrap();
        } else {
            fs::copy(&mine, &twin).unwrap();
            it.done();
            let id = it.id_there("private/mine").unwrap();
            let trashed = it.client.trash_file(&it.token, &id);
            it.executor.block_on(trashed).unwrap();
        }
        it.done();
        let item = it.question("private/mine").expect("a question");
        it.rename_here("private", "was private");
        it.rename_here("shared", "private");
        let refused = it.press(&item, action);
        assert!(refused.is_some(), "{action:?} did not notice");
        // Neither appeared nor went.
        assert_eq!([mine.exists(), was.exists()], [!here, !here], "{action:?}");
    }
}

/// Two files take each other's names in Drive, and the app is killed before the first
/// step, when that step is done, or when it is noted. Then the one that lost its place
/// gets another name in Drive. Its body here is the one of the other file by now, and
/// must not go up as an edit.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_kill_in_an_exchange_of_names_brings_no_body_into_another_file() {
    for ring in [false, true] {
        for at in 0..=5 {
            for renamed in 0..3 {
                let mut it = Story::new(8);
                let names = ["one", "two", "three"];
                for name in names {
                    it.write_there("", name);
                }
                it.done();
                let ids = names.map(|name| it.id_there(name).unwrap());
                // The size tells which body it is.
                let bodies = it.sizes(&ids);
                // Each gets the name of the next one, or the first two swap.
                let count = if ring { 3 } else { 2 };
                it.rename_there(&ids[0], "aside");
                for item in (1..count).rev() {
                    it.rename_there(&ids[item], names[(item + 1) % count]);
                }
                it.rename_there(&ids[0], names[1]);
                it.pass(Kill::At(at));
                it.rename_there(&ids[renamed], "new name");
                for _ in 0..4 {
                    it.pass(Kill::Never);
                }
                let log = it.log.join("\n");
                assert_eq!(it.sizes(&ids), bodies, "{ring} {at} {renamed}\n{log}");
            }
        }
    }
}

/// A new folder goes up, and the app is killed when a file in it is up. On a busy disk
/// only the list of uploads was saved by then. Before the next start the person renames
/// the folder. Or it was one that somebody had deleted in Drive. Drive has both items,
/// and the app knows neither: that holds nothing else back.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_kill_before_a_new_folder_is_saved_stops_nothing() {
    for deleted_there in [false, true] {
        for at in 3..=8 {
            let mut it = Story::with_two_folders();
            if deleted_there {
                let id = it.id_there("private").unwrap();
                let trashed = it.client.trash_file(&it.token, &id);
                it.executor.block_on(trashed).unwrap();
                it.trashed.insert(id);
                it.rename_here("private", "kept");
            } else {
                fs::create_dir(it.at(Path::new("kept"))).unwrap();
            }
            // One of them is no text and goes up in pieces.
            it.write("kept/one");
            it.write("kept/two");
            let state = it.folder.path().join("state.json");
            let before = fs::read(&state).unwrap();
            it.pass(Kill::At(at));
            fs::write(&state, before).unwrap();
            if !deleted_there {
                it.rename_here("kept", "renamed");
            }
            it.write("more");
            it.settle();
            it.check();
        }
    }
}

/// The whole location was put away, and another folder has its place. A question that
/// is still open is about the old one, so its button does nothing in Drive.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn an_answer_does_nothing_in_drive_when_the_location_is_another_folder() {
    for action in [ReviewAction::DeleteFromDrive, ReviewAction::RestoreToDrive] {
        let mut it = Story::with_two_folders();
        it.write_there("private", "mine");
        it.done();
        let id = it.id_there("private/mine").unwrap();
        if action == ReviewAction::DeleteFromDrive {
            fs::remove_file(it.at(Path::new("private/mine"))).unwrap();
        } else {
            let trashed = it.client.trash_file(&it.token, &id);
            it.executor.block_on(trashed).unwrap();
        }
        it.done();
        let item = it.question("private/mine").expect("a question");
        let before = it.id_there("private/mine");
        let root = it.pair.local_root.clone();
        fs::rename(&root, root.with_file_name("put away")).unwrap();
        fs::create_dir(&root).unwrap();
        let refused = it.press(&item, action);
        assert!(refused.is_some(), "{action:?} did not notice");
        assert_eq!(it.id_there("private/mine"), before, "{action:?}");
    }
}

/// Nothing syncs with that folder any more, so nobody hears that it is missing. Only the
/// question is left.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_location_that_has_lost_its_access_and_its_folder_keeps_its_question() {
    let mut it = Story::with_two_folders();
    it.end_access();
    it.done();
    let asked = it.state().reviews;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].kind, ReviewKind::AccessRemoved);
    let root = it.pair.local_root.clone();
    fs::rename(&root, root.with_file_name("elsewhere")).unwrap();
    for _ in 0..2 {
        it.done();
        assert_eq!(it.state().reviews, asked);
    }
}

/// Another location of the same server. This account may not open its folder, or another
/// program has it open and shares it with nobody.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_location_that_cannot_be_opened_stops_only_itself() {
    let mut it = Story::with_two_folders();
    let mut other = it.pair.clone();
    other.workspace_id = "another".to_string();
    other.local_root = it.folder.path().join("other");
    fs::create_dir(&other.local_root).unwrap();
    other.local_root_identity = Some(system::identity_of(&other.local_root));
    system::mark(&other.local_root, &PairMarker::from(&other));
    let mut state = it.state();
    state.configure_pair(other.clone()).unwrap();
    state.activate_pair(&sync_pair_id(&it.pair)).unwrap();
    it.store().save(&state).unwrap();
    let mut goes_on = |name: &str| {
        it.write(&format!("{name} here"));
        it.write_there("", &format!("{name} there"));
        for _ in 0..2 {
            it.done();
        }
        assert_eq!(it.here(), it.there(), "{name}");
        let error = it.state().inactive_pairs[0].last_error.clone();
        let error = error.expect("its own error");
        assert!(
            error.contains(other.local_root.to_str().unwrap()) || cfg!(unix),
            "{error}"
        );
    };
    system::close(&other.local_root);
    goes_on("no access");
    system::open(&other.local_root);
    #[cfg(windows)]
    {
        let _held = system::hold(&other.local_root, 0).expect("held by this program");
        goes_on("held");
    }
}
