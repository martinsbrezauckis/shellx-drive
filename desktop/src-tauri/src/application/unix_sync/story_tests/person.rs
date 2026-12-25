//! What people do in a story: here, in Drive, and when the app asks them.

use std::io::Cursor;

use shellx_drive_desktop_core::{CurrentUpload, RemoteMoveTransfer, ReviewKind};

use super::{system::rename_new, *};

/// Few names, so that they often meet. The last ones cannot be on every system.
const NAMES: &[&str] = &["a", "b", "c", "a", "b", "c", "d", "A", "CON", "d."];

/// Every second story has some of these. The names of a group are one name to some
/// system, or they are one name in two forms, or Drive makes one of the other.
const OF_THE_WORLD: &[&[&str]] = &[
    &["ģ", "g\u{327}", "Ģ"],
    &["ΟΔΟΣ", "οδος", "Οδοσ"],
    &["папка", "Папка", "и\u{306}"],
    &["straße", "STRASSE"],
    &["报告 二", "报告"],
    &["קובץ", "תיק"],
    &["👩🏽\u{200d}🚀", "👩🏽🚀", "😀"],
    &["a – b’s", "№\u{a0}5"],
    &["x\u{30c}", "X\u{30c}"],
    &["a", " a", "a\u{a0}"],
    &["a:b", "nul.txt"],
];

pub(super) fn names_of(seed: u64) -> Vec<&'static str> {
    if seed.is_multiple_of(2) {
        return NAMES.to_vec();
    }
    let groups = OF_THE_WORLD.len() as u64;
    let first = seed / 2 % groups;
    let step = 1 + seed / (2 * groups) % (groups - 1);
    let chosen = (0..4).map(|number| (first + number * step) % groups);
    let names = chosen.flat_map(|group| OF_THE_WORLD[group as usize]);
    names.copied().collect()
}

impl Story {
    /// The changes and passes of a story.
    pub(super) fn happen(&mut self) {
        for _ in 0..4 + self.next(4) {
            self.change_in_drive();
            self.change_here();
        }
        self.pass(Kill::Never);
        self.pass(Kill::Never);
        for _ in 0..4 + self.next(6) {
            for _ in 0..1 + self.next(3) {
                self.change();
            }
            match self.next(8) {
                0..=2 => {
                    self.pass(Kill::Never);
                }
                3 | 4 => {
                    let at = Kill::At(self.next(9));
                    self.pass(at);
                    // Before anybody else does something, so that it often meets what the
                    // app could not save any more.
                    if self.next(2) == 0 {
                        self.change_what_had_just_come();
                    }
                }
                5 => {
                    let after = Kill::After(Duration::from_millis(self.next(500) as u64));
                    self.pass(after);
                }
                6 => {
                    self.log.push("pass, and meanwhile".to_string());
                    self.step(None, Kill::Never, |story| {
                        for _ in 0..1 + story.next(4) {
                            std::thread::sleep(Duration::from_millis(story.next(120) as u64));
                            story.change();
                        }
                    });
                }
                _ => {
                    self.pass(Kill::Never);
                    let reviews = self.state().reviews;
                    if !reviews.is_empty() {
                        let item = &reviews[self.next(reviews.len())];
                        self.answer(item);
                    }
                }
            }
        }
    }

    fn change(&mut self) {
        #[cfg(windows)]
        if self.next(6) == 0 {
            return self.hold_or_let_go();
        }
        match self.next(2) {
            0 => self.change_here(),
            _ => self.change_in_drive(),
        }
    }

    fn version(&mut self) -> u64 {
        self.versions += 1;
        self.versions
    }

    fn some_name(&mut self) -> &'static str {
        let one = self.next(self.names.len());
        self.names[one]
    }

    pub(super) fn at(&self, path: &Path) -> PathBuf {
        self.pair.local_root.join(path)
    }

    /// One of the items here, or the folder of the location itself.
    fn some_folder_here(&mut self) -> PathBuf {
        let folders = self.here().into_iter().filter(|(_, size)| size.is_none());
        let mut folders = folders.map(|(path, _)| path).collect::<Vec<_>>();
        folders.push(PathBuf::new());
        folders.swap_remove(self.next(folders.len()))
    }

    fn give_up(&mut self, item: &Path) {
        self.see();
        let gone = self.here().into_iter();
        let gone = gone.filter(|(path, _)| path.starts_with(item));
        let gone = gone.filter_map(|(_, size)| size.map(version_of));
        self.given_up_here.extend(gone);
    }

    fn change_here(&mut self) {
        let all = self.here().into_iter().collect::<Vec<_>>();
        let folder = self.some_folder_here();
        let name = self.some_name();
        if !system::may_be_here(name) {
            return;
        }
        let new = folder.join(name);
        let what = self.next(20);
        let some = (!all.is_empty()).then(|| all[self.next(all.len())].clone());
        let done = match (what, some) {
            (0..=3, _) | (_, None) => {
                let version = self.version();
                let free = fs::symlink_metadata(self.at(&new)).is_err();
                let written = free && fs::write(self.at(&new), text(version)).is_ok();
                self.written.extend(written.then_some(version));
                format!("write {new:?} {version} {written}")
            }
            (4, _) => format!("make {new:?} {}", fs::create_dir(self.at(&new)).is_ok()),
            (5..=8, Some((path, Some(_)))) => {
                self.give_up(&path);
                let version = self.version();
                // Some programs write into the file, others put a new one in its place.
                let at = self.at(&path);
                let written = if what < 7 {
                    fs::metadata(&at).is_ok() && fs::write(&at, text(version)).is_ok()
                } else {
                    let new = self.folder.path().join("new");
                    fs::write(&new, text(version)).unwrap();
                    at.exists() && fs::rename(&new, &at).is_ok()
                };
                self.written.extend(written.then_some(version));
                format!("edit {path:?} {version} {written}")
            }
            (5..=13, Some((path, _))) => {
                let moved = !new.starts_with(&path) && rename_new(&self.at(&path), &self.at(&new));
                format!("move {path:?} to {new:?} {moved}")
            }
            (14 | 15, Some((path, size))) => {
                self.give_up(&path);
                let at = self.at(&path);
                let gone = match size {
                    Some(_) => fs::remove_file(at).is_ok(),
                    None => fs::remove_dir_all(at).is_ok(),
                };
                format!("delete {path:?} {gone}")
            }
            (16, Some((path, _))) => {
                system::close(&self.at(&path));
                format!("nobody may read {path:?}")
            }
            (17, Some((path, _))) => {
                // The item goes aside, and a link takes its place.
                self.kept_aside += 1;
                let aside = self.at(Path::new(&format!("aside {}", self.kept_aside)));
                let moved = rename_new(&self.at(&path), &aside);
                let outside = self.folder.path().join("outside");
                let linked = moved && system::link(&outside, &self.at(&path)).is_ok();
                format!("link in the place of {path:?} {linked}")
            }
            (18, Some((path, Some(_)))) => {
                let copied = fs::hard_link(self.at(&path), self.at(&new)).is_ok();
                format!("second name {new:?} for {path:?} {copied}")
            }
            (_, Some(_)) => {
                self.open_everything();
                "open everything".to_string()
            }
        };
        self.log.push(done);
    }

    pub(super) fn change_in_drive(&mut self) {
        let files = self.listing();
        let folders = files
            .iter()
            .filter(|file| file.kind == RemoteFileKind::Folder);
        let mut folders = folders
            .map(|file| Some(file.id.clone()))
            .collect::<Vec<_>>();
        folders.push(None);
        let folder = folders.swap_remove(self.next(folders.len()));
        let name = self.some_name();
        let workspace = self.pair.workspace_id.clone();
        let some = (!files.is_empty()).then(|| files[self.next(files.len())].clone());
        let (token, client) = (self.token.clone(), self.client.clone());
        let done = match (self.next(14), some) {
            (0..=2, _) | (_, None) => {
                let version = self.version();
                let text = text(version);
                let made = self.make_in_drive(folder.as_deref(), name, &text);
                let made = made.map(|made| made.id);
                self.note_in_drive(version, made.is_ok());
                self.came_with
                    .extend(made.iter().map(|id| (version, id.clone())));
                format!("write {name} {version} in {folder:?} {made:?}")
            }
            (3, _) => {
                let made = client.create_folder(&token, &workspace, folder.as_deref(), name);
                let made = self.executor.block_on(made);
                format!("make {name} in {folder:?} {:?}", made.map(|made| made.id))
            }
            (4..=6, Some(file)) if file.kind == RemoteFileKind::File => {
                self.edit_this_in_drive(&file)
            }
            (4..=10, Some(file)) => {
                let (parent, name) = match self.next(2) {
                    0 => (file.parent_id.clone(), name.to_string()),
                    _ => (folder, file.name.clone()),
                };
                let moved = self.move_in_drive(&file, parent.as_deref(), &name);
                format!(
                    "move {} {} to {name} in {parent:?} {moved}",
                    file.name, file.id
                )
            }
            (11 | 12, Some(file)) => {
                // From the menu of the item, or with a tick at it.
                let ticked = self.next(2) == 0;
                let trashed = match ticked {
                    true => self.tick("trash", std::slice::from_ref(&file.id)),
                    false => self.trash_in_drive(&file.id),
                };
                format!("trash {} {} {ticked} {trashed}", file.name, file.id)
            }
            (_, Some(_)) => {
                let trashed = self.trashed.iter().cloned().collect::<Vec<_>>();
                let id = match trashed.len() {
                    0 => return,
                    count => trashed[self.next(count)].clone(),
                };
                let ticked = self.next(2) == 0;
                let back = match ticked {
                    true => self.tick("restore", std::slice::from_ref(&id)),
                    false => {
                        let path = format!("/files/{id}/restore");
                        self.ask("POST", &path, None).is_ok()
                    }
                };
                format!("take {id} out of the trash {ticked} {back}")
            }
        };
        self.log.push(format!("in Drive: {done}"));
        self.listing();
    }

    fn edit_this_in_drive(&mut self, file: &RemoteFile) -> String {
        let version = self.version();
        let text = text(version);
        let edited = self.replace_in_drive(&file.id, file.revision, &text);
        let done = matches!(edited, Ok(ExistingFileTransfer::Updated(_)));
        self.note_in_drive(version, done);
        if done {
            self.came_with.insert(version, file.id.clone());
        }
        let refused = (!done).then_some(edited);
        format!(
            "edit {} {} {version} {done} {refused:?}",
            file.name, file.id
        )
    }

    /// This very item gets a new version or another name, or it goes away.
    pub(super) fn change_this_in_drive(&mut self, file: &RemoteFile) {
        let done = match self.next(6) {
            0..=2 if file.kind == RemoteFileKind::File => self.edit_this_in_drive(file),
            5 => format!("trash {} {}", file.name, self.trash_in_drive(&file.id)),
            _ => {
                let name = self.some_name();
                let moved = self.move_in_drive(file, file.parent_id.as_deref(), name);
                format!("rename {} {} to {name} {moved}", file.name, file.id)
            }
        };
        self.log.push(format!("in Drive, just come: {done}"));
        self.listing();
    }

    pub(super) fn make_in_drive(
        &self,
        folder: Option<&str>,
        name: &str,
        body: &[u8],
    ) -> CoreResult<RemoteFile> {
        self.make_as(&self.token, folder, name, body)
    }

    /// The same by another account.
    pub(super) fn make_as(
        &self,
        token: &str,
        folder: Option<&str>,
        name: &str,
        body: &[u8],
    ) -> CoreResult<RemoteFile> {
        let workspace = &self.pair.workspace_id;
        let (size, other) = (body.len() as u64, CurrentUpload::default());
        let body = Cursor::new(body);
        let made = self
            .client
            .send_new_file(token, workspace, folder, name, body, size, &other);
        self.executor.block_on(made)
    }

    pub(super) fn replace_in_drive(
        &self,
        id: &str,
        revision: i64,
        body: &[u8],
    ) -> CoreResult<ExistingFileTransfer> {
        let (size, other) = (body.len() as u64, CurrentUpload::default());
        let body = Cursor::new(body);
        let (client, token) = (&self.client, &self.token);
        let edited = client.send_replacement(token, id, revision, body, size, &other);
        self.executor.block_on(edited)
    }

    fn note_in_drive(&mut self, version: u64, done: bool) {
        if done {
            self.written.insert(version);
            self.written_in_drive.insert(version);
        } else {
            self.perhaps_in_drive.insert(version);
        }
    }

    pub(super) fn move_in_drive(
        &mut self,
        file: &RemoteFile,
        parent: Option<&str>,
        name: &str,
    ) -> bool {
        let client = self.client.clone();
        let moved = client.move_remote_file(&self.token, &file.id, file.revision, parent, name);
        let moved = self.executor.block_on(moved);
        matches!(moved, Ok(RemoteMoveTransfer::Moved(_)))
    }

    /// Somebody ticks items in the web app.
    pub(super) fn tick(&mut self, action: &str, ids: &[String]) -> bool {
        if action == "trash" {
            self.trashed.extend(ids.iter().cloned());
        }
        let body = serde_json::json!({ "action": action, "file_ids": ids });
        let body = body.to_string();
        self.ask("POST", "/files/bulk", Some(&body)).is_ok()
    }

    pub(super) fn trash_in_drive(&mut self, id: &str) -> bool {
        self.trashed.insert(id.to_string());
        let trashed = self.client.trash_file(&self.token, id);
        self.executor.block_on(trashed).is_ok()
    }

    /// Somebody gives access again. Links and second names stay.
    pub(super) fn open_everything(&mut self) {
        self.held.clear();
        let mut folders = vec![self.pair.local_root.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let kind = fs::symlink_metadata(&path).unwrap().file_type();
                if kind.is_dir() {
                    system::open(&path);
                    folders.push(path);
                } else if kind.is_file() {
                    system::open(&path);
                }
            }
        }
    }

    fn free_name(&mut self) -> String {
        self.kept_aside += 1;
        format!("kept {}", self.kept_aside)
    }

    /// Another name in the same folder.
    fn put_aside(&mut self, path: &Path) {
        let name = self.free_name();
        self.put(path, path.with_file_name(name));
    }

    fn put(&mut self, path: &Path, to: PathBuf) {
        let moved = rename_new(&self.at(path), &self.at(&to));
        self.log
            .push(format!("  put {path:?} aside to {to:?} {moved}"));
    }

    /// The app cannot sync this item. Somebody makes an ordinary one of it.
    fn make_ordinary(&mut self, path: &Path) {
        // Nobody can do that while a program has it open.
        self.held.clear();
        let at = self.at(path);
        let Ok(metadata) = fs::symlink_metadata(&at) else {
            return;
        };
        if metadata.is_symlink() {
            system::remove_link(&at).unwrap();
            self.log.push(format!("  the link {path:?} is gone"));
        } else if metadata.is_file() && system::names_of(&at) > 1 {
            let copy = self.folder.path().join("copy");
            system::open(&at);
            fs::copy(&at, &copy).unwrap();
            fs::rename(copy, at).unwrap();
        } else if system::is_closed(&at) {
            system::open(&at);
        } else {
            self.put_aside(path);
        }
    }

    /// A button of the question, as the app carries it out.
    pub(super) fn choose(&mut self, item: &ReviewItem, action: ReviewAction) {
        if action == ReviewAction::DeleteFromDrive {
            let baseline = self.state().baseline;
            let mut known = baseline.values();
            let saved = known.find(|saved| saved.relative_path == item.relative_path);
            self.trashed
                .extend(saved.map(|saved| saved.remote_id.clone()));
        }
        let action = serde_json::to_string(&action).unwrap();
        self.log.push(format!("  choose {action} for {}", item.id));
        self.step(Some(format!("{action}|{}", item.id)), Kill::Never, |_| ());
    }

    /// One of the ways that the question names.
    pub(super) fn answer(&mut self, item: &ReviewItem) {
        self.log
            .push(format!("asked {} {:?}", item.id, item.summary));
        let path = item.relative_path.clone();
        match item.kind {
            ReviewKind::RemoteDeletion | ReviewKind::LocalDeletion => {
                let way = self.next(item.actions.len() + 1);
                match item.actions.get(way) {
                    Some(action) => self.choose(item, *action),
                    // Or without a button.
                    None if item.kind == ReviewKind::RemoteDeletion => self.put_aside(&path),
                    None => {
                        let baseline = self.state().baseline;
                        let mut known = baseline.values();
                        let saved = known.find(|saved| saved.relative_path == path);
                        let id = saved
                            .expect("a saved item for the buttons")
                            .remote_id
                            .clone();
                        self.trash_in_drive(&id);
                    }
                }
            }
            ReviewKind::ContentConflict => match item.id.strip_prefix("ContentConflict:") {
                Some(mine) => {
                    let mine = PathBuf::from(mine);
                    if self.next(2) == 0 {
                        self.give_up(&path);
                        fs::remove_file(self.at(&path)).ok();
                    }
                    match self.next(3) {
                        0 => self.put_aside(&mine),
                        1 => {
                            self.give_up(&mine);
                            fs::remove_file(self.at(&mine)).ok();
                        }
                        _ => self.keep_only_mine(&mine),
                    }
                }
                // Only the next look at it ends this one.
                None => {
                    self.step(Some("recheck".to_string()), Kill::Never, |_| ());
                }
            },
            ReviewKind::PathConflict => {
                let text = &item.summary;
                let named = text.split(['\u{201c}', '\u{201d}']).skip(1).step_by(2);
                let named = named.map(PathBuf::from).collect::<Vec<_>>();
                if text.contains("cannot be synced") || text.contains("cannot move with") {
                    let last = named.last().expect("the item in the way").clone();
                    return self.make_ordinary(&last);
                }
                let all = std::iter::once(path).chain(named);
                let here = all.filter(|path| fs::symlink_metadata(self.at(path)).is_ok());
                let here = here.collect::<Vec<_>>();
                if here.is_empty() {
                    // The pass that would have seen the answer has not ended.
                    assert!(self.state().work_left, "it names nothing here: {text}");
                    return;
                }
                let one = here[self.next(here.len())].clone();
                if text.contains("out of there") {
                    let name = self.free_name();
                    return self.put(&one, PathBuf::from(name));
                }
                self.put_aside(&one);
            }
            ReviewKind::UnsafePath => match item.id.split_once(':') {
                Some(("remote-path", id)) => {
                    let files = self.listing();
                    let file = files.iter().find(|file| file.id == id);
                    let file = file.expect("the item that is asked about").clone();
                    let name = self.free_name();
                    let done = self.move_in_drive(&file, file.parent_id.as_deref(), &name);
                    self.log
                        .push(format!("  rename {id} in Drive to {name} {done}"));
                }
                _ => self.make_ordinary(&path),
            },
            _ => panic!("unexpected question {item:?}"),
        }
    }

    /// As the question says: move it out, wait for the one from Drive, copy it over.
    fn keep_only_mine(&mut self, mine: &Path) {
        let aside = self.folder.path().join("mine");
        if fs::rename(self.at(mine), &aside).is_err() {
            return;
        }
        // Somebody has put a link in its place since. There is nothing in it to copy back.
        if fs::symlink_metadata(&aside).unwrap().is_symlink() {
            return system::remove_link(&aside).unwrap();
        }
        // Nobody may have been allowed to read it.
        system::open(&aside);
        for _ in 0..3 {
            self.pass(Kill::Never);
        }
        if self.at(mine).is_file() {
            self.give_up(mine);
            fs::copy(&aside, self.at(mine)).unwrap();
        } else {
            let name = self.free_name();
            fs::copy(&aside, self.at(Path::new(&name))).unwrap();
        }
        self.log.push(format!("  mine is back at {mine:?}"));
    }

    /// Everything that was trashed is found there, and a person gets it back.
    pub(super) fn take_out_of_the_trash(&mut self, mut gone: Vec<String>) {
        for _ in 0..8 {
            for id in &gone {
                self.ask("POST", &format!("/files/{id}/restore"), None).ok();
            }
            let live = self.listing();
            gone.retain(|id| !live.iter().any(|file| file.id == *id));
            if gone.is_empty() {
                return;
            }
            // Something else has the name now. The trash knows the last name of an
            // item, also when the app has moved it just before.
            let all = self.ask("GET", "/files", None).expect("all files");
            for id in &gone {
                let mut all = all["files"].as_array().unwrap().iter();
                let Some(old) = all.find(|file| file["id"] == id.as_str()) else {
                    continue;
                };
                let name = old["name"].as_str().unwrap();
                let taken = live.iter().find(|file| {
                    file.parent_id.as_deref() == old["parent_id"].as_str()
                        && file.name.eq_ignore_ascii_case(name)
                });
                if let Some(taken) = taken {
                    let name = self.free_name();
                    self.move_in_drive(taken, taken.parent_id.as_deref(), &name);
                }
            }
        }
        panic!("nobody gets these out of the trash: {gone:?}");
    }
}
