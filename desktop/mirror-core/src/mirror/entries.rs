//! What is here and what is in Drive, item by item.

use super::*;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteEntryKind {
    File,
    Folder,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RemoteEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: RemoteEntryKind,
    pub revision: i64,
    pub content_hash: Option<String>,
    pub size_bytes: Option<u64>,
    pub trashed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalEntry {
    pub relative_path: PathBuf,
    pub content_hash: Option<String>,
    pub size_bytes: u64,
    pub is_directory: bool,
    /// Filled by the native shell for directories scanned from a checked,
    /// non-link handle. The core never guesses it from a path or contents.
    pub directory_identity: Option<crate::DirectoryIdentity>,
}

impl LocalEntry {
    /// A folder that an action created or found under this name.
    pub fn directory(path: &Path, identity: crate::DirectoryIdentity) -> Self {
        Self {
            relative_path: path.to_path_buf(),
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
            directory_identity: Some(identity),
        }
    }

    /// The published body of `row`. Every download is hashed against its row
    /// before it is published.
    pub fn downloaded(row: &RemoteEntry, path: &Path) -> Self {
        Self {
            relative_path: path.to_path_buf(),
            content_hash: row.content_hash.clone(),
            size_bytes: row.size_bytes.unwrap_or_default(),
            is_directory: false,
            directory_identity: None,
        }
    }
}

/// The end of the reason when a name is stored in parts, see `paths::names::composed`.
pub(crate) const UNUSUAL_FORM: &str = "in an unusual form, although it looks right";

/// Why the scan could not list an item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalIssueKind {
    /// Not every system can hold this name.
    Name,
    /// A link, or anything else that is no ordinary file or folder.
    NotAFile,
    TooLarge,
    /// This account may not read it.
    NoAccess,
    /// Windows keeps everybody from reading it.
    Blocked,
    /// Another program has it open and does not share it. That is ordinary work
    /// and may take all day, so nobody is asked or alarmed.
    Open,
    /// It is being written. The next scan reads it.
    Changing,
    /// This pass has read enough. The next one goes on.
    NotRead,
}

/// An item here that the scan could not list. It is there, so it is never taken
/// for deleted. Only this item and what is in it wait.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalPathIssue {
    pub path: PathBuf,
    pub reason: String,
    pub kind: LocalIssueKind,
    /// An ordinary file, as far as it is known without reading it.
    pub is_file: bool,
    /// What is known of such a file. The hash is there when only its name is wrong.
    pub size_bytes: Option<u64>,
    pub content_hash: Option<String>,
}

impl LocalPathIssue {
    pub(crate) fn no_access(path: PathBuf) -> Self {
        Self {
            path,
            reason: "this account may not read it".to_string(),
            kind: LocalIssueKind::NoAccess,
            is_file: false,
            size_bytes: None,
            content_hash: None,
        }
    }

    /// Only a person can change this. The others end by themselves.
    pub(crate) fn needs_a_person(&self) -> bool {
        use LocalIssueKind::{Changing, NotRead, Open};
        !matches!(self.kind, Open | Changing | NotRead)
    }

    pub(crate) fn may_be_a_folder(&self) -> bool {
        use LocalIssueKind::{Name, NoAccess, Open};
        !self.is_file && matches!(self.kind, Name | NoAccess | Open)
    }

    /// Whether a known file that is gone from its place can be this one, under another
    /// name. When somebody has changed it as well, nobody can tell, and the question
    /// about the missing one is right: this file stays whatever the answer is.
    ///
    /// The same for one that another program has open: that can last all day, and until
    /// then no deletion would reach Drive.
    pub(super) fn may_be_file(&self, content_hash: Option<&str>, size: Option<u64>) -> bool {
        // Nobody knows yet how large it gets. It is read soon.
        let is_growing = self.kind == LocalIssueKind::Changing;
        let same_hash = self
            .content_hash
            .as_deref()
            .is_none_or(|here| Some(here) == content_hash);
        let same_size = self
            .size_bytes
            .is_none_or(|here| size.is_none_or(|size| here == size));
        self.is_file && (is_growing || same_hash && same_size)
    }

    /// What it is, and what the person can do about it.
    pub(super) fn told(&self) -> String {
        let way_out = match self.kind {
            // It already looks right, so another name would be no help.
            LocalIssueKind::Name if self.reason.ends_with(UNUSUAL_FORM) => "Type its name again",
            LocalIssueKind::Name => "Rename it",
            LocalIssueKind::NoAccess => {
                "Give your account access to it, or move it out of the Drive folder"
            }
            _ => "Move it out of the Drive folder",
        };
        format!("{}. {way_out}.", self.reason)
    }
}

/// The non-mutating local tree inspection used by sync planning.  Strict
/// execution and recovery code may continue to call `scan_local_tree`, which
/// rejects any issue before it can alter the filesystem.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalTreeInspection {
    pub entries: Vec<LocalEntry>,
    pub issues: Vec<LocalPathIssue>,
}
