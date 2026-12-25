use std::sync::mpsc::channel;

use super::*;

fn arguments(words: &[&str]) -> std::vec::IntoIter<OsString> {
    words
        .iter()
        .map(OsString::from)
        .collect::<Vec<_>>()
        .into_iter()
}

#[test]
fn only_the_one_fixed_word_is_a_start_at_login() {
    assert!(is_login_start(arguments(&["--started-at-login"])));
    for refused in [
        &[][..],
        &["--started-at-login", "--started-at-login"],
        &["--started-at-login", ""],
        &["--started-at-login=1"],
        &["--Started-At-Login"],
        &["started-at-login"],
        &["--uninstall-cleanup"],
        &["--uninstall-cleanup", "--started-at-login"],
    ] {
        assert!(!is_login_start(arguments(refused)), "{refused:?}");
    }
}

#[test]
fn a_start_shows_the_window_unless_nobody_asked_for_it() {
    let person = Start::default();
    let login = Start {
        at_login: true,
        ..Start::default()
    };
    let agent = Start {
        updated_by_agent: true,
        ..Start::default()
    };
    // The restart after an update passes on the argument of the first start.
    let update_of_login_start = Start {
        at_login: true,
        updated_by_person: true,
        ..Start::default()
    };
    for (start, with_server) in [
        (person, true),
        (login, false),
        (agent, false),
        (update_of_login_start, true),
    ] {
        assert_eq!(start.shows_window(true), with_server);
        assert!(start.shows_window(false), "nothing to do without a window");
    }
}

#[test]
fn closing_hides_only_an_app_that_has_work_and_stays_visible() {
    for (has_work, place, expected) in [
        (true, true, OnClose::Hide),
        (true, false, OnClose::Ask),
        (false, true, OnClose::End),
        (false, false, OnClose::End),
    ] {
        assert_eq!(on_close(false, has_work, || place), expected);
        // The question belongs to the window. It would vanish with it.
        assert_eq!(on_close(true, has_work, || place), OnClose::Stay);
    }
    on_close(false, false, || {
        panic!("without work nobody has to ask the desktop")
    });
}

#[test]
fn the_window_stays_as_long_as_a_question_of_the_system_is_open() {
    let before = OPEN_QUESTIONS.load(Ordering::Acquire);
    let first = OpenQuestion::counted();
    let second = OpenQuestion::counted();
    drop(first);
    assert!(OpenQuestion::any());
    drop(second);
    assert_eq!(OPEN_QUESTIONS.load(Ordering::Acquire), before);
}

#[test]
fn the_note_counts_only_when_it_was_on_the_screen() {
    let seen_after = Duration::from_millis(20);
    let folder = tempfile::tempdir().unwrap();

    let (closed, answer) = channel::<()>();
    drop(closed);
    remember_seen_note(folder.path(), &answer, seen_after);
    assert!(!note_was_seen(folder.path()), "it could not be shown");

    let (_still_open, answer) = channel::<()>();
    remember_seen_note(folder.path(), &answer, seen_after);
    assert!(note_was_seen(folder.path()), "it stood there long enough");

    let other = tempfile::tempdir().unwrap();
    let (closed, answer) = channel::<()>();
    closed.send(()).unwrap();
    remember_seen_note(other.path(), &answer, Duration::from_secs(60));
    assert!(note_was_seen(other.path()), "OK was pressed at once");
}

#[cfg(unix)]
#[test]
fn the_note_never_empties_a_file_of_the_person() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("letter.txt");
    std::fs::write(&file, "mine").unwrap();
    std::os::unix::fs::symlink(&file, folder.path().join(NOTE_FILE)).unwrap();
    let (closed, answer) = channel::<()>();
    closed.send(()).unwrap();
    remember_seen_note(folder.path(), &answer, Duration::from_secs(60));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
}

#[test]
fn the_texts_say_where_the_icon_is_and_what_stops() {
    assert!(NOTE.starts_with("Your files go on syncing."));
    assert!(NOTE.contains("use its icon"));
    #[cfg(target_os = "windows")]
    assert!(NOTE.contains("arrow (^)"));
    assert!(QUIT_STOPS_SYNC.contains("do not sync until you open ShellX Drive again"));
    for text in [NOTE, QUIT_STOPS_SYNC, QUIT_STOPS_UPDATE] {
        for word in ["tray", "background", "process", "notifier"] {
            assert!(!text.contains(word), "{text}");
        }
    }
}
