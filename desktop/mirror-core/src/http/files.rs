//! Workspaces and files: a body from Drive, a new folder, renames, moves, and the trash.

use super::*;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub storage_mode: String,
    pub archived: bool,
    /// Legacy workspace-list callers do not supply root authority metadata.
    /// Keep it when present so adapter/UI layers never erase a server-provided
    /// owner label, grant identity, or effective role while migrating to
    /// `/sync/roots`.
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub grant_id: Option<String>,
    #[serde(default)]
    pub role: Option<crate::SyncRootRole>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteFileKind {
    File,
    Folder,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RemoteFile {
    pub id: String,
    pub workspace_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: RemoteFileKind,
    pub revision: i64,
    pub trashed: bool,
    pub content_hash: Option<String>,
    pub size_bytes: Option<i64>,
}

/// Outcome of a revision-checked metadata move. A rejected metadata update is
/// intentionally distinct from a transport failure so the shell can preserve
/// both sides as a review instead of projecting an unsafe completed sync.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteMoveTransfer {
    Moved(RemoteFile),
    Conflict,
    NeedsReview,
}

impl DriveHttpClient {
    pub async fn list_workspaces(&self, bearer_token: &str) -> Result<Vec<Workspace>> {
        let response = self
            .authorized(Method::GET, "/sync/workspaces", bearer_token)
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_success(response).await?;
        let workspaces: WorkspaceListResponse = self
            .decode_json_limited(response, MAX_SYNC_JSON_BYTES, "workspace list")
            .await?;
        if workspaces.workspaces.len() > MAX_SYNC_RESPONSE_ITEMS {
            return Err(DesktopError::InvalidState(format!(
                "Drive workspace list exceeds the {MAX_SYNC_RESPONSE_ITEMS}-item limit"
            )));
        }
        Ok(workspaces
            .workspaces
            .into_iter()
            .filter(|workspace| !workspace.archived)
            .collect())
    }

    /// Streams a download to a caller-provided sink. The desktop shell writes
    /// the chunks to an owned temporary file, hashes them, then atomically
    /// publishes only a verified body. No full remote file needs to be held in
    /// memory by this contract. It ends when the sink refuses a chunk.
    pub async fn download_file_chunks(
        &self,
        bearer_token: &str,
        file_id: &str,
        expected_size: u64,
        mut sink: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let response = self
            .download_request(bearer_token, file_id, expected_size)
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let mut response = require_success(response).await?;
        validate_download_size(expected_size, response.content_length())?;
        let mut received = 0_u64;
        while let Some(chunk) = response.chunk().await? {
            received = advance_download_budget(received, chunk.len(), expected_size)?;
            sink(&chunk)?;
        }
        if received != expected_size {
            return Err(DesktopError::ChangedDuringSync);
        }
        Ok(())
    }

    pub async fn create_folder(
        &self,
        bearer_token: &str,
        workspace_id: &str,
        parent_id: Option<&str>,
        name: &str,
    ) -> Result<RemoteFile> {
        let response = self
            .authorized(Method::POST, "/files", bearer_token)
            .json(&serde_json::json!({
                "workspace_id": workspace_id,
                "parent_id": parent_id,
                "name": name,
                "kind": "folder",
            }))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let envelope: FileEnvelope = self.decode_success_json(response, "folder create").await?;
        Ok(envelope.file)
    }

    fn download_request(
        &self,
        bearer_token: &str,
        file_id: &str,
        expected_size: u64,
    ) -> reqwest::RequestBuilder {
        self.authorized(
            Method::GET,
            &format!("/files/{file_id}/content"),
            bearer_token,
        )
        .timeout(body_time_limit(expected_size))
    }

    /// Move/rename metadata with the desktop's persisted common-ancestor
    /// revision. The server must atomically reject a stale baseline rather than
    /// moving a concurrently changed Drive object.
    pub async fn move_remote_file(
        &self,
        bearer_token: &str,
        file_id: &str,
        base_revision: i64,
        parent_id: Option<&str>,
        name: &str,
    ) -> Result<RemoteMoveTransfer> {
        let response = self
            .authorized(Method::PATCH, &format!("/files/{file_id}"), bearer_token)
            .json(&remote_move_body(base_revision, parent_id, name))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        if let Some(outcome) = remote_move_terminal_outcome(response.status()) {
            return Ok(outcome);
        }
        let envelope: FileEnvelope = self.decode_success_json(response, "remote move").await?;
        Ok(RemoteMoveTransfer::Moved(envelope.file))
    }

    /// Recoverable remote deletion: Drive's trash endpoint, never its
    /// permanent `DELETE /files/{id}` route.
    pub async fn trash_file(&self, bearer_token: &str, file_id: &str) -> Result<RemoteFile> {
        let response = self
            .authorized(
                Method::POST,
                &format!("/files/{file_id}/trash"),
                bearer_token,
            )
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let envelope: FileEnvelope = self.decode_success_json(response, "trash file").await?;
        Ok(envelope.file)
    }

    /// Restore the exact item a deletion review was recorded for. The caller
    /// first runs `ensure_reviewed_item_is_restorable` on a current manifest.
    pub async fn restore_reviewed_item(
        &self,
        bearer_token: &str,
        workspace_id: &str,
        saved: &BaselineEntry,
    ) -> Result<()> {
        let response = self
            .authorized(
                Method::POST,
                &format!("/files/{}/restore", saved.remote_id),
                bearer_token,
            )
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(DesktopError::InvalidState(
                "Drive no longer has this item in its trash. The local copy was left in place."
                    .to_string(),
            ));
        }
        let envelope: FileEnvelope = self.decode_success_json(response, "restore file").await?;
        if !restored_remote_response_matches(&envelope.file, workspace_id, saved) {
            return Err(DesktopError::InvalidState(
                "Drive did not confirm the restored item; the review remains pending".to_string(),
            ));
        }
        Ok(())
    }
}

fn validate_download_size(expected_size: u64, declared_size: Option<u64>) -> Result<()> {
    if expected_size > MAX_SYNC_DOWNLOAD_BYTES {
        return Err(DesktopError::InvalidState(format!(
            "Drive file exceeds the {MAX_SYNC_DOWNLOAD_BYTES}-byte sync download limit"
        )));
    }
    if let Some(declared_size) = declared_size {
        if declared_size != expected_size {
            return Err(DesktopError::ChangedDuringSync);
        }
    }
    Ok(())
}

fn advance_download_budget(received: u64, chunk_len: usize, expected_size: u64) -> Result<u64> {
    let received = received
        .checked_add(u64::try_from(chunk_len).map_err(|_| {
            DesktopError::InvalidState("Drive download chunk size overflowed".to_string())
        })?)
        .ok_or_else(|| {
            DesktopError::InvalidState("Drive download byte count overflowed".to_string())
        })?;
    if received > expected_size {
        return Err(DesktopError::ChangedDuringSync);
    }
    if received > MAX_SYNC_DOWNLOAD_BYTES {
        return Err(DesktopError::InvalidState(format!(
            "Drive file exceeds the {MAX_SYNC_DOWNLOAD_BYTES}-byte sync download limit"
        )));
    }
    Ok(received)
}

#[derive(Deserialize)]
struct WorkspaceListResponse {
    workspaces: Vec<Workspace>,
}

#[derive(Deserialize)]
pub(super) struct FileEnvelope {
    pub(super) file: RemoteFile,
}

fn remote_move_body(base_revision: i64, parent_id: Option<&str>, name: &str) -> serde_json::Value {
    serde_json::json!({
        "base_revision": base_revision,
        "name": name,
        "parent_id": parent_id,
        "move_to_root": parent_id.is_none(),
        // When the name is taken, no other name that nobody chose. It answers 409.
        "collision_policy": "cancel",
    })
}

fn remote_move_terminal_outcome(status: StatusCode) -> Option<RemoteMoveTransfer> {
    match status {
        StatusCode::CONFLICT => Some(RemoteMoveTransfer::Conflict),
        // These statuses can mean a stale revision or a rejected target path.
        // Keep both copies intact and let the desktop surface a review; do not
        // retry a guessed destination. A file or parent that is gone answers
        // 404 and is planned again from the next listing.
        StatusCode::BAD_REQUEST | StatusCode::PRECONDITION_FAILED | StatusCode::LOCKED => {
            Some(RemoteMoveTransfer::NeedsReview)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{http::tests::answer_once, remote_move_response_matches};

    #[test]
    fn download_budget_rejects_oversize_or_inconsistent_responses() {
        assert!(validate_download_size(MAX_SYNC_DOWNLOAD_BYTES, None).is_ok());
        assert!(validate_download_size(MAX_SYNC_DOWNLOAD_BYTES + 1, None).is_err());
        assert!(validate_download_size(4, Some(5)).is_err());
        assert_eq!(advance_download_budget(0, 4, 4).unwrap(), 4);
        assert!(advance_download_budget(4, 1, 4).is_err());
    }

    #[test]
    fn a_download_gets_time_for_its_size_on_a_slow_line_but_never_forever() {
        let client = DriveHttpClient::new("https://drive.example").unwrap();
        let seconds = std::time::Duration::from_secs;
        let limit = |size: u64| {
            let request = client.download_request("bearer", "file", size).build();
            *request.unwrap().timeout().expect("a limit of its own")
        };
        // 100 MB on a 20 kB/s line needs 5000 seconds.
        assert!(limit(100_000_000) > seconds(5_000));
        assert_eq!(limit(0), REQUEST_TIMEOUT);
        assert!(limit(MAX_SYNC_DOWNLOAD_BYTES) < seconds(37 * 60 * 60));
    }

    #[test]
    fn restore_to_drive_works_from_a_manifest_that_never_lists_trash() {
        let saved = BaselineEntry {
            remote_id: "file".to_string(),
            parent_id: None,
            relative_path: "report.txt".into(),
            kind: "file".to_string(),
            content_hash: Some("body".to_string()),
            revision: 1,
            directory_identity: None,
        };
        // The deleted item is simply missing from the current manifest.
        crate::ensure_reviewed_item_is_restorable(&saved, None, &[]).unwrap();

        let restored = serde_json::json!({ "file": {
            "id": "file", "workspace_id": "workspace", "parent_id": null, "name": "report.txt",
            "kind": "file", "revision": 3, "trashed": false, "content_hash": "body", "size_bytes": 4,
        }});
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let restore = |status: &str, body: String| {
            let (base_url, server) = answer_once(status, body);
            let mut client = DriveHttpClient::new("https://drive.example").unwrap();
            client.base_url = base_url;
            let result =
                runtime.block_on(client.restore_reviewed_item("bearer", "workspace", &saved));
            assert_eq!(server.join().unwrap(), "POST /files/file/restore HTTP/1.1");
            result
        };
        restore("200 OK", restored.to_string()).unwrap();
        let purged = restore("404 Not Found", "{}".to_string()).unwrap_err();
        assert!(purged.to_string().contains("no longer has this item"));
    }

    #[test]
    fn remote_move_contract_carries_the_common_ancestor_and_accepts_only_exact_result() {
        assert_eq!(
            remote_move_body(7, Some("folder-9"), "renamed.pdf"),
            serde_json::json!({
                "base_revision": 7,
                "name": "renamed.pdf",
                "parent_id": "folder-9",
                "move_to_root": false,
                "collision_policy": "cancel",
            })
        );
        let moved = RemoteFile {
            id: "file-42".to_string(),
            workspace_id: "workspace-1".to_string(),
            parent_id: Some("folder-9".to_string()),
            name: "renamed.pdf".to_string(),
            kind: RemoteFileKind::File,
            revision: 8,
            trashed: false,
            content_hash: Some("same-body".to_string()),
            size_bytes: Some(9),
        };
        assert!(remote_move_response_matches(
            &moved,
            "file-42",
            "workspace-1",
            7,
            Some("folder-9"),
            "renamed.pdf",
        ));
        for wrong in [
            RemoteFile {
                id: "other-file".to_string(),
                ..moved.clone()
            },
            RemoteFile {
                revision: 9,
                ..moved.clone()
            },
            RemoteFile {
                parent_id: None,
                ..moved.clone()
            },
            RemoteFile {
                name: "unexpected.pdf".to_string(),
                ..moved.clone()
            },
        ] {
            assert!(!remote_move_response_matches(
                &wrong,
                "file-42",
                "workspace-1",
                7,
                Some("folder-9"),
                "renamed.pdf",
            ));
        }
    }

    #[test]
    fn stale_or_unusable_move_responses_never_report_a_completed_move() {
        assert_eq!(
            remote_move_terminal_outcome(StatusCode::CONFLICT),
            Some(RemoteMoveTransfer::Conflict)
        );
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::PRECONDITION_FAILED,
            StatusCode::LOCKED,
        ] {
            assert_eq!(
                remote_move_terminal_outcome(status),
                Some(RemoteMoveTransfer::NeedsReview)
            );
        }
        assert_eq!(remote_move_terminal_outcome(StatusCode::OK), None);
        assert_eq!(remote_move_terminal_outcome(StatusCode::NOT_FOUND), None);
    }
}
