use std::{
    io,
    path::{Path, PathBuf},
};

use thiserror::Error;

mod person_text;
pub(crate) use person_text::text_to_search_for_secrets;
pub use person_text::{saved_error_for_person, saved_result_for_person};

pub type Result<T, E = DesktopError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum DesktopError {
    #[error("another synchronization pass is already active")]
    SyncAlreadyRunning,
    #[error("synchronization stopped because Disconnect is waiting")]
    SyncCancelledForDisconnect,
    #[error("sync is paused; resume before starting a reconciliation pass")]
    SyncPaused,
    #[error("a deletion or conflict review is pending; recheck it before another sync pass")]
    ReviewPending,
    #[error("a sync pair has not been configured")]
    NeedsSetup,
    #[error("the saved Drive pair needs you to sign in again before synchronization can continue")]
    NeedsReconnect,
    /// The window needs the server that has this account already, so its ID stands
    /// beside the name and nobody searches for it in a sentence.
    #[error("this server account already belongs to \u{201c}{name}\u{201d} ({connection_id})")]
    AccountAlreadyHere { connection_id: String, name: String },
    #[error("local folder must be empty before it can be paired: {0}")]
    LocalFolderNotEmpty(PathBuf),
    #[error("unsafe filesystem link, hard link, or Windows reparse point: {0}")]
    UnsafeLink(PathBuf),
    #[error("unsafe local path: {0}")]
    UnsafePath(String),
    #[error("selected remote folder was not present in the manifest: {0}")]
    UnknownRemoteRoot(String),
    #[error("remote manifest has a parent cycle at {0}")]
    RemoteParentCycle(String),
    #[error("remote manifest contains a case-colliding path: {0}")]
    CaseCollision(String),
    #[error("unsupported server URL: {0}")]
    InvalidServerUrl(String),
    #[error("server rejected the request ({status}): {message}")]
    Server { status: u16, message: String },
    /// Drive has no room for what this step adds. Everything else that adds
    /// something to the same workspace gets the same answer.
    #[error("The storage limit of this Drive workspace is reached. Delete files you do not need there, empty its trash, or ask its administrator for more space.")]
    StorageLimitReached,
    /// The app cannot save or read a record of its own, for example because
    /// another program holds that file. It says nothing about the item that needed
    /// it: every other upload would meet the same.
    #[error("The app cannot write to its own folder on this computer. Check that the disk has room and that your account may write there.")]
    AppDataNotSaved(#[source] io::Error),
    /// A file is sent from a private copy, and this disk has no room for that. Only
    /// this file waits.
    #[error("\u{201c}{}\u{201d} is not sent yet. The app sends large files from a copy, and the disk of \u{201c}{}\u{201d} has {} too little free space for it. Free some space there.", .file.display(), .disk.display(), size_text(*.missing))]
    NoRoomForCopy {
        file: PathBuf,
        disk: PathBuf,
        missing: u64,
    },
    #[error("Drive has more available locations than this desktop can discover; existing locations may continue, but adding locations is paused")]
    RootDiscoveryOverflow,
    #[error("credential store error: {0}")]
    Credential(String),
    /// An item is no longer what the listing of this pass said. Nothing local is
    /// at stake; the next pass plans from the current listing.
    #[error("Drive changed this item during the sync")]
    ChangedDuringSync,
    /// Another program has this item open, or something in it. The path is the
    /// one inside the location.
    #[error("\u{201c}{}\u{201d} is open in another program", .0.display())]
    InUse(PathBuf),
    /// Somebody moved, renamed or deleted this item while its location was read. What
    /// was read until then may have it at two places, or at none.
    #[error("\u{201c}{}\u{201d} went away while its location was read", .0.display())]
    WentAway(PathBuf),
    /// Something does not permit this step now. A text made of sentences is shown
    /// to the person as it is, so it has to say what. A name of the person stands
    /// in quotation marks or behind the first colon. See `for_person`.
    #[error("{0}")]
    InvalidState(String),
    #[error("sync cycle resource budget exceeded: {0}")]
    SyncCycleBudgetExceeded(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

impl DesktopError {
    /// This item was there a moment ago.
    pub fn while_reading(self, item: &Path) -> Self {
        match self {
            Self::Io(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Self::WentAway(item.to_path_buf())
            }
            Self::ChangedDuringSync => Self::WentAway(item.to_path_buf()),
            error => error,
        }
    }
}

/// Rounded up, because so much has to be freed.
fn size_text(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    match bytes.div_ceil(MB) {
        size if size < 1024 => format!("{size} MB"),
        size => {
            let tenths = (size * 10).div_ceil(1024);
            format!("{}.{} GB", tenths / 10, tenths % 10)
        }
    }
}
