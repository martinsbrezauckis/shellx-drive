//! The folder in Drive that a large file is on its way to changes meanwhile. The
//! file arrives in the folder it was planned for, wherever that is now, or nowhere.

use shellx_drive_desktop_core::ReviewKind;

use super::*;

/// What becomes of the folder in Drive that a large file is on its way to.
#[derive(Clone, Copy, Debug)]
enum Target {
    /// Into another folder.
    Moved,
    /// It and another folder take each other's names.
    Exchanged,
    /// Into the trash and out again, before the app asks for anything.
    Trashed,
    /// The same, and the app runs in between.
    TrashedForAWhile,
    /// This account may only look for a while.
    ViewerForAWhile,
}

impl Films {
    /// Two folders that this app knows.
    fn with_other_folder() -> Self {
        let mut films = Self::new();
        fs::create_dir(films.it.pair.local_root.join("other")).unwrap();
        films.it.rest("the other folder");
        films
    }

    fn row(&mut self, id: &str) -> RemoteFile {
        let files = self.it.listing();
        files.into_iter().find(|file| file.id == id).unwrap()
    }

    fn rename_in_drive(&mut self, id: &str, name: &str) {
        let row = self.row(id);
        assert!(self.it.move_in_drive(&row, None, name));
    }

    /// Returns the ID of the folder that the file was planned for.
    fn change_target(&mut self, what: Target) -> String {
        let id = self.it.in_drive(&self.folder).unwrap().id;
        let other = self.it.in_drive(Path::new("other")).unwrap().id;
        let name = self.folder.to_str().unwrap().to_string();
        let folder = format!("/files/{id}");
        match what {
            Target::Moved => {
                let row = self.row(&id);
                assert!(self.it.move_in_drive(&row, Some(&other), &name));
            }
            Target::Exchanged => {
                self.rename_in_drive(&id, "for a moment");
                self.rename_in_drive(&other, &name);
                self.rename_in_drive(&id, "other");
            }
            Target::Trashed | Target::TrashedForAWhile => {
                let trash = format!("{folder}/trash");
                self.it.ask("POST", &trash, None).unwrap();
                if matches!(what, Target::Trashed) {
                    self.give_back(what, &id);
                }
            }
            Target::ViewerForAWhile => self.it.become_a("viewer"),
        }
        id
    }

    fn give_back(&mut self, what: Target, id: &str) {
        match what {
            Target::Trashed | Target::TrashedForAWhile => {
                let restore = format!("/files/{id}/restore");
                self.it.ask("POST", &restore, None).unwrap();
            }
            Target::ViewerForAWhile => self.it.become_a("editor"),
            Target::Moved | Target::Exchanged => {}
        }
    }

    fn assert_nowhere_else(&mut self, id: &str, case: &str) {
        for file in self.it.listing() {
            let right =
                file.kind == RemoteFileKind::Folder || file.parent_id.as_deref() == Some(id);
            assert!(right, "{case}: {file:?}\n{}", self.it.log.join("\n"));
        }
    }

    /// Passes to the end, then the file is once in Drive, in the planned folder.
    fn check_target(&mut self, what: Target, id: &str, body: &[u8], case: &str) {
        self.assert_nowhere_else(id, case);
        if matches!(what, Target::TrashedForAWhile | Target::ViewerForAWhile) {
            for _ in 0..2 {
                let pass = self.it.begin_watched(None);
                self.it.end_watched(pass, Kill::Never);
            }
            self.give_back(what, id);
        }
        if matches!(what, Target::Exchanged) {
            // Two folders here cannot take each other's names without a person.
            for _ in 0..2 {
                self.it.pass(Kill::Never);
                self.assert_nowhere_else(id, case);
            }
            self.it.settle();
        }
        self.it.rest(case);
        let files = self.it.listing();
        let films = files
            .iter()
            .filter(|file| file.kind == RemoteFileKind::File);
        let films = films.collect::<Vec<_>>();
        assert_eq!(films.len(), 1, "{case}: {films:?}");
        assert_eq!(films[0].parent_id.as_deref(), Some(id), "{case}");
        let there = self.it.there().into_iter();
        let path = there
            .filter(|(_, size)| size.is_some())
            .map(|(path, _)| path)
            .next();
        self.it.check_film(&path.unwrap(), body, case);
    }
}

impl Story {
    /// The administrator of the server gives this account another role. The owner of
    /// a workspace cannot lose his, so somebody else owns it first.
    fn become_a(&mut self, role: &str) {
        let give = |story: &Self, email: &str, role: &str| {
            let body = serde_json::json!({ "email": email, "role": role });
            story.admin("POST", "members", body.to_string())
        };
        let me = self.pair.account_email.clone();
        if give(self, &me, role).is_err() {
            give(self, "owner@example.test", "editor").unwrap();
            let path = format!("/workspaces/{}/transfer-owner", self.pair.workspace_id);
            let owner = Some(r#"{"email":"owner@example.test"}"#);
            self.ask("POST", &path, owner).unwrap();
            give(self, &me, role).unwrap();
        }
    }
}

const TARGETS: [Target; 5] = [
    Target::Moved,
    Target::Exchanged,
    Target::Trashed,
    Target::TrashedForAWhile,
    Target::ViewerForAWhile,
];

/// The pass waits at one request while the folder changes, and goes on.
fn target_changes_at(what: Target, when: When, case: &str) {
    let mut films = Films::with_other_folder();
    let (_, body) = films.next(false);
    let mut pass = films.it.begin_watched(Some((when, Cut::Hold)));
    assert!(films.it.stopped(&mut pass), "{case}");
    plan().watching = false;
    let id = films.change_target(what);
    plan().watching = true;
    films.it.end_watched(pass, Kill::Never);
    let seen = plan().seen.clone();
    let pieces = seen.iter().filter(|line| line.starts_with("PUT /uploads"));
    // The last piece is the one that makes the file. The folder is looked at first.
    let pieces = pieces.count();
    assert!(
        matches!(what, Target::Trashed) || pieces < 4,
        "{case}: {seen:?}"
    );
    films.check_target(what, &id, &body, case);
}

#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_large_file_stays_with_its_folder_while_its_pieces_go_up() {
    for what in TARGETS {
        for piece in [0, 1, 2] {
            let case = format!("{what:?} at piece {piece}");
            target_changes_at(what, When::Piece(piece), &case);
        }
    }
}

#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_large_file_stays_with_its_folder_while_the_app_is_dead() {
    for what in TARGETS {
        for request in [4, 5] {
            let case = format!("{what:?}, killed at request {request}");
            let mut films = Films::with_other_folder();
            let (_, body) = films.next(false);
            assert!(films.it.killed_at(request, Cut::Before), "{case}");
            let id = films.change_target(what);
            films.check_target(what, &id, &body, &case);
        }
    }
}

/// An upload belongs to its folder and its item, not to the path. When the folder has
/// moved, in Drive or here, only the rest goes up.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_large_file_goes_on_where_it_stopped_when_its_folder_has_moved() {
    for changed in [false, true] {
        for (dead, here) in [(true, false), (true, true), (false, false)] {
            let case = format!("changed {changed}, dead {dead}, moved here {here}");
            let mut films = Films::with_other_folder();
            let (path, body) = films.next(changed);
            let id = films.it.in_drive(&films.folder).unwrap().id;
            let cut = if dead { Cut::Before } else { Cut::Hold };
            let stop = Some((When::Piece(2), cut));
            let mut pass = films.it.begin_watched(stop);
            assert!(films.it.stopped(&mut pass), "{case}");
            let pass = match dead {
                true => {
                    films.it.end_watched(pass, Kill::After(Duration::ZERO));
                    None
                }
                false => Some(pass),
            };
            plan().watching = false;
            if here {
                let root = &films.it.pair.local_root;
                fs::rename(root.join(&films.folder), root.join("other/films")).unwrap();
            } else {
                films.change_target(Target::Moved);
            }
            if let Some(pass) = pass {
                plan().watching = true;
                films.it.end_watched(pass, Kill::Never);
            }
            films.it.rest(&case);
            let sent = plan().sent;
            let place = Path::new("other").join(if here {
                Path::new("films")
            } else {
                &films.folder
            });
            let place = place.join(path.file_name().unwrap());
            films.it.check_film(&place, &body, &case);
            let files = films.it.listing();
            let film = files.iter().find(|file| file.kind == RemoteFileKind::File);
            assert_eq!(film.unwrap().parent_id.as_ref(), Some(&id), "{case}");
            // The piece that the killed one had on its way goes twice.
            let lost = if dead { PIECE } else { 0 };
            assert_eq!(sent, SIZE + lost, "{case}: {:?}", plan().seen);
        }
    }
}

/// The file cannot be read, so nothing of it is planned, and its folder moves. The upload
/// waits for it, wherever it is. A folder that moved in Drive follows here only when the
/// file can be read again.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn an_upload_waits_for_its_file_also_when_the_folder_moves() {
    for (changed, here) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("changed {changed}, moved here {here}");
        let mut films = Films::with_other_folder();
        let (path, body) = films.next(changed);
        assert!(films.it.killed_at(5, Cut::Before), "{case}");
        let root = films.it.pair.local_root.clone();
        let moved = Path::new("other").join(&path);
        if here {
            let to = Path::new("other").join(&films.folder);
            fs::rename(root.join(&films.folder), root.join(to)).unwrap();
        } else {
            films.change_target(Target::Moved);
        }
        let place = root.join(if here { &moved } else { &path });
        system::close(&place);
        for pass in 0..3 {
            films.it.pass(Kill::Never);
            assert_eq!(films.it.open_sessions().len(), 1, "{case}, pass {pass}");
        }
        system::open(&place);
        films.it.rest(&case);
        films.it.check_film(&moved, &body, &case);
        let sent = plan().sent;
        assert!(sent <= SIZE + PIECE, "{case}: {sent} bytes");
    }
}

/// The plan is made, and its folder is another one before the first request of the
/// upload: for one that begins and for one that goes on.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_large_file_never_goes_to_another_folder_of_that_name() {
    for what in [Target::Moved, Target::Exchanged] {
        target_changes_at(what, When::Request(1), &format!("{what:?} after the plan"));
        let case = format!("{what:?} after the plan of the next pass");
        let mut films = Films::with_other_folder();
        let (_, body) = films.next(false);
        assert!(films.it.killed_at(5, Cut::Before), "{case}");
        let mut pass = films.it.begin_watched(Some((When::Request(1), Cut::Hold)));
        assert!(films.it.stopped(&mut pass), "{case}");
        plan().watching = false;
        let id = films.change_target(what);
        plan().watching = true;
        films.it.end_watched(pass, Kill::Never);
        films.check_target(what, &id, &body, &case);
    }
}

/// A folder of somebody else that this account may edit, as the only location.
struct Shared {
    owner: Story,
    films: Films,
    grant: String,
}

impl Shared {
    fn new() -> Self {
        // The films come first: the line to the server begins with them.
        let (mut films, owner) = (Films::new(), Story::new(2));
        let (workspace, token) = (&owner.pair.workspace_id, &owner.token);
        let made = owner.client.create_folder(token, workspace, None, "shared");
        let id = owner.executor.block_on(made).unwrap().id;
        let grant = give(&owner, &id, &films.it.pair.account_email);
        let it = &mut films.it;
        let roots = it
            .executor
            .block_on(it.client.discover_sync_roots(&it.token));
        let mut roots = roots.unwrap().into_iter();
        let root = roots.find(|root| root.root_file_id.as_deref() == Some(id.as_str()));
        it.root = root.expect("the shared folder");
        let local_root = it.folder.path().join("Shared");
        fs::create_dir(&local_root).unwrap();
        let identity = system::identity_of(&local_root);
        it.pair = SyncPair {
            workspace_id: it.root.workspace_id.clone(),
            remote_root_id: Some(id),
            remote_root_name: Some("shared".to_string()),
            local_root,
            local_root_identity: Some(identity),
            ..it.pair.clone()
        };
        system::mark(&it.pair.local_root, &PairMarker::from(&it.pair));
        let mut state = DesktopState::default();
        state.configure_pair(it.pair.clone()).unwrap();
        state.record_sync_root(&it.pair, it.root.clone()).unwrap();
        it.store().save(&state).unwrap();
        films.folder = PathBuf::new();
        Self {
            owner,
            films,
            grant,
        }
    }

    fn take_away(&mut self) {
        let grant = format!("/human-grants/{}", self.grant);
        self.owner.ask("DELETE", &grant, None).unwrap();
    }

    /// The files that the owner sees.
    fn files(&mut self) -> Vec<RemoteFile> {
        let files = self.owner.listing().into_iter();
        files
            .filter(|file| file.kind == RemoteFileKind::File)
            .collect()
    }
}

fn give(owner: &Story, folder: &str, account: &str) -> String {
    let body = serde_json::json!({
        "principal_kind": "account", "principal_ref": account, "role": "editor"
    });
    let path = format!("/files/{folder}/human-grants");
    let made = owner.ask("POST", &path, Some(&body.to_string())).unwrap();
    made["grant"]["id"].as_str().unwrap().to_string()
}

/// The owner takes the folder back while the file is on its way to it. Nothing
/// arrives there, the file here stays as it is, and the person is told.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn nothing_arrives_in_a_folder_that_is_no_longer_shared() {
    for (at, dead) in [(1, false), (3, false), (2, true)] {
        let case = format!("piece {at}, dead {dead}");
        let mut shared = Shared::new();
        let (path, body) = shared.films.next(false);
        let here = shared.films.it.pair.local_root.join(&path);
        let cut = if dead { Cut::Before } else { Cut::Hold };
        let stop = Some((When::Piece(at), cut));
        let mut pass = shared.films.it.begin_watched(stop);
        assert!(shared.films.it.stopped(&mut pass), "{case}");
        if dead {
            shared
                .films
                .it
                .end_watched(pass, Kill::After(Duration::ZERO));
            shared.take_away();
        } else {
            shared.take_away();
            shared.films.it.end_watched(pass, Kill::Never);
        }
        for _ in 0..2 {
            assert_eq!(shared.files(), [], "{case}");
            let pass = shared.films.it.begin_watched(None);
            shared.films.it.end_watched(pass, Kill::Never);
        }
        assert_eq!(shared.files(), [], "{case}");
        assert_eq!(fs::read(&here).unwrap(), body, "{case}");
        assert_eq!(shared.films.it.staged_copies(), 0, "{case}");
        let reviews = shared.films.it.state().reviews;
        let kinds = reviews
            .into_iter()
            .map(|review| review.kind)
            .collect::<Vec<_>>();
        assert_eq!(kinds, [ReviewKind::AccessRemoved], "{case}");
    }
}
