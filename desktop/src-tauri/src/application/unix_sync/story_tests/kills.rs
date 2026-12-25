//! The app is killed, and by its next start Drive has changed what the app had just put
//! here. It is the work of the app all the same, and nobody is asked whose it is. See
//! `coordinator/exchange.rs` in the core.

use shellx_drive_desktop_core::ReviewKind;

use super::*;

type Change = fn(&mut Story);

/// A pass with four steps passes no more of them, see `kill_point`.
const KILL_POINTS: usize = 14;

impl Story {
    fn new_name_there(&mut self, path: &str, name: &str) {
        let id = self.id_there(path).unwrap();
        self.rename_there(&id, name);
    }

    fn delete_there(&mut self, path: &str) {
        let id = self.id_there(path).unwrap();
        assert!(self.trash_in_drive(&id));
    }

    /// The app takes a file for somebody else's that it has brought here itself.
    pub(super) fn needless_question(&mut self) -> Option<String> {
        let state = self.state();
        let asked = state.reviews.into_iter().filter(|review| {
            review.kind == ReviewKind::PathConflict
                && review.summary.starts_with("Drive has another item")
        });
        let asked = asked.collect::<Vec<_>>();
        if asked.is_empty() {
            return None;
        }
        let (here, there) = (self.here(), self.places_there());
        let needless = asked.into_iter().find(|review| {
            let path = &review.relative_path;
            let size = here.get(path).copied().flatten();
            let from = size.and_then(|size| self.came_with.get(&version_of(size)));
            // When the app knows it, the question is about another item with that name.
            from.is_some_and(|id| !state.baseline.contains_key(id) && there.get(id) == Some(path))
        });
        needless.map(|review| review.id)
    }

    fn places_there(&mut self) -> BTreeMap<String, PathBuf> {
        let files = self.listing();
        let rows = files.iter().map(|file| (file.id.as_str(), file));
        let rows = rows.collect::<BTreeMap<_, _>>();
        let around = |file| {
            std::iter::successors(Some(file), |file: &&RemoteFile| {
                rows.get(file.parent_id.as_deref()?).copied()
            })
        };
        let places = files.iter().map(|file| {
            let names = around(file).map(|file| file.name.as_str());
            let mut names = names.collect::<Vec<_>>();
            names.reverse();
            let place = names.into_iter().collect::<PathBuf>();
            (file.id.clone(), in_one_form(&place))
        });
        places.collect()
    }

    /// Drive changes something that is here and that the app has not saved yet, if there
    /// is such a thing.
    pub(super) fn change_what_had_just_come(&mut self) {
        let known = self.state().baseline;
        let (here, places) = (self.here(), self.places_there());
        let mut new = self.listing();
        new.retain(|file| {
            let saved = known.get(&file.id);
            here.contains_key(&places[&file.id])
                && saved.is_none_or(|saved| {
                    saved.revision < file.revision || saved.relative_path != places[&file.id]
                })
        });
        if !new.is_empty() {
            let file = new.swap_remove(self.next(new.len()));
            self.change_this_in_drive(&file);
        }
    }
}

/// Every kill point of a pass, and then a change in Drive. What was deleted there is
/// asked about, and nothing else. And nothing goes up, because nobody was here.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn what_the_app_did_before_a_kill_is_no_question() {
    let nothing: Change = |_| {};
    let edits: Change = |it| {
        for name in ["one", "two", "three"] {
            it.edit_there(&format!("new/{name}"));
        }
    };
    let renames: Change = |it| it.new_name_there("new", "other");
    let renames_file: Change = |it| {
        it.new_name_there("new/one", "other");
        it.edit_there("new/other");
    };
    let edits_again: Change = |it| it.edit_there("new/other");
    let stories: [(&str, Change, Change, bool); 6] = [
        ("new files, edited", nothing, edits, false),
        ("a new folder, renamed", nothing, renames, false),
        (
            "a new folder, deleted",
            nothing,
            |it| it.delete_there("new"),
            true,
        ),
        (
            "renamed and edited, edited",
            renames_file,
            edits_again,
            false,
        ),
        (
            "a file renamed, deleted",
            renames_file,
            |it| it.delete_there("new/other"),
            true,
        ),
        (
            "a folder renamed, deleted",
            renames,
            |it| it.delete_there("other"),
            true,
        ),
    ];
    for (number, (what, before, then, deletes)) in stories.into_iter().enumerate() {
        for at in 0..KILL_POINTS {
            let mut it = Story::new(8);
            it.folder_there("", "new");
            for name in ["one", "two", "three"] {
                it.write_there("new", name);
            }
            if number > 2 {
                it.done();
            }
            before(&mut it);
            it.pass(Kill::At(at));
            then(&mut it);
            let there = it.there();
            for _ in 0..4 {
                it.pass(Kill::Never);
            }
            let log = format!("{what}, killed at {at}\n{}", it.log.join("\n"));
            for review in it.state().reviews {
                let deleted = deletes && review.kind == ReviewKind::RemoteDeletion;
                assert!(deleted, "{:?} {log}", review.id);
            }
            assert_eq!(it.there(), there, "{log}");
            if !deletes {
                assert_eq!(it.here(), there, "{log}");
            }
        }
    }
}

/// The other way round: a file has just gone up, as a new one or as a new version, and
/// Drive has a newer version of it when the app starts again. This holds for what goes up
/// in pieces. A small text goes up in one request that leaves no trace here, so the app
/// asks about that one.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn what_went_up_before_a_kill_is_no_question() {
    let mut went_up = 0;
    for is_new in [true, false] {
        for at in 0..6 {
            let mut it = Story::new(8);
            if !is_new {
                it.write("sent");
                it.done();
                // Every second version is a text, see `text`.
                it.versions += 1;
            }
            it.write("sent");
            let mine = Some(size_of(it.versions) as u64);
            it.pass(Kill::At(at));
            if it.there().get(Path::new("sent")) != Some(&mine) {
                continue;
            }
            went_up += 1;
            it.edit_there("sent");
            let there = it.there();
            for _ in 0..4 {
                it.pass(Kill::Never);
            }
            let log = format!("new {is_new}, killed at {at}\n{}", it.log.join("\n"));
            assert_eq!(it.state().reviews, [], "{log}");
            assert_eq!((it.here(), it.there()), (there.clone(), there), "{log}");
        }
    }
    assert!(went_up > 6, "{went_up}");
}

/// Nobody touches anything here. The app is killed again and again, and Drive goes on
/// changing, mostly what has just come. So Drive never gets anything from here.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn random_kills_send_nothing_to_drive() {
    let number = |name: &str, other| setting(name).map_or(other, |value| value.parse().unwrap());
    let from = number("FROM", 1);
    for seed in from..=number("TO", from) {
        let mut it = Story::new(seed);
        it.app_keeps_running = seed.is_multiple_of(2);
        for _ in 0..6 {
            it.change_in_drive();
        }
        for _ in 0..8 + it.next(5) {
            let kill = match it.next(4) {
                0 => Kill::Never,
                1 => Kill::After(Duration::from_millis(it.next(400) as u64)),
                _ => Kill::At(it.next(16)),
            };
            let there = it.there();
            it.pass(kill);
            assert_eq!(it.there(), there, "seed {seed}\n{}", it.log.join("\n"));
            for _ in 0..1 + it.next(2) {
                match it.next(3) {
                    0 => it.change_in_drive(),
                    _ => it.change_what_had_just_come(),
                }
            }
        }
        let there = it.there();
        for _ in 0..3 {
            it.pass(Kill::Never);
        }
        assert_eq!(it.there(), there, "seed {seed}\n{}", it.log.join("\n"));
        it.settle();
        it.check();
        println!("story {seed}: {} steps", it.log.len());
    }
}
