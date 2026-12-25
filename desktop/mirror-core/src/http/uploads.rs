//! Bodies on their way to Drive.
//!
//! A large or binary body goes up in pieces over a session, and Drive confirms
//! each piece once it is on its disk. After an interruption Drive is therefore
//! asked how far it got, and the upload goes on there.
//!
//! The last piece also makes the file. When its answer is lost, Drive may be
//! done, still at work, or may never have received it. A new session would then
//! find the name taken, or put a new version beside the same one as a conflict. So
//! none is begun for a place until the earlier one there is known to have ended.

use std::{
    io::{Cursor, Read, Seek, SeekFrom},
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};

use super::{
    read_refusal, require_success, server_error, CycleBudgetedRequest, DriveHttpClient,
    FileEnvelope, RemoteFile, RemoteFileKind, MAX_ENVELOPE_JSON_BYTES,
};
use crate::{
    created_remote_response_matches,
    open_uploads::{CurrentUpload, OpenUpload, OpenUploads, Over, SessionId},
    DesktopError, Result, StateStore, SyncPair, SIMPLE_EXISTING_REPLACEMENT_LIMIT,
};

const PIECE: u64 = crate::budget::RESUMABLE_UPLOAD_CHUNK_BYTES;
/// How often in a row a piece is tried without getting on.
const TRIES: u32 = 3;
/// From this size on Drive has to refuse a name that is taken by the end, because the way
/// there is long. For every upload that asks for it, the servers up to 0.1.17 add up the
/// whole workspace first: 6 ms without, and with 4,300 files half a second to a second.
/// Thousands of photos would wait for hours, so for them it stays as in 0.1.17: when the
/// name is taken in the second between the look and the end, Drive keeps both, this one as
/// "photo (copy)".
const LONG_UPLOAD: u64 = if cfg!(test) {
    2 * PIECE
} else {
    64 * 1024 * 1024
};
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 2_000 });
/// How long a finish may be at work before the pass goes on without it. Drive
/// gives every request this time.
const LONGEST_FINISH: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 300 });
/// Remove server does not wait longer than this for the uploads it cancels.
const CANCEL_ALL: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExistingFileTransfer {
    Updated(RemoteFile),
    Conflict,
    /// A deliberately user-visible block. A legacy server did not expose the
    /// optimistic resumable replacement session, so no bytes were sent to an
    /// unsafe substitute endpoint.
    UnsupportedResumableReplacement {
        size_bytes: u64,
        required_endpoint: &'static str,
    },
}

/// What became of a session that was to be cancelled.
#[derive(Debug)]
pub(crate) enum Ending {
    Over(Over),
    /// It was complete already and made this file.
    Completed(Option<String>),
}

enum Target<'a> {
    New {
        workspace_id: &'a str,
        parent_id: Option<&'a str>,
        name: &'a str,
    },
    /// Only the item and its known revision are supplied. Drive takes the rest
    /// from the item, and keeps both versions if the revision went stale.
    Existing {
        file_id: &'a str,
        base_revision: i64,
    },
}

#[derive(Deserialize)]
struct SessionEnvelope<T> {
    session: T,
}

#[derive(Deserialize)]
struct NewSession {
    id: SessionId,
}

#[derive(Deserialize)]
struct Session {
    workspace_id: String,
    parent_id: Option<String>,
    name: String,
    total_size: Option<u64>,
    received_bytes: u64,
    completed: bool,
    canceled: bool,
    file_id: Option<String>,
    target_file_id: Option<String>,
    base_revision: Option<i64>,
}

#[derive(Deserialize)]
struct PieceAnswer {
    file: Option<RemoteFile>,
    #[serde(default)]
    conflict: Option<serde_json::Value>,
}

/// The answer to the last piece.
struct Finished {
    file: RemoteFile,
    /// The item was no longer at the known revision, so Drive kept it and made
    /// this file beside it.
    conflict: bool,
}

impl Finished {
    /// The file that both sides share now.
    fn made(&self) -> Option<&RemoteFile> {
        (!self.conflict).then_some(&self.file)
    }
}

impl TryFrom<PieceAnswer> for Finished {
    type Error = DesktopError;

    fn try_from(answer: PieceAnswer) -> Result<Self> {
        let file = answer.file.ok_or_else(|| {
            DesktopError::InvalidState("Drive did not name the file it has received".to_string())
        })?;
        Ok(Self {
            file,
            conflict: answer.conflict.is_some(),
        })
    }
}

enum Standing {
    Open(Session),
    Completed(Option<String>),
    Over(Over),
}

/// Why a request about a session did not succeed.
enum Trouble {
    /// It may have been done, may still be at work or may never have arrived.
    Unclear(DesktopError),
    /// Drive does not know this session.
    Gone,
    /// Drive refuses it, and will refuse it again.
    Refused(DesktopError),
    /// Anything else, also an answer in an unknown form.
    Other(DesktopError),
}

impl From<Trouble> for DesktopError {
    fn from(trouble: Trouble) -> Self {
        match trouble {
            Trouble::Unclear(error) | Trouble::Refused(error) | Trouble::Other(error) => error,
            Trouble::Gone => server_error(StatusCode::NOT_FOUND),
        }
    }
}

fn is_conflict(error: &DesktopError) -> bool {
    matches!(error, DesktopError::Server { status: 409, .. })
}

impl Target<'_> {
    fn session_body(&self, size_bytes: u64) -> serde_json::Value {
        match self {
            Self::New {
                workspace_id,
                parent_id,
                name,
            } => serde_json::json!({
                "workspace_id": workspace_id,
                "parent_id": parent_id,
                "name": name,
                "total_size": size_bytes,
                // When the name is taken at the end, no second file under a name that
                // nobody chose. The next plan sees both and asks.
                "duplicate_policy": if size_bytes >= LONG_UPLOAD { "cancel" } else { "keep_both" },
            }),
            Self::Existing {
                file_id,
                base_revision,
            } => serde_json::json!({
                "target_file_id": file_id,
                "base_revision": base_revision,
                "total_size": size_bytes,
            }),
        }
    }

    fn is_target_of(&self, session: &Session, size_bytes: u64) -> bool {
        let same_place = match self {
            Self::New {
                workspace_id,
                parent_id,
                name,
            } => {
                session.target_file_id.is_none()
                    && session.workspace_id == *workspace_id
                    && session.parent_id.as_deref() == *parent_id
                    && session.name == *name
            }
            Self::Existing {
                file_id,
                base_revision,
            } => {
                session.target_file_id.as_deref() == Some(*file_id)
                    && session.base_revision == Some(*base_revision)
            }
        };
        same_place && session.total_size == Some(size_bytes) && session.received_bytes <= size_bytes
    }

    /// The file is still what the upload has made of it.
    fn is_done_in(&self, file: &RemoteFile, content_hash: &str) -> bool {
        let hash = Some(content_hash);
        match self {
            Self::New {
                workspace_id,
                parent_id,
                name,
            } => {
                let kind = RemoteFileKind::File;
                created_remote_response_matches(file, workspace_id, *parent_id, name, kind, hash)
            }
            Self::Existing {
                file_id,
                base_revision,
            } => {
                file.id == *file_id
                    && base_revision.checked_add(1) == Some(file.revision)
                    && !file.trashed
                    && file.content_hash.as_deref() == hash
            }
        }
    }
}

impl DriveHttpClient {
    /// Upload a new file, or go on with it. The caller opened a checked source
    /// and keeps its handle, so that no later path swap changes the bytes. The
    /// source is read piece by piece and only from where Drive needs it.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_new_file(
        &self,
        bearer_token: &str,
        workspace_id: &str,
        parent_id: Option<&str>,
        name: &str,
        mut reader: impl Read + Seek,
        size_bytes: u64,
        current: &CurrentUpload<'_>,
    ) -> Result<RemoteFile> {
        let target = Target::New {
            workspace_id,
            parent_id,
            name,
        };
        let answer = if size_bytes <= SIMPLE_EXISTING_REPLACEMENT_LIMIT {
            let bytes = read_small(&mut reader, size_bytes)?;
            if let Ok(content) = std::str::from_utf8(&bytes) {
                let response = self
                    .authorized(Method::POST, "/files", bearer_token)
                    .json(&serde_json::json!({
                        "workspace_id": workspace_id,
                        "parent_id": parent_id,
                        "name": name,
                        "kind": "file",
                        "content": content,
                    }))
                    .send_with_cycle_budget(self.cycle_budget.as_ref())
                    .await?;
                let envelope: FileEnvelope =
                    self.decode_success_json(response, "file create").await?;
                return Ok(envelope.file);
            }
            let bytes = Cursor::new(bytes);
            self.transfer(bearer_token, &target, bytes, size_bytes, current)
                .await?
        } else {
            self.transfer(bearer_token, &target, reader, size_bytes, current)
                .await?
        };
        let finished = answer.ok_or_else(|| server_error(StatusCode::NOT_IMPLEMENTED))?;
        Ok(finished.file)
    }

    /// Replace the content of a known revision, or go on with that. The same
    /// holds for the source as in `send_new_file`.
    pub async fn send_replacement(
        &self,
        bearer_token: &str,
        file_id: &str,
        base_revision: i64,
        mut reader: impl Read + Seek,
        size_bytes: u64,
        current: &CurrentUpload<'_>,
    ) -> Result<ExistingFileTransfer> {
        let target = Target::Existing {
            file_id,
            base_revision,
        };
        let answer = if size_bytes <= SIMPLE_EXISTING_REPLACEMENT_LIMIT {
            let bytes = read_small(&mut reader, size_bytes)?;
            if let Ok(content) = std::str::from_utf8(&bytes) {
                return self
                    .replace_existing_utf8(bearer_token, file_id, base_revision, content)
                    .await;
            }
            let bytes = Cursor::new(bytes);
            self.transfer(bearer_token, &target, bytes, size_bytes, current)
                .await?
        } else {
            self.transfer(bearer_token, &target, reader, size_bytes, current)
                .await?
        };
        Ok(match answer {
            Some(finished) if finished.conflict => ExistingFileTransfer::Conflict,
            Some(finished) => ExistingFileTransfer::Updated(finished.file),
            None => ExistingFileTransfer::UnsupportedResumableReplacement {
                size_bytes,
                required_endpoint: "POST /uploads/resumable with target_file_id and base_revision",
            },
        })
    }

    async fn replace_existing_utf8(
        &self,
        bearer_token: &str,
        file_id: &str,
        base_revision: i64,
        content: &str,
    ) -> Result<ExistingFileTransfer> {
        let response = self
            .authorized(
                Method::PUT,
                &format!("/files/{file_id}/content"),
                bearer_token,
            )
            .json(&serde_json::json!({
                "base_revision": base_revision,
                "content": content,
            }))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        if response.status() == StatusCode::CONFLICT {
            return Ok(ExistingFileTransfer::Conflict);
        }
        let file: FileEnvelope = self
            .decode_success_json(response, "file replacement")
            .await?;
        let file = file.file;
        Ok(ExistingFileTransfer::Updated(file))
    }

    /// Everything up to the finished file. Nothing comes back from a server that
    /// has no session for a replacement.
    async fn transfer(
        &self,
        bearer_token: &str,
        target: &Target<'_>,
        mut reader: impl Read + Seek,
        size_bytes: u64,
        current: &CurrentUpload<'_>,
    ) -> Result<Option<Finished>> {
        let mut begun = self
            .find_begun(bearer_token, target, size_bytes, current)
            .await?;
        // A session can end under our hands, for example because it is a day old.
        for _ in 0..2 {
            let (session, from) = match begun.take() {
                Some(begun) => begun,
                None => {
                    let created = self.begin(bearer_token, target, size_bytes).await?;
                    let Some(session) = created else {
                        return Ok(None);
                    };
                    // Without the record nobody would find it after a break, not
                    // even to see that it has made the file already.
                    if let Err(error) = current.record(&session) {
                        let _ = self.end_upload(bearer_token, &session).await;
                        return Err(error);
                    }
                    (session, Some(0))
                }
            };
            let sent = match from {
                Some(offset) => {
                    self.send_from(
                        bearer_token,
                        &session,
                        &mut reader,
                        offset,
                        size_bytes,
                        current,
                    )
                    .await?
                }
                None => Sent::Earlier,
            };
            match sent {
                Sent::Now(finished) => {
                    current.end(&session, finished.made());
                    return Ok(Some(finished));
                }
                Sent::Earlier => {
                    let finished = self
                        .result(bearer_token, target, &session, size_bytes, current)
                        .await?;
                    return Ok(Some(finished));
                }
                Sent::Over(over) => current.over(&session, over),
            }
        }
        Err(DesktopError::ChangedDuringSync)
    }

    /// The session that an earlier pass has begun for exactly this upload, and
    /// how far it got; no offset when it is complete. Any other one for the same
    /// place has ended when this returns.
    async fn find_begun(
        &self,
        bearer_token: &str,
        target: &Target<'_>,
        size_bytes: u64,
        current: &CurrentUpload<'_>,
    ) -> Result<Option<(SessionId, Option<u64>)>> {
        let mut begun = None;
        for open in current.open_here()? {
            let planned = current.upload.as_ref();
            if begun.is_none() && planned.is_some_and(|planned| planned.is_same(&open.upload)) {
                match self.ask(bearer_token, &open.session).await? {
                    Standing::Open(session) if target.is_target_of(&session, size_bytes) => {
                        begun = Some((open.session, Some(session.received_bytes)));
                        continue;
                    }
                    Standing::Completed(_) => {
                        begun = Some((open.session, None));
                        continue;
                    }
                    Standing::Over(over) => {
                        current.over(&open.session, over);
                        continue;
                    }
                    Standing::Open(_) => {}
                }
            }
            self.clear_place(bearer_token, &open.session, current)
                .await?;
        }
        Ok(begun)
    }

    /// End a session whose place is needed for something else.
    async fn clear_place(
        &self,
        bearer_token: &str,
        session: &SessionId,
        current: &CurrentUpload<'_>,
    ) -> Result<()> {
        match self
            .end_upload_patiently(bearer_token, session, current)
            .await?
        {
            Ending::Over(over) => {
                current.over(session, over);
                Ok(())
            }
            // The plan does not know the file it has made. The next pass takes that over
            // from the saved upload.
            Ending::Completed(_) => Err(DesktopError::ChangedDuringSync),
        }
    }

    async fn begin(
        &self,
        bearer_token: &str,
        target: &Target<'_>,
        size_bytes: u64,
    ) -> Result<Option<SessionId>> {
        let response = self
            .authorized(Method::POST, "/uploads/resumable", bearer_token)
            .json(&target.session_body(size_bytes))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        if matches!(target, Target::Existing { .. })
            && is_unsupported_replacement_status(response.status())
        {
            return Ok(None);
        }
        // The name is taken since the listing.
        if response.status() == StatusCode::CONFLICT {
            return Err(DesktopError::ChangedDuringSync);
        }
        let response = require_success(response).await?;
        let created: SessionEnvelope<NewSession> = self
            .decode_json_limited(response, MAX_ENVELOPE_JSON_BYTES, "new upload session")
            .await?;
        Ok(Some(created.session.id))
    }

    async fn send_from(
        &self,
        bearer_token: &str,
        session: &SessionId,
        reader: &mut (impl Read + Seek),
        mut offset: u64,
        size_bytes: u64,
        current: &CurrentUpload<'_>,
    ) -> Result<Sent> {
        let mut piece = Vec::new();
        let mut tries = 0;
        let mut since = Instant::now();
        loop {
            current.ensure_not_stopped()?;
            let length = PIECE.min(size_bytes - offset);
            read_piece(reader, offset, length, &mut piece)?;
            let finish = offset + length == size_bytes;
            if finish && (offset > 0 || tries > 0) {
                current.look_again().await?;
            }
            let sent = self
                .put_piece(bearer_token, session, offset, &piece, finish)
                .await;
            let error = match sent {
                Ok(answer) if finish => return Ok(Sent::Now(answer.try_into()?)),
                Ok(_) => {
                    offset += length;
                    tries = 0;
                    since = Instant::now();
                    continue;
                }
                Err(Trouble::Gone) => return Ok(Sent::Over(Over::NotFound)),
                Err(Trouble::Refused(error)) => {
                    self.give_up(bearer_token, session, current).await;
                    return Err(error);
                }
                Err(Trouble::Other(error)) => return Err(error),
                Err(Trouble::Unclear(error)) => error,
            };
            let standing = loop {
                tries += 1;
                match self
                    .stand_after(bearer_token, session, offset, since, current)
                    .await
                {
                    Ok(standing) => break standing,
                    // The line may be back in a moment.
                    Err(DesktopError::Http(_)) if tries < TRIES => wait(PAUSE, current).await?,
                    Err(DesktopError::Http(_)) => return Err(error),
                    Err(other) => return Err(other),
                }
            };
            match standing {
                Standing::Completed(_) => return Ok(Sent::Earlier),
                Standing::Over(over) => return Ok(Sent::Over(over)),
                Standing::Open(open) if open.received_bytes > size_bytes => {
                    self.give_up(bearer_token, session, current).await;
                    return Err(DesktopError::ChangedDuringSync);
                }
                Standing::Open(open) if open.received_bytes > offset => {
                    offset = open.received_bytes;
                    tries = 0;
                    since = Instant::now();
                }
                Standing::Open(open) => {
                    offset = open.received_bytes;
                    if tries >= TRIES {
                        if !is_conflict(&error) {
                            return Err(error);
                        }
                        // Nothing else is at work, and still Drive cannot take it.
                        // Only a new plan can tell what has changed there.
                        self.give_up(bearer_token, session, current).await;
                        return Err(DesktopError::ChangedDuringSync);
                    }
                    wait(PAUSE, current).await?;
                }
            }
        }
    }

    /// Where the session stands after a request without a clear answer.
    ///
    /// Drive goes on with a request when the line breaks, and answers 409 to
    /// another one for the same session meanwhile. It does not say why, and the
    /// session looks as before the request. A piece without content is refused in
    /// the same way, but changes nothing otherwise: that tells a finish at work
    /// from one that never arrived, without sending the last piece again.
    async fn stand_after(
        &self,
        bearer_token: &str,
        session: &SessionId,
        offset: u64,
        since: Instant,
        current: &CurrentUpload<'_>,
    ) -> Result<Standing> {
        loop {
            current.ensure_not_stopped()?;
            let open = match self.ask(bearer_token, session).await? {
                Standing::Open(open) if open.received_bytes <= offset => open,
                standing => return Ok(standing),
            };
            let probe = self
                .put_piece(bearer_token, session, open.received_bytes, &[], false)
                .await;
            match probe {
                Ok(_) => return Ok(Standing::Open(open)),
                Err(Trouble::Gone) => return Ok(Standing::Over(Over::NotFound)),
                Err(Trouble::Unclear(error)) if is_conflict(&error) => {}
                Err(trouble) => return Err(trouble.into()),
            }
            if since.elapsed() >= LONGEST_FINISH {
                return Err(server_error(StatusCode::SERVICE_UNAVAILABLE));
            }
            wait(PAUSE, current).await?;
        }
    }

    /// The file of a session that Drive has completed. When it is no longer what
    /// was uploaded, somebody has worked with it since, and the next plan sees it.
    async fn result(
        &self,
        bearer_token: &str,
        target: &Target<'_>,
        session: &SessionId,
        size_bytes: u64,
        current: &CurrentUpload<'_>,
    ) -> Result<Finished> {
        let finished = self.finished(bearer_token, session, size_bytes).await?;
        // Without a plan the caller compares it, as it does with every answer.
        let done = |finished: &Finished| {
            let upload = current.upload.as_ref();
            finished.conflict
                || upload
                    .is_none_or(|upload| target.is_done_in(&finished.file, &upload.content_hash))
        };
        let finished = finished.filter(done);
        current.end(session, finished.as_ref().and_then(Finished::made));
        finished.ok_or(DesktopError::ChangedDuringSync)
    }

    /// Drive repeats its last answer to a completed session, with the file as it
    /// is now. Nothing when that file is gone or not ours to see any more.
    async fn finished(
        &self,
        bearer_token: &str,
        session: &SessionId,
        size_bytes: u64,
    ) -> Result<Option<Finished>> {
        let answer = self
            .put_piece(bearer_token, session, size_bytes, &[], true)
            .await;
        match answer {
            Ok(answer) => Ok(Some(answer.try_into()?)),
            Err(Trouble::Gone | Trouble::Refused(_)) => Ok(None),
            Err(Trouble::Unclear(error)) if is_conflict(&error) => Ok(None),
            Err(trouble) => Err(trouble.into()),
        }
    }

    /// The file that this exact upload has made, as it was then. Drive may have changed or
    /// trashed it since, and that is a change of Drive.
    pub(crate) async fn file_made_by(
        &self,
        bearer_token: &str,
        open: &OpenUpload,
    ) -> Result<Option<RemoteFile>> {
        let upload = &open.upload;
        let finished = self
            .finished(bearer_token, &open.session, upload.size_bytes)
            .await?;
        let base = upload.replaces.as_ref().map_or(0, |(_, base)| *base);
        let hash = Some(&upload.content_hash);
        let made = finished.filter(|Finished { file, conflict }| {
            let is_changed = file.revision > base.saturating_add(1);
            !conflict && file.revision > base && (is_changed || file.content_hash.as_ref() == hash)
        });
        Ok(made.map(|finished| RemoteFile {
            revision: base + 1,
            content_hash: hash.cloned(),
            trashed: false,
            ..finished.file
        }))
    }

    async fn ask(&self, bearer_token: &str, session: &SessionId) -> Result<Standing> {
        let path = format!("/uploads/resumable/{session}");
        let request = self.authorized(Method::GET, &path, bearer_token);
        let answer: std::result::Result<SessionEnvelope<Session>, _> =
            self.session_request(request, "upload session").await;
        match answer {
            Ok(SessionEnvelope { session }) if session.completed => {
                Ok(Standing::Completed(session.file_id))
            }
            Ok(SessionEnvelope { session }) if session.canceled => {
                Ok(Standing::Over(Over::Canceled))
            }
            Ok(SessionEnvelope { session }) => Ok(Standing::Open(session)),
            Err(Trouble::Gone | Trouble::Refused(_)) => Ok(Standing::Over(Over::NotFound)),
            Err(trouble) => Err(trouble.into()),
        }
    }

    /// Cancel a session, which frees the space that Drive holds for it. None: another
    /// request still works on it.
    async fn end_upload(&self, bearer_token: &str, session: &SessionId) -> Result<Option<Ending>> {
        let path = format!("/uploads/resumable/{session}/cancel");
        let request = self.authorized(Method::POST, &path, bearer_token);
        let answer: std::result::Result<SessionEnvelope<Session>, _> =
            self.session_request(request, "upload cancellation").await;
        match answer {
            Ok(SessionEnvelope { session }) if session.canceled => {
                Ok(Some(Ending::Over(Over::Canceled)))
            }
            Ok(_) => Err(DesktopError::InvalidState(
                "Drive did not confirm the end of an upload".to_string(),
            )),
            Err(Trouble::Gone | Trouble::Refused(_)) => Ok(Some(Ending::Over(Over::NotFound))),
            Err(Trouble::Unclear(error)) if is_conflict(&error) => {
                Ok(match self.ask(bearer_token, session).await? {
                    Standing::Completed(file) => Some(Ending::Completed(file)),
                    Standing::Over(over) => Some(Ending::Over(over)),
                    Standing::Open(_) => None,
                })
            }
            Err(trouble) => Err(trouble.into()),
        }
    }

    /// `end_upload` between two other steps of a pass, where trouble of a moment is no
    /// reason to go on without knowing. Nor is a last piece that Drive is still at work
    /// with, when the app was killed right after it, for example: its file would come
    /// when nobody expects it.
    pub(crate) async fn end_upload_patiently(
        &self,
        bearer_token: &str,
        session: &SessionId,
        current: &CurrentUpload<'_>,
    ) -> Result<Ending> {
        let (mut tries, since) = (1, Instant::now());
        loop {
            current.ensure_not_stopped()?;
            match self.end_upload(bearer_token, session).await {
                Err(
                    DesktopError::Http(_)
                    | DesktopError::Server {
                        status: 408 | 429 | 500..=599,
                        ..
                    },
                ) if tries < TRIES => tries += 1,
                Ok(None) if since.elapsed() < LONGEST_FINISH => {}
                Ok(None) => return Err(server_error(StatusCode::SERVICE_UNAVAILABLE)),
                Ok(Some(ending)) => return Ok(ending),
                Err(error) => return Err(error),
            }
            wait(PAUSE, current).await?;
        }
    }

    /// A session that this upload cannot use any more. What Drive does not answer
    /// here, the next pass asks again.
    async fn give_up(&self, bearer_token: &str, session: &SessionId, current: &CurrentUpload<'_>) {
        if let Ok(Some(Ending::Over(over))) = self.end_upload(bearer_token, session).await {
            current.over(session, over);
        }
    }

    /// Before Remove server ends the sign-in: cancel what this connection has
    /// begun, as far as that is possible in a short time. Drive ends the rest by
    /// itself after a day.
    pub async fn cancel_open_uploads(
        &self,
        bearer_token: &str,
        store: &StateStore,
        pair: &SyncPair,
    ) {
        let saved = OpenUploads::beside(store, pair);
        let all = async {
            let open = saved.keep(|open| !open.is_done());
            for open in open.unwrap_or_default() {
                let ended = self.end_upload(bearer_token, &open.session).await;
                if matches!(ended, Ok(Some(_))) {
                    saved.forget(&open.session);
                }
            }
        };
        let _ = tokio::time::timeout(CANCEL_ALL, all).await;
    }

    async fn put_piece(
        &self,
        bearer_token: &str,
        session: &SessionId,
        offset: u64,
        bytes: &[u8],
        finish: bool,
    ) -> std::result::Result<PieceAnswer, Trouble> {
        let path = format!("/uploads/resumable/{session}");
        let request = self
            .authorized(Method::PUT, &path, bearer_token)
            .json(&serde_json::json!({
                "offset": offset,
                "content_base64": STANDARD.encode(bytes),
                "finish": finish,
            }));
        self.session_request(request, "upload chunk").await
    }

    async fn session_request<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        label: &str,
    ) -> std::result::Result<T, Trouble> {
        let unclear_line = |error| match error {
            DesktopError::Http(_) => Trouble::Unclear(error),
            error => Trouble::Other(error),
        };
        let response = request
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await
            .map_err(unclear_line)?;
        let status = response.status();
        if status.is_success() {
            return self
                .decode_json_limited(response, MAX_ENVELOPE_JSON_BYTES, label)
                .await
                .map_err(unclear_line);
        }
        let (refusal, error) = read_refusal(response).await;
        Err(match (status.as_u16(), refusal.error.as_str()) {
            (404, "not_found") | (410, _) => Trouble::Gone,
            (400, "validation_error") | (403, "forbidden") | (413, "payload_too_large") => {
                Trouble::Refused(error)
            }
            (408 | 409 | 429 | 500..=599, _) => Trouble::Unclear(error),
            _ => Trouble::Other(error),
        })
    }
}

enum Sent {
    /// The last piece was answered.
    Now(Finished),
    /// The session is complete, but that answer is not here.
    Earlier,
    Over(Over),
}

/// Wait before the next question, but not longer than a request to stop allows.
async fn wait(time: Duration, current: &CurrentUpload<'_>) -> Result<()> {
    let until = Instant::now() + time;
    loop {
        current.ensure_not_stopped()?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        tokio::time::sleep(left.min(Duration::from_millis(100))).await;
    }
}

fn read_small(reader: &mut impl Read, size_bytes: u64) -> Result<Vec<u8>> {
    let size = usize::try_from(size_bytes).map_err(|_| {
        DesktopError::InvalidState("bounded upload size cannot fit in memory".to_string())
    })?;
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_piece(
    reader: &mut (impl Read + Seek),
    offset: u64,
    length: u64,
    piece: &mut Vec<u8>,
) -> Result<()> {
    piece.clear();
    reader.seek(SeekFrom::Start(offset))?;
    reader.by_ref().take(length).read_to_end(piece)?;
    if piece.len() as u64 != length {
        return Err(DesktopError::InvalidState(
            "local file changed while its upload was in progress".to_string(),
        ));
    }
    Ok(())
}

fn is_unsupported_replacement_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
    )
}

#[cfg(test)]
mod tests;
