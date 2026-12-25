//! Interrupted uploads, seen from whole passes of the app.

mod app;
mod drive;
mod endings;
mod real_server;
mod waiting;

use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::DesktopError;
use app::{App, Pass};
use drive::{refuses, Drive, Fate, Kind, FULL, WORKSPACE};

const PIECE_BYTES: usize = PIECE as usize;
const NAME: &str = "report.bin";

/// How often a random test runs; more with this variable.
fn random_runs(usual: usize) -> usize {
    let wanted = std::env::var("SHELLX_DRIVE_RANDOM_RUNS").ok();
    wanted.map_or(usual, |runs| runs.parse().unwrap())
}

/// A number below the given one, always the same row of them; another row with
/// this variable, so that long runs can go side by side.
fn random_numbers() -> impl FnMut(usize) -> usize {
    let row = std::env::var("SHELLX_DRIVE_RANDOM_ROW").map_or(1, |row| row.parse().unwrap());
    let mut state = 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(2 * row - 1);
    move |below| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % below
    }
}

/// Bytes that are no text, different in every piece.
fn body(length: usize, seed: u8) -> Vec<u8> {
    let bytes = (0..length).map(|at| (at / 251 + at * 7) as u8 ^ seed | 0x80);
    bytes.collect()
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// Drive with one new file of six pieces to upload.
fn new_file() -> (Drive, App) {
    let drive = Drive::start();
    let mut app = App::new(&drive.url, "secret-token", WORKSPACE);
    app.put(NAME, body(5 * PIECE_BYTES + 1000, 1));
    (drive, app)
}

/// The same with a file that is synced and was then changed here.
fn changed_file() -> (Drive, App) {
    let (drive, mut app) = new_file();
    block_on(app.finish(false));
    app.put(NAME, body(5 * PIECE_BYTES + 1000, 2));
    drive.log();
    (drive, app)
}

/// The line breaks at this request and stays down for the rest of the pass.
fn line_down(drive: &Drive, kind: Kind, after: usize) {
    drive.fate(kind, after, Fate::Lost);
    for _ in 0..TRIES {
        drive.fate(Kind::Ask, 0, Fate::Lost);
    }
}

fn count(log: &[(Kind, String)], of: Kind) -> usize {
    log.iter().filter(|(kind, _)| *kind == of).count()
}

/// Exactly the file that is here, once, and nothing left of the way to it.
fn assert_settled(drive: &Drive, app: &App, revision: i64, case: &str) {
    drive.with(|state| {
        let live = state.files.iter().filter(|file| !file.trashed);
        let live = live.collect::<Vec<_>>();
        assert_eq!(live.len(), 1, "{case}: one file");
        assert_eq!(live[0].name, NAME, "{case}");
        assert!(live[0].body == app.body(NAME), "{case}: content");
        assert_eq!(live[0].revision, revision, "{case}: revision");
    });
    assert_eq!(drive.open_sessions(), 0, "{case}: open sessions");
    assert_eq!(app.unfinished_uploads(), 0, "{case}: saved uploads");
}

/// The app stops waiting for the answer to the last piece, and Drive is still
/// at work when the next pass lists it. The file is not there yet, so it is
/// planned again. It must not be in Drive twice afterwards.
#[test]
fn a_finish_without_an_answer_makes_no_second_file() {
    let sizes = [1000, PIECE_BYTES, 5 * PIECE_BYTES + 1000];
    for (requests, size) in [0, 1, 2, 3, 6, 10, 30]
        .iter()
        .flat_map(|n| sizes.map(|s| (*n, s)))
    {
        for restarts in [false, true] {
            let (drive, mut app) = new_file();
            app.put(NAME, body(size, 1));
            drive.fate(Kind::Finish, 0, Fate::RunsFor(requests));
            // The pass ends before it could ask.
            for _ in 0..TRIES {
                drive.fate(Kind::Ask, 0, Fate::Lost);
            }
            block_on(app.pass()).unwrap_err();
            block_on(app.finish(restarts));
            assert_settled(&drive, &app, 1, &format!("{size} {requests} {restarts}"));
            assert_eq!(count(&drive.log(), Kind::Create), 1);
        }
    }
}

/// Every byte that Drive has confirmed is sent once.
#[test]
fn an_interrupted_upload_goes_on_where_it_stopped() {
    let (drive, mut app) = new_file();
    line_down(&drive, Kind::Piece, 3);
    assert!(matches!(block_on(app.pass()), Err(DesktopError::Http(_))));
    assert!(app.saved_uploads().exists());
    app.restart();
    assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
    let log = drive.log();
    assert_eq!(count(&log, Kind::Piece) + count(&log, Kind::Finish), 6 + 1);
    assert_eq!(count(&log, Kind::Create), 1);
    assert_settled(&drive, &app, 1, "");
}

/// A break of a moment costs no pass, and neither does a lost answer.
#[test]
fn a_short_break_does_not_end_the_pass() {
    let fates = [
        Fate::Lost,
        Fate::AnswerLost,
        refuses(500, "internal_error"),
        refuses(429, "too_many_requests"),
        Fate::Says(502, json!("a proxy")),
    ];
    for fate in fates {
        for (kind, after) in [(Kind::Piece, 0), (Kind::Piece, 4), (Kind::Finish, 0)] {
            for new in [true, false] {
                let (drive, mut app) = if new { new_file() } else { changed_file() };
                let case = format!("{fate:?} {kind:?} {after} {new}");
                drive.fate(kind, after, fate.clone());
                let ended = block_on(app.pass());
                assert!(matches!(ended, Ok(Pass::Complete)), "{case}: {ended:?}");
                assert_eq!(count(&drive.log(), Kind::Create), 1, "{case}");
                assert_settled(&drive, &app, if new { 1 } else { 2 }, &case);
            }
        }
    }
}

/// An upload that was given up reserves its size. The next try of a file that
/// just fits is refused, unless the first one is cancelled.
#[test]
fn an_upload_nobody_needs_reserves_no_space() {
    let (drive, mut app) = new_file();
    drive.with(|state| state.limit = Some(8 * PIECE_BYTES));
    line_down(&drive, Kind::Piece, 3);
    block_on(app.pass()).unwrap_err();
    app.put(NAME, body(5 * PIECE_BYTES + 1000, 2));
    app.restart();
    assert!(matches!(block_on(app.pass()), Ok(Pass::Complete)));
    assert_settled(&drive, &app, 1, "");
}

/// Drive loses, answers or delays requests of every kind in random order. In the
/// end there is one file with the right content, and the session of the web app
/// is where it was.
#[test]
fn random_interruptions_end_with_one_file() {
    let mut next = random_numbers();
    for case in 0..random_runs(60) {
        let drive = Drive::start();
        let mut app = App::new(&drive.url, "secret-token", WORKSPACE);
        let size = [1000, 2 * PIECE_BYTES + 1000][next(2)];
        app.put(NAME, body(size, 1));
        let foreign = drive.foreign_session();
        let new = next(2) == 0;
        if !new {
            block_on(app.finish(false));
            app.put(NAME, body(size, 2));
        }
        let mut told = Vec::new();
        for _ in 0..1 + next(8) {
            let kinds = [
                Kind::Piece,
                Kind::Finish,
                Kind::Finish,
                Kind::Result,
                Kind::Probe,
                Kind::Ask,
                Kind::Cancel,
                Kind::List,
            ];
            let kind = kinds[next(kinds.len())];
            let fate = match next(8) {
                0 | 1 => Fate::Lost,
                2 | 3 => Fate::AnswerLost,
                4 | 5 if kind == Kind::Finish => Fate::RunsFor(next(12)),
                4 => refuses(500, "internal_error"),
                5 => refuses(429, "too_many_requests"),
                6 => refuses(503, "maintenance"),
                _ => Fate::Says(408, json!(null)),
            };
            let after = next(3);
            told.push(format!("{kind:?} {after} {fate:?}"));
            drive.fate(kind, after, fate);
        }
        // The person changes the file once more in the middle of it, or after the app
        // was killed.
        let mut revision = if new { 1..=1 } else { 2..=2 };
        if next(3) == 0 {
            app.killed_after = [None, Some(1)][next(2)];
            let _ = block_on(app.pass());
            app.put(NAME, body(size, 3));
            revision = *revision.start()..=revision.end() + 1;
        }
        block_on(app.finish(next(2) == 0));
        let case = format!("case {case}, new {new}, {size}: {told:?}");
        let live = drive.with(|state| state.files.clone());
        assert_eq!(live.len(), 1, "{case}: one file");
        assert!(live[0].body == app.body(NAME), "{case}");
        assert!(revision.contains(&live[0].revision), "{case}: revision");
        assert_eq!(drive.open_sessions(), 1, "{case}: open sessions");
        assert_eq!(app.unfinished_uploads(), 0, "{case}: saved uploads");
        drive.assert_untouched(&foreign);
    }
}

#[test]
fn a_replacement_names_only_the_item_and_its_revision() {
    let target = Target::Existing {
        file_id: "file-42",
        base_revision: 7,
    };
    assert_eq!(
        target.session_body(1_572_864),
        json!({"target_file_id": "file-42", "base_revision": 7, "total_size": 1_572_864})
    );
    const { assert!(SIMPLE_EXISTING_REPLACEMENT_LIMIT < 2 * 1024 * 1024) };
    // Drive answers 404 when the file to replace was trashed meanwhile.
    assert!(!is_unsupported_replacement_status(StatusCode::NOT_FOUND));
    assert!(is_unsupported_replacement_status(
        StatusCode::NOT_IMPLEMENTED
    ));
    assert!(!is_unsupported_replacement_status(StatusCode::CONFLICT));
}
