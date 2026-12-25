//! The same passes against the server program, over a line that can be cut.
//!
//! Needs the program and is not run by default:
//! `SHELLX_DRIVE_SERVER=/path/to/shellx-drive cargo test --release -p
//! shellx-drive-desktop-core real_server -- --ignored`
//! The server waits for its disk with every piece, so `TMPDIR` in memory helps.

use std::{
    io::Write,
    net::{Shutdown, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};

use serde_json::Value;
use tempfile::TempDir;

use super::{
    app::ACCOUNT,
    drive::{hash, read_message},
    *,
};

const PASSWORD: &str = "a long password for this test";

/// The program with an empty data folder of its own.
struct Server {
    program: Child,
    data: TempDir,
    port: u16,
    operator: String,
}

impl Server {
    fn start() -> Self {
        let data = tempfile::tempdir().unwrap();
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let operator = hash(data.path().as_os_str().as_encoded_bytes());
        let mut server = Self {
            program: Self::run(&data, port, &operator),
            data,
            port,
            operator,
        };
        server.wait();
        server
    }

    fn run(data: &TempDir, port: u16, operator: &str) -> Child {
        let program = std::env::var("SHELLX_DRIVE_SERVER").expect("SHELLX_DRIVE_SERVER is set");
        Command::new(program)
            .args(["--e2e", "--bind", &format!("127.0.0.1:{port}")])
            .arg("--data-dir")
            .arg(data.path())
            .env("SHELLX_DRIVE_TOKEN", operator)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn wait(&mut self) {
        for _ in 0..600 {
            assert!(self.program.try_wait().unwrap().is_none(), "it ended");
            if TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the server did not start");
    }

    /// The power goes off, and the server comes back.
    fn kill_and_start(&mut self) {
        self.program.kill().unwrap();
        self.program.wait().unwrap();
        self.program = Self::run(&self.data, self.port, &self.operator);
        self.wait();
    }

    fn call(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        call(self.port, method, path, token, body)
    }

    fn ok(&self, method: &str, path: &str, token: &str, body: Value) -> Value {
        let (status, answer) = self.call(method, path, token, body);
        assert!(status < 300, "{method} {path}: {status} {answer}");
        answer
    }

    /// Sign in a person who is no administrator.
    fn sign_in(&self) -> String {
        let admin = json!({"email": "admin@example.test", "password": PASSWORD});
        let admin = self.ok("POST", "/auth/bootstrap", &self.operator, admin);
        let admin = admin["token"].as_str().unwrap();
        let person = json!({"email": ACCOUNT, "password": PASSWORD, "is_admin": false});
        self.ok("POST", "/admin/auth/users", admin, person);
        let person = json!({"email": ACCOUNT, "password": PASSWORD});
        let person = self.ok("POST", "/auth/login", "", person);
        person["token"].as_str().unwrap().to_string()
    }

    fn workspace(&self) -> String {
        let body = json!({"name": "Films", "owner_email": ACCOUNT});
        let answer = self.ok("POST", "/workspaces", &self.operator, body);
        answer["workspace"]["id"].as_str().unwrap().to_string()
    }

    fn limit(&self, workspace: &str, bytes: usize) {
        let path = format!("/workspaces/{workspace}/policy");
        self.ok(
            "PATCH",
            &path,
            &self.operator,
            json!({"quota_bytes": bytes}),
        );
    }

    fn files(&self, token: &str, workspace: &str) -> Vec<Value> {
        let path = format!("/sync/workspaces/{workspace}/manifest");
        let answer = self.ok("GET", &path, token, Value::Null);
        answer["files"].as_array().unwrap().clone()
    }

    /// What anybody gets who downloads the file.
    fn content(&self, token: &str, file: &Value) -> Vec<u8> {
        let id = file["id"].as_str().unwrap();
        let url = format!("http://127.0.0.1:{}/files/{id}/content", self.port);
        block_on(async {
            let request = reqwest::Client::new().get(url).bearer_auth(token);
            let answer = request.send().await.unwrap();
            assert!(answer.status().is_success());
            answer.bytes().await.unwrap().to_vec()
        })
    }

    fn open_sessions(&self, token: &str, workspace: &str) -> Vec<Value> {
        let path = format!("/workspaces/{workspace}/uploads");
        let answer = self.ok("GET", &path, token, Value::Null);
        let mut sessions = answer["sessions"].as_array().unwrap().clone();
        sessions.retain(|session| session["completed"] == false && session["canceled"] == false);
        sessions
    }

    /// The web app of the same person has sent a part of a film.
    fn foreign_session(&self, token: &str, workspace: &str) -> String {
        let body = json!({"workspace_id": workspace, "name": "web app.mov", "total_size": 9});
        let answer = self.ok("POST", "/uploads/resumable", token, body);
        let id = answer["session"]["id"].as_str().unwrap().to_string();
        let piece = json!({"offset": 0, "content": "half", "finish": false});
        self.ok("PUT", &format!("/uploads/resumable/{id}"), token, piece);
        id
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

fn call(port: u16, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
    block_on(async {
        let url = format!("http://127.0.0.1:{port}{path}");
        let client = reqwest::Client::new();
        let mut request = client.request(method.parse().unwrap(), url);
        if !token.is_empty() {
            request = request.bearer_auth(token);
        }
        if !body.is_null() {
            request = request.json(&body);
        }
        let answer = request.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or(Value::Null))
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Cut {
    /// Before the request arrives.
    Before,
    /// In the middle of the request.
    Middle,
    /// After the server has answered.
    Answer,
    /// While the server is at work.
    Work,
}

type Step = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Plan {
    /// Requests by their number, from 0.
    cuts: Vec<(usize, Cut)>,
    /// What somebody else does just before a request.
    meanwhile: Vec<(usize, Step)>,
    seen: Vec<String>,
    /// Sessions that the server was to create and could not tell the app about.
    unknown: usize,
    ended: bool,
}

/// The line between the app and the server.
struct Line {
    plan: Arc<Mutex<Plan>>,
    url: String,
}

impl Line {
    fn to(server: &Server) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let plan = Arc::new(Mutex::new(Plan::default()));
        let port = server.port;
        let shared = plan.clone();
        std::thread::spawn(move || {
            for app in listener.incoming() {
                let _ = carry(app.unwrap(), port, &shared);
                if shared.lock().unwrap().ended {
                    return;
                }
            }
        });
        Self { plan, url }
    }

    fn cut(&self, at: impl IntoIterator<Item = usize>, cut: Cut) {
        let cuts = &mut self.plan.lock().unwrap().cuts;
        for at in at {
            cuts.retain(|(other, _)| *other != at);
            cuts.push((at, cut));
        }
    }

    fn meanwhile(&self, at: usize, step: impl FnOnce() + Send + 'static) {
        let mut plan = self.plan.lock().unwrap();
        plan.meanwhile.push((at, Box::new(step)));
    }

    /// Count from 0 again, and forget the cuts.
    fn renew(&self) -> Plan {
        std::mem::take(&mut *self.plan.lock().unwrap())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.plan.lock().unwrap().ended = true;
        let address = self.url.trim_start_matches("http://").trim_end_matches('/');
        drop(TcpStream::connect(address));
    }
}

fn carry(mut app: TcpStream, port: u16, plan: &Mutex<Plan>) -> Option<()> {
    let (mut request, head) = read_message(&mut app)?;
    let first = request.split(|byte| *byte == b'\r').next().unwrap();
    let first = String::from_utf8_lossy(first).into_owned();
    let (cut, step) = {
        let mut plan = plan.lock().unwrap();
        let number = plan.seen.len();
        plan.seen.push(first);
        let cut = plan.cuts.iter().find(|(at, _)| *at == number);
        let cut = cut.map(|(_, cut)| *cut);
        let creation = plan.seen[number].starts_with("POST /uploads/resumable ");
        if creation && matches!(cut, Some(Cut::Answer | Cut::Work)) {
            plan.unknown += 1;
        }
        let step = plan.meanwhile.iter().position(|(at, _)| *at == number);
        (cut, step.map(|step| plan.meanwhile.remove(step).1))
    };
    if let Some(step) = step {
        step();
    }
    if cut == Some(Cut::Before) {
        return None;
    }
    // One request for each connection keeps the numbers simple.
    request.splice(head - 2..head - 2, *b"Connection: close\r\n");
    let mut server = TcpStream::connect(("127.0.0.1", port)).ok()?;
    if cut == Some(Cut::Middle) {
        let half = request.len() / 2;
        server.write_all(&request[..half]).ok()?;
        let _ = server.shutdown(Shutdown::Both);
        return None;
    }
    server.write_all(&request).ok()?;
    if cut == Some(Cut::Work) {
        // The whole request is with the server.
        std::thread::sleep(Duration::from_millis(30));
        return None;
    }
    let (answer, _) = read_message(&mut server)?;
    if cut == Some(Cut::Answer) {
        return None;
    }
    app.write_all(&answer).ok()
}

struct Case {
    app: App,
    line: Line,
    token: String,
    workspace: String,
    foreign: String,
}

impl Case {
    fn new(server: &Server, token: &str) -> Self {
        let workspace = server.workspace();
        let line = Line::to(server);
        Self {
            app: App::new(&line.url, token, &workspace),
            line,
            token: token.to_string(),
            foreign: server.foreign_session(token, &workspace),
            workspace,
        }
    }

    /// One file, exactly the one that is here, and nothing else is left except
    /// the session of the web app and those the app never heard of.
    fn assert_settled(&self, server: &Server, revision: i64, case: &str) {
        let files = server.files(&self.token, &self.workspace);
        assert_eq!(files.len(), 1, "{case}: {files:?}");
        assert_eq!(files[0]["name"], NAME, "{case}");
        assert_eq!(files[0]["revision"], revision, "{case}");
        assert_eq!(
            files[0]["content_hash"],
            hash(self.app.body(NAME)),
            "{case}"
        );
        let content = server.content(&self.token, &files[0]);
        assert!(content == self.app.body(NAME), "{case}: content");
        let open = server.open_sessions(&self.token, &self.workspace);
        let plan = self.line.renew();
        // Of those the app never heard of, some never began: the server drops a
        // request whose sender is gone before it was looked at.
        let unknown = open.iter().filter(|session| session["received_bytes"] == 0);
        assert!(unknown.count() <= plan.unknown, "{case}: {open:?}");
        let begun = open.iter().filter(|session| session["received_bytes"] != 0);
        assert_eq!(begun.count(), 1, "{case}: {open:?}");
        let foreign = open.iter().find(|session| session["id"] == *self.foreign);
        assert_eq!(foreign.expect(case)["received_bytes"], 4, "{case}");
        assert_eq!(self.app.unfinished_uploads(), 0, "{case}");
        // The app names no session that it did not begin, and lists none.
        let seen = plan.seen;
        assert!(!seen.iter().any(|request| request.contains(&self.foreign)));
        assert!(!seen
            .iter()
            .any(|request| request.ends_with("/uploads HTTP/1.1")));
    }

    /// Everything is given back, so that eight sessions are not reached.
    fn end(self, server: &Server) {
        for session in server.open_sessions(&self.token, &self.workspace) {
            let id = session["id"].as_str().unwrap();
            let path = format!("/uploads/resumable/{id}/cancel");
            let (status, answer) = server.call("POST", &path, &self.token, json!({}));
            // A request that was cut off can reach the server late and end it first.
            assert!(status < 300 || status == 409, "{status} {answer}");
        }
    }
}

/// Every request of an upload is cut once, in every way, alone or together with
/// what the app tries next.
#[test]
#[ignore = "needs the server program"]
fn real_server_every_cut_ends_with_one_file() {
    let server = Server::start();
    let token = server.sign_in();
    let mut runs = 0;
    for new in [true, false] {
        for restarts in [false, true] {
            for cut in [Cut::Before, Cut::Middle, Cut::Answer, Cut::Work] {
                for at in 0..9 {
                    for more in [0, 1, 4] {
                        let case = format!("new {new}, {cut:?} at {at} and {more}, {restarts}");
                        let mut run = Case::new(&server, &token);
                        run.app.put(NAME, body(2 * PIECE_BYTES + 1000, 1));
                        if !new {
                            block_on(run.app.finish(false));
                            run.app.put(NAME, body(2 * PIECE_BYTES + 1000, 2));
                            run.line.renew();
                        }
                        run.line.cut(at..=at + more, cut);
                        block_on(run.app.finish(restarts));
                        run.assert_settled(&server, if new { 1 } else { 2 }, &case);
                        run.end(&server);
                        runs += 1;
                    }
                }
            }
        }
    }
    println!("{runs} runs");
}

/// Random cuts, a server that is killed, an app that is killed behind an answer or
/// restarted, and a person who goes on working with the file.
#[test]
#[ignore = "needs the server program"]
fn real_server_random_interruptions_end_with_one_file() {
    let mut server = Server::start();
    let token = server.sign_in();
    let mut next = random_numbers();
    let mut kills = 0;
    for case in 0..random_runs(300) {
        let mut run = Case::new(&server, &token);
        let size = [1000, 3 * PIECE_BYTES + 1000][next(2)];
        run.app.put(NAME, body(size, 1));
        let mut last = 1;
        if next(2) == 0 {
            block_on(run.app.finish(false));
            run.app.put(NAME, body(size, 2));
            last = 2;
        }
        run.line.renew();
        let mut told = Vec::new();
        for _ in 0..1 + next(8) {
            let cut = [Cut::Before, Cut::Middle, Cut::Answer, Cut::Work][next(4)];
            let at = next(15);
            told.push((at, cut));
            run.line.cut([at], cut);
        }
        for seed in 3..3 + next(3) as u8 {
            run.app.killed_after = [None, None, Some(1)][next(3)];
            let _ = block_on(run.app.pass());
            if next(2) == 0 {
                server.kill_and_start();
                kills += 1;
            }
            run.app.put(NAME, body(size, seed));
            last += 1;
        }
        block_on(run.app.finish(next(2) == 0));
        let case = format!("case {case}, {size}: {told:?}");
        let files = server.files(&token, &run.workspace);
        assert_eq!(files.len(), 1, "{case}: {files:?}");
        let revision = files[0]["revision"].as_i64().unwrap();
        assert!((1..=last).contains(&revision), "{case}: {revision}");
        run.assert_settled(&server, revision, &case);
        run.end(&server);
    }
    println!("{kills} times the server was killed");
}

/// The finish of a large file is at work for seconds, and no answer comes.
#[test]
#[ignore = "needs the server program"]
fn real_server_a_long_finish_makes_no_second_file() {
    let server = Server::start();
    let token = server.sign_in();
    let mut run = Case::new(&server, &token);
    let mebibytes =
        std::env::var("SHELLX_DRIVE_LARGE_MIB").map_or(600, |size| size.parse().unwrap());
    let pieces = mebibytes * 2;
    run.app.put(NAME, body(pieces * PIECE_BYTES, 1));
    // The listing, the session, all pieces but the last.
    run.line.cut([1 + pieces], Cut::Work);
    run.line
        .cut(2 + pieces..=1 + pieces + TRIES as usize, Cut::Before);
    block_on(run.app.pass()).unwrap_err();
    let began = Instant::now();
    let listed = server.files(&token, &run.workspace).len();
    let mut passes = Vec::new();
    while !matches!(passes.last(), Some(Ok(Pass::Complete))) {
        run.app.restart();
        passes.push(block_on(run.app.pass()));
        assert!(passes.len() < 100, "{passes:?}");
    }
    println!(
        "listed {listed} files at once, complete after {:?} and {} passes",
        began.elapsed(),
        passes.len()
    );
    let seen = run.line.plan.lock().unwrap().seen.clone();
    let created = seen.iter();
    let created = created.filter(|text| text.starts_with("POST /uploads/resumable "));
    assert_eq!(created.count(), 1);
    run.assert_settled(&server, 1, "");
}

/// A second try of a file that just fits, and a workspace that really is full.
#[test]
#[ignore = "needs the server program"]
fn real_server_the_storage_limit() {
    let server = Server::start();
    let token = server.sign_in();
    let mut run = Case::new(&server, &token);
    server.limit(&run.workspace, 7 * PIECE_BYTES);
    run.app.put(NAME, body(5 * PIECE_BYTES, 1));
    run.line.cut(4..12, Cut::Before);
    block_on(run.app.pass()).unwrap_err();
    assert_eq!(server.open_sessions(&token, &run.workspace).len(), 2);
    run.app.put(NAME, body(5 * PIECE_BYTES, 2));
    run.line.renew();
    block_on(run.app.finish(true));
    run.assert_settled(&server, 1, "");
    // A replacement keeps the old version, so this has no room.
    run.app.put(NAME, body(3 * PIECE_BYTES, 3));
    let error = block_on(run.app.pass()).unwrap_err();
    assert!(
        matches!(error, DesktopError::StorageLimitReached),
        "{error}"
    );
    // The same answer to a small text, which goes another way.
    let mut run = Case::new(&server, &token);
    run.app.put("note.txt", b"a note".to_vec());
    server.limit(&run.workspace, 5);
    let error = block_on(run.app.pass()).unwrap_err();
    assert!(
        matches!(error, DesktopError::StorageLimitReached),
        "{error}"
    );
    // The limit is lowered while the pieces arrive.
    let mut run = Case::new(&server, &token);
    run.app.put(NAME, body(5 * PIECE_BYTES, 1));
    let (port, operator) = (server.port, server.operator.clone());
    let path = format!("/workspaces/{}/policy", run.workspace);
    run.line.meanwhile(4, move || {
        let limit = json!({"quota_bytes": 1000});
        assert_eq!(call(port, "PATCH", &path, &operator, limit).0, 200);
    });
    let error = block_on(run.app.pass()).unwrap_err();
    assert!(
        matches!(error, DesktopError::StorageLimitReached),
        "{error}"
    );
    assert_eq!(server.open_sessions(&token, &run.workspace).len(), 1);
    // With room again the next pass sends it, and nothing is left of the first try.
    server.limit(&run.workspace, 6 * PIECE_BYTES);
    block_on(run.app.finish(false));
    run.assert_settled(&server, 1, "");
}

/// The place of an upload goes to the trash while the pieces arrive, and comes
/// back later. The new content is almost as large as the free space, so there is
/// room for it only when the first session was cancelled.
#[test]
#[ignore = "needs the server program"]
fn real_server_a_place_that_was_trashed_has_room_again() {
    let server = Server::start();
    let token = server.sign_in();
    for in_folder in [false, true] {
        let mut run = Case::new(&server, &token);
        run.app.put(NAME, body(2 * PIECE_BYTES, 1));
        run.app.folder = in_folder.then(|| "films".into());
        block_on(run.app.finish(false));
        let size = 5 * PIECE_BYTES;
        let (path, trashed) = if in_folder {
            ("films/party.bin", "films")
        } else {
            (NAME, NAME)
        };
        run.app.put(path, body(size, 2));
        // The session of the web app has 9 bytes, and a folder counts as one.
        server.limit(&run.workspace, 2 * PIECE_BYTES + size + 100);
        let files = server.files(&token, &run.workspace);
        let place = files.iter().find(|file| file["name"] == trashed).unwrap();
        let place = format!("/files/{}", place["id"].as_str().unwrap());
        let (port, person, address) = (server.port, token.clone(), format!("{place}/trash"));
        run.line.renew();
        run.line.meanwhile(5, move || {
            assert_eq!(call(port, "POST", &address, &person, json!({})).0, 200);
        });
        let error = block_on(run.app.pass()).unwrap_err();
        let gone = matches!(error, DesktopError::Server { status: 404, .. });
        assert!(gone, "{error}");
        for _ in 0..2 {
            run.app.restart();
            let ended = block_on(run.app.pass());
            assert!(!matches!(ended, Ok(Pass::Complete)), "{ended:?}");
        }
        assert_eq!(server.open_sessions(&token, &run.workspace).len(), 2);
        server.ok("POST", &format!("{place}/restore"), &token, json!({}));
        let ended = block_on(run.app.pass());
        assert!(
            matches!(ended, Ok(Pass::Complete)),
            "{in_folder}: {ended:?}"
        );
        assert_eq!(server.open_sessions(&token, &run.workspace).len(), 1);
        assert_eq!(run.app.unfinished_uploads(), 0);
        let files = server.files(&token, &run.workspace);
        let name = path.rsplit('/').next().unwrap();
        let file = files.iter().find(|file| file["name"] == name).unwrap();
        assert!(server.content(&token, file) == run.app.body(path));
        run.end(&server);
    }
}

/// The item goes to the trash between the listing and the cancellation of an
/// upload that an edit has made useless.
#[test]
#[ignore = "needs the server program"]
fn real_server_a_cancellation_of_a_trashed_place_is_repeated() {
    let server = Server::start();
    let token = server.sign_in();
    let mut run = Case::new(&server, &token);
    run.app.put(NAME, body(2 * PIECE_BYTES, 1));
    block_on(run.app.finish(false));
    let size = 5 * PIECE_BYTES;
    server.limit(&run.workspace, 2 * PIECE_BYTES + size + 100);
    run.app.put(NAME, body(size, 2));
    run.line.renew();
    run.line.cut(4..12, Cut::Before);
    block_on(run.app.pass()).unwrap_err();
    assert_eq!(server.open_sessions(&token, &run.workspace).len(), 2);
    run.app.put(NAME, body(size, 3));
    let item = server.files(&token, &run.workspace)[0]["id"].clone();
    let item = format!("/files/{}", item.as_str().unwrap());
    let (port, person, address) = (server.port, token.clone(), format!("{item}/trash"));
    run.line.renew();
    run.line.meanwhile(1, move || {
        assert_eq!(call(port, "POST", &address, &person, json!({})).0, 200);
    });
    let error = block_on(run.app.pass()).unwrap_err();
    let gone = matches!(error, DesktopError::Server { status: 404, .. });
    assert!(gone, "{error}");
    server.ok("POST", &format!("{item}/restore"), &token, json!({}));
    run.app.restart();
    let ended = block_on(run.app.pass());
    assert!(matches!(ended, Ok(Pass::Complete)), "{ended:?}");
    run.assert_settled(&server, 4, "");
}

/// No check, only the time of it.
#[test]
#[ignore = "needs the server program"]
fn real_server_time_of_a_thousand_small_files() {
    let server = Server::start();
    let token = server.sign_in();
    for round in 0..3 {
        let mut run = Case::new(&server, &token);
        for number in 0..1000 {
            let mut bytes = body(4000, number as u8);
            bytes.extend_from_slice(format!("{round} {number}").as_bytes());
            run.app.put(&format!("photo {number:04}.bin"), bytes);
        }
        let began = Instant::now();
        let ended = block_on(run.app.pass());
        println!("1000 small files: {:?}", began.elapsed());
        assert!(matches!(ended, Ok(Pass::Complete)), "{ended:?}");
        run.end(&server);
    }
}

#[test]
#[ignore = "needs the server program"]
fn real_server_takes_files_of_every_size() {
    let server = Server::start();
    let token = server.sign_in();
    for length in [
        0,
        1,
        1000,
        PIECE_BYTES - 1,
        PIECE_BYTES,
        PIECE_BYTES + 1,
        3 * PIECE_BYTES,
    ] {
        for text in [true, false] {
            let mut run = Case::new(&server, &token);
            for seed in 1..3 {
                let bytes = if text {
                    vec![b'a' + seed; length]
                } else {
                    body(length, seed)
                };
                run.app.put(NAME, bytes);
                assert!(matches!(block_on(run.app.pass()), Ok(Pass::Complete)));
                let revision = if length == 0 { 1 } else { seed.into() };
                run.assert_settled(&server, revision, &format!("{length} {text}"));
            }
            run.end(&server);
        }
    }
}
