//! Questions that an older version saved and that are read differently now.

use std::{collections::BTreeMap, path::Path};

use crate::{BaselineEntry, ReviewItem, ReviewKind};

/// 0.1.15 saved the question about a folder deleted in Drive as one about a
/// file (`is_directory: false`). The baseline still knows it was a folder.
/// The baseline is keyed by item id, so the question is matched by its path.
/// Anything but exactly one folder there leaves the question as it was saved.
pub(super) fn correct_folder_reviews<'a>(
    baseline: &BTreeMap<String, BaselineEntry>,
    reviews: impl IntoIterator<Item = &'a mut ReviewItem>,
) {
    for review in reviews {
        if review.kind != ReviewKind::RemoteDeletion || review.is_directory {
            continue;
        }
        let folders = baseline.values().filter(|entry| {
            entry.relative_path.as_path() == Path::new(&review.relative_path)
                && entry.kind.eq_ignore_ascii_case("folder")
        });
        review.is_directory = folders.count() == 1;
    }
}

/// 0.1.15 explained a folder move that it could not settle with the "NTFS
/// directory identity", also on Linux and macOS. This version settles them.
pub(super) fn explain_old_folder_moves<'a>(reviews: impl IntoIterator<Item = &'a mut ReviewItem>) {
    for review in reviews {
        if review.kind == ReviewKind::PathConflict && review.summary.contains("NTFS") {
            review.summary = "This folder was renamed or moved, and an earlier version of ShellX Drive could not settle it. Choose Sync now.".to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use crate::{DesktopState, StateStore};

    /// The question as the Linux tester's 0.1.15 device saved it.
    fn saved_question(path: &str) -> Value {
        json!({
            "id": format!("RemoteDeletion:{path}"),
            "kind": "remote_deletion",
            "relative_path": path,
            "descendant_count": 3,
            "is_directory": false,
            "summary": "Deleted in Drive. Choose whether to remove the local copy or restore it to Drive.",
            "actions": ["remove_local_copy", "restore_to_drive"]
        })
    }

    fn entry(path: &str, kind: &str) -> Value {
        json!({ "remote_id": path, "parent_id": null, "relative_path": path,
                "kind": kind, "content_hash": null, "revision": 1 })
    }

    fn read(baseline: Value, path: &str) -> DesktopState {
        let mut saved = serde_json::to_value(DesktopState::default()).unwrap();
        saved["baseline"] = baseline.clone();
        saved["reviews"] = json!([saved_question(path)]);
        let pair = json!({ "server_url": "https://drive.example", "account_email": "owner@example.test",
            "workspace_id": "other", "workspace_name": "Other", "local_root": "/drive/other" });
        saved["inactive_pairs"] = json!([{ "pair": pair, "baseline": baseline,
            "change_cursor": 0, "reviews": [saved_question(path)], "activity": [],
            "paused": false, "work_left": false, "last_successful_sync": null, "last_error": null }]);
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("state.json");
        std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
        StateStore::new(file).load().unwrap()
    }

    fn is_folder(state: &DesktopState) -> [bool; 2] {
        [
            state.reviews[0].is_directory,
            state.inactive_pairs[0].reviews[0].is_directory,
        ]
    }

    #[test]
    fn a_folder_question_saved_as_a_file_question_is_read_as_a_folder() {
        let path = "native-windows-live";
        let folder = read(json!({ "a": entry(path, "folder") }), path);
        assert_eq!(is_folder(&folder), [true, true]);
        assert_eq!(folder.reviews[0].descendant_count, 3);
    }

    /// The three texts of 0.1.15. Linux and macOS have no NTFS, and "Recheck
    /// review" settles what the old version could not.
    #[test]
    fn a_question_about_ntfs_says_what_to_do_instead() {
        for text in [
            "The saved folder has no NTFS identity yet; complete an unchanged sync before automatic folder moves are enabled.",
            "The inbound folder move could not prove one unchanged local NTFS directory and an empty safe destination.",
            "The local folder path changed but no one-to-one unchanged NTFS directory identity and remote revision proof was available.",
        ] {
            let mut question = saved_question("photos");
            question["kind"] = json!("path_conflict");
            question["summary"] = json!(text);
            let mut saved = serde_json::to_value(DesktopState::default()).unwrap();
            saved["reviews"] = json!([question]);
            let directory = tempfile::tempdir().unwrap();
            let file = directory.path().join("state.json");
            std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
            let read = StateStore::new(file).load().unwrap();
            let shown = &read.reviews[0].summary;
            assert!(!shown.contains("NTFS"), "{shown}");
            assert!(shown.ends_with("Choose Sync now."), "{shown}");
        }
    }

    #[test]
    fn a_file_question_or_an_unclear_one_stays_as_saved() {
        let path = "native-windows-live";
        for baseline in [
            json!({}),
            json!({ "a": entry(path, "file") }),
            json!({ "a": entry("elsewhere", "folder") }),
            json!({ "a": entry(path, "folder"), "b": entry(path, "folder") }),
        ] {
            assert_eq!(is_folder(&read(baseline, path)), [false, false]);
        }
    }
}
