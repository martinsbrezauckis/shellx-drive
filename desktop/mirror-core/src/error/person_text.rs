//! What a person reads when something does not work.
//!
//! `Display` of an error is the technical text and goes to the log. This text
//! says what happened and what to do, on all three systems with the same words.

use std::io::ErrorKind;

use super::DesktopError;

/// A piece of a technical text, and what a person reads instead. `{}` is the
/// name in the technical text, see `words_to_look_up`. The first piece that fits
/// decides, so an exact one stands before a general one.
const KNOWN: &[(&str, &str)] = &[
    // Names and items that cannot be synced.
    ("its name ends with a ", ENDS_BADLY),
    ("which Drive does not keep", "The name of {} begins or ends with a space, which Drive does not keep. Rename it, then sync again."),
    (" in a name", NOT_ON_WINDOWS),
    ("its name has a", "The name of {} has a character that nobody can see and that Windows does not allow. Rename it, then sync again."),
    ("is a name that Windows keeps for itself", OF_WINDOWS),
    ("its name is too long", NAME_TOO_LONG),
    ("too long together", PATH_TOO_LONG),
    ("in an unusual form", "The name of {} looks right, but it is stored in an unusual form. Type its name again, then sync again."),
    ("is no text", "Part of the name of {} is damaged and cannot be read. Rename it, then sync again."),
    ("nearly the same name", ONE_NAME),
    ("path depth", "{} is inside too many folders. Move it higher up, then sync again."),
    ("folders deep", "{} is inside too many folders. Move it higher up, then sync again."),
    ("two items in Drive have this name", "Drive has two items named {}. Rename one of them in Drive on the web, then sync again."),
    ("it is a link", LINK),
    ("it is a hard link", LINK),
    // The same in the words of 0.1.17 and older.
    ("may not be empty or end with a space or period", ENDS_BADLY),
    ("contains a character Windows cannot create", NOT_ON_WINDOWS),
    ("name is reserved by Windows", OF_WINDOWS),
    ("contains Unicode whose Windows normalization", "The name of {} has letters or signs that could not be synced before. Choose Sync now."),
    ("path component is longer than", NAME_TOO_LONG),
    ("path is longer than", PATH_TOO_LONG),
    ("has this name with other upper or lower case", ONE_NAME),
    ("symbolic link or Windows reparse point", LINK),
    ("more than one filesystem hard link", LINK),
    ("no ordinary file or folder", "{} is not a normal file or folder. Move it out of your local Drive folder, then sync again."),
    ("this account may not read it", "Your account on this computer may not read {}. Give it access to it, then try again."),
    ("it is open in another program", "{} is open in another program. Close it there, then try again."),
    ("it is being written", "{} is being written at this moment. Try again."),
    ("it is larger than", "{} is too large to sync. Move it out of your local Drive folder, then sync again."),
    ("local file exceeds the", "{} is too large to sync. Move it out of your local Drive folder, then sync again."),
    ("Drive file exceeds the", "A file in Drive is too large to download here. Move it out of this location in Drive on the web, then sync again."),
    ("local tree exceeds the", "Your local Drive folder has more in it than ShellX Drive can sync. Move some of it out, then sync again."),
    ("upload source exceeds", "A file in your local Drive folder is too large to sync. Move it out, then sync again."),
    ("manifest exceeds the", TOO_MUCH),
    ("sync plan exceeds the", TOO_MUCH),
    ("aggregate upload limit", TOO_MUCH_UP),
    ("request estimate limit", TOO_MUCH_UP),
    ("sync pass exceeds its", TOO_MUCH),
    ("desktop sync pass limit", TOO_MUCH_BACK),
    ("reviewed restore exceeds", TOO_MUCH_BACK),
    ("Drive returned too many", MANY_LOCATIONS),
    (" free bytes ", "There is not enough free space on this disk for the download. Free some space, then choose Sync now."),
    // The folder of a location is not the one that was connected.
    ("the configured Drive folder was replaced", "{} is not the folder that was synced before, so nothing was changed. Put the original back, or choose a new folder in Edit server."),
    ("folder marker is missing", "The hidden file .shellx-drive-pair.json is missing in {}, so nothing was changed. Put the original folder back, or choose a new folder in Edit server."),
    ("pair marker is malformed", "The hidden file .shellx-drive-pair.json of this location is damaged, so nothing was changed. Put the original folder back, or choose a new folder in Edit server."),
    ("pair the folder again", OLD_CONNECTION),
    ("pair it again", OLD_CONNECTION),
    ("marker belongs to another", OTHER_LOCATION),
    ("a mounted filesystem", OTHER_DISK),
    ("on different filesystems", OTHER_DISK),
    // The hidden work folder, where a download waits until it is complete.
    ("contains unowned content", "{} is in the hidden work folder of ShellX Drive, but the app did not put it there. Move it away, then sync again."),
    ("private staging marker", "ShellX Drive cannot be sure that the hidden folder {} is its own, so nothing in it was changed. Move this folder away, then sync again."),
    ("others may open the private folder", "Other users of this computer can open the hidden folder {}, so ShellX Drive does not use it. Move this folder away, then sync again. The app makes a new one."),
    ("others may open the settings folder", "Other users of this computer can open the folder {} with the settings of this server. Let only your own account open it, then start ShellX Drive again."),
    ("others may open a private file", OPEN_FILE),
    ("private staging ACL", OPEN_FILE),
    ("private staging has an unknown ACL", OPEN_FILE),
    ("this disk cannot keep", NOT_PRIVATE),
    ("DACL", NOT_PRIVATE),
    // Answering a question.
    ("did not confirm the", UNCONFIRMED),
    ("did not return the exact", UNCONFIRMED),
    ("location is no longer selected", "Another location is open now. Open this question again and answer it."),
    // Choosing locations and folders.
    ("already configured on this PC", "This location is already on this computer."),
    ("already has the maximum of", "This server already has 100 locations, and more are not possible."),
    ("outside every existing Drive folder", OVERLAP),
    ("Drive folders overlap", OVERLAP),
    ("resolve to the same or nested", OVERLAP),
    ("all authorized Drive", "This server already has a local Drive folder, and its locations stay together there. To use another folder, choose Edit server."),
    ("save app preferences before adding", "Save the app settings first, then add a server."),
    ("connection name must contain", "This name is empty or too long. Enter a short name."),
    ("maximum number of Drive connections", "There are already 16 servers, and more are not possible. Remove one first."),
    ("must use the server and account retained", SAME_ACCOUNT),
    ("only for its retained server and account", SAME_ACCOUNT),
    ("no longer registered", NOT_HERE),
    ("unknown connection ID", NOT_HERE),
    ("unknown server connection", NOT_HERE),
    ("unknown Drive location", NOT_HERE),
    ("must finish before saving this connection", "Finish the sign-in and choose the folder first, then save."),
    ("setup or removal must finish", "This server is still being set up or removed. Try again when that has finished."),
    ("managed with Remove server", "This server is connected already. To remove it, choose Remove server."),
    // Sign-in.
    ("exactly one TOTP code", "Enter one code, either from your authenticator app or a recovery code."),
    ("synchronization has not stopped", STILL_STOPPING),
    ("waiting for synchronization to stop", STILL_STOPPING),
    ("no Drive server answers", "There is no ShellX Drive server at this address. Check the address, then try again."),
    ("no default keyring", "This computer has no default keyring to keep your sign-in in. Open \u{201c}Passwords and Keys\u{201d}, choose +, then \u{201c}Password keyring\u{201d}. Right-click the new one and choose Set as default. Then sign in again."),
    ("the keyring stays locked", "The keyring of this computer is locked, so your sign-in cannot be saved. Unlock it when the computer asks. Then sign in again."),
    ("no keyring service answers", "No keyring service runs on this computer, so your sign-in cannot be saved. Install one, such as GNOME Keyring or KDE Wallet. Then sign in again."),
    ("retirement was not confirmed", "The server did not confirm that the earlier sign-in ended. Check your connection, then try again."),
    ("remote retirement", "The server did not confirm that the earlier sign-in ended. Check your connection, then try again."),
    ("protected credential removal", "The server ended this sign-in, but it could not be removed from this computer. Close ShellX Drive, open it again, and sign in."),
    ("credential recovery", "An earlier sign-in was not finished. Sign in again with the same server and account."),
    ("removal is pending", REMOVING),
    ("removal must finish", REMOVING),
    ("canceled by Disconnect", "The sign-in ended, because this server is being removed."),
    ("retirement or cleanup is still pending", REMOVING),
    // Launch at login.
    ("launch at login failed", NO_LOGIN_ENTRY),
    ("launch-at-login needs repair", "The app settings were not saved. Check Launch at login, then save again."),
    ("executable path", "ShellX Drive cannot start at login from its folder, because the path has a character that is not allowed there. Move the app to another folder and try again."),
    ("autostart ", "This computer has a login entry for ShellX Drive that the app did not make, so it was left alone. Remove it in the settings of this computer, then try again."),
    // Updates.
    ("desktop update is in progress", "An update of ShellX Drive is being installed. Try again when it has finished."),
    ("desktop update is already in progress", "An update of ShellX Drive is already being installed."),
    // The saved settings.
    ("credential ownership recovery", "Remote agent control of this server does not work now. Unlock the password store of this computer. Then close ShellX Drive and open it again."),
    ("connection state changed", UNREADABLE_SETTINGS),
    ("retained connection state", UNREADABLE_SETTINGS),
    ("saved state file is damaged", "The saved settings of this server cannot be read. The file is damaged, or a newer version of ShellX Drive wrote it. Install the newest version."),
    ("saved state is unavailable", UNREADABLE_SETTINGS),
    ("connection state is unavailable", UNREADABLE_SETTINGS),
];

/// What the rest says in general.
const GENERAL: &[(&str, &str)] = &[
    ("isconnect", REMOVING),
    ("Viewer access", ONLY_VIEW),
    ("no longer allowed to change this root", ONLY_VIEW),
    ("occup", "Something else already has this name, so nothing was overwritten. Rename or move it, then try again."),
    ("review", "This item changed after the question was asked, so nothing was done. Choose Sync now, then answer again."),
    ("root authority", "Your access to this location changed, and your files here were left alone. Choose Sync now to check it again."),
    ("root access", "Your access to this location ended. Your files here were left alone."),
    ("not a regular file", "{} is not a normal file or folder. Move it out of your local Drive folder, then sync again."),
    (" disappeared ", CHANGED),
    (" changed ", CHANGED),
];

/// The history keeps its sentences, also those of earlier versions, so they are
/// put into plain words where they are shown.
const HISTORY: &[(&str, &str)] = &[
    ("reconciliation completed", "Sync finished."),
    ("Mirror completed safely", "Sync finished."),
    (
        "Offline; retry remains available",
        "The server could not be reached. ShellX Drive tries again by itself.",
    ),
    (
        "other locations continued and retry remains",
        "The server could not be reached for one location. The others went on.",
    ),
    (
        "did not finish syncing; other locations",
        "One location did not finish syncing. The others went on.",
    ),
    (
        "sync cycle reached its resource limit",
        "There was too much for one sync. The next one goes on.",
    ),
    (
        "retained local Drive root to recovery",
        "The local folder of this location was moved to recovery. Nothing was changed in Drive.",
    ),
    ("Moved the Drive item to trash", "Moved to Drive trash."),
    ("Restored the Drive copy locally", "Restored from Drive."),
    (
        "Moved the local copy to the recovery area",
        "Moved the local copy to recovery.",
    ),
    ("Restored the Drive item from trash", "Restored to Drive."),
    (
        "Nothing is left to decide",
        "No questions are left. The next sync does the rest.",
    ),
    (
        "a decision is still needed",
        "Checked again. A question is still open.",
    ),
    (
        "Files changed during this sync",
        "This changed during the sync. The next sync goes on with it.",
    ),
];

pub fn saved_result_for_person(saved: &str) -> String {
    HISTORY
        .iter()
        .find(|(piece, _)| saved.contains(piece))
        .map_or(saved, |(_, text)| *text)
        .to_string()
}

const CHANGED: &str =
    "Something changed at the same moment, so ShellX Drive stopped before this step. Try again.";
const TOO_MUCH: &str = "This location has too much in it for one sync. Delete what you do not need in Drive on the web, or ask your administrator for a second workspace.";
const TOO_MUCH_UP: &str = "There is too much to upload in one sync. Move some of the new files out of your local Drive folder. When the rest is in Drive, put them back.";
const TOO_MUCH_BACK: &str = "This is too much to restore in one step, so nothing was restored. It is still in Drive. You can download it in Drive on the web.";
const MANY_LOCATIONS: &str = "This account has more locations than the app can list. The ones here go on syncing, but you cannot add more.";
const OLD_CONNECTION: &str = "A much older version of ShellX Drive connected this folder. Remove this server and add it again. Your files stay in their folders.";
const UNCONFIRMED: &str = "Drive did not confirm how this ended. Choose Sync now to see it.";
const NOT_HERE: &str =
    "This server or location is not in the app any more. Open Servers and try again.";
const STILL_STOPPING: &str = "The sync is still stopping. Try again in a moment.";
const UNREADABLE_SETTINGS: &str =
    "The saved settings of this server cannot be read. Close ShellX Drive and open it again.";
const ENDS_BADLY: &str = "The name of {} ends with a space or a dot, which Windows does not allow. Rename it, then sync again.";
const NOT_ON_WINDOWS: &str = "The name of {} has a character that Windows does not allow, such as : ? or *. Rename it, then sync again.";
const OF_WINDOWS: &str = "Windows does not allow the name of {}. Rename it, then sync again.";
const NAME_TOO_LONG: &str = "The name of {} is too long. Shorten it, then sync again.";
const PATH_TOO_LONG: &str =
    "The names of {} and its folders are too long together. Shorten them, then sync again.";
const ONE_NAME: &str = "{} and another item have nearly the same name, and Windows or macOS takes both for one. Rename one of them, then sync again.";
const LINK: &str = "{} is a link, or the same file under a second name. Drive does not sync these. Put a normal copy in its place, then sync again.";
const OTHER_LOCATION: &str = "{} belongs to another location or server. Nothing was changed. Put the right folder back, or choose another. If that server is not used any more, move your files out of this folder and delete it.";
const OTHER_DISK: &str = "A folder in your local Drive folder is on another disk. All folders of a server must be on one disk. Move it, or choose another folder in Edit server.";
const NOT_PRIVATE: &str = "The hidden work folder of ShellX Drive cannot be kept private on this disk, so nothing was changed. Disks with the FAT32 or exFAT format cannot do this. Choose a folder on another disk.";
const OPEN_FILE: &str = "Other users of this computer can open a file that ShellX Drive keeps private, so the app did not use it. Let only your own account open it, then try again.";
const NO_LOGIN_ENTRY: &str = "Launch at login could not be changed. Look in the settings of this computer whether ShellX Drive may start at login, then try again.";
const OVERLAP: &str = "This folder is already used for Drive, or it is inside or around a folder that is. Choose a separate folder.";
const SAME_ACCOUNT: &str = "Sign in with the same server and account as before. To use another account, add it as a new server.";
const REMOVING: &str =
    "Removing this server is not finished. Choose \u{201c}Remove server\u{201d} again.";
const ONLY_VIEW: &str =
    "You can only view this shared location, so nothing was changed in Drive. Ask its owner for the right to edit.";

#[cfg(target_os = "linux")]
const SIGN_IN_STORE: &str = "your keyring";
#[cfg(target_os = "macos")]
const SIGN_IN_STORE: &str = "your login keychain";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const SIGN_IN_STORE: &str = "Windows Credential Manager";

impl DesktopError {
    /// The text for the window. The technical one stays available as `Display`.
    pub fn for_person(&self) -> String {
        match self {
            Self::SyncAlreadyRunning => {
                "A sync is running. Try again when it has finished.".to_string()
            }
            Self::SyncCancelledForDisconnect => {
                "The sync stopped, because you chose Pause, a sign-in, an update or Remove server."
                    .to_string()
            }
            Self::SyncPaused => "Sync is paused. Choose \u{201c}Resume sync\u{201d} first.".to_string(),
            Self::ReviewPending => {
                "A question about your files is waiting. Answer it, then choose Sync now."
                    .to_string()
            }
            Self::NeedsSetup => "No location is connected yet. Add a server first.".to_string(),
            Self::NeedsReconnect => {
                "Sign in again to go on syncing. Your files stay where they are.".to_string()
            }
            Self::LocalFolderNotEmpty(path) => format!(
                "\u{201c}{}\u{201d} is not empty, and hidden files count too. Choose an empty folder, or move its files somewhere else first and move back what is missing after the first sync.",
                path.display()
            ),
            Self::UnsafeLink(path) => about(LINK, &path.display().to_string()),
            Self::UnknownRemoteRoot(_) => {
                "The folder of this location is not in Drive any more. Look for it in Drive on the web."
                    .to_string()
            }
            Self::RemoteParentCycle(_) => unexpected(self),
            Self::CaseCollision(path) => format!(
                "Another item in Drive has the name of \u{201c}{path}\u{201d}, or nearly the same, and Windows or macOS takes both for one. Rename one of them in Drive on the web, then sync again."
            ),
            Self::InvalidServerUrl(_) => {
                "This is not a server address. Enter the full address, such as https://drive.example.com."
                    .to_string()
            }
            Self::Server { status, .. } => server_answer(*status),
            Self::AccountAlreadyHere { name, .. } => {
                format!("This account of this server is already here as \u{201c}{name}\u{201d}.")
            }
            Self::RootDiscoveryOverflow => MANY_LOCATIONS.to_string(),
            Self::ChangedDuringSync => {
                "This item changed in Drive during the sync. The next sync goes on from there."
                    .to_string()
            }
            // These are sentences already, and stand in questions and messages too.
            Self::StorageLimitReached | Self::AppDataNotSaved(_) | Self::NoRoomForCopy { .. } => {
                self.to_string()
            }
            Self::InUse(path) => format!(
                "\u{201c}{}\u{201d} is open in another program. Close it there, then try again.",
                path.display()
            ),
            Self::WentAway(path) => format!(
                "\u{201c}{}\u{201d} was moved, renamed or deleted in the meantime. Try again.",
                path.display()
            ),
            Self::SyncCycleBudgetExceeded(_) => {
                "There was too much for one sync. The next one goes on from here.".to_string()
            }
            Self::UnsafePath(text) => for_text(text).unwrap_or_else(|| unexpected(self)),
            Self::InvalidState(text) => for_text(text).unwrap_or_else(|| unexpected(self)),
            // No name is in these, and a colon stands before the exact reason.
            Self::Credential(text) => look_up(text, text, "").unwrap_or_else(|| {
                    format!("Your sign-in could not be saved in or read from {SIGN_IN_STORE}. Unlock it, then try again.")
                }),
            Self::Io(error) => file_error(error),
            Self::Json(_) => unexpected(self),
            Self::Http(_) => {
                "The server cannot be reached. Check your connection and the server address, then try again."
                    .to_string()
            }
        }
    }
}

/// The same for an error that was saved as text, also by an older version.
pub fn saved_error_for_person(saved: &str) -> String {
    let text = if let Some(text) = saved.strip_prefix("unsafe local path: ") {
        saved_item(text).or_else(|| for_text(text))
    } else if let Some(text) = saved.strip_prefix("credential store error: ") {
        look_up(text, text, "")
    } else {
        for_text(saved)
    };
    text.unwrap_or_else(|| saved.to_string())
}

/// Up to 0.1.17 the name of an item stood in front of its reason, without
/// quotation marks. These are the beginnings of all reasons.
fn saved_item(text: &str) -> Option<String> {
    let (name, reason) = text.rsplit_once(": ")?;
    let reasons = [
        "a Windows ",
        "name ",
        "path ",
        "contains Unicode",
        "it is a symbolic link",
        "it has more than one",
    ];
    let is_reason = reasons.iter().any(|begin| reason.starts_with(begin));
    is_reason.then(|| known(KNOWN, reason, name)).flatten()
}

fn for_text(text: &str) -> Option<String> {
    let (words, name) = words_to_look_up(text);
    look_up(text, &words, name)
}

fn look_up(text: &str, words: &str, name: &str) -> Option<String> {
    if is_for_person(text, words) {
        return Some(text.to_string());
    }
    known(KNOWN, words, name).or_else(|| known(GENERAL, words, name))
}

/// A name that a person gave (server, file, folder, location) never chooses the
/// text: it stands in quotation marks or behind the first colon of a technical
/// text, and only the rest is looked up. Returns that rest, and the name.
///
/// Not for finding secrets, see `text_to_search_for_secrets`.
fn words_to_look_up(technical: &str) -> (String, &str) {
    let (open, close) = ('\u{201c}', '\u{201d}');
    let colon = technical.find(": ").unwrap_or(technical.len());
    match technical.split_once(open) {
        Some((before, rest)) if before.len() < colon => {
            // Up to the last mark, because a name can have such marks too. A
            // saved text can be cut off in the middle of the name.
            let (name, after) = rest.rsplit_once(close).unwrap_or((rest, ""));
            (format!("{before}{after}"), name)
        }
        _ => {
            let (words, name) = technical.split_once(": ").unwrap_or((technical, ""));
            (words.to_string(), name)
        }
    }
}

/// Everything except what stands in quotation marks. Only our own code writes
/// these, around names. A secret would stand behind a colon, so that part stays,
/// other than in `words_to_look_up`.
pub(crate) fn text_to_search_for_secrets(message: &str) -> String {
    let mut parts = message.split('\u{201c}');
    let mut searched = parts.next().unwrap_or_default().to_string();
    for part in parts {
        // Up to the next mark: what is between two names is searched too.
        searched.push_str(part.split_once('\u{201d}').map_or(part, |(_, after)| after));
    }
    searched
}

/// Texts for people are sentences: a capital letter or a name in front, and a
/// full stop. The technical ones are not. `words` is the text without its name.
fn is_for_person(text: &str, words: &str) -> bool {
    let begins = text
        .chars()
        .next()
        .is_some_and(|first| first.is_uppercase() || first == '\u{201c}');
    let technical = [
        "isconnect",
        "credentials were kept",
        "sync remains paused for recovery",
        "protected credential removal",
        "staged for recovery",
        "retained connection state",
        "(os error",
    ];
    begins
        && (words.ends_with('.') || words.contains(". "))
        && !technical.iter().any(|piece| words.contains(piece))
}

fn known(texts: &[(&str, &str)], words: &str, name: &str) -> Option<String> {
    let mut texts = texts.iter();
    let (_, text) = texts.find(|(piece, _)| words.contains(piece))?;
    Some(about(text, name))
}

fn about(text: &str, named: &str) -> String {
    let named = if named.is_empty() {
        "one item".to_string()
    } else {
        format!("\u{201c}{named}\u{201d}")
    };
    let text = text.replace("{}", &named);
    let mut rest = text.chars();
    let first = rest.next().into_iter().flat_map(char::to_uppercase);
    first.chain(rest).collect()
}

/// Nobody has seen this one, so the technical text is all there is to report.
fn unexpected(error: &DesktopError) -> String {
    format!("This did not work. Try again. If it happens again, report this text: {error}")
}

fn server_answer(status: u16) -> String {
    match status {
        401 => "The server did not accept this sign-in. Check your email, password and code."
            .to_string(),
        403 => "Your account has no access to this in Drive. Ask its owner.".to_string(),
        404 | 410 => "Drive does not have this any more, or your access ended.".to_string(),
        409 | 412 => "This changed in Drive at the same moment. Try again.".to_string(),
        // Of the server: a file over 2 GB, or more than 10,000 files and folders in a
        // workspace. When one is added, those in the trash count too. A proxy in front
        // of it answers so when a part is too long for it.
        413 => "This is too much for Drive: a file is too large, or there are too many files and folders. Move large files out, or delete what you do not need and empty the trash in Drive on the web."
            .to_string(),
        507 => "Drive has no room for this. Free some space in Drive, then try again.".to_string(),
        429 => "The server asks for a pause. Wait a minute, then try again.".to_string(),
        500..=599 => "The server has a problem at the moment. Try again later.".to_string(),
        _ => format!("The server did not accept this (answer {status}). Try again."),
    }
}

fn file_error(error: &std::io::Error) -> String {
    // Windows: another program has the file open and does not share it.
    if cfg!(target_os = "windows") && matches!(error.raw_os_error(), Some(32 | 33)) {
        return "Another program has a file open. Close it there, then try again.".to_string();
    }
    match error.kind() {
        ErrorKind::NotFound => "A file or folder is not there any more. Try again.".to_string(),
        ErrorKind::PermissionDenied => {
            "This computer did not let ShellX Drive use a file or folder. Check who may change it, then try again.".to_string()
        }
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
            "This disk is full. Free some space, then try again.".to_string()
        }
        ErrorKind::ReadOnlyFilesystem => {
            "This disk can only be read. Choose a folder on another disk.".to_string()
        }
        _ => format!("A file could not be read or written. Try again. The computer says: {error}"),
    }
}

#[cfg(test)]
mod tests;
