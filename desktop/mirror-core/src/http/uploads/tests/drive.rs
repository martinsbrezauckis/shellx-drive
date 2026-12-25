//! A small model of Drive that can cut a connection or be slow at any request.
//! `real_server.rs` checks the same behaviour against the server program.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread::JoinHandle,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const WORKSPACE: &str = "workspace";
pub const FULL: &str = "validation error: not enough space left in this workspace";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    List,
    /// A new folder.
    Folder,
    Create,
    Piece,
    /// The last piece.
    Finish,
    /// A finish without a piece: the result of a completed session.
    Result,
    /// A piece without content: is another request still at work?
    Probe,
    Ask,
    Cancel,
}

#[derive(Clone, Debug)]
pub enum Fate {
    /// The request never arrives.
    Lost,
    /// Drive does it, but the connection breaks before the answer.
    AnswerLost,
    /// Like `AnswerLost`, and the work goes on during so many more requests.
    RunsFor(usize),
    /// Drive answers this and does nothing.
    Says(u16, Value),
    /// The session has only so many bytes any more.
    SetBack(usize),
    /// Somebody renames the newest file before the request is answered.
    Renamed(&'static str),
    /// Somebody trashes every file before the request is answered.
    Trashed,
    /// Somebody else makes a file of the same name before the request is answered.
    NameTaken,
}

/// See `Fate::NameTaken`.
pub const OF_SOMEBODY: &[u8] = b"of somebody else";

/// Drive's own refusal in its own form.
pub fn refuses(status: u16, code: &str) -> Fate {
    Fate::Says(status, json!({"error": code, "message": code}))
}

#[derive(Clone, Debug)]
pub struct File {
    pub id: String,
    pub parent: Option<String>,
    pub name: String,
    pub revision: i64,
    pub body: Vec<u8>,
    pub hash: String,
    pub folder: bool,
    pub trashed: bool,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub parent: Option<String>,
    pub name: String,
    pub total: usize,
    pub body: Vec<u8>,
    pub target: Option<(String, i64)>,
    pub completed: bool,
    pub canceled: bool,
    pub file: Option<String>,
    pub conflict: bool,
    /// What to do when the name is taken: put the file beside it, or refuse.
    keeps_both: bool,
    /// A finish at work: its last piece, and how many requests it still takes.
    running: Option<(Vec<u8>, usize)>,
}

type Event = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct State {
    pub files: Vec<File>,
    pub sessions: Vec<Session>,
    /// What to do with a request of this kind, after so many others of it.
    pub fates: Vec<(Kind, usize, Fate)>,
    pub log: Vec<(Kind, String)>,
    /// Happens before a request of this kind is answered, after so many others.
    pub meanwhile: Option<(Kind, usize, Event)>,
    pub limit: Option<usize>,
    next: u64,
}

pub struct Drive {
    pub state: Arc<Mutex<State>>,
    pub url: String,
    thread: Option<JoinHandle<()>>,
}

impl Drive {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let served = state.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let Some((method, path, body)) = read_request(&mut stream) else {
                    return;
                };
                let answer = served.lock().unwrap().request(&method, &path, &body);
                if let Some((status, body)) = answer {
                    let body = body.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} Answer\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });
        Self {
            state,
            url: format!("http://{address}/"),
            thread: Some(thread),
        }
    }

    pub fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.state.lock().unwrap())
    }

    pub fn fate(&self, kind: Kind, after: usize, fate: Fate) {
        self.with(|state| state.fates.push((kind, after, fate)));
    }

    /// The web app of the same person is uploading to the same workspace.
    pub fn foreign_session(&self) -> Session {
        self.with(|state| {
            let session = Session {
                id: state.new_id(),
                parent: None,
                name: "from the web app.mov".to_string(),
                total: 1000,
                body: vec![7; 400],
                target: None,
                completed: false,
                canceled: false,
                file: None,
                conflict: false,
                keeps_both: true,
                running: None,
            };
            state.sessions.push(session.clone());
            session
        })
    }

    pub fn assert_untouched(&self, session: &Session) {
        self.with(|state| {
            let mut sessions = state.sessions.iter();
            let now = sessions.find(|now| now.id == session.id).unwrap();
            assert!(!now.canceled && !now.completed && now.body == session.body);
            let named = state.log.iter().any(|(_, what)| what.contains(&session.id));
            assert!(!named, "nobody asked about it");
        });
    }

    /// Kinds and places of the requests about sessions since the last call.
    pub fn log(&self) -> Vec<(Kind, String)> {
        let log = self.with(|state| std::mem::take(&mut state.log));
        log.into_iter()
            .filter(|(kind, _)| *kind != Kind::List)
            .collect()
    }

    pub fn open_sessions(&self) -> usize {
        self.with(|state| {
            let ended = |session: &&Session| !session.completed && !session.canceled;
            state.sessions.iter().filter(ended).count()
        })
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        // An empty connection ends the thread.
        let address = self.url.trim_start_matches("http://").trim_end_matches('/');
        drop(TcpStream::connect(address));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Method, path and body.
fn read_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let (bytes, head) = read_message(stream)?;
    let text = String::from_utf8_lossy(&bytes[..head]).into_owned();
    let mut first = text.lines().next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    Some((method, path, bytes[head..].to_vec()))
}

/// A whole request or answer, and the length of its head.
pub fn read_message(stream: &mut TcpStream) -> Option<(Vec<u8>, usize)> {
    let mut bytes = Vec::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let head = loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let text = String::from_utf8_lossy(&bytes[..head]).into_owned();
    let length = text
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.trim().parse::<usize>().unwrap());
    while bytes.len() < head + length {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Some((bytes, head))
}

fn conflict() -> (u16, Value) {
    (409, json!({"error": "conflict", "message": "conflict"}))
}

pub fn not_found() -> (u16, Value) {
    (404, json!({"error": "not_found", "message": "not found"}))
}

pub fn hash(body: &[u8]) -> String {
    crate::hex_digest(Sha256::digest(body).as_slice())
}

impl State {
    /// Every finish at work ends after so many requests.
    pub fn end_running(&mut self, requests: usize) {
        for session in &mut self.sessions {
            if let Some((_, more)) = &mut session.running {
                *more = requests;
            }
        }
    }

    fn new_id(&mut self) -> String {
        self.next += 1;
        format!("01900000-0000-7000-8000-{:012x}", self.next)
    }

    fn request(&mut self, method: &str, path: &str, body: &[u8]) -> Option<(u16, Value)> {
        let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        for at in 0..self.sessions.len() {
            match self.sessions[at].running.take() {
                Some((last, 0)) => {
                    let _ = self.complete(at, &last);
                }
                Some((last, more)) => self.sessions[at].running = Some((last, more - 1)),
                None => {}
            }
        }
        let id = path.trim_start_matches("/uploads/resumable").to_string();
        let id = id.trim_matches('/').trim_end_matches("/cancel").to_string();
        let piece = STANDARD.decode(body["content_base64"].as_str().unwrap_or(""));
        let piece = piece.unwrap();
        let kind = match (method, body["finish"].as_bool(), piece.is_empty()) {
            ("GET", ..) if path.contains("manifest") => Kind::List,
            ("GET", ..) => Kind::Ask,
            ("POST", ..) if path == "/files" => Kind::Folder,
            ("POST", ..) if path.ends_with("/cancel") => Kind::Cancel,
            ("POST", ..) => Kind::Create,
            (_, Some(true), true) => Kind::Result,
            (_, Some(true), false) => Kind::Finish,
            (_, _, true) => Kind::Probe,
            _ => Kind::Piece,
        };
        let offset = body["offset"].as_u64().unwrap_or(0) as usize;
        self.log.push((kind, format!("{id}@{offset}")));
        match self.meanwhile.take() {
            Some((of, 0, happens)) if of == kind => happens(),
            Some((of, after, happens)) => {
                let after = after - usize::from(of == kind);
                self.meanwhile = Some((of, after, happens));
            }
            None => {}
        }
        let mut fate = None;
        self.fates.retain_mut(|(of, after, what)| {
            if *of != kind || fate.is_some() {
                return true;
            }
            if *after > 0 {
                *after -= 1;
                return true;
            }
            fate = Some(what.clone());
            false
        });
        match fate {
            Some(Fate::Lost) => None,
            Some(Fate::Says(status, answer)) => Some((status, answer)),
            Some(Fate::RunsFor(requests)) => {
                let session = self.sessions.iter_mut().find(|session| session.id == id);
                session.unwrap().running = Some((piece, requests));
                None
            }
            Some(Fate::SetBack(length)) => {
                self.sessions[0].body.truncate(length);
                Some(self.answer(kind, &id, offset, &piece, &body))
            }
            Some(Fate::Renamed(name)) => {
                let file = self.files.last_mut().unwrap();
                (file.name, file.revision) = (name.to_string(), file.revision + 1);
                Some(self.answer(kind, &id, offset, &piece, &body))
            }
            Some(Fate::NameTaken) => {
                let mut sessions = self.sessions.iter();
                let session = sessions.find(|session| session.id == id).unwrap();
                let other = File {
                    id: "01900000-0000-7000-8000-00000000beef".to_string(),
                    parent: session.parent.clone(),
                    name: session.name.clone(),
                    revision: 1,
                    hash: hash(OF_SOMEBODY),
                    body: OF_SOMEBODY.to_vec(),
                    folder: false,
                    trashed: false,
                };
                self.files.push(other);
                Some(self.answer(kind, &id, offset, &piece, &body))
            }
            Some(Fate::Trashed) => {
                let names = self.files.iter().map(|file| file.name.clone());
                for name in names.collect::<Vec<_>>() {
                    self.trash(&name, true);
                }
                Some(self.answer(kind, &id, offset, &piece, &body))
            }
            Some(Fate::AnswerLost) => {
                self.answer(kind, &id, offset, &piece, &body);
                None
            }
            None => Some(self.answer(kind, &id, offset, &piece, &body)),
        }
    }

    fn answer(
        &mut self,
        kind: Kind,
        id: &str,
        offset: usize,
        piece: &[u8],
        body: &Value,
    ) -> (u16, Value) {
        match kind {
            Kind::List => {
                let live = self.files.iter().filter(|file| !file.trashed);
                let files = live.map(file_json).collect::<Vec<_>>();
                return (200, json!({"workspace_id": WORKSPACE, "files": files}));
            }
            Kind::Folder => {
                let id = self.new_id();
                self.files.push(File {
                    id,
                    parent: None,
                    name: body["name"].as_str().unwrap().to_string(),
                    revision: 1,
                    body: Vec::new(),
                    hash: String::new(),
                    folder: true,
                    trashed: false,
                });
                return (201, json!({"file": file_json(self.files.last().unwrap())}));
            }
            Kind::Create => return self.create(body),
            _ => {}
        }
        let Some(at) = self.sessions.iter().position(|session| session.id == id) else {
            return not_found();
        };
        // Drive lets nobody at a session whose item or folder is in the trash, not
        // even to cancel it.
        let session = &self.sessions[at];
        let target = session.target.as_ref().map(|(target, _)| target);
        if self.is_trashed(target) || self.is_trashed(session.parent.as_ref()) {
            return not_found();
        }
        let session = &mut self.sessions[at];
        if kind == Kind::Ask {
            return (200, json!({"session": session_json(session)}));
        }
        if session.running.is_some() {
            return conflict();
        }
        let finish = matches!(kind, Kind::Finish | Kind::Result);
        if session.completed && finish {
            return self.result(at);
        }
        if session.completed || session.canceled {
            return conflict();
        }
        if kind == Kind::Cancel {
            session.canceled = true;
            return (200, json!({"session": session_json(session)}));
        }
        if offset != session.body.len() {
            return conflict();
        }
        if finish {
            return match self.complete(at, piece) {
                Ok(()) => self.result(at),
                Err(refused) => refused,
            };
        }
        session.body.extend_from_slice(piece);
        (200, json!({"session": session_json(session), "file": null}))
    }

    fn is_trashed(&self, id: Option<&String>) -> bool {
        let mut files = self.files.iter();
        files.any(|file| Some(&file.id) == id && file.trashed)
    }

    fn is_taken(&self, session: &Session, name: &str) -> bool {
        let mut live = self.files.iter().filter(|file| !file.trashed);
        live.any(|file| file.name == name && file.parent == session.parent)
    }

    /// Somebody puts an item into the trash or takes it out again.
    pub fn trash(&mut self, name: &str, trashed: bool) {
        for file in self.files.iter_mut().filter(|file| file.name == name) {
            file.trashed = trashed;
            file.revision += 1;
        }
    }

    fn create(&mut self, body: &Value) -> (u16, Value) {
        let text = |field: &str| body[field].as_str().map(str::to_string);
        let target = text("target_file_id");
        if self.is_trashed(target.as_ref()) || self.is_trashed(text("parent_id").as_ref()) {
            return not_found();
        }
        let total = body["total_size"].as_u64().unwrap() as usize;
        let open = self.sessions.iter();
        let open = open.filter(|session| !session.completed && !session.canceled);
        let reserved = open.map(|session| session.total).sum::<usize>();
        let used = self.files.iter().map(|file| file.body.len()).sum::<usize>();
        if self
            .limit
            .is_some_and(|limit| used + reserved + total > limit)
        {
            return (400, json!({"error": "validation_error", "message": FULL}));
        }
        let of = target.as_ref().map(|target| {
            let file = self.files.iter().find(|file| file.id == *target);
            file.expect("the replaced file").clone()
        });
        let session = Session {
            id: self.new_id(),
            parent: of
                .as_ref()
                .map_or(text("parent_id"), |file| file.parent.clone()),
            name: of.map_or_else(|| text("name").unwrap(), |file| file.name),
            total,
            body: Vec::new(),
            target: target.map(|target| (target, body["base_revision"].as_i64().unwrap())),
            completed: false,
            canceled: false,
            file: None,
            conflict: false,
            keeps_both: body["duplicate_policy"] != "cancel",
            running: None,
        };
        if !session.keeps_both && self.is_taken(&session, &session.name) {
            return conflict();
        }
        let answer = json!({"session": session_json(&session)});
        self.sessions.push(session);
        (201, answer)
    }

    /// The last piece and the file in one step, as the server does it.
    fn complete(&mut self, at: usize, last: &[u8]) -> Result<(), (u16, Value)> {
        let mut session = self.sessions[at].clone();
        session.body.extend_from_slice(last);
        assert_eq!(session.body.len(), session.total, "a whole file");
        let target = session.target.as_ref().map(|(target, base)| {
            let file = self.files.iter().position(|file| file.id == *target);
            (file.unwrap(), *base)
        });
        match target {
            Some((file, _)) if self.files[file].trashed => return Err(conflict()),
            Some((file, base)) if self.files[file].revision == base => {
                self.files[file].revision += 1;
                self.files[file].hash = hash(&session.body);
                self.files[file].body = session.body.clone();
                session.file = Some(self.files[file].id.clone());
            }
            _ => {
                session.conflict = target.is_some();
                let mut name = session.name.clone();
                if !session.keeps_both && self.is_taken(&session, &name) {
                    return Err(conflict());
                }
                while self.is_taken(&session, &name) {
                    name = name.replacen('.', " (copy).", 1);
                }
                let id = self.new_id();
                session.file = Some(id.clone());
                self.files.push(File {
                    id,
                    parent: session.parent.clone(),
                    name,
                    revision: 1,
                    hash: hash(&session.body),
                    body: session.body.clone(),
                    folder: false,
                    trashed: false,
                });
            }
        }
        session.completed = true;
        self.sessions[at] = session;
        Ok(())
    }

    fn result(&self, at: usize) -> (u16, Value) {
        let session = &self.sessions[at];
        let file = self
            .files
            .iter()
            .find(|file| Some(&file.id) == session.file.as_ref());
        let mut answer = json!({
            "session": session_json(session),
            "file": file_json(file.unwrap()),
        });
        if session.conflict {
            answer["conflict"] = json!({"error": "stale_revision"});
        }
        (200, answer)
    }
}

fn file_json(file: &File) -> Value {
    json!({
        "id": file.id, "workspace_id": WORKSPACE, "parent_id": file.parent, "name": file.name,
        "kind": if file.folder { "folder" } else { "file" },
        "revision": file.revision, "trashed": file.trashed,
        "content_hash": (!file.folder).then_some(&file.hash),
        "size_bytes": (!file.folder).then_some(file.body.len()),
    })
}

fn session_json(session: &Session) -> Value {
    let (target, base) = session.target.clone().unzip();
    json!({
        "id": session.id, "workspace_id": WORKSPACE, "parent_id": session.parent,
        "name": session.name, "total_size": session.total, "received_bytes": session.body.len(),
        "completed": session.completed, "canceled": session.canceled, "file_id": session.file,
        "target_file_id": target, "base_revision": base,
    })
}
