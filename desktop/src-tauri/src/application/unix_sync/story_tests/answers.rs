//! The buttons of a question, with the real server. Each looks at its own item: what
//! happens beside it never refuses it, and what happened to it is never missed.

use super::*;

/// What happens to the item itself after the question was asked, on the side that
/// the button changes.
type Change = fn(&mut Story);

struct Case {
    /// The item that somebody deleted, here or in Drive.
    item: &'static str,
    here: bool,
    action: ReviewAction,
    /// Where it has to be afterwards: here, in Drive.
    ends: (bool, bool),
    changes: &'static [(&'static str, Change)],
}

const CASES: &[Case] = &[
    Case {
        item: "file",
        here: true,
        action: ReviewAction::DeleteFromDrive,
        ends: (false, false),
        changes: &[("edited in Drive", |it| it.edit_there("file"))],
    },
    Case {
        item: "file",
        here: true,
        action: ReviewAction::RestoreLocalCopy,
        ends: (true, true),
        changes: &[
            ("edited in Drive", |it| it.edit_there("file")),
            ("another one here", |it| it.write("file")),
            ("another one here in capitals", |it| it.write("FILE")),
        ],
    },
    Case {
        item: "folder",
        here: true,
        action: ReviewAction::RestoreLocalCopy,
        ends: (true, true),
        changes: &[
            ("a file in it edited in Drive", |it| {
                it.edit_there("folder/sub/inside")
            }),
            ("a new file in it in Drive", |it| {
                it.write_there("folder/sub", "new")
            }),
            ("a file has its name here", |it| it.write("folder")),
        ],
    },
    Case {
        item: "file",
        here: false,
        action: ReviewAction::RemoveLocalCopy,
        ends: (false, false),
        changes: &[
            ("edited here", |it| it.write("file")),
            ("a link in its place", |it| it.link("file")),
        ],
    },
    Case {
        item: "folder",
        here: false,
        action: ReviewAction::RemoveLocalCopy,
        ends: (false, false),
        changes: &[
            ("a file in it edited here", |it| {
                it.write("folder/sub/inside")
            }),
            ("a file in it renamed here", |it| {
                let at = |name: &str| it.pair.local_root.join("folder/sub").join(name);
                fs::rename(at("inside"), at("renamed")).unwrap();
            }),
            ("a new file in it", |it| it.write("folder/sub/new")),
            ("a link in it", |it| it.link("folder/sub/link")),
            ("nobody may read a part of it", |it| it.close("folder/sub")),
            ("a link in the place of a folder in it", |it| {
                it.link("folder/sub")
            }),
        ],
    },
    Case {
        item: "file",
        here: false,
        action: ReviewAction::RestoreToDrive,
        ends: (true, true),
        changes: &[("another one in Drive", |it| it.write_there("", "file"))],
    },
    Case {
        item: "folder",
        here: false,
        action: ReviewAction::RestoreToDrive,
        ends: (true, true),
        changes: &[("another one in Drive", |it| it.write_there("", "folder"))],
    },
];

impl Story {
    pub(super) fn write(&mut self, path: &str) {
        if system::may_be_here(path) {
            self.versions += 1;
            self.written.insert(self.versions);
            fs::write(self.pair.local_root.join(path), text(self.versions)).unwrap();
        }
    }

    /// Nobody may read this item any more.
    fn close(&mut self, path: &str) {
        let at = self.pair.local_root.join(path);
        system::close(&at);
        assert!(system::is_closed(&at));
    }

    /// A link takes the name. What had it goes out of the location.
    fn link(&mut self, path: &str) {
        let at = self.pair.local_root.join(path);
        fs::rename(&at, self.folder.path().join("was there")).ok();
        system::link(&self.folder.path().join("outside"), &at).unwrap();
    }

    pub(super) fn id_there(&mut self, path: &str) -> Option<String> {
        let mut parent = None;
        let files = self.listing();
        for name in path.split('/').filter(|name| !name.is_empty()) {
            let file = files
                .iter()
                .find(|file| file.name == name && file.parent_id == parent)?;
            parent = Some(file.id.clone());
        }
        parent
    }

    pub(super) fn write_there(&mut self, folder: &str, name: &str) {
        self.versions += 1;
        self.written.insert(self.versions);
        self.written_in_drive.insert(self.versions);
        let parent = self.id_there(folder);
        let text = text(self.versions);
        self.make_in_drive(parent.as_deref(), name, &text).unwrap();
    }

    pub(super) fn folder_there(&mut self, folder: &str, name: &str) {
        let parent = self.id_there(folder);
        let workspace = &self.pair.workspace_id;
        let made = self
            .client
            .create_folder(&self.token, workspace, parent.as_deref(), name);
        self.executor.block_on(made).unwrap();
    }

    pub(super) fn edit_there(&mut self, path: &str) {
        self.versions += 1;
        let id = self.id_there(path).unwrap();
        let text = text(self.versions);
        let revision = self.in_drive[&id].revision;
        self.replace_in_drive(&id, revision, &text).unwrap();
    }

    pub(super) fn done(&mut self) {
        assert_eq!(self.pass(Kill::Never), None);
        assert_eq!(self.state().last_error, None);
    }

    /// The item was deleted on one side, and the question about it is open.
    fn asked(case: &Case) -> (Self, ReviewItem) {
        let mut it = Self::new(7);
        for (folder, name) in [("", "folder"), ("folder", "sub")] {
            it.folder_there(folder, name);
        }
        for (folder, name) in [("", "file"), ("", "beside"), ("folder/sub", "inside")] {
            it.write_there(folder, name);
        }
        it.done();
        let at = it.pair.local_root.join(case.item);
        assert!(at.exists());
        if !case.here {
            let id = it.id_there(case.item).unwrap();
            let trashed = it.client.trash_file(&it.token, &id);
            it.executor.block_on(trashed).unwrap();
        } else if at.is_dir() {
            fs::remove_dir_all(at).unwrap();
        } else {
            fs::remove_file(at).unwrap();
        }
        it.done();
        let item = it.question(case.item).expect("a question");
        assert!(item.actions.contains(&case.action), "{item:?}");
        (it, item)
    }

    pub(super) fn question(&self, path: &str) -> Option<ReviewItem> {
        let mut reviews = self.state().reviews.into_iter();
        reviews.find(|item| item.relative_path == Path::new(path))
    }

    pub(super) fn press(&mut self, item: &ReviewItem, action: ReviewAction) -> Option<String> {
        let action = serde_json::to_string(&action).unwrap();
        self.step(Some(format!("{action}|{}", item.id)), Kill::Never, |_| ())
    }

    /// Everything that keeps another item from syncing, on both sides.
    fn trouble_beside_it(&mut self) {
        self.write("CON");
        self.link("link");
        fs::create_dir(self.pair.local_root.join("closed")).unwrap();
        self.write("closed/inside");
        self.close("closed");
        self.write("beside");
        self.write_there("", "NUL");
        self.edit_there("beside");
    }

    fn both(&mut self) -> [BTreeMap<PathBuf, Option<u64>>; 2] {
        [self.here(), self.there()]
    }
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_button_works_whatever_happens_beside_its_item() {
    for case in CASES {
        let (mut it, item) = Story::asked(case);
        it.trouble_beside_it();
        let name = format!("{:?} of the {}", case.action, case.item);
        assert_eq!(it.press(&item, case.action), None, "{name}");
        let [here, there] = it.both();
        let path = Path::new(case.item);
        let is = (here.contains_key(path), there.contains_key(path));
        assert_eq!(is, case.ends, "{name}");
        // The next passes have nothing more to ask about it.
        it.pass(Kill::Never);
        assert_eq!(it.question(case.item), None, "{name}");
        let [here, there] = it.both();
        let part = |all: BTreeMap<PathBuf, Option<u64>>| {
            let part = all.into_iter().filter(|(at, _)| at.starts_with(path));
            part.collect::<Vec<_>>()
        };
        assert_eq!(part(here), part(there), "{name}");
        it.open_everything();
    }
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_button_does_nothing_when_its_item_was_changed_meanwhile() {
    for case in CASES {
        for (what, change) in case.changes {
            let (mut it, item) = Story::asked(case);
            change(&mut it);
            let before = it.both();
            let refused = it.press(&item, case.action);
            let name = format!("{:?} of the {}, {what}", case.action, case.item);
            let refused = refused.unwrap_or_else(|| panic!("{name} did not notice"));
            assert_eq!(it.both(), before, "{name}: {refused}");
            println!("{name}: {refused}");
            let secret = it.folder.path().join("outside/secret");
            let secret = fs::read_to_string(secret).unwrap();
            assert_eq!(secret, "nobody may read or change this");
            // It is not refused for ever. The person does what the text says.
            it.open_everything();
            for link in ["file", "folder/sub", "folder/sub/link"] {
                let link = it.pair.local_root.join(link);
                if link.is_symlink() {
                    system::remove_link(&link).unwrap();
                }
            }
            for _ in 0..3 {
                it.pass(Kill::Never);
                it.pass(Kill::Never);
                let item = it.question(case.item);
                let Some(item) = item.filter(|item| item.actions.contains(&case.action)) else {
                    break;
                };
                let Some(refused) = it.press(&item, case.action) else {
                    break;
                };
                if refused.contains("has this name here now") {
                    let taken = refused.split(['\u{201c}', '\u{201d}']).nth(1).unwrap();
                    let at = it.pair.local_root.join(taken);
                    fs::rename(&at, at.with_file_name("renamed")).unwrap();
                } else if refused.contains("Something else already has this name") {
                    let there = it.id_there(case.item).unwrap();
                    let there = it.in_drive[&there].clone();
                    it.move_in_drive(&there, None, "renamed");
                } else {
                    assert!(
                        refused.contains("choose Restore to Drive"),
                        "{name}: {refused}"
                    );
                    let restore = ReviewAction::RestoreToDrive;
                    assert_eq!(it.press(&item, restore), None, "{name}");
                }
            }
            it.pass(Kill::Never);
            let log = it.log.join("\n");
            assert_eq!(it.question(case.item), None, "{name}\n{log}");
            let [here, there] = it.both();
            assert_eq!(here, there, "{name}\n{log}");
        }
    }
}
