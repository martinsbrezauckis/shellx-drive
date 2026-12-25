//! Large files that are killed and changed in the middle of their upload.
//!
//! As in the stories, every pass is a process of its own and is killed for real: at
//! each request, before it, in the middle of it, while Drive is at work and right
//! after the answer. What the app sends is counted.
//!
//! The TLS front of the server has to lead to a free port of this computer. This
//! test carries every request from there to the server:
//!
//! ```text
//! DRIVE_STORY_LINE=<that port>:<port of the server>
//! ```

use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{Mutex, MutexGuard, OnceLock},
    time::Instant,
};

use shellx_drive_desktop_core::hash_reader_bounded;

use super::*;

#[path = "uploads/places.rs"]
mod places;
#[path = "uploads/quiet.rs"]
mod quiet;
#[path = "uploads/stopped.rs"]
mod stopped;

const PIECE: usize = 512 * 1024;
const SIZE: usize = 3 * PIECE + 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// The process is killed before Drive gets the request.
    Before,
    /// Drive gets the first half of it.
    Middle,
    /// Drive has got it and begins to work.
    Sent,
    /// Drive has done it, and nobody hears of that.
    Work,
    /// The answer is on its way to the process, which is killed at once.
    Answer,
    /// The request waits while something else happens.
    Hold,
    /// The second half of the answer trickles in.
    Slow,
}

/// How many requests `system::begin` makes: one, for the rights to all locations.
const ASKED_BEFORE: usize = 1;

#[derive(Clone, Copy, Debug)]
enum When {
    /// Any request of the pass, the first one is 0. See `ASKED_BEFORE`.
    Request(usize),
    /// A piece of an upload.
    Piece(usize),
    /// The first rename or move in Drive.
    Move,
    /// The content of a file from Drive.
    Body,
}

#[derive(Default)]
struct Plan {
    /// A pass runs. Requests of the test itself are not counted.
    watching: bool,
    seen: Vec<String>,
    /// Bytes of file content that the app has sent, also those that got lost.
    sent: usize,
    /// Bytes of all answers, with their heads.
    got: usize,
    stop: Option<(When, Cut)>,
    reached: bool,
    go: bool,
    /// What went wrong on the line that nobody wanted.
    trouble: Vec<String>,
}

fn plan() -> MutexGuard<'static, Plan> {
    static PLAN: OnceLock<Mutex<Plan>> = OnceLock::new();
    let plan = PLAN.get_or_init(|| {
        let ports = setting("DRIVE_STORY_LINE").expect("DRIVE_STORY_LINE");
        let (front, server) = ports.split_once(':').unwrap();
        let listener = TcpListener::bind(format!("127.0.0.1:{front}")).unwrap();
        let server = format!("127.0.0.1:{server}");
        std::thread::spawn(move || {
            for app in listener.incoming() {
                let server = server.clone();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    if let Err(error) = carry(app.unwrap(), &server, &mut line) {
                        plan().trouble.push(format!("{line}: {error}"));
                    }
                });
            }
        });
        Mutex::default()
    });
    plan.lock().unwrap()
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let since = Instant::now();
    while !done() {
        assert!(since.elapsed() < Duration::from_secs(120), "it never comes");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The head of a request or an answer, and all of it with the content that it announces.
/// Without a length it ends with the connection.
fn read_all(from: &mut TcpStream) -> io::Result<(Vec<u8>, usize)> {
    let (mut bytes, mut buffer) = (Vec::new(), vec![0; 64 * 1024]);
    let mut whole: Option<(usize, Option<usize>)> = None;
    loop {
        if let Some((head, all)) = whole {
            if all.is_some_and(|all| bytes.len() >= all) {
                return Ok((bytes, head));
            }
        } else if let Some(at) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            let text = String::from_utf8_lossy(&bytes[..at]).to_ascii_lowercase();
            let length = text.split("\r\ncontent-length:").nth(1);
            let length = length.map(|rest| rest.lines().next().unwrap().trim());
            let length = length.map(|length| length.parse::<usize>().unwrap());
            let is_request = !text.starts_with("http/");
            let none = is_request.then_some(0);
            whole = Some((at + 4, length.or(none).map(|length| at + 4 + length)));
            continue;
        }
        let read = from.read(&mut buffer)?;
        if read == 0 {
            return match whole {
                Some((head, None)) => Ok((bytes, head)),
                _ if bytes.is_empty() => Err(io::ErrorKind::UnexpectedEof.into()),
                _ => Err(io::Error::other(format!("cut after {} bytes", bytes.len()))),
            };
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
}

fn content_in(body: &[u8]) -> usize {
    let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let coded = body["content_base64"].as_str().unwrap_or("");
    coded.len() / 4 * 3 - coded.bytes().filter(|byte| *byte == b'=').count()
}

/// One request and its answer. `line` is the first line of the request.
fn carry(mut app: TcpStream, server: &str, line: &mut String) -> io::Result<()> {
    let (mut request, head) = match read_all(&mut app) {
        // Somebody looks whether anybody is there.
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
        read => read?,
    };
    let first = request.split(|byte| *byte == b'\r').next();
    *line = String::from_utf8_lossy(first.unwrap()).into_owned();
    let is_piece = |line: &str| line.starts_with("PUT /uploads/resumable/");
    let cut = {
        let mut plan = plan();
        let counted = plan.watching;
        if counted {
            plan.seen.push(line.clone());
            plan.sent += content_in(&request[head..]);
        }
        let number = plan.seen.len();
        let pieces = plan.seen.iter().filter(|line| is_piece(line)).count();
        let stop = plan.stop.filter(|(when, _)| {
            counted
                && match when {
                    When::Request(at) => number == ASKED_BEFORE + at + 1,
                    When::Piece(at) => is_piece(line) && pieces == at + 1,
                    When::Move => line.starts_with("PATCH /files/"),
                    When::Body => line.starts_with("GET /files/") && line.contains("/content"),
                }
        });
        stop.map(|(_, cut)| cut)
    };
    let reached = || {
        plan().reached = true;
        wait_until(|| plan().go);
    };
    match cut {
        Some(Cut::Before) => {
            reached();
            return Ok(());
        }
        Some(Cut::Hold) => reached(),
        _ => {}
    }
    request.splice(head - 2..head - 2, *b"Connection: close\r\n");
    let mut server = TcpStream::connect(server)?;
    if cut == Some(Cut::Middle) {
        server.write_all(&request[..request.len() / 2])?;
        server.shutdown(Shutdown::Both).ok();
        reached();
        return Ok(());
    }
    server.write_all(&request)?;
    if cut == Some(Cut::Sent) {
        reached();
    }
    let (answer, _) = read_all(&mut server)?;
    plan().got += answer.len();
    if cut == Some(Cut::Work) {
        reached();
        return Ok(());
    }
    if cut == Some(Cut::Slow) {
        let (first, rest) = answer.split_at(answer.len() / 2);
        app.write_all(first)?;
        plan().reached = true;
        for part in rest.chunks(16 * 1024) {
            std::thread::sleep(Duration::from_millis(50));
            app.write_all(part)?;
        }
    } else {
        app.write_all(&answer)?;
    }
    if cut == Some(Cut::Answer) {
        reached();
    }
    // Whoever closes first can take away what is still on its way to the other one.
    app.shutdown(Shutdown::Write).ok();
    app.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let _closed = app.read(&mut [0]);
    Ok(())
}

/// Bytes that are no text and different in every piece.
fn film(number: usize, size: usize) -> Vec<u8> {
    let bytes = (0..size).map(|at| (at / 251 + at * 7 + number * 13) as u8 | 0x80);
    bytes.collect()
}

/// The requests of a pass without their numbers.
fn short(seen: &[String]) -> Vec<String> {
    let seen = seen.iter().map(|line| {
        let mut parts = line.split([' ', '/', '?']).filter(|part| !part.is_empty());
        let method = parts.next().unwrap_or_default();
        let words = parts.filter(|part| part.bytes().all(|byte| byte.is_ascii_lowercase()));
        let words = words.collect::<Vec<_>>().join("/");
        format!("{method} {words}")
    });
    seen.collect()
}

/// What the app asks while this happens, and how many bytes come back.
fn asked_in(happens: impl FnOnce()) -> (Vec<String>, usize) {
    let mut line = plan();
    (line.seen, line.got, line.stop, line.watching) = (Vec::new(), 0, None, true);
    drop(line);
    happens();
    let mut line = plan();
    line.watching = false;
    assert!(line.trouble.is_empty(), "{:?}", line.trouble);
    (short(&line.seen), line.got)
}

impl Story {
    fn begin_watched(&mut self, stop: Option<(When, Cut)>) -> Child {
        self.begin_passes(stop, 1)
    }

    /// So many passes of one program that keeps running.
    fn begin_passes(&mut self, stop: Option<(When, Cut)>, count: usize) -> Child {
        let mut plan = plan();
        plan.seen.clear();
        (plan.watching, plan.stop) = (true, stop);
        (plan.reached, plan.go) = (false, false);
        drop(plan);
        let mut command = self.command(None, Kill::Never);
        let command = command.env("DRIVE_STORY_PASSES", count.to_string());
        command.spawn().unwrap()
    }

    /// Returns false when the pass ends before that request.
    fn stopped(&mut self, child: &mut Child) -> bool {
        wait_until(|| plan().reached || child.try_wait().unwrap().is_some());
        plan().reached
    }

    fn end_watched(&mut self, child: Child, kill: Kill) {
        if matches!(kill, Kill::Never) {
            plan().go = true;
        }
        self.end(child, kill);
        let mut plan = plan();
        (plan.watching, plan.go) = (false, true);
        let trouble = plan.trouble.drain(..).map(|text| format!("  LINE {text}"));
        self.log.extend(trouble);
        let asked = short(&plan.seen).join(", ");
        self.log.push(format!("  asked {asked}"));
    }

    /// Kill the pass at this request. Returns whether it got there.
    fn killed_at(&mut self, at: usize, cut: Cut) -> bool {
        let mut child = self.begin_watched(Some((When::Request(at), cut)));
        let reached = self.stopped(&mut child);
        let kill = match reached {
            true => Kill::After(Duration::ZERO),
            false => Kill::Never,
        };
        self.end_watched(child, kill);
        reached
    }

    /// Passes until nothing is left to do. Nobody is asked anything.
    fn rest(&mut self, case: &str) {
        let mut quiet = 0;
        for _ in 0..12 {
            let pass = self.begin_watched(None);
            self.end_watched(pass, Kill::Never);
            let state = self.state();
            assert_eq!(state.reviews, [], "{case}\n{}", self.log.join("\n"));
            let done = !state.work_left
                && state.last_error.is_none()
                && state.last_successful_sync.is_some();
            quiet = if done { quiet + 1 } else { 0 };
            if quiet == 2 {
                return;
            }
        }
        panic!("{case}: it never comes to rest\n{}", self.log.join("\n"));
    }

    fn save_here(&mut self, path: &Path, body: &[u8]) {
        // As most programs do: a new file takes the place of the old one.
        let new = self.folder.path().join("new");
        fs::write(&new, body).unwrap();
        fs::rename(&new, self.pair.local_root.join(path)).unwrap();
    }

    fn in_drive(&mut self, path: &Path) -> Option<RemoteFile> {
        let files = self.listing();
        let mut parent = None;
        let mut found = None;
        for name in path {
            let mut rows = files.iter();
            let row = rows.find(|row| row.parent_id == parent && *row.name == *name);
            found = row.cloned();
            parent = Some(found.as_ref()?.id.clone());
        }
        found
    }

    /// Exactly one file, with this content, and no upload is left open.
    fn check_film(&mut self, path: &Path, body: &[u8], case: &str) {
        let case = format!("{case}\n{}\n{:?}", self.log.join("\n"), plan().seen);
        assert_eq!(self.here(), self.there(), "{case}");
        let hash = hash_reader_bounded(body, u64::MAX).unwrap().0;
        let files = self.listing();
        let same = files
            .iter()
            .filter(|file| file.content_hash.as_deref() == Some(hash.as_str()));
        assert_eq!(same.count(), 1, "{case}");
        let file = self.in_drive(path).expect(&case);
        assert_eq!(file.content_hash.as_deref(), Some(hash.as_str()), "{case}");
        assert_eq!(
            fs::read(self.pair.local_root.join(path)).unwrap(),
            body,
            "{case}"
        );
        assert_eq!(self.staged_copies(), 0, "{case}");
        for session in self.open_sessions() {
            // One that Drive has made and could not tell anybody about.
            assert_eq!(session["received_bytes"], 0, "{case}: {session}");
            let id = session["id"].as_str().unwrap();
            let cancel = format!("/uploads/resumable/{id}/cancel");
            self.ask("POST", &cancel, Some("{}")).expect(&case);
        }
        let saved = fs::read_to_string(self.folder.path().join("uploads.json"));
        let saved = saved.unwrap_or_default();
        assert!(
            !saved.contains("\"open\"") && !saved.contains("\"hidden\""),
            "{case}: {saved}"
        );
    }

    /// The private copies that the pieces are read from.
    fn staged_copies(&self) -> usize {
        let folder = |path: &Path| {
            fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
        };
        let areas = folder(self.folder.path()).filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            name.starts_with(".shellx-drive-upload-staging")
        });
        let batches = areas.flat_map(|area| folder(&area).collect::<Vec<_>>());
        batches
            .filter(|batch| batch.join("payload").exists())
            .count()
    }

    fn sign_in_again(&mut self) {
        let login = serde_json::json!({
            "email": self.pair.account_email, "password": "only-for-this-test-2026"
        });
        let server = &self.pair.server_url;
        let session = ask_patiently(server, &self.token, "/auth/login", &login.to_string());
        self.token = session["token"].as_str().unwrap().to_string();
    }

    fn open_sessions(&self) -> Vec<serde_json::Value> {
        let path = format!("/workspaces/{}/uploads", self.pair.workspace_id);
        let answer = self.ask("GET", &path, None).unwrap();
        let mut sessions = answer["sessions"].as_array().unwrap().clone();
        sessions.retain(|session| session["completed"] == false && session["canceled"] == false);
        sessions
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Meanwhile {
    Nothing,
    Edited,
    Renamed,
    FolderRenamed,
    FolderRenamedInDrive,
    /// Only a file that Drive has already.
    RenamedInDrive,
}

/// A location with one folder, and a film in it that is new or was changed.
struct Films {
    it: Story,
    folder: PathBuf,
    number: usize,
}

impl Films {
    fn new() -> Self {
        drop(plan());
        let mut it = Story::new(1);
        let folder = PathBuf::from("films 0");
        fs::create_dir(it.pair.local_root.join(&folder)).unwrap();
        it.rest("the folder");
        Self {
            it,
            folder,
            number: 0,
        }
    }

    fn next(&mut self, changed: bool) -> (PathBuf, Vec<u8>) {
        self.number += 1;
        let path = self.folder.join(format!("film {}.bin", self.number));
        if changed {
            self.it.save_here(&path, &film(self.number, 1000));
            self.it.rest("the first version");
        }
        let body = film(self.number, SIZE);
        self.it.save_here(&path, &body);
        self.it.log.clear();
        plan().sent = 0;
        (path, body)
    }

    fn change(&mut self, what: Meanwhile, path: &mut PathBuf, body: &mut Vec<u8>) {
        let root = self.it.pair.local_root.clone();
        let other = PathBuf::from(format!("films {}", self.number));
        let name = path.file_name().unwrap().to_os_string();
        match what {
            Meanwhile::Nothing => {}
            Meanwhile::Edited => {
                *body = film(self.number + 500, SIZE + 1);
                self.it.save_here(path, body);
            }
            Meanwhile::Renamed => {
                let to = self.folder.join(format!("cut {}.bin", self.number));
                fs::rename(root.join(&*path), root.join(&to)).unwrap();
                *path = to;
            }
            Meanwhile::FolderRenamed => {
                fs::rename(root.join(&self.folder), root.join(&other)).unwrap();
                *path = other.join(name);
                self.folder = other;
            }
            Meanwhile::RenamedInDrive => {
                let file = self.it.in_drive(path).unwrap();
                let to = format!("cut {}.bin", self.number);
                let parent = file.parent_id.clone();
                assert!(self.it.move_in_drive(&file, parent.as_deref(), &to));
                *path = self.folder.join(to);
            }
            Meanwhile::FolderRenamedInDrive => {
                let folder = self.it.in_drive(&self.folder).unwrap();
                let name_there = other.to_str().unwrap();
                assert!(self.it.move_in_drive(&folder, None, name_there));
                *path = other.join(name);
                self.folder = other;
            }
        }
    }

    /// Both sides forget it, so that the next case begins as this one did.
    fn clear(&mut self, path: &Path) {
        let file = self.it.in_drive(path).unwrap();
        let trash = format!("/files/{}/trash", file.id);
        self.it.ask("POST", &trash, None).unwrap();
        fs::remove_file(self.it.pair.local_root.join(path)).unwrap();
        self.it.rest("cleared");
    }
}

/// Killed at every request of the pass, in every way, and started again.
fn killed_everywhere(what: Meanwhile) {
    let mut films = Films::new();
    let mut cases = 0;
    // A synced file that was edited and renamed is a question in any case.
    let with_changed = what != Meanwhile::Renamed;
    for changed in [false, true]
        .into_iter()
        .take(1 + usize::from(with_changed))
    {
        for cut in [Cut::Before, Cut::Middle, Cut::Work, Cut::Answer] {
            for at in 0.. {
                let case = format!("{what:?}, changed {changed}, {cut:?} at {at}");
                let (mut path, mut body) = films.next(changed);
                let reached = films.it.killed_at(at, cut);
                let before = plan().sent;
                films.change(what, &mut path, &mut body);
                films.it.rest(&case);
                films.it.check_film(&path, &body, &case);
                let sent = plan().sent;
                let most = match what {
                    // One piece can be on its way when the process ends.
                    Meanwhile::Nothing => SIZE + if reached { PIECE } else { 0 },
                    _ => before + body.len(),
                };
                assert!(sent <= most, "{case}: {sent} bytes of {}", body.len());
                films.clear(&path);
                cases += 1;
                if !reached {
                    break;
                }
            }
        }
    }
    println!("{what:?}: {cases} cases");
}

#[test]
#[ignore = "needs a server, see the top of this file"]
fn an_upload_that_is_killed_anywhere_goes_on_where_it_stopped() {
    killed_everywhere(Meanwhile::Nothing);
}

#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_file_that_changed_while_the_app_was_dead_goes_up_once() {
    killed_everywhere(Meanwhile::Edited);
    killed_everywhere(Meanwhile::Renamed);
}

#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_folder_that_moved_while_the_app_was_dead_takes_the_file_along() {
    killed_everywhere(Meanwhile::FolderRenamed);
    killed_everywhere(Meanwhile::FolderRenamedInDrive);
}

/// The process lives, and somebody changes something between two pieces or right
/// before the last one.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_change_during_the_upload_makes_no_second_file() {
    let mut films = Films::new();
    let all = [
        Meanwhile::Edited,
        Meanwhile::Renamed,
        Meanwhile::FolderRenamed,
        Meanwhile::FolderRenamedInDrive,
        Meanwhile::RenamedInDrive,
    ];
    for what in all {
        for changed in [what == Meanwhile::RenamedInDrive, true] {
            for piece in [0, 1, 2] {
                let case = format!("{what:?}, changed {changed}, during piece {piece}");
                let (mut path, mut body) = films.next(changed);
                let stop = Some((When::Piece(piece), Cut::Hold));
                let mut pass = films.it.begin_watched(stop);
                assert!(films.it.stopped(&mut pass), "{case}");
                plan().watching = false;
                films.change(what, &mut path, &mut body);
                plan().watching = true;
                films.it.end_watched(pass, Kill::Never);
                films.it.rest(&case);
                films.it.check_film(&path, &body, &case);
                films.clear(&path);
            }
        }
    }
}

impl Films {
    /// Another file of this name in the same folder of Drive, while the pass waits.
    fn made_by_another(&mut self, name: &str) {
        plan().watching = false;
        let folder = self.it.in_drive(&self.folder).unwrap().id;
        let other = film(77, 2000);
        let made = self.it.make_in_drive(Some(&folder), name, &other);
        assert_eq!(made.unwrap().name, name);
        plan().watching = true;
    }
}

/// Somebody puts another file of that name into the same folder of Drive while the
/// pieces of this one are on their way, also after the last look at that place. Drive
/// would put this one beside it, under a name that nobody chose. It asks instead, and
/// both contents are kept.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_name_that_is_taken_meanwhile_becomes_a_question() {
    const LONG: usize = 64 * 1024 * 1024 + 1000;
    for piece in [2, LONG / PIECE] {
        let case = format!("piece {piece}");
        let (mut films, path, body) = taken_meanwhile(piece, LONG);
        let there = films.it.there();
        assert_eq!(
            there.len(),
            2,
            "{case}, the folder and the other: {there:?}"
        );
        assert_eq!(films.it.open_sessions().len(), 0, "{case}");
        let here = films.it.pair.local_root.join(&path);
        assert!(fs::read(here).unwrap() == body, "{case}");
        let reviews = films.it.state().reviews;
        assert_eq!(reviews.len(), 1, "{case}: {reviews:?}");
        films.it.settle();
        let sizes = films.it.there().into_values().flatten().collect::<Vec<_>>();
        let kept = |size: usize| sizes.contains(&(size as u64));
        assert!(kept(LONG) || kept(2000), "{case}: {sizes:?}");
    }
}

/// With a small one that is a matter of a second, and asking for it is too expensive, see
/// `LONG_UPLOAD` in the core. Drive keeps both, and so does the folder here.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_small_file_whose_name_is_taken_meanwhile_is_kept_beside_the_other() {
    for (piece, size) in [(0, 3000), (3, SIZE)] {
        let (mut films, _, body) = taken_meanwhile(piece, size);
        films.it.settle();
        let there = films.it.there().into_values().flatten();
        let mut there = there.collect::<Vec<_>>();
        there.sort_unstable();
        assert_eq!(there, [2000, size as u64], "{piece}");
        assert_eq!(films.it.state().reviews, [], "{piece}");
        let folder = films.it.pair.local_root.join(&films.folder);
        let files = fs::read_dir(folder).unwrap();
        let mut here = files.map(|file| fs::read(file.unwrap().path()).unwrap());
        assert!(here.any(|content| content == body), "{piece}");
    }
}

/// The name of an upload of this size is taken when Drive has got this piece.
fn taken_meanwhile(piece: usize, size: usize) -> (Films, PathBuf, Vec<u8>) {
    let mut films = Films::new();
    let path = films.folder.join("film 1.bin");
    let body = film(1, size);
    films.it.save_here(&path, &body);
    let stop = Some((When::Piece(piece), Cut::Hold));
    let mut pass = films.it.begin_watched(stop);
    assert!(films.it.stopped(&mut pass), "piece {piece} of {size} bytes");
    films.made_by_another("film 1.bin");
    films.it.end_watched(pass, Kill::Never);
    films.it.pass(Kill::Never);
    (films, path, body)
}

/// The same for a rename here that goes to Drive at that moment.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_rename_into_a_name_that_is_taken_meanwhile_makes_no_other_name() {
    let mut films = Films::new();
    let (path, body) = films.next(false);
    films.it.rest("the film");
    let to = films.folder.join("other name.bin");
    let root = films.it.pair.local_root.clone();
    fs::rename(root.join(&path), root.join(&to)).unwrap();
    let mut pass = films.it.begin_watched(Some((When::Move, Cut::Hold)));
    assert!(films.it.stopped(&mut pass));
    films.made_by_another("other name.bin");
    films.it.end_watched(pass, Kill::Never);
    let names = |films: &mut Films| {
        let files = films.it.listing().into_iter();
        let files = files.filter(|file| file.kind == RemoteFileKind::File);
        files.map(|file| file.name).collect::<BTreeSet<_>>()
    };
    let expected = ["film 1.bin", "other name.bin"].map(str::to_string);
    assert_eq!(names(&mut films), expected.into());
    films.it.pass(Kill::Never);
    assert_eq!(fs::read(root.join(&to)).unwrap(), body);
    assert!(!films.it.state().reviews.is_empty(), "the person is asked");
}

/// Drive has renamed the file, or not, and the app does not hear of it.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_rename_whose_answer_is_lost_is_no_deletion() {
    let mut films = Films::new();
    let root = films.it.pair.local_root.clone();
    for cut in [Cut::Before, Cut::Middle, Cut::Work, Cut::Answer] {
        for dead in [false, true] {
            let case = format!("{cut:?}, dead {dead}");
            let (path, body) = films.next(false);
            films.it.rest(&case);
            let to = films.folder.join(format!("cut {}.bin", films.number));
            fs::rename(root.join(&path), root.join(&to)).unwrap();
            let mut pass = films.it.begin_watched(Some((When::Move, cut)));
            assert!(films.it.stopped(&mut pass), "{case}");
            let kill = if dead {
                Kill::After(Duration::ZERO)
            } else {
                Kill::Never
            };
            films.it.end_watched(pass, kill);
            plan().sent = 0;
            films.it.rest(&case);
            films.it.check_film(&to, &body, &case);
            assert_eq!(plan().sent, 0, "{case}: nothing goes up again");
            films.clear(&to);
        }
    }
}

/// The app is killed right after it has sent the last piece, and Drive needs a moment to
/// finish. In that moment the person renames the file, and the app starts again.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_file_that_is_renamed_while_drive_finishes_it_goes_up_once() {
    const PIECES: usize = 4;
    let mut at_work = 0;
    for _ in 0..5 {
        let mut films = Films::new();
        let path = films.folder.join("film 1.bin");
        let mut body = film(1, PIECES * PIECE + 1000);
        // Drive has less to do for a content that it has already.
        body.extend(uuid::Uuid::new_v4().as_bytes());
        films.it.save_here(&path, &body);
        let last = Some((When::Piece(PIECES), Cut::Sent));
        let mut pass = films.it.begin_watched(last);
        assert!(films.it.stopped(&mut pass));
        films.it.end_watched(pass, Kill::After(Duration::ZERO));
        let to = films.folder.join("cut 1.bin");
        let root = films.it.pair.local_root.clone();
        fs::rename(root.join(&path), root.join(&to)).unwrap();
        let pass = films.it.begin_watched(None);
        films.it.end_watched(pass, Kill::Never);
        // It asks again and again until Drive has finished.
        let seen = plan().seen.clone();
        let asked = seen.iter().filter(|line| line.contains("/cancel "));
        at_work += usize::from(asked.count() > 1);
        films.it.rest("renamed");
        films.it.check_film(&to, &body, "renamed");
        let there = films.it.there();
        assert_eq!(there.len(), 2, "the folder and the film: {there:?}");
    }
    println!("Drive was still at work {at_work} times of 5");
}

/// Killed again and again in a file of many pieces. `DRIVE_STORY_MIB` sets its size.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_large_file_goes_up_once_in_spite_of_many_kills() {
    let mebibytes = setting("DRIVE_STORY_MIB").map_or(40, |size| size.parse().unwrap());
    let mut films = Films::new();
    let path = films.folder.join("large.bin");
    let body = film(1, mebibytes * 2 * PIECE + 1);
    films.it.save_here(&path, &body);
    plan().sent = 0;
    let mut kills = 0;
    for cut in [
        Cut::Middle,
        Cut::Work,
        Cut::Before,
        Cut::Answer,
        Cut::Middle,
    ] {
        let stop = Some((When::Piece(mebibytes / 3), cut));
        let mut pass = films.it.begin_watched(stop);
        assert!(films.it.stopped(&mut pass), "{cut:?}");
        films.it.end_watched(pass, Kill::After(Duration::ZERO));
        kills += 1;
    }
    films.it.rest("large");
    films.it.check_film(&path, &body, "large");
    let sent = plan().sent;
    assert!(
        sent <= body.len() + kills * PIECE,
        "{sent} of {}",
        body.len()
    );
    println!("{sent} bytes sent for {} after {kills} kills", body.len());
}

/// Nobody can read the file for a while. Its upload is neither ended nor asked
/// about, and the copy that the killed pass has left is gone.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn an_upload_waits_for_a_file_that_cannot_be_read() {
    let mut films = Films::new();
    for changed in [false, true] {
        let (path, body) = films.next(changed);
        let here = films.it.pair.local_root.join(&path);
        assert!(films.it.killed_at(5, Cut::Before));
        assert_eq!(films.it.staged_copies(), 1);
        let sent = plan().sent;
        system::close(&here);
        for _ in 0..3 {
            films.it.pass(Kill::Never);
            assert_eq!(
                films.it.state().reviews.len(),
                1,
                "one question about the file"
            );
            assert_eq!(films.it.open_sessions().len(), 1);
            assert_eq!(films.it.staged_copies(), 0);
        }
        system::open(&here);
        films.it.rest("readable again");
        films.it.check_film(&path, &body, "readable again");
        assert!(sent > PIECE);
        assert!(plan().sent <= SIZE + PIECE, "{} bytes", plan().sent);
        films.clear(&path);
    }
}

/// The disk has no room for the copy of a large file. Only that file waits, without a
/// request, and the person hears which one and how much is missing.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn a_file_without_room_for_its_copy_waits_alone() {
    let mut films = Films::new();
    let (path, body) = films.next(false);
    let free = films.it.folder.path().join("free room");
    fs::write(&free, "2000000").unwrap();
    let small = [films.folder.join("a"), films.folder.join("z")];
    for path in &small {
        films.it.save_here(path, &film(2, 1000));
    }
    let passes = films.it.begin_passes(None, 3);
    films.it.end_watched(passes, Kill::Never);
    let there = films.it.there();
    assert!(small.iter().all(|path| there.contains_key(path)));
    assert!(!there.contains_key(&path), "{there:?}");
    assert_eq!(plan().sent, 2000);
    let state = films.it.state();
    assert_eq!(state.reviews, []);
    let text = state.last_error.expect("a message");
    let name = path.display().to_string();
    assert!(
        text.contains(&name) && text.contains("2 MB too little"),
        "{text}"
    );
    assert!(text.ends_with("Everything else keeps syncing."), "{text}");
    fs::remove_file(free).unwrap();
    films.it.rest("room again");
    films.it.check_film(&path, &body, "room again");
}

/// Remove server in the middle of an upload gives its space back, before the sign-in
/// ends that is needed for it.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn removing_the_server_ends_its_uploads() {
    use shellx_drive_desktop_core::{
        DisconnectCleanupIntent, DisconnectCredentialNamespace, DisconnectCredentialSlot,
    };
    let mut films = Films::new();
    films.next(false);
    assert!(films.it.killed_at(5, Cut::Before));
    assert_eq!(films.it.open_sessions().len(), 1);

    let mut state = films.it.state();
    let saved = FakeCredentialStore::default();
    let pair = &films.it.pair;
    let key = Runtime::credential_key(&pair.server_url, &pair.account_email);
    saved.set(&key, &films.it.token).unwrap();
    let slot = DisconnectCredentialSlot {
        namespace: DisconnectCredentialNamespace::Canonical,
        account_key: key,
    };
    let pairs = state.pairs().cloned().collect();
    let intent = DisconnectCleanupIntent::for_disconnect_pairs(pairs, vec![slot]);
    state.begin_disconnect_cleanup(intent.unwrap()).unwrap();
    let removed = system::sign_out(films.it.store(), state, saved);
    films.it.executor.block_on(removed).unwrap();

    let uploads = format!("/workspaces/{}/uploads", pair.workspace_id);
    assert!(films.it.ask("GET", &uploads, None).is_err(), "signed out");
    films.it.sign_in_again();
    assert_eq!(films.it.open_sessions().len(), 0);
}

fn block_on<T>(work: impl std::future::Future<Output = T>) -> T {
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    executor.unwrap().block_on(work)
}

/// Pause is heard after the piece that is on its way, and nothing goes up twice.
#[test]
#[ignore = "needs a server, see the top of this file"]
fn pause_ends_an_upload_after_its_piece() {
    use crate::application::lifecycle::persist_paused_state;
    let mut films = Films::new();
    let (path, body) = films.next(false);
    let app = started_in(films.it.folder.path());
    {
        let mut plan = plan();
        plan.seen.clear();
        (plan.watching, plan.stop) = (true, Some((When::Piece(1), Cut::Hold)));
        (plan.reached, plan.go) = (false, false);
    }
    std::thread::scope(|threads| {
        let pass = threads.spawn(|| {
            let mut run = app.coordinator.begin_run().unwrap();
            block_on(reconcile_all_roots(&app, &mut run, false))
        });
        wait_until(|| plan().reached);
        let pause = threads.spawn(|| block_on(persist_paused_state(&app, true)));
        wait_until(|| app.coordinator.view_snapshot().disconnect_requested);
        plan().go = true;
        let ended = pass.join().unwrap();
        assert!(matches!(
            ended,
            Err(DesktopError::SyncCancelledForDisconnect)
        ));
        pause.join().unwrap().unwrap();
    });
    let pieces = |plan: &Plan| {
        let pieces = plan.seen.iter().filter(|line| line.starts_with("PUT "));
        pieces.count()
    };
    assert_eq!(pieces(&plan()), 2);
    assert!(films.it.state().paused);
    block_on(persist_paused_state(&app, false)).unwrap();
    films.it.rest("after the pause");
    films.it.check_film(&path, &body, "after the pause");
    assert_eq!(plan().sent, SIZE);
}
