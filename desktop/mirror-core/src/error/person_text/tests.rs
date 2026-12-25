use std::{fs, io, path::Path};

use super::*;

fn unsafe_path(text: &str) -> String {
    DesktopError::UnsafePath(text.to_string()).for_person()
}

fn invalid_state(text: &str) -> String {
    DesktopError::InvalidState(text.to_string()).for_person()
}

/// As the testers of 0.1.16 and 0.1.17 read them in the window.
#[test]
fn the_window_shows_no_raw_prefix_and_names_the_item() {
    let folder = "/drive/work/My files";
    let replaced = unsafe_path(&format!(
        "the configured Drive folder was replaced: {folder}"
    ));
    assert_eq!(
        replaced,
        "\u{201c}/drive/work/My files\u{201d} is not the folder that was synced before, so nothing was changed. Put the original back, or choose a new folder in Edit server."
    );
    let marker = crate::folder_without_marker(Path::new(folder)).for_person();
    assert!(
        marker.starts_with("The hidden file .shellx-drive-pair.json is missing"),
        "{marker}"
    );
    let other = crate::folder_of_another_connection(Path::new(folder)).for_person();
    assert!(other.contains("belongs to another location"), "{other}");
    for text in [marker, other] {
        assert!(text.contains(folder), "{text}");
    }
    let staging = DesktopError::Credential(
        "Drive credential staging was not confirmed; credentials were kept for recovery."
            .to_string(),
    );
    let staging = staging.for_person();
    assert!(
        staging.starts_with("Your sign-in could not be saved"),
        "{staging}"
    );
}

#[test]
fn an_item_is_named_wherever_the_technical_text_has_it() {
    for (technical, named) in [
        (
            "\u{201c}docs/a: b.txt\u{201d}: name is reserved by Windows",
            "docs/a: b.txt",
        ),
        (
            "\u{201c}docs/long\u{201d}: a Windows path component is longer than 240 UTF-16 characters",
            "docs/long",
        ),
        (
            "\u{201c}docs/a: b\u{201d}: it is no ordinary file or folder",
            "docs/a: b",
        ),
        (
            "local file exceeds the 5-byte scan limit: /drive/film.mov",
            "/drive/film.mov",
        ),
    ] {
        let text = unsafe_path(technical);
        assert!(text.contains(&format!("\u{201c}{named}\u{201d}")), "{text}");
    }
    let nameless = unsafe_path("path depth must be between 1 and 64");
    assert!(
        nameless.starts_with("One item is inside too many folders"),
        "{nameless}"
    );
}

#[test]
fn a_text_that_is_written_for_a_person_stays_as_it_is() {
    for text in [
        "\u{201c}a.txt\u{201d} was changed here since the last sync, so nothing was moved. The changed file stays here and syncs to Drive as a new file.",
        "There is no pending review to recheck.",
        "Resolve this server's pending reviews before changing its local folder.",
    ] {
        assert_eq!(invalid_state(text), text);
    }
    let missing = crate::pair_profiles::missing_local_folder(Path::new("/media/usb/Drive"));
    assert_eq!(missing.for_person(), missing.to_string());
}

#[test]
fn what_nobody_has_seen_yet_can_still_be_reported() {
    let text = invalid_state("sync-run generation overflowed");
    assert!(text.starts_with("This did not work. Try again."), "{text}");
    assert!(text.ends_with("sync-run generation overflowed"), "{text}");
}

#[test]
fn files_and_the_server_are_explained_without_codes() {
    let gone = DesktopError::Io(io::Error::from(io::ErrorKind::NotFound)).for_person();
    assert!(
        gone.starts_with("A file or folder is not there any more"),
        "{gone}"
    );
    let full = DesktopError::Io(io::Error::from(io::ErrorKind::StorageFull)).for_person();
    assert!(full.starts_with("This disk is full"), "{full}");
    for status in [401, 403, 404, 409, 429, 502] {
        let answer = DesktopError::Server {
            status,
            message: "raw".to_string(),
        };
        let text = answer.for_person();
        assert!(
            !text.contains("raw") && !text.contains(&status.to_string()),
            "{text}"
        );
    }
}

/// After Remove server the files are still there, and somebody chooses the same folder.
#[test]
fn a_folder_with_files_in_it_gets_the_way_that_the_guides_name() {
    let path = Path::new("/Drive/My files").to_path_buf();
    let text = DesktopError::LocalFolderNotEmpty(path).for_person();
    let begin = "\u{201c}/Drive/My files\u{201d} is not empty";
    assert!(text.starts_with(begin), "{text}");
    for part in [
        "move its files somewhere else first",
        "after the first sync",
    ] {
        assert!(text.contains(part), "{text}");
    }
    assert_eq!(text.matches(". ").count(), 1, "two sentences: {text}");
}

/// 413 is about one request that is too large. The full storage has its own answers.
#[test]
fn too_much_at_once_is_not_a_full_drive() {
    let answer = |status| {
        let message = "raw".to_string();
        DesktopError::Server { status, message }.for_person()
    };
    let (too_much, full) = (answer(413), answer(507));
    assert!(
        too_much.contains("too large") && too_much.contains("too many files"),
        "{too_much}"
    );
    assert!(!too_much.contains("room"), "{too_much}");
    assert!(too_much.contains("empty the trash"), "{too_much}");
    assert!(full.contains("no room"), "{full}");
}

/// The picker of locations has no folders of the person's own workspaces.
#[test]
fn a_location_that_is_too_large_gets_advice_that_can_be_followed() {
    for technical in [
        "Drive manifest exceeds the 10000-item pass limit",
        "sync pass exceeds its 5-byte aggregate download limit",
    ] {
        let text = invalid_state(technical);
        assert!(text.contains("Delete what you do not need"), "{text}");
        assert!(!text.contains("smaller folder"), "{text}");
    }
    let up = invalid_state("sync pass exceeds its 5-byte aggregate upload limit");
    assert!(up.contains("put them back"), "{up}");
}

/// What the app keeps of an error has no secret in it.
#[test]
fn a_name_is_shown_and_a_secret_is_not() {
    let kept = |message: &str| {
        let coordinator = crate::MirrorCoordinator::new(crate::DesktopState::default());
        coordinator.record_error(message);
        coordinator.snapshot().last_error.unwrap()
    };
    // What to do stands at the end, behind a path of any usual length.
    let folder = Path::new("/drive/My files").join("a long name/".repeat(40));
    let long = crate::folder_without_marker(&folder).for_person();
    assert_eq!(kept(&long), long);
    for shown in [
        "\u{201c}docs/Passwords.xlsx\u{201d} is too large to sync.",
        "Open \u{201c}Passwords and Keys\u{201d}, choose +, then \u{201c}Password keyring\u{201d}.",
        "\u{201c}Cookie recipes\u{201d} and \u{201c}authorization.pdf\u{201d} have one name.",
    ] {
        assert_eq!(kept(shown), shown);
    }
    for secret in [
        "The server answered: password=hunter2",
        "the server answered \"Bearer abc.def\"",
        "\u{201c}a.txt\u{201d} was refused: authorization: abc",
        "\u{201c}a\u{201d} cookie=abc \u{201c}b\u{201d}",
        "\u{201c}a.txt was refused: password=hunter2",
    ] {
        let kept = kept(secret);
        assert!(kept.contains("protected request"), "{secret}: {kept}");
    }
}

#[test]
fn every_text_is_a_short_sentence_without_our_own_words() {
    for (piece, text) in KNOWN.iter().chain(GENERAL) {
        let shown = about(text, "a.txt");
        assert!(
            is_for_person(&shown, &words_to_look_up(&shown).0) && shown.ends_with('.'),
            "{piece}: {shown}"
        );
        // The coordinator keeps 1,000 characters of an error, and a path is in it.
        assert!(
            shown.chars().count() <= 200,
            "{piece}: {}",
            shown.chars().count()
        );
        for word in [
            "pair ",
            "paired",
            "marker",
            "staging",
            "manifest",
            "retire",
            "credential",
            "remote",
        ] {
            assert!(!shown.contains(word), "{piece}: {word}");
        }
    }
}

/// All sources of the app, without these texts.
fn sources() -> String {
    fn read(folder: &Path, all: &mut String) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                read(&path, all);
            } else if !path.to_string_lossy().contains("person_text") {
                all.push_str(&fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources = String::new();
    read(&here.join("src"), &mut sources);
    read(&here.join("../src-tauri/src"), &mut sources);
    sources
}

/// A technical text that is changed later must not lose its text for people.
#[test]
fn every_known_piece_is_still_in_the_sources() {
    let sources = sources();
    // Written up to 0.1.17. They may stand in a saved error or history.
    let of_older_versions = [
        "reconciliation completed",
        "reviewed restore exceeds",
        "upload source exceeds",
        "did not return the exact",
        "may not be empty or end with a space or period",
        "contains a character Windows cannot create",
        "name is reserved by Windows",
        "contains Unicode whose Windows normalization",
        "path component is longer than",
        "path is longer than",
        "has this name with other upper or lower case",
        "symbolic link or Windows reparse point",
        "more than one filesystem hard link",
    ];
    for (piece, _) in KNOWN.iter().chain(GENERAL).chain(HISTORY) {
        let known = sources.contains(piece) || of_older_versions.contains(piece);
        assert!(known, "{piece}");
    }
}

/// Every technical text in the sources that carries a name, with `name` in it.
/// Limits and the like become a number.
fn texts_with(name: &str, sources: &str) -> Vec<String> {
    let mut texts = Vec::new();
    for error in ["UnsafePath(", "InvalidState(", "invalid("] {
        for (start, _) in sources.match_indices(error) {
            let Some(call) = sources[start + error.len()..]
                .trim_start()
                .strip_prefix("format!(")
            else {
                continue;
            };
            let Some(call) = call.trim_start().strip_prefix('"') else {
                continue;
            };
            let mut quotes = call.match_indices('"');
            let end = quotes.find(|(at, _)| !call[..*at].ends_with('\\'));
            let end = end.unwrap().0;
            let own = call[..end].replace("\\u{201c}", "\u{201c}");
            let own = own.replace("\\u{201d}", "\u{201d}");
            let values = &call[end + 1..];
            let values = values[..values.find("))").unwrap_or(values.len())].split(',');
            let mut values = values.map(str::trim).filter(|value| !value.is_empty());
            let mut parts = own.split('{');
            let mut text = parts.next().unwrap().to_string();
            let mut named = false;
            for part in parts {
                let (value, rest) = part.split_once('}').unwrap();
                let value = match value {
                    "" => values.next().unwrap_or_default(),
                    inline => inline,
                };
                let is_name = ["display()", "to_string_lossy()", ".name", "owner"]
                    .iter()
                    .any(|end| value.ends_with(end));
                named |= is_name;
                text.push_str(match value {
                    // This function puts the quotation marks itself.
                    _ if value.starts_with("shown(") => "\u{201c}a\u{201d}",
                    _ if is_name => name,
                    _ if value.ends_with("reason") => "name is reserved by Windows",
                    _ => "5",
                });
                text.push_str(rest);
            }
            if named {
                texts.push(format!("{error}{text}"));
            }
        }
    }
    texts
}

/// Server, file, folder and location names are the person's own words. Whatever
/// is in them, the text says the same as with any other name.
#[test]
fn a_name_never_chooses_the_text() {
    fn shown(text: &str) -> String {
        match text.strip_prefix("UnsafePath(") {
            Some(text) => unsafe_path(text),
            None => invalid_state(text.split_once('(').unwrap().1),
        }
    }
    const PLAIN: &str = "plain name";
    let sources = sources();
    let plain = texts_with(PLAIN, &sources);
    assert!(plain.len() > 50, "{}", plain.len());
    let pieces = KNOWN.iter().chain(GENERAL).map(|(piece, _)| *piece);
    let others = [
        "Mr. Smith",
        "Disconnect",
        "a: b",
        "\u{201c}a\u{201d}: b",
        "(os error 5)",
    ];
    let mut wrong = Vec::new();
    for piece in pieces.chain(others) {
        for name in [piece.to_string(), format!("/drive/{piece}/a.txt")] {
            for (text, plain) in texts_with(&name, &sources).iter().zip(&plain) {
                let expected = shown(plain).replace(PLAIN, &name);
                if shown(text) != expected {
                    wrong.push(format!("{text}\n  says: {}", shown(text)));
                }
            }
        }
    }
    let first = wrong.iter().take(12).cloned().collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), first.join("\n"));
}

/// The same for what an earlier version saved: the name in front of the reason.
#[test]
fn a_name_in_a_saved_text_does_not_choose_either() {
    for name in ["Mr. Smith/aux", "docs/review", "Disconnect", "a: b"] {
        let saved = format!("unsafe local path: {name}: name is reserved by Windows");
        let expected = format!(
            "Windows does not allow the name of \u{201c}{name}\u{201d}. Rename it, then sync again."
        );
        assert_eq!(saved_error_for_person(&saved), expected);
    }
}

/// The catalog of connections keeps this sentence, so it cannot be rewritten there.
#[test]
fn the_saved_text_about_remote_agent_control_is_explained() {
    let shown = saved_error_for_person("Desktop-agent credential ownership recovery is pending. Its retained secret was kept; restore all retained connection states and reopen Drive before retrying desktop control or Disconnect.");
    assert!(
        shown.starts_with("Remote agent control of this server"),
        "{shown}"
    );
    assert!(!shown.contains("report this text"), "{shown}");
}

#[test]
fn the_history_speaks_plainly_and_leaves_other_sentences_alone() {
    for (saved, shown) in [
        ("Linux Drive reconciliation completed.", "Sync finished."),
        ("macOS Drive reconciliation completed.", "Sync finished."),
        ("Mirror completed safely.", "Sync finished."),
        (
            "Restored the Drive item from trash; verifying the mirror.",
            "Restored to Drive.",
        ),
        ("Something else.", "Something else."),
    ] {
        assert_eq!(saved_result_for_person(saved), shown);
    }
}
