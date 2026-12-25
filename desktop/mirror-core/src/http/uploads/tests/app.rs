//! The app as far as uploads need it: whole passes over one location.

use std::{
    collections::BTreeMap,
    future::Future,
    io::Cursor,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use chrono::Utc;
use tempfile::TempDir;

use super::drive::hash;
use crate::{
    created_remote_response_matches, updated_remote_response_matches, DesktopError, DesktopState,
    DirectoryIdentity, DriveHttpClient, ExistingFileTransfer, LocalEntry, LocalIssueKind,
    LocalPathIssue, LocalTreeInspection, MirrorCoordinator, RemoteEntry, RemoteEntryKind,
    RemoteFile, RemoteFileKind, Result, StateStore, SyncAction, SyncPair, SyncRun,
};

pub const ACCOUNT: &str = "owner@example.test";

#[derive(Debug)]
pub enum Pass {
    /// Both sides are equal.
    Complete,
    /// The next pass goes on.
    Later,
    /// The person is asked something.
    Question(PathBuf),
}

/// Bytes and their hash, which takes long without optimization.
#[derive(Clone)]
pub struct Body {
    pub bytes: Arc<[u8]>,
    hash: String,
}

pub struct App {
    pub url: String,
    pub token: String,
    pub workspace: String,
    /// The folder of the location.
    pub files: BTreeMap<PathBuf, Body>,
    pub folder: Option<PathBuf>,
    /// The process ends when Drive has answered so many more uploads, before
    /// anything of the last one is noted.
    pub killed_after: Option<usize>,
    /// Another program has these files open, so nobody can read them.
    pub open: Vec<PathBuf>,
    /// What the desktop finds before the last piece, and how often it looked.
    pub place_is_gone: bool,
    pub looks: Arc<AtomicUsize>,
    pub data: TempDir,
    pub coordinator: MirrorCoordinator,
}

impl App {
    pub fn new(url: &str, token: &str, workspace: &str) -> Self {
        let data = tempfile::tempdir().unwrap();
        let state = DesktopState {
            pair: Some(SyncPair {
                server_url: "https://drive.example".to_string(),
                account_email: ACCOUNT.to_string(),
                workspace_id: workspace.to_string(),
                workspace_name: "Workspace".to_string(),
                remote_root_id: None,
                remote_root_name: None,
                local_root: data.path().join("Drive"),
                local_root_identity: None,
            }),
            ..DesktopState::default()
        };
        StateStore::new(data.path().join("state.json"))
            .save(&state)
            .unwrap();
        Self {
            url: url.to_string(),
            token: token.to_string(),
            workspace: workspace.to_string(),
            files: BTreeMap::new(),
            folder: None,
            killed_after: None,
            open: Vec::new(),
            place_is_gone: false,
            looks: Default::default(),
            data,
            coordinator: MirrorCoordinator::new(state),
        }
    }

    /// The person saves a file.
    pub fn put(&mut self, name: &str, bytes: Vec<u8>) {
        let hash = hash(&bytes);
        let bytes = bytes.into();
        self.files.insert(name.into(), Body { bytes, hash });
    }

    pub fn body(&self, name: &str) -> &[u8] {
        &self.files[Path::new(name)].bytes
    }

    pub fn store(&self) -> StateStore {
        StateStore::new(self.data.path().join("state.json"))
    }

    pub fn saved_uploads(&self) -> PathBuf {
        self.data.path().join("uploads.json")
    }

    /// The saved uploads that Drive may still have to be asked about.
    pub fn unfinished_uploads(&self) -> usize {
        let Ok(bytes) = std::fs::read(self.saved_uploads()) else {
            return 0;
        };
        let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let mut uploads = saved["uploads"].as_array().unwrap().clone();
        uploads.retain(|upload| upload["stage"]["done"].is_null());
        uploads.len()
    }

    /// The process ends and starts again; only the saved files are left.
    pub fn restart(&mut self) {
        self.coordinator = MirrorCoordinator::new(self.store().load().unwrap());
    }

    pub fn client(&self) -> DriveHttpClient {
        let mut client = DriveHttpClient::new("https://drive.example").unwrap();
        client.base_url = url::Url::parse(&self.url).unwrap();
        client
    }

    pub fn local(&self) -> LocalTreeInspection {
        let files = self.files.iter();
        let files = files.filter(|(path, _)| !self.open.contains(path));
        let entries = files.map(|(path, body)| LocalEntry {
            relative_path: path.clone(),
            content_hash: Some(body.hash.clone()),
            size_bytes: body.bytes.len() as u64,
            is_directory: false,
            directory_identity: None,
        });
        let folder = self.folder.iter();
        let folder = folder.map(|path| LocalEntry::directory(path, DirectoryIdentity::unix(1, 1)));
        LocalTreeInspection {
            entries: folder.chain(entries).collect(),
            issues: self.open.iter().map(|path| open_elsewhere(path)).collect(),
        }
    }

    pub async fn listing(&self) -> Result<Vec<RemoteEntry>> {
        let client = self.client();
        let files = client.workspace_manifest(&self.token, &self.workspace);
        Ok(files.await?.into_iter().map(entry).collect())
    }

    /// One pass, the way the three systems do it, and its saved end.
    pub async fn pass(&mut self) -> Result<Pass> {
        let mut run = self.coordinator.begin_run()?;
        run.save_progress_in(&self.store());
        let ended = self.sync(&mut run).await;
        if self.killed_after == Some(0) {
            self.killed_after = None;
            self.restart();
            return ended;
        }
        let state = run.state().clone();
        let store = self.store();
        run.finish_persisted_state(state, |state| store.save(state))?;
        ended
    }

    async fn sync(&mut self, run: &mut SyncRun) -> Result<Pass> {
        let client = self.client();
        let mut listing = self.listing().await?;
        let (local, again) = (self.local(), || self.listing());
        let plan = run
            .plan_and_settle(&client, &self.token, &mut listing, &local, again)
            .await?;
        run.begin_actions(&plan);
        if let Some(review) = plan.reviews.first() {
            return Ok(Pass::Question(review.relative_path.clone()));
        }
        for action in &plan.actions {
            if !run.begin_item(action)? {
                continue;
            }
            if !self.act(run, &client, action, &listing).await? {
                return Ok(Pass::Question(action.item().to_path_buf()));
            }
        }
        let current = self.listing().await?;
        let complete = run.finish_pass(&listing, &current, &self.local(), Utc::now())?;
        Ok(if complete {
            Pass::Complete
        } else {
            Pass::Later
        })
    }

    async fn act(
        &mut self,
        run: &mut SyncRun,
        client: &DriveHttpClient,
        action: &SyncAction,
        listing: &[RemoteEntry],
    ) -> Result<bool> {
        let (looks, place_is_gone) = (self.looks.clone(), self.place_is_gone);
        let look = move || -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
            looks.fetch_add(1, Ordering::Relaxed);
            let changed = place_is_gone.then_some(DesktopError::ChangedDuringSync);
            Box::pin(async { changed.map_or(Ok(()), Err) })
        };
        match action {
            SyncAction::UploadNew {
                relative_path,
                is_directory: true,
                local,
            } => {
                let name = relative_path.to_str().unwrap();
                let created = client
                    .create_folder(&self.token, &self.workspace, None, name)
                    .await?;
                run.record_synced(&entry(created), local);
                Ok(true)
            }
            SyncAction::UploadNew {
                relative_path,
                local,
                ..
            } => {
                let body = self.files[relative_path].bytes.clone();
                let name = relative_path.file_name().unwrap().to_str().unwrap();
                let mut known = run.state().baseline.values();
                let folder = known.find(|row| Some(&*row.relative_path) == relative_path.parent());
                let folder = folder.map(|row| row.remote_id.clone());
                let created = client
                    .send_new_file(
                        &self.token,
                        &self.workspace,
                        folder.as_deref(),
                        name,
                        Cursor::new(body),
                        local.size_bytes,
                        &run.current_upload().looking_again(&look),
                    )
                    .await?;
                self.live()?;
                let hash = local.content_hash.as_deref();
                let kind = RemoteFileKind::File;
                let exact = created_remote_response_matches(
                    &created,
                    &self.workspace,
                    folder.as_deref(),
                    name,
                    kind,
                    hash,
                );
                if exact {
                    run.record_synced(&entry(created), local);
                }
                Ok(exact)
            }
            SyncAction::UploadExisting {
                remote_id,
                relative_path,
                base_revision,
                local,
            } => {
                let body = self.files[relative_path].bytes.clone();
                let transfer = client
                    .send_replacement(
                        &self.token,
                        remote_id,
                        *base_revision,
                        Cursor::new(body),
                        local.size_bytes,
                        &run.current_upload().looking_again(&look),
                    )
                    .await?;
                self.live()?;
                let source = listing.iter().find(|row| row.id == *remote_id).unwrap();
                let ExistingFileTransfer::Updated(updated) = transfer else {
                    return Ok(false);
                };
                let exact = updated_remote_response_matches(
                    &updated,
                    remote_id,
                    &self.workspace,
                    *base_revision,
                    source,
                    local.content_hash.as_deref(),
                    local.size_bytes,
                );
                if exact {
                    run.record_synced(&entry(updated), local);
                }
                Ok(exact)
            }
            other => Err(DesktopError::InvalidState(format!("unexpected {other:?}"))),
        }
    }

    /// Drive has answered an upload. Is the process still there?
    fn live(&mut self) -> Result<()> {
        if let Some(more) = &mut self.killed_after {
            *more -= 1;
            if *more == 0 {
                return Err(DesktopError::InvalidState("killed".to_string()));
            }
        }
        Ok(())
    }

    /// Passes until both sides are equal, with or without a restart before each.
    pub async fn finish(&mut self, restarts: bool) {
        let mut ended = Vec::new();
        for _ in 0..8 {
            if restarts {
                self.restart();
            }
            match self.pass().await {
                Ok(Pass::Complete) => return,
                Ok(Pass::Question(item)) => panic!("asks about {}", item.display()),
                other => ended.push(other),
            }
        }
        panic!("not equal after eight passes: {ended:?}");
    }
}

fn open_elsewhere(path: &Path) -> LocalPathIssue {
    LocalPathIssue {
        path: path.to_path_buf(),
        reason: "open in another program".to_string(),
        kind: LocalIssueKind::Open,
        is_file: true,
        size_bytes: None,
        content_hash: None,
    }
}

fn entry(file: RemoteFile) -> RemoteEntry {
    RemoteEntry {
        id: file.id,
        parent_id: file.parent_id,
        name: file.name,
        kind: match file.kind {
            RemoteFileKind::File => RemoteEntryKind::File,
            RemoteFileKind::Folder => RemoteEntryKind::Folder,
        },
        revision: file.revision,
        content_hash: file.content_hash,
        size_bytes: file.size_bytes.map(|size| size as u64),
        trashed: file.trashed,
    }
}
