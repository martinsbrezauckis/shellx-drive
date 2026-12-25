//! Which locations an account may sync: all of them, page by page, or the ones it has already.

use super::*;

impl DriveHttpClient {
    /// Discover every root the current account may synchronize. The opaque
    /// root subject remains route data only; local namespace labels come from
    /// the separately bounded owner/root presentation fields.
    pub async fn discover_sync_roots(&self, bearer_token: &str) -> Result<Vec<SyncRoot>> {
        let response = self
            .authorized(Method::GET, "/sync/roots", bearer_token)
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_root_discovery_success(response).await?;
        let discovery: SyncRootDiscoveryResponse = self
            .decode_json_limited(response, MAX_SYNC_JSON_BYTES, "sync root discovery")
            .await?;
        validate_sync_root_discovery(discovery)
    }

    pub async fn discover_sync_root_page_limited(
        &self,
        bearer_token: &str,
        cursor: Option<&str>,
        limit: u8,
    ) -> Result<SyncRootPage> {
        if !(1..=50).contains(&limit) {
            return Err(DesktopError::InvalidState(
                "invalid Drive root page limit".to_string(),
            ));
        }
        if cursor.is_some_and(|value| value.is_empty() || value.len() > 2_048) {
            return Err(DesktopError::InvalidState(
                "invalid Drive root cursor".to_string(),
            ));
        }
        let mut url = self.url("/sync/roots/page");
        url.query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("cursor", cursor);
        }
        let response = self
            .http
            .request(Method::GET, url)
            .bearer_auth(bearer_token)
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_success(response).await?;
        let page: SyncRootPage = self
            .decode_json_limited(response, MAX_ENVELOPE_JSON_BYTES, "sync root page")
            .await?;
        validate_sync_root_page(page, cursor, limit)
    }

    /// Resolve one picker choice under current server authority. Missing and
    /// revoked choices have the same outcome; labels and roles are never input.
    pub async fn revalidate_selected_sync_root(
        &self,
        bearer_token: &str,
        root_id: &str,
        workspace_id: &str,
        root_file_id: Option<&str>,
    ) -> Result<SyncRoot> {
        if root_id.is_empty()
            || root_id.len() > 4_096
            || workspace_id.is_empty()
            || workspace_id.len() > 4_096
        {
            return Err(DesktopError::InvalidState(
                "invalid selected Drive root".to_string(),
            ));
        }
        let response = self
            .authorized(Method::POST, "/sync/roots/revalidate", bearer_token)
            .json(&serde_json::json!({"root_ids": [root_id]}))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_success(response).await?;
        let result: ConfiguredRootRevalidationResponse = self
            .decode_json_limited(
                response,
                MAX_ENVELOPE_JSON_BYTES,
                "selected root revalidation",
            )
            .await?;
        validate_selected_root_revalidation(root_id, workspace_id, root_file_id, result)
    }

    /// Refresh only already configured root subjects when unrelated shares make
    /// full discovery overflow. The server checks all IDs under one credential
    /// and storage transaction; a partial or mismatched reply is never used.
    pub async fn revalidate_configured_sync_roots(
        &self,
        bearer_token: &str,
        configured: &[SyncRoot],
    ) -> Result<Vec<SyncRoot>> {
        if configured.len() > MAX_DISCOVERY_ROOTS {
            return Err(DesktopError::InvalidState(
                "too many configured Drive roots".to_string(),
            ));
        }
        let ids = configured
            .iter()
            .map(|root| root.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if ids.len() != configured.len() {
            return Err(DesktopError::InvalidState(
                "duplicate configured Drive root ID".to_string(),
            ));
        }
        let response = self
            .authorized(Method::POST, "/sync/roots/revalidate", bearer_token)
            .json(&serde_json::json!({"root_ids": ids}))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_success(response).await?;
        let result: ConfiguredRootRevalidationResponse = decode_json_limited_with_budget(
            response,
            MAX_ENVELOPE_JSON_BYTES,
            "configured root revalidation",
            self.cycle_budget.as_ref(),
            false,
        )
        .await?;
        validate_configured_root_revalidation(configured, result)
    }
}

#[derive(Deserialize)]
struct SyncRootDiscoveryResponse {
    roots: Vec<SyncRoot>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct SyncRootPage {
    pub roots: Vec<SyncRoot>,
    pub next_cursor: Option<String>,
}

fn validate_sync_root_page(
    page: SyncRootPage,
    previous: Option<&str>,
    limit: u8,
) -> Result<SyncRootPage> {
    if page.roots.len() > usize::from(limit)
        || page
            .next_cursor
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 2_048 || Some(value) == previous)
    {
        return Err(DesktopError::InvalidState(
            "invalid bounded Drive root page".to_string(),
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut subjects = std::collections::BTreeSet::new();
    for root in &page.roots {
        root.validate()?;
        if !ids.insert(root.id.as_str())
            || !subjects.insert((root.workspace_id.as_str(), root.root_file_id.as_deref()))
        {
            return Err(DesktopError::InvalidState(
                "Drive root page repeats a subject".to_string(),
            ));
        }
    }
    Ok(page)
}

#[derive(Deserialize)]
struct ConfiguredRootRevalidationResponse {
    roots: Vec<SyncRoot>,
    revoked_ids: Vec<String>,
    #[serde(default)]
    replacements: Vec<SyncRootReplacement>,
}

#[derive(Deserialize)]
struct SyncRootReplacement {
    requested_id: String,
    root: SyncRoot,
}

fn validate_selected_root_revalidation(
    root_id: &str,
    workspace_id: &str,
    root_file_id: Option<&str>,
    result: ConfiguredRootRevalidationResponse,
) -> Result<SyncRoot> {
    if !result.revoked_ids.is_empty() || result.roots.len() + result.replacements.len() != 1 {
        return Err(sync_root_access_removed_error());
    }
    let is_replacement = !result.replacements.is_empty();
    let root = if let Some(replacement) = result.replacements.into_iter().next() {
        if replacement.requested_id != root_id
            || root_file_id.is_none()
            || replacement.root.id == root_id
        {
            return Err(DesktopError::InvalidState(
                "invalid selected root replacement".to_string(),
            ));
        }
        replacement.root
    } else {
        result
            .roots
            .into_iter()
            .next()
            .ok_or_else(sync_root_access_removed_error)?
    };
    root.validate()?;
    if (!is_replacement && root.id != root_id)
        || root.workspace_id != workspace_id
        || root.root_file_id.as_deref() != root_file_id
    {
        return Err(DesktopError::InvalidState(
            "selected Drive root changed subject".to_string(),
        ));
    }
    Ok(root)
}

fn validate_configured_root_revalidation(
    configured: &[SyncRoot],
    result: ConfiguredRootRevalidationResponse,
) -> Result<Vec<SyncRoot>> {
    let expected = configured
        .iter()
        .map(|root| (root.id.as_str(), root))
        .collect::<std::collections::BTreeMap<_, _>>();
    if expected.len() != configured.len()
        || result.roots.len() + result.revoked_ids.len() + result.replacements.len()
            != configured.len()
    {
        return Err(DesktopError::InvalidState(
            "incomplete configured root revalidation".to_string(),
        ));
    }
    let mut observed = std::collections::BTreeSet::new();
    for root in &result.roots {
        root.validate()?;
        if !expected
            .get(root.id.as_str())
            .is_some_and(|saved| saved.same_manifest_subject(root))
            || !observed.insert(root.id.clone())
        {
            return Err(DesktopError::InvalidState(
                "configured root revalidation changed a root subject".to_string(),
            ));
        }
    }
    for id in &result.revoked_ids {
        if !expected.contains_key(id.as_str()) || !observed.insert(id.clone()) {
            return Err(DesktopError::InvalidState(
                "configured root revalidation returned an unknown revoked ID".to_string(),
            ));
        }
    }
    let mut refreshed = result.roots;
    let mut returned_ids = refreshed
        .iter()
        .map(|root| root.id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    for replacement in &result.replacements {
        replacement.root.validate()?;
        if !expected
            .get(replacement.requested_id.as_str())
            .is_some_and(|saved| {
                saved.kind == SyncRootKind::ItemGrant
                    && replacement.root.kind == SyncRootKind::ItemGrant
                    && saved.same_canonical_root(&replacement.root)
                    && saved.id != replacement.root.id
            })
            || !observed.insert(replacement.requested_id.clone())
            || !returned_ids.insert(replacement.root.id.clone())
        {
            return Err(DesktopError::InvalidState(
                "configured root replacement changed subject or repeated an ID".to_string(),
            ));
        }
    }
    refreshed.extend(
        result
            .replacements
            .into_iter()
            .map(|replacement| replacement.root),
    );
    Ok(refreshed)
}

fn validate_sync_root_discovery(discovery: SyncRootDiscoveryResponse) -> Result<Vec<SyncRoot>> {
    if discovery.roots.len() > MAX_DISCOVERY_ROOTS {
        return Err(DesktopError::RootDiscoveryOverflow);
    }
    let mut ids = std::collections::BTreeSet::new();
    for root in &discovery.roots {
        root.validate()?;
        if !ids.insert(root.id.as_str()) {
            return Err(DesktopError::InvalidState(
                "Drive sync root discovery contains duplicate root identities".to_string(),
            ));
        }
    }
    converge_sync_roots(&discovery.roots)
}

async fn require_root_discovery_success(response: Response) -> Result<Response> {
    if response.status() != StatusCode::PAYLOAD_TOO_LARGE {
        return require_success(response).await;
    }
    #[derive(Deserialize)]
    struct ErrorCode {
        error: String,
    }
    let value: Result<ErrorCode> =
        decode_json_limited(response, 4 * 1024, "root discovery error").await;
    if matches!(value, Ok(ErrorCode { error }) if error == "sync_root_discovery_overflow") {
        Err(DesktopError::RootDiscoveryOverflow)
    } else {
        Err(server_error(StatusCode::PAYLOAD_TOO_LARGE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{manifests::refreshed_manifest_root, tests::scoped_root};

    #[test]
    fn unrelated_101st_root_overflows_discovery_but_exact_configured_revalidation_succeeds() {
        let configured = (0..100)
            .map(|index| {
                let mut root = scoped_root(1);
                root.id = format!("item-grant:{index}");
                root.root_file_id = Some(format!("folder-{index}"));
                root.grant_id = Some(format!("grant-{index}"));
                root
            })
            .collect::<Vec<_>>();
        assert!(validate_sync_root_discovery(SyncRootDiscoveryResponse {
            roots: configured.clone(),
        })
        .is_ok());
        let mut adversarial = configured.clone();
        let mut extra = scoped_root(1);
        extra.id = "item-grant:adversarial".to_string();
        extra.root_file_id = Some("folder-adversarial".to_string());
        extra.grant_id = Some("grant-adversarial".to_string());
        adversarial.push(extra);
        assert!(matches!(
            validate_sync_root_discovery(SyncRootDiscoveryResponse { roots: adversarial }),
            Err(DesktopError::RootDiscoveryOverflow)
        ));
        let active = validate_configured_root_revalidation(
            &configured,
            ConfiguredRootRevalidationResponse {
                roots: configured.clone(),
                revoked_ids: Vec::new(),
                replacements: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(active, configured);
    }

    #[test]
    fn configured_revalidation_requires_complete_exact_subjects() {
        let root = scoped_root(1);
        let mut wrong = root.clone();
        wrong.root_file_id = Some("sibling".to_string());
        for response in [
            ConfiguredRootRevalidationResponse {
                roots: Vec::new(),
                revoked_ids: Vec::new(),
                replacements: Vec::new(),
            },
            ConfiguredRootRevalidationResponse {
                roots: vec![wrong],
                revoked_ids: Vec::new(),
                replacements: Vec::new(),
            },
            ConfiguredRootRevalidationResponse {
                roots: vec![root.clone()],
                revoked_ids: vec![root.id.clone()],
                replacements: Vec::new(),
            },
        ] {
            assert!(
                validate_configured_root_revalidation(std::slice::from_ref(&root), response)
                    .is_err()
            );
        }
        assert!(validate_configured_root_revalidation(
            std::slice::from_ref(&root),
            ConfiguredRootRevalidationResponse {
                roots: Vec::new(),
                revoked_ids: vec![root.id.clone()],
                replacements: Vec::new(),
            }
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn configured_revalidation_accepts_only_unique_same_file_grant_replacements() {
        let saved = scoped_root(4);
        let mut replacement = saved.clone();
        replacement.id = "item-grant:new-grant".to_string();
        replacement.grant_id = Some("new-grant".to_string());
        replacement.access_generation = 5;
        let response = |root: SyncRoot| ConfiguredRootRevalidationResponse {
            roots: Vec::new(),
            revoked_ids: Vec::new(),
            replacements: vec![SyncRootReplacement {
                requested_id: saved.id.clone(),
                root,
            }],
        };
        assert_eq!(
            validate_configured_root_revalidation(
                std::slice::from_ref(&saved),
                response(replacement.clone())
            )
            .unwrap(),
            vec![replacement.clone()]
        );
        assert_eq!(
            refreshed_manifest_root(&saved, vec![replacement.clone()]).unwrap(),
            replacement
        );

        let mut wrong_file = replacement.clone();
        wrong_file.root_file_id = Some("sibling".to_string());
        assert!(validate_configured_root_revalidation(
            std::slice::from_ref(&saved),
            response(wrong_file)
        )
        .is_err());
        let mut wrong_workspace = replacement.clone();
        wrong_workspace.workspace_id = "other".to_string();
        assert!(validate_configured_root_revalidation(
            std::slice::from_ref(&saved),
            response(wrong_workspace)
        )
        .is_err());
        let mut duplicate = response(replacement);
        duplicate.revoked_ids.push(saved.id.clone());
        assert!(
            validate_configured_root_revalidation(std::slice::from_ref(&saved), duplicate).is_err()
        );
    }

    #[test]
    fn selected_pair_revalidation_requires_exact_current_file_subject() {
        let saved = scoped_root(1);
        let response = |root: SyncRoot| ConfiguredRootRevalidationResponse {
            roots: vec![root],
            revoked_ids: Vec::new(),
            replacements: Vec::new(),
        };
        assert_eq!(
            validate_selected_root_revalidation(
                &saved.id,
                &saved.workspace_id,
                saved.root_file_id.as_deref(),
                response(saved.clone())
            )
            .unwrap(),
            saved
        );
        let mut wrong = scoped_root(1);
        wrong.root_file_id = Some("sibling".to_string());
        assert!(validate_selected_root_revalidation(
            &saved.id,
            &saved.workspace_id,
            saved.root_file_id.as_deref(),
            response(wrong)
        )
        .is_err());
        let mut new_grant = scoped_root(2);
        new_grant.id = "item-grant:new".to_string();
        new_grant.grant_id = Some("new".to_string());
        let replacement = ConfiguredRootRevalidationResponse {
            roots: Vec::new(),
            revoked_ids: Vec::new(),
            replacements: vec![SyncRootReplacement {
                requested_id: saved.id.clone(),
                root: new_grant.clone(),
            }],
        };
        assert_eq!(
            validate_selected_root_revalidation(
                &saved.id,
                &saved.workspace_id,
                saved.root_file_id.as_deref(),
                replacement
            )
            .unwrap(),
            new_grant
        );
    }

    #[test]
    fn root_pages_reject_oversize_duplicate_and_nonadvancing_cursor() {
        let root = scoped_root(1);
        let page = SyncRootPage {
            roots: vec![root.clone()],
            next_cursor: Some("next".to_string()),
        };
        assert!(validate_sync_root_page(page, None, 50).is_ok());
        assert!(validate_sync_root_page(
            SyncRootPage {
                roots: vec![root.clone(), root],
                next_cursor: None
            },
            None,
            50
        )
        .is_err());
        assert!(validate_sync_root_page(
            SyncRootPage {
                roots: Vec::new(),
                next_cursor: Some("same".to_string())
            },
            Some("same"),
            50
        )
        .is_err());
    }

    #[test]
    fn root_discovery_rejects_missing_access_generation_and_converges_overlaps() {
        let absent_generation = serde_json::json!({
            "id": "item-grant:opaque",
            "kind": "item_grant",
            "workspace_id": "workspace-1",
            "root_file_id": "folder-1",
            "grant_id": "grant-1",
            "owner_label": "Avery Example",
            "role": "viewer",
            "expires_at": null,
            "label": "Projects"
        });
        assert!(serde_json::from_value::<SyncRoot>(absent_generation).is_err());

        let direct = scoped_root(2);
        let mut group = direct.clone();
        group.id = "item-grant:group".to_string();
        group.grant_id = Some("group-grant".to_string());
        group.role = crate::SyncRootRole::Editor;
        group.access_generation = 3;
        let roots = validate_sync_root_discovery(SyncRootDiscoveryResponse {
            roots: vec![direct, group.clone()],
        })
        .unwrap();
        assert_eq!(roots, vec![group]);
    }
}
