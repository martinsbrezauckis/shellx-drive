//! Reconciliation planner and coordinator regression coverage.

use std::{fs, time::Duration};

use super::*;
use crate::{DesktopState, DirectoryIdentity, MirrorCoordinator, SyncPair, SyncStatus};

#[path = "mirror_tests/convergence.rs"]
mod convergence;

#[path = "mirror_tests/upload_plan_witness.rs"]
mod upload_plan_witness;

#[path = "mirror_tests/unsynced_names.rs"]
mod unsynced_names;

#[path = "mirror_tests/deletions.rs"]
mod deletions;

#[path = "mirror_tests/files.rs"]
mod files;

#[path = "mirror_tests/folder_moves.rs"]
mod folder_moves;

#[path = "mirror_tests/folders.rs"]
mod folders;

#[path = "mirror_tests/names.rs"]
mod names;

#[path = "mirror_tests/runs.rs"]
mod runs;

const WHEN: &str = "2026-08-12T17:30:45Z";

fn timestamp() -> DateTime<Utc> {
    WHEN.parse().unwrap()
}

fn remote(id: &str, hash: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        id: id.into(),
        parent_id: None,
        name: "report.pdf".into(),
        kind: RemoteEntryKind::File,
        revision,
        content_hash: Some(hash.into()),
        size_bytes: Some(2),
        trashed: false,
    }
}

fn local(hash: &str, size_bytes: u64) -> LocalEntry {
    local_at("report.pdf", hash, size_bytes)
}

fn local_at(path: &str, hash: &str, size_bytes: u64) -> LocalEntry {
    LocalEntry {
        relative_path: PathBuf::from(path),
        content_hash: Some(hash.into()),
        size_bytes,
        is_directory: false,
        directory_identity: None,
    }
}

fn scan(entries: &[LocalEntry]) -> LocalTreeInspection {
    LocalTreeInspection {
        entries: entries.to_vec(),
        issues: Vec::new(),
    }
}

fn local_directory(path: &str) -> LocalEntry {
    LocalEntry {
        relative_path: PathBuf::from(path),
        content_hash: None,
        size_bytes: 0,
        is_directory: true,
        directory_identity: None,
    }
}

fn directory_identity(byte: u8) -> DirectoryIdentity {
    DirectoryIdentity::windows(42, [byte; 16])
}

fn local_directory_with_identity(path: &str, byte: u8) -> LocalEntry {
    LocalEntry {
        directory_identity: Some(directory_identity(byte)),
        ..local_directory(path)
    }
}

fn folder_baseline(id: &str, path: &str, revision: i64, identity: Option<u8>) -> BaselineEntry {
    BaselineEntry {
        remote_id: id.to_string(),
        parent_id: None,
        relative_path: PathBuf::from(path),
        kind: "folder".to_string(),
        content_hash: None,
        revision,
        directory_identity: identity.map(directory_identity),
    }
}

fn file_baseline(
    id: &str,
    parent_id: &str,
    path: &str,
    hash: &str,
    revision: i64,
) -> BaselineEntry {
    BaselineEntry {
        remote_id: id.to_string(),
        parent_id: Some(parent_id.to_string()),
        relative_path: PathBuf::from(path),
        kind: "file".to_string(),
        content_hash: Some(hash.to_string()),
        revision,
        directory_identity: None,
    }
}

fn folder_remote(id: &str, name: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        id: id.to_string(),
        parent_id: None,
        name: name.to_string(),
        kind: RemoteEntryKind::Folder,
        revision,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }
}

fn baseline() -> BTreeMap<String, BaselineEntry> {
    BTreeMap::from([(
        "f1".into(),
        BaselineEntry {
            remote_id: "f1".into(),
            parent_id: None,
            relative_path: PathBuf::from("report.pdf"),
            kind: "file".into(),
            content_hash: Some("base".into()),
            revision: 1,
            directory_identity: None,
        },
    )])
}
