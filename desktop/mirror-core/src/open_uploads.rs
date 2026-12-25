//! The uploads this app has begun and not ended, kept from one pass to the next
//! and over a restart.
//!
//! Only a session that stands here is ever continued or cancelled: the web app
//! of the same person may be uploading at this very moment. The file is no
//! authority. It gives no access, and what is read from it is used only after it
//! was compared with the current plan and with Drive's own answer. A file that
//! cannot be used counts as an empty one; Drive ends the sessions by itself
//! after a day. An upload that cannot be saved does not begin. The state file
//! does not mention any of this, so an older version of the app does not see it.

use std::{
    fmt,
    fs::{self, File},
    future::Future,
    io::{self, ErrorKind, Read},
    path::PathBuf,
    pin::Pin,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    state::{replace_file, while_held},
    sync_pair_identity_matches, DesktopError, RemoteEntry, RemoteFile, Result, StateStore,
    SyncAction, SyncPair, SyncRun,
};

const FILE: &str = "uploads.json";
const VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Drive lets an account have eight open sessions.
const MAX_UPLOADS: usize = 32;
const PIECE: u64 = crate::budget::RESUMABLE_UPLOAD_CHUNK_BYTES;

/// A session ID in the exact form Drive gives out, a lowercase UUID. Nothing
/// else gets into the address of a request.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct SessionId(String);

impl TryFrom<String> for SessionId {
    type Error = &'static str;

    fn try_from(text: String) -> std::result::Result<Self, Self::Error> {
        let exact = text.len() == 36
            && text.bytes().enumerate().all(|(at, byte)| match at {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
            });
        if exact {
            Ok(Self(text))
        } else {
            Err("an upload session has an ID of another form")
        }
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> Self {
        id.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What exactly is uploaded, and where. An upload belongs to its item, or to a name
/// in a folder of Drive. Its path here changes when a folder around it moves.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Upload {
    /// Where it was when the upload began.
    pub relative_path: PathBuf,
    /// The item that gets the new content and its planned revision. A new file
    /// has none.
    pub replaces: Option<(String, i64)>,
    /// The folder in Drive that a new file goes to; none is the workspace itself.
    pub folder: Option<String>,
    pub content_hash: String,
    pub size_bytes: u64,
}

impl Upload {
    /// `folder` as Drive knows it, or nothing when Drive has not made it yet. Then no
    /// upload into it can have begun.
    pub fn planned(action: &SyncAction, folder: Option<Option<String>>) -> Option<Self> {
        let (local, replaces, folder) = match action {
            SyncAction::UploadNew {
                is_directory: false,
                local,
                ..
            } => (local, None, folder?),
            SyncAction::UploadExisting {
                remote_id,
                base_revision,
                local,
                ..
            } => (local, Some((remote_id.clone(), *base_revision)), None),
            _ => return None,
        };
        Some(Self {
            relative_path: action.item().to_path_buf(),
            replaces,
            folder,
            content_hash: local.content_hash.clone()?,
            size_bytes: local.size_bytes,
        })
    }

    /// The same content for the same place. Such an upload goes on.
    pub fn is_same(&self, other: &Self) -> bool {
        self.content_hash == other.content_hash
            && self.size_bytes == other.size_bytes
            && self.replaces == other.replaces
            && (self.replaces.is_some() || self.has_name_of(other))
    }

    fn has_name_of(&self, other: &Self) -> bool {
        self.folder == other.folder
            && self.relative_path.file_name() == other.relative_path.file_name()
    }

    /// Both would end in the same place in Drive.
    fn has_place_of(&self, other: &Self) -> bool {
        match (&self.replaces, &other.replaces) {
            (Some((one, _)), Some((other, _))) => one == other,
            (None, None) => self.has_name_of(other),
            // A new file that is in Drive by now, and gets its next version.
            _ => self.relative_path == other.relative_path,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct OpenUpload {
    pub session: SessionId,
    /// The location by its pair ID.
    pub location: String,
    #[serde(flatten)]
    pub upload: Upload,
    pub stage: Stage,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    /// Not known to have ended.
    Open,
    /// Since then Drive does not find it, or its item or folder is not in the
    /// listing. While that is in the trash or not shared, Drive says 404 to everything
    /// about the session, as if it were over, but goes on to hold its space.
    Hidden {
        since: DateTime<Utc>,
        /// The revision that its item or folder had in the listing before that. The
        /// trash raises it. None for the top of the location, or when it is not known.
        place: Option<i64>,
    },
    /// Drive has made this file of it, which the saved state may not know yet.
    Done(String),
}

impl Stage {
    fn hidden(place: Option<i64>) -> Self {
        let since = Utc::now();
        Self::Hidden { since, place }
    }
}

/// Why Drive takes nothing more for a session.
#[derive(Debug)]
pub(crate) enum Over {
    Canceled,
    /// Also the answer while its place is in the trash or not shared.
    NotFound,
}

impl OpenUpload {
    /// Not known to have ended, and going to the same place as `upload`.
    ///
    /// Only in the same location. When a folder moves to another one, here and in
    /// Drive, while Drive is still finishing a file in it, that file can be there
    /// twice. To look over all locations would let one answer for the plan of
    /// another, which is the larger risk.
    fn is_at(&self, location: &str, upload: &Upload) -> bool {
        self.stage == Stage::Open && self.location == location && self.upload.has_place_of(upload)
    }

    pub fn is_done(&self) -> bool {
        matches!(self.stage, Stage::Done(_))
    }

    /// Its item, or the folder of a new file. None is the workspace itself.
    fn place(&self) -> Option<&str> {
        let item = self.upload.replaces.as_ref().map(|(item, _)| item);
        item.or(self.upload.folder.as_ref()).map(String::as_str)
    }

    pub fn revision_of_place(&self, listing: &[RemoteEntry]) -> Option<i64> {
        let mut live = listing.iter().filter(|row| !row.trashed);
        let place = live.find(|row| Some(row.id.as_str()) == self.place());
        place.map(|row| row.revision)
    }

    /// Drive lets this person at the session.
    pub fn is_reachable_in(&self, listing: &[RemoteEntry], root: Option<&str>) -> bool {
        let place = self.place();
        place.is_none() || place == root || self.revision_of_place(listing).is_some()
    }
}

#[derive(Deserialize, Serialize)]
struct SavedUploads {
    version: u32,
    server_url: String,
    account_email: String,
    uploads: Vec<OpenUpload>,
}

/// The saved uploads of one server and account.
#[derive(Clone, Debug)]
pub(crate) struct OpenUploads {
    path: PathBuf,
    pair: SyncPair,
}

impl OpenUploads {
    pub fn beside(store: &StateStore, pair: &SyncPair) -> Self {
        Self {
            path: store.path().with_file_name(FILE),
            pair: pair.clone(),
        }
    }

    /// Fails only when there is a file that cannot be read now. One that is
    /// damaged, too large, newer or of another account has nothing for us.
    pub fn read(&self) -> Result<Vec<OpenUpload>> {
        let read = || {
            let mut bytes = Vec::new();
            match File::open(&self.path) {
                Ok(file) => file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?,
                Err(error) if error.kind() == ErrorKind::NotFound => 0,
                Err(error) => return Err(error),
            };
            Ok(bytes)
        };
        let bytes = while_held(read).map_err(DesktopError::AppDataNotSaved)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Ok(Vec::new());
        }
        let ours = |saved: &SavedUploads| {
            saved.version == VERSION
                && saved.uploads.len() <= MAX_UPLOADS
                && sync_pair_identity_matches(&self.pair, &saved.server_url, &saved.account_email)
        };
        let saved = serde_json::from_slice(&bytes).ok().filter(ours);
        Ok(saved.map(|saved| saved.uploads).unwrap_or_default())
    }

    fn write(&self, uploads: Vec<OpenUpload>) -> Result<()> {
        if uploads.is_empty() {
            return remove(&self.path);
        }
        // A killed app loses nothing that it has written; only a power cut does.
        // A file of one piece is done long before the power is back, so the disk is
        // not waited for as long as nothing larger may go on.
        let larger =
            |open: &OpenUpload| open.stage == Stage::Open && open.upload.size_bytes > PIECE;
        let wait_for_disk = uploads.iter().any(larger);
        let bytes = serde_json::to_vec_pretty(&SavedUploads {
            version: VERSION,
            server_url: self.pair.server_url.clone(),
            account_email: self.pair.account_email.clone(),
            uploads,
        })?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(DesktopError::InvalidState(
                "the list of open uploads is too long".to_string(),
            ));
        }
        replace_file(&self.path, &bytes, wait_for_disk)
    }

    /// The new one is always saved. A full list gives up one that is done, or else
    /// its oldest one, which Drive ends by itself after a day.
    fn add(&self, upload: OpenUpload) -> Result<()> {
        let mut uploads = self.read()?;
        if uploads.len() >= MAX_UPLOADS {
            let done = uploads.iter().position(OpenUpload::is_done);
            uploads.remove(done.unwrap_or(0));
        }
        uploads.push(upload);
        self.write(uploads).map_err(|error| {
            DesktopError::AppDataNotSaved(match error {
                DesktopError::Io(error) => error,
                other => io::Error::other(other),
            })
        })
    }

    pub fn mark(&self, session: &SessionId, stage: Stage) {
        if let Ok(mut uploads) = self.read() {
            let open = uploads.iter_mut().find(|open| open.session == *session);
            if let Some(open) = open.filter(|open| open.stage != stage) {
                open.stage = stage;
                let _ = self.write(uploads);
            }
        }
    }

    /// Drive does not find a session either when its place went to the trash after
    /// this pass has listed it, and then goes on to hold its space. So that answer is
    /// believed the second time only, and only when its place was not in the trash in
    /// between: then it still has the same revision.
    pub fn over(&self, session: &SessionId, before: &Stage, over: Over, place: Option<i64>) {
        let again = matches!(before, Stage::Hidden { place: then, .. } if *then == place);
        match over {
            Over::NotFound if !again => self.mark(session, Stage::hidden(place)),
            _ => self.forget(session),
        }
    }

    /// Returns those that stay. A session that stays here although it ended does
    /// no harm: the next pass asks Drive about it again.
    pub fn keep(&self, keep: impl Fn(&OpenUpload) -> bool) -> Result<Vec<OpenUpload>> {
        let mut uploads = self.read()?;
        let before = uploads.len();
        uploads.retain(keep);
        if uploads.len() < before {
            let _ = self.write(uploads.clone());
        }
        Ok(uploads)
    }

    pub fn forget(&self, session: &SessionId) {
        let _ = self.keep(|open| open.session != *session);
    }
}

fn remove(path: &std::path::Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// After Remove server nothing is left to go on with.
pub fn forget_open_uploads(store: &StateStore) -> Result<()> {
    remove(&store.path().with_file_name(FILE))
}

/// What the desktop checks before it sends something.
pub type Look<'a> =
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> + Send + Sync + 'a;

/// The upload that the current action of a pass needs, with what is saved about
/// it, and with the request to stop.
#[derive(Default)]
pub struct CurrentUpload<'a> {
    pub(crate) run: Option<&'a SyncRun>,
    pub(crate) saved: Option<OpenUploads>,
    pub(crate) location: String,
    pub(crate) upload: Option<Upload>,
    pub(crate) look: Option<&'a Look<'a>>,
}

impl<'a> CurrentUpload<'a> {
    /// The pieces of a large file can take hours, and only the last one changes
    /// something in Drive. So what the caller has checked before the first one is
    /// checked once more right before that one.
    pub fn looking_again<'b>(self, look: &'b Look<'b>) -> CurrentUpload<'b>
    where
        'a: 'b,
    {
        CurrentUpload {
            run: self.run,
            saved: self.saved,
            location: self.location,
            upload: self.upload,
            look: Some(look),
        }
    }

    pub(crate) async fn look_again(&self) -> Result<()> {
        match self.look {
            Some(look) => look().await,
            None => Ok(()),
        }
    }

    /// Pause, Remove server, a new sign-in and a change of the folder wait for this.
    pub(crate) fn ensure_not_stopped(&self) -> Result<()> {
        self.run.map_or(Ok(()), SyncRun::ensure_not_cancelled)
    }

    /// What is still open for the same place in Drive, this upload or another.
    pub(crate) fn open_here(&self) -> Result<Vec<OpenUpload>> {
        let (Some(saved), Some(upload)) = (&self.saved, &self.upload) else {
            return Ok(Vec::new());
        };
        let mut open = saved.read()?;
        open.retain(|open| open.is_at(&self.location, upload));
        Ok(open)
    }

    pub(crate) fn record(&self, session: &SessionId) -> Result<()> {
        let (Some(saved), Some(upload)) = (&self.saved, &self.upload) else {
            return Ok(());
        };
        saved.add(OpenUpload {
            session: session.clone(),
            location: self.location.clone(),
            upload: upload.clone(),
            stage: Stage::Open,
        })
    }

    pub(crate) fn over(&self, session: &SessionId, over: Over) {
        if let Some(saved) = &self.saved {
            saved.over(session, &Stage::Open, over, None);
        }
    }

    /// The session is complete, with this file or a changed one. A finished upload
    /// stays saved until the state is, which the next pass finds out: when the app
    /// is killed before, an edit of the file would look like a conflict.
    pub(crate) fn end(&self, session: &SessionId, file: Option<&RemoteFile>) {
        match (&self.saved, file) {
            (Some(saved), Some(file)) => saved.mark(session, Stage::Done(file.id.clone())),
            (Some(saved), None) => saved.forget(session),
            (None, _) => {}
        }
    }
}

#[cfg(test)]
#[path = "open_uploads_tests.rs"]
mod tests;
