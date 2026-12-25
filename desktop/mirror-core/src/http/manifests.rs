//! What Drive has in a location or a workspace, and that the listing is one of exactly that.

use super::*;

/// A root-bound manifest. The returned root is current server authority, not
/// merely the discovery snapshot supplied by the caller; its role or expiry
/// can be narrowed before the client plans any remote mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncRootManifest {
    pub root: SyncRoot,
    pub scoped: bool,
    pub next_cursor: i64,
    pub files: Vec<RemoteFile>,
}

impl DriveHttpClient {
    /// Fetch the exact root's currently authorized manifest. Item grants must
    /// use this scoped route: falling back to a workspace manifest would leak
    /// sibling metadata before local filtering could run.
    pub async fn sync_root_manifest(
        &self,
        bearer_token: &str,
        requested_root: &SyncRoot,
    ) -> Result<SyncRootManifest> {
        requested_root.validate()?;
        match self
            .fetch_sync_root_manifest(bearer_token, requested_root)
            .await
        {
            Err(error) if access_generation_precondition_failed(&error) => {
                let refreshed_root = refreshed_manifest_root(
                    requested_root,
                    self.revalidate_configured_sync_roots(
                        bearer_token,
                        std::slice::from_ref(requested_root),
                    )
                    .await?,
                )?;
                self.fetch_sync_root_manifest(bearer_token, &refreshed_root)
                    .await
            }
            result => result,
        }
    }

    async fn fetch_sync_root_manifest(
        &self,
        bearer_token: &str,
        requested_root: &SyncRoot,
    ) -> Result<SyncRootManifest> {
        let response = self
            .http
            .request(Method::GET, self.sync_root_manifest_url(requested_root)?)
            .bearer_auth(bearer_token)
            .timeout(body_time_limit(MAX_SYNC_JSON_BYTES as u64))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_success(response).await?;
        let manifest: SyncRootManifestResponse = decode_json_limited_with_budget(
            response,
            MAX_SYNC_JSON_BYTES,
            "sync root manifest",
            self.cycle_budget.as_ref(),
            true,
        )
        .await?;
        validate_sync_root_manifest(requested_root, manifest)
    }

    /// Whether Drive has noted anything in this workspace since a listing with this
    /// `next_cursor`. Only a member may ask that.
    pub(crate) async fn workspace_changed_since(
        &self,
        bearer_token: &str,
        workspace_id: &str,
        cursor: i64,
    ) -> Result<bool> {
        let path = format!("/sync/workspaces/{workspace_id}/changes?cursor={cursor}");
        let response = self
            .authorized(Method::GET, &path, bearer_token)
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let answer: ChangesResponse = self.decode_success_json(response, "changes").await?;
        Ok(!answer.changes.is_empty())
    }

    pub async fn workspace_manifest(
        &self,
        bearer_token: &str,
        workspace_id: &str,
    ) -> Result<Vec<RemoteFile>> {
        let response = self
            .authorized(
                Method::GET,
                &format!("/sync/workspaces/{workspace_id}/manifest"),
                bearer_token,
            )
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_success(response).await?;
        let manifest: ManifestResponse = self
            .decode_json_limited(response, MAX_SYNC_JSON_BYTES, "workspace manifest")
            .await?;
        validate_workspace_manifest(workspace_id, manifest)
    }

    fn sync_root_manifest_url(&self, root: &SyncRoot) -> Result<Url> {
        if root.id.is_empty() || root.id.len() > 4 * 1024 {
            return Err(DesktopError::InvalidState(
                "sync root ID is empty or exceeds its bound".to_string(),
            ));
        }
        let mut url = self.url("/sync/roots/");
        url.path_segments_mut()
            .map_err(|_| {
                DesktopError::InvalidState(
                    "Drive server URL cannot contain path segments".to_string(),
                )
            })?
            .pop_if_empty()
            .push(&root.id)
            .push("manifest");
        url.query_pairs_mut()
            .append_pair("access_generation", &root.access_generation.to_string());
        Ok(url)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum SyncRootManifestMode {
    FullDesktopSync,
    ScopedDesktopSync,
}

#[derive(Deserialize)]
struct SyncRootManifestResponse {
    root: SyncRoot,
    mode: SyncRootManifestMode,
    next_cursor: i64,
    files: Vec<RemoteFile>,
}

#[derive(Deserialize)]
struct ChangesResponse {
    changes: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct ManifestResponse {
    workspace_id: String,
    files: Vec<RemoteFile>,
}

fn validate_workspace_manifest(
    expected_workspace_id: &str,
    manifest: ManifestResponse,
) -> Result<Vec<RemoteFile>> {
    if manifest.workspace_id != expected_workspace_id
        || manifest
            .files
            .iter()
            .any(|file| file.workspace_id != expected_workspace_id)
    {
        return Err(DesktopError::InvalidState(
            "Drive workspace manifest is not bound to the requested workspace".to_string(),
        ));
    }
    if manifest.files.len() > MAX_SYNC_RESPONSE_ITEMS {
        return Err(DesktopError::InvalidState(format!(
            "Drive workspace manifest exceeds the {MAX_SYNC_RESPONSE_ITEMS}-item limit"
        )));
    }
    Ok(manifest.files)
}

fn validate_sync_root_manifest(
    requested_root: &SyncRoot,
    manifest: SyncRootManifestResponse,
) -> Result<SyncRootManifest> {
    manifest.root.validate()?;
    if !requested_root.same_manifest_subject(&manifest.root)
        || manifest.root.access_generation != requested_root.access_generation
    {
        return Err(DesktopError::InvalidState(
            "Drive sync manifest is not bound to the requested root subject".to_string(),
        ));
    }
    let scoped = match (requested_root.kind, manifest.mode) {
        (SyncRootKind::Workspace, SyncRootManifestMode::FullDesktopSync) => false,
        (SyncRootKind::ItemGrant, SyncRootManifestMode::ScopedDesktopSync) => true,
        _ => {
            return Err(DesktopError::InvalidState(
                "Drive sync manifest mode does not match the requested root authority".to_string(),
            ));
        }
    };
    if manifest.files.len() > MAX_SYNC_RESPONSE_ITEMS {
        return Err(DesktopError::InvalidState(format!(
            "Drive sync root manifest exceeds the {MAX_SYNC_RESPONSE_ITEMS}-item limit"
        )));
    }
    if manifest
        .files
        .iter()
        .any(|file| file.workspace_id != requested_root.workspace_id)
    {
        return Err(DesktopError::InvalidState(
            "Drive sync root manifest contains a file from another workspace".to_string(),
        ));
    }
    if scoped {
        validate_scoped_root_descendants(requested_root, &manifest.files)?;
    }
    let mut files = manifest.files;
    if scoped {
        let root_id = requested_root.root_file_id.as_deref().ok_or_else(|| {
            DesktopError::InvalidState("scoped sync root is missing its root file ID".to_string())
        })?;
        let root = files
            .iter_mut()
            .find(|file| file.id == root_id)
            .ok_or_else(|| {
                DesktopError::InvalidState(
                    "scoped sync manifest is missing its canonical root".to_string(),
                )
            })?;
        // The selected item is the local tree root. Its server parent is an
        // authority-irrelevant ancestor and must not enter the pair engine,
        // where it could create an escaping or sibling-derived path.
        root.parent_id = None;
    }
    Ok(SyncRootManifest {
        root: manifest.root,
        scoped,
        next_cursor: manifest.next_cursor,
        files,
    })
}

fn validate_scoped_root_descendants(root: &SyncRoot, files: &[RemoteFile]) -> Result<()> {
    let root_id = root.root_file_id.as_deref().ok_or_else(|| {
        DesktopError::InvalidState("scoped sync root is missing its root file ID".to_string())
    })?;
    let by_id = files
        .iter()
        .map(|file| (file.id.as_str(), file))
        .collect::<std::collections::BTreeMap<_, _>>();
    if by_id.len() != files.len() || !by_id.contains_key(root_id) {
        return Err(DesktopError::InvalidState(
            "scoped sync manifest is missing its canonical root or repeats an item ID".to_string(),
        ));
    }
    // Every validated chain joins the root or a previously validated chain.
    // Retaining those witnesses avoids walking a deep ancestry once per item.
    let mut rooted = std::collections::BTreeSet::from([root_id]);
    for file in files {
        let mut current = file;
        let mut ancestors = std::collections::BTreeSet::new();
        while !rooted.contains(current.id.as_str()) {
            if !ancestors.insert(current.id.as_str()) {
                return Err(DesktopError::InvalidState(
                    "scoped sync manifest contains a parent cycle".to_string(),
                ));
            }
            let parent_id = current.parent_id.as_deref().ok_or_else(|| {
                DesktopError::InvalidState(
                    "scoped sync manifest includes an item outside the granted subtree".to_string(),
                )
            })?;
            current = by_id.get(parent_id).copied().ok_or_else(|| {
                DesktopError::InvalidState(
                    "scoped sync manifest omits a descendant parent".to_string(),
                )
            })?;
        }
        rooted.extend(ancestors);
    }
    Ok(())
}

fn access_generation_precondition_failed(error: &DesktopError) -> bool {
    matches!(error, DesktopError::Server { status: 412, .. })
}

pub(super) fn sync_root_access_removed_error() -> DesktopError {
    DesktopError::Server {
        status: StatusCode::NOT_FOUND.as_u16(),
        message: "the Drive location no longer has current access".to_string(),
    }
}

pub(super) fn refreshed_manifest_root(
    requested: &SyncRoot,
    roots: Vec<SyncRoot>,
) -> Result<SyncRoot> {
    roots
        .into_iter()
        .find(|root| {
            requested.same_manifest_subject(root)
                || (requested.kind == SyncRootKind::ItemGrant
                    && root.kind == SyncRootKind::ItemGrant
                    && requested.same_canonical_root(root))
        })
        .ok_or_else(sync_root_access_removed_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::scoped_root;

    #[test]
    fn workspace_manifest_rejects_envelope_or_record_workspace_mismatch() {
        let file = RemoteFile {
            id: "file-1".to_string(),
            workspace_id: "workspace-1".to_string(),
            parent_id: None,
            name: "file.txt".to_string(),
            kind: RemoteFileKind::File,
            revision: 1,
            trashed: false,
            content_hash: Some("a".repeat(64)),
            size_bytes: Some(1),
        };
        assert!(validate_workspace_manifest(
            "workspace-1",
            ManifestResponse {
                workspace_id: "workspace-2".to_string(),
                files: vec![file.clone()],
            },
        )
        .is_err());

        let mut wrong_record = file;
        wrong_record.workspace_id = "workspace-2".to_string();
        assert!(validate_workspace_manifest(
            "workspace-1",
            ManifestResponse {
                workspace_id: "workspace-1".to_string(),
                files: vec![wrong_record],
            },
        )
        .is_err());
    }

    fn manifest_file(id: &str, parent_id: Option<&str>) -> RemoteFile {
        RemoteFile {
            id: id.to_string(),
            workspace_id: "workspace-1".to_string(),
            parent_id: parent_id.map(str::to_string),
            name: id.to_string(),
            kind: RemoteFileKind::Folder,
            revision: 1,
            trashed: false,
            content_hash: None,
            size_bytes: None,
        }
    }

    #[test]
    fn scoped_ancestry_accepts_a_full_deep_manifest_in_either_order() {
        let requested = scoped_root(1);
        let mut files = vec![manifest_file("folder-1", Some("private-parent"))];
        for index in 1..MAX_SYNC_RESPONSE_ITEMS {
            let id = format!("descendant-{index}");
            let parent = if index == 1 {
                "folder-1".to_string()
            } else {
                format!("descendant-{}", index - 1)
            };
            files.push(manifest_file(&id, Some(&parent)));
        }
        validate_scoped_root_descendants(&requested, &files).unwrap();
        files.reverse();
        validate_scoped_root_descendants(&requested, &files).unwrap();
    }

    #[test]
    fn scoped_ancestry_keeps_rejecting_invalid_branches_after_a_valid_chain() {
        let requested = scoped_root(1);
        let valid = vec![
            manifest_file("folder-1", None),
            manifest_file("parent", Some("folder-1")),
            manifest_file("child", Some("parent")),
        ];
        for invalid in [
            vec![manifest_file("sibling", None)],
            vec![manifest_file("missing", Some("absent"))],
            vec![
                manifest_file("loop-a", Some("loop-b")),
                manifest_file("loop-b", Some("loop-a")),
            ],
            vec![manifest_file("child", Some("folder-1"))],
        ] {
            let mut files = valid.clone();
            files.extend(invalid);
            assert!(validate_scoped_root_descendants(&requested, &files).is_err());
        }
    }

    #[test]
    fn scoped_manifest_binds_root_generation_and_rejects_siblings() {
        let requested = scoped_root(4);
        let mut current = requested.clone();
        current.access_generation = 5;
        assert!(validate_sync_root_manifest(
            &requested,
            SyncRootManifestResponse {
                root: current.clone(),
                mode: SyncRootManifestMode::ScopedDesktopSync,
                next_cursor: 9,
                files: vec![
                    manifest_file("folder-1", None),
                    manifest_file("child", Some("folder-1")),
                ],
            },
        )
        .is_err());
        let accepted = validate_sync_root_manifest(
            &current,
            SyncRootManifestResponse {
                root: current.clone(),
                mode: SyncRootManifestMode::ScopedDesktopSync,
                next_cursor: 9,
                files: vec![
                    manifest_file("folder-1", None),
                    manifest_file("child", Some("folder-1")),
                ],
            },
        )
        .unwrap();
        assert!(accepted.scoped);
        assert_eq!(accepted.root.access_generation, 5);
        assert_eq!(
            accepted
                .files
                .iter()
                .find(|file| file.id == "folder-1")
                .and_then(|file| file.parent_id.as_deref()),
            None
        );

        assert!(validate_sync_root_manifest(
            &requested,
            SyncRootManifestResponse {
                root: requested.clone(),
                mode: SyncRootManifestMode::ScopedDesktopSync,
                next_cursor: 10,
                files: vec![
                    manifest_file("folder-1", None),
                    manifest_file("sibling", None),
                ],
            },
        )
        .is_err());
    }

    #[test]
    fn manifest_request_uses_the_exact_discovered_generation_and_retries_current_role() {
        let requested = scoped_root(4);
        let mut refreshed = requested.clone();
        refreshed.access_generation = 5;
        refreshed.role = crate::SyncRootRole::Editor;
        assert_eq!(
            refreshed_manifest_root(&requested, vec![refreshed.clone()]).unwrap(),
            refreshed
        );

        let client = DriveHttpClient::new("https://drive.example.test").unwrap();
        let url = client.sync_root_manifest_url(&refreshed).unwrap();
        assert_eq!(url.query(), Some("access_generation=5"));
        assert_eq!(
            url.path_segments().unwrap().collect::<Vec<_>>(),
            vec!["sync", "roots", "item-grant:opaque-subject", "manifest"]
        );
        assert!(access_generation_precondition_failed(
            &DesktopError::Server {
                status: 412,
                message: "changed".to_string(),
            }
        ));
        assert!(refreshed_manifest_root(&requested, Vec::new()).is_err());
    }

    #[test]
    fn scoped_manifest_projects_the_selected_root_without_its_server_parent() {
        let requested = scoped_root(1);
        let accepted = validate_sync_root_manifest(
            &requested,
            SyncRootManifestResponse {
                root: requested.clone(),
                mode: SyncRootManifestMode::ScopedDesktopSync,
                next_cursor: 0,
                files: vec![
                    manifest_file("folder-1", Some("private-parent")),
                    manifest_file("child", Some("folder-1")),
                ],
            },
        )
        .unwrap();
        assert_eq!(accepted.files[0].parent_id, None);
        assert_eq!(accepted.files[1].parent_id.as_deref(), Some("folder-1"));
    }
}
