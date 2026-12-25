//! Another program has a file or a folder open. Only Windows cares: such an item can
//! neither be read, replaced nor renamed, depending on what that program permits. It
//! is normal work, so nobody is told, and the rest of the location goes on.

use shellx_drive_desktop_core::ReviewKind;

use super::*;

/// What one of several passes of the same program has said.
#[derive(Debug)]
struct Said {
    open: Vec<PathBuf>,
    /// The person gets a notification.
    tells: bool,
}

impl Story {
    /// Another program opens something, or closes everything it has open.
    pub(super) fn hold_or_let_go(&mut self) {
        if self.next(3) == 0 {
            self.held.clear();
            return self.log.push("let everything go".to_string());
        }
        let all = self.here().into_iter().collect::<Vec<_>>();
        if all.is_empty() {
            return;
        }
        let (path, size) = &all[self.next(all.len())];
        // The story itself has to look into a folder.
        let manner = match size {
            Some(_) => self.next(system::MANNERS.len()),
            None => 1 + self.next(system::MANNERS.len() - 1),
        };
        let held = system::hold(&self.at(path), manner);
        let done = held.is_some();
        self.held.extend(held);
        self.log
            .push(format!("hold {path:?} in manner {manner} {done}"));
    }

    fn hold(&mut self, path: &str, manner: usize) {
        let at = self.at(Path::new(path));
        // A virus scanner may look at it just now.
        let mut held = (0..100).filter_map(|_| {
            let held = system::hold(&at, manner);
            std::thread::sleep(Duration::from_millis(20 * u64::from(held.is_none())));
            held
        });
        self.held.push(held.next().expect("an open item"));
    }

    /// So many passes of one program that keeps running, as over an hour.
    fn passes(&mut self, count: usize) -> Vec<Said> {
        let mut command = self.command(None, Kill::Never);
        let child = command.env("DRIVE_STORY_PASSES", count.to_string());
        let output = child.spawn().unwrap().wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success() && !text.contains("REFUSED"),
            "{text}"
        );
        self.log.extend(text.lines().map(str::to_string));
        let lines = text.lines().filter_map(|line| line.split_once("OPEN "));
        let said = lines.map(|(_, said)| {
            let (tells, open) = said.split_once(' ').unwrap();
            let open = open.split('|').filter(|path| !path.is_empty());
            Said {
                open: open.map(PathBuf::from).collect(),
                tells: tells == "true",
            }
        });
        let said = said.collect::<Vec<_>>();
        assert_eq!(said.len(), count, "{text}");
        said
    }

    /// Nobody is asked or told anything, and this is the open item. An hour later too.
    fn is_quiet_about(&mut self, open: &str) {
        let said = self.passes(5);
        let state = self.state();
        let open = PathBuf::from_iter(open.split('/'));
        for one in &said {
            let quiet = !one.tells && one.open == [open.as_path()];
            let log = self.log.join("\n");
            assert!(
                quiet,
                "{said:?} {:?} {:?}\n{log}",
                state.last_error, state.reviews
            );
        }
        assert_eq!((state.last_error, state.reviews), (None, Vec::new()));
        assert!(state.last_successful_sync.is_some());
    }

    /// The program is closed. Then one pass is enough.
    fn is_done_when_it_is_closed(&mut self) {
        self.held.clear();
        self.done();
        assert_eq!(self.here(), self.there());
        assert_eq!(self.state().reviews, []);
        assert!(self.passes(1)[0].open.is_empty());
    }
}

/// "doc" and "folder/sub/doc", with something beside each.
fn with_documents() -> Story {
    let mut it = Story::new(9);
    it.folder_there("", "folder");
    it.folder_there("folder", "sub");
    for (folder, name) in [("", "doc"), ("", "beside"), ("folder", "beside")] {
        it.write_there(folder, name);
    }
    it.write_there("folder/sub", "doc");
    it.done();
    it
}

type Change = fn(&mut Story);

/// What happens in Drive to a file that is open here.
const CHANGES: &[(&str, Change)] = &[
    ("edited", |it| it.edit_there("folder/sub/doc")),
    ("renamed", |it| {
        it.move_there("folder/sub/doc", "folder/sub", "new name")
    }),
    ("moved", |it| {
        it.move_there("folder/sub/doc", "", "new name")
    }),
    ("edited and renamed", |it| {
        it.edit_there("folder/sub/doc");
        it.move_there("folder/sub/doc", "folder/sub", "new name");
    }),
    ("its folder renamed", |it| {
        it.move_there("folder/sub", "folder", "new name")
    }),
    ("the folder above renamed", |it| {
        it.move_there("folder", "", "new name")
    }),
    ("the folder above moved into a new one", |it| {
        it.folder_there("", "new");
        it.move_there("folder", "new", "folder");
    }),
    ("another file took its name", |it| {
        it.move_there("folder/sub/doc", "folder/sub", "new name");
        it.move_there("doc", "folder/sub", "doc");
    }),
];

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn an_open_file_waits_quietly_and_everything_else_goes_on() {
    for manner in 0..3 {
        for (what, change) in CHANGES {
            println!("{what}, manner {manner}");
            let mut it = with_documents();
            it.hold("folder/sub/doc", manner);
            change(&mut it);
            it.write_there("", "from Drive");
            it.write("from here");
            it.is_quiet_about("folder/sub/doc");
            assert!(it.at(Path::new("from Drive")).exists());
            assert!(it.there().contains_key(Path::new("from here")));
            it.is_done_when_it_is_closed();
        }
    }
}

/// The folder itself is open, as in a terminal or in Explorer.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn an_open_folder_waits_quietly_and_everything_else_goes_on() {
    for (manner, folder) in [
        (1, "folder"),
        (2, "folder"),
        (2, "folder/sub"),
        (3, "folder/sub"),
    ] {
        println!("{folder}, manner {manner}");
        let mut it = with_documents();
        it.hold(folder, manner);
        it.move_there("folder", "", "new name");
        it.write_there("", "from Drive");
        it.is_quiet_about(folder);
        assert!(it.at(Path::new("from Drive")).exists());
        it.is_done_when_it_is_closed();
    }
}

/// Somebody writes into a document for an hour, and the program has it open all the
/// time. The last state goes up when it is closed.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_document_goes_up_when_its_program_is_closed() {
    use std::io::Write;
    for manner in [1, 2] {
        let mut it = with_documents();
        let at = it.at(Path::new("doc"));
        for _ in 0..3 {
            it.write("doc");
            it.hold("doc", manner);
            let mut writer = fs::OpenOptions::new();
            // What it writes is read by the scan, and never half sent.
            if manner == 2 {
                let mut writer = writer.append(true).open(&at).unwrap();
                writer.write_all(b"").unwrap();
                it.held.push(writer);
                it.is_quiet_about("doc");
            }
            it.held.clear();
        }
        it.is_done_when_it_is_closed();
    }
}

/// Opened between the listing and the step that needs it.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_file_that_is_opened_during_a_pass_waits_like_any_other() {
    for manner in 0..3 {
        for (what, change) in CHANGES {
            println!("{what}, manner {manner}");
            let mut it = with_documents();
            change(&mut it);
            it.write_there("", "from Drive");
            assert_eq!(it.pass_with(|it| it.hold("folder/sub/doc", manner)), None);
            assert_eq!(it.state().last_error, None);
            assert_eq!(it.state().reviews, []);
            assert!(it.at(Path::new("from Drive")).exists());
            it.is_done_when_it_is_closed();
        }
    }
}

/// Deleted in Drive while it is open here. The question comes, and its button says
/// what is in the way.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_file_that_was_deleted_in_drive_can_go_when_it_is_closed() {
    for manner in 0..3 {
        for (gone, open) in [("doc", "doc"), ("folder", "folder/sub/doc")] {
            println!("{gone}, manner {manner}");
            let mut it = with_documents();
            it.hold(open, manner);
            let id = it.id_there(gone).unwrap();
            let trashed = it.client.trash_file(&it.token, &id);
            it.executor.block_on(trashed).unwrap();
            it.pass(Kill::Never);
            let state = it.state();
            println!("{:?} {:?}", state.last_error, state.reviews);
            assert_eq!(state.last_error, None);
            if let Some(item) = it.question(gone) {
                let refused = it.press(&item, ReviewAction::RemoveLocalCopy);
                let name = PathBuf::from_iter(open.split('/'));
                let expected = format!(
                    "\u{201c}{}\u{201d} is open in another program. Close it there, then try again.",
                    name.display()
                );
                assert_eq!(refused.as_deref(), Some(expected.as_str()));
                assert!(it.at(Path::new(open)).exists());
            }
            it.held.clear();
            it.pass(Kill::Never);
            let item = it.question(gone).expect("a question");
            assert_eq!(it.press(&item, ReviewAction::RemoveLocalCopy), None);
            it.is_done_when_it_is_closed();
            assert!(!it.at(Path::new(gone)).exists());
        }
    }
}

/// The app is stopped at every point of a replacement. Meanwhile Drive goes on, or
/// cannot be reached for the first passes.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_stop_in_the_middle_of_a_replacement_loses_nothing_and_asks_nothing() {
    let changes: &[(&str, Change)] = &[
        ("nothing", |_| {}),
        ("a newer version", |it| it.edit_there("folder/sub/doc")),
        ("renamed", |it| {
            it.move_there("folder/sub/doc", "folder/sub", "new name")
        }),
        ("moved", |it| {
            it.move_there("folder/sub/doc", "", "new name")
        }),
        ("its folder renamed", |it| {
            it.move_there("folder", "", "new name")
        }),
        ("trashed", |it| it.trash_there("folder/sub/doc")),
        ("its folder trashed", |it| it.trash_there("folder")),
        ("access ended", |it| it.end_access()),
    ];
    // Before the step, before each rename, after the last one, and twice after the step.
    for at in 0..6 {
        for (what, change) in changes {
            for offline in [0, 2] {
                let name = format!("stopped at {at}, {what}, {offline} passes offline");
                println!("{name}");
                let mut it = with_documents();
                let doc = it.at(Path::new("folder/sub/doc"));
                let old = fs::read(&doc).unwrap();
                it.edit_there("folder/sub/doc");
                it.pass(Kill::At(at));
                change(&mut it);
                for _ in 0..offline {
                    it.pass_offline();
                    // It is back at its place at once, or the new one is there.
                    assert!(doc.exists(), "{name}");
                }
                assert_eq!(it.state().reviews, [], "{name}");
                for _ in 0..3 {
                    it.pass(Kill::Never);
                }
                let state = it.state();
                let kinds = state.reviews.iter().map(|review| review.kind.clone());
                let kinds = kinds.collect::<Vec<_>>();
                let asked = match *what {
                    "trashed" | "its folder trashed" => vec![ReviewKind::RemoteDeletion],
                    "access ended" => vec![ReviewKind::AccessRemoved],
                    _ => Vec::new(),
                };
                assert_eq!(kinds, asked, "{name}: {:?}", state.reviews);
                if asked.is_empty() {
                    assert_eq!(it.here(), it.there(), "{name}");
                    assert_eq!(state.last_error, None, "{name}");
                } else {
                    // One of the versions that Drive has had, whole.
                    let now = fs::read(&doc).unwrap();
                    assert!(now == old || now.starts_with(b"version "), "{name}");
                }
                // Without access nothing proves that Drive still has the old version.
                assert!(
                    *what == "access ended" || !it.has_private_leftovers(),
                    "{name}"
                );
            }
        }
    }
}

/// The same stop with the place empty, and then the old file cannot go back at once.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn an_old_file_that_cannot_go_back_at_once_is_not_lost() {
    for (held, folder_is) in [
        (true, "there"),
        (true, "renamed"),
        (false, "renamed"),
        (false, "deleted"),
        (true, "deleted"),
    ] {
        for offline in [0, 2] {
            let name = format!("held {held}, its folder is {folder_is}, {offline} passes offline");
            println!("{name}");
            let mut it = with_documents();
            let folder = it.at(Path::new("folder/sub"));
            let before = fs::read(folder.join("doc")).unwrap();
            it.edit_there("folder/sub/doc");
            it.pass(Kill::At(2));
            assert!(!folder.join("doc").exists(), "{name}");
            let aside = it.file_aside().expect("the old file");
            if held {
                it.held.extend(system::hold(&aside, 1));
            }
            let doc = match folder_is {
                "renamed" => {
                    fs::rename(&folder, folder.with_file_name("new")).unwrap();
                    "folder/new/doc"
                }
                "deleted" => {
                    fs::remove_dir(&folder).unwrap();
                    ""
                }
                _ => "folder/sub/doc",
            };
            for _ in 0..offline {
                it.pass_offline();
                assert_eq!(it.state().reviews, [], "{name}");
            }
            if folder_is == "deleted" {
                it.is_told_where(&aside, &before, &name);
                continue;
            }
            if held {
                it.is_quiet_about(doc);
                assert_eq!(fs::read(&aside).unwrap(), before, "{name}");
            }
            it.is_done_when_it_is_closed();
            assert!(it.at(Path::new(doc)).exists(), "{name}");
            assert!(!it.has_private_leftovers(), "{name}");
        }
    }
}

impl Story {
    /// Under this name it is in a private folder.
    fn file_aside(&self) -> Option<PathBuf> {
        let folders = fs::read_dir(self.folder.path()).unwrap().flatten();
        let batches = folders.filter_map(|area| fs::read_dir(area.path()).ok());
        let mut files = batches.flatten().flatten().map(|it| it.path().join("old"));
        files.find(|file| file.exists())
    }

    /// Its folder is not there any more. One question names the place, until the person
    /// has looked, and the file stays there.
    fn is_told_where(&mut self, aside: &Path, before: &[u8], name: &str) {
        let place = aside.parent().unwrap().to_str().unwrap().to_string();
        let asked = |it: &Self| {
            let reviews = it.state().reviews.into_iter();
            let mut asked = reviews.filter(|review| review.summary.contains(&place));
            let first = asked.next();
            assert!(asked.next().is_none(), "{name}");
            first
        };
        for _ in 0..3 {
            self.pass(Kill::Never);
            let review = asked(self).unwrap_or_else(|| panic!("{name}\n{}", self.log.join("\n")));
            assert_eq!(review.kind, ReviewKind::ContentConflict, "{name}");
            assert_eq!(review.relative_path, Path::new("folder/sub/doc"), "{name}");
        }
        let looked = self.begin(Some("I have checked it".to_string()), Kill::Never);
        self.end(looked, Kill::Never);
        for _ in 0..3 {
            assert_eq!(asked(self), None, "{name}");
            self.pass(Kill::Never);
        }
        self.held.clear();
        assert_eq!(fs::read(aside).unwrap(), before, "{name}");
    }

    fn move_there(&mut self, item: &str, folder: &str, name: &str) {
        let id = self.id_there(item).unwrap();
        let folder = self.id_there(folder);
        let file = self.in_drive[&id].clone();
        assert!(self.move_in_drive(&file, folder.as_deref(), name));
    }

    fn trash_there(&mut self, item: &str) {
        let id = self.id_there(item).unwrap();
        let trashed = self.client.trash_file(&self.token, &id);
        self.executor.block_on(trashed).unwrap();
    }

    /// Nothing answers at this proxy.
    fn pass_offline(&mut self) {
        let mut command = self.command(None, Kill::Never);
        let child = command.env("HTTPS_PROXY", "http://127.0.0.1:9").spawn();
        let refused = self.end(child.unwrap(), Kill::Never);
        refused.expect("no answer of the server");
    }

    fn has_private_leftovers(&self) -> bool {
        let folders = fs::read_dir(self.folder.path()).unwrap();
        let folders = folders.map(|entry| entry.unwrap().path());
        let mut areas = folders.filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.contains("-staging-")
        });
        areas.any(|area| {
            let mut inside = fs::read_dir(area).unwrap();
            inside.any(|entry| entry.unwrap().path().is_dir())
        })
    }
}
