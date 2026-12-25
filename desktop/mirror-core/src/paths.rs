use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::{error::Result, hex_digest, DesktopError};

mod boundary;
mod disk_format;
mod leftovers;
#[cfg(test)]
mod leftovers_tests;
mod names;
mod new_location;
#[cfg(target_os = "windows")]
mod private_staging;
mod remote;
mod staging;
#[cfg(test)]
mod staging_tests;
#[cfg(unix)]
mod unix_staging;

#[cfg(target_os = "windows")]
use boundary::is_windows_reparse_point;
pub use boundary::{
    capture_local_operation_boundary, ensure_local_operation_boundary,
    ensure_single_linked_regular_file, ensure_tree_has_no_links, verify_local_operation_boundary,
    LocalOperationBoundary,
};
pub(crate) use boundary::{ensure_not_link, open_local_regular_file};
pub use disk_format::ensure_disk_can_sync;
#[cfg(unix)]
pub use leftovers::remove_second_names;
pub use leftovers::{
    ensure_only_leftovers, is_finder_file, remove_empty_folders, remove_leftovers, remove_location,
};
pub use names::{
    composed, is_same_place, name_in_the_way, place_key, validate_local_relative, PathIssue,
};
pub(crate) use names::{is_refused_name, is_unsynced_path};
use names::{why_not, MAX_PATH_DEPTH, MAX_WINDOWS_PATH_CHARS, TOO_LONG_TOGETHER};
pub use new_location::{
    ensure_empty_local_root, ensure_folder_for_new_location, folder_of_another_connection,
    folder_without_marker,
};
pub use remote::{inspect_remote_paths, map_remote_paths, RemotePathIssue, RemotePathMapping};
#[cfg(target_os = "windows")]
use staging::pin_windows_absolute_directory_chain;
#[cfg(target_os = "macos")]
pub use staging::protect_new_private_staging_file;
#[cfg(test)]
use staging::STAGING_RETAINED_MARKER;
use staging::{
    batch_prefix, disk_keeps_nothing_private, open_to_others, path_binding, staging_pair_binding,
    DOWNLOAD_STAGING_DIR, RESTORE_STAGING_DIR, STAGING_BATCH_MARKER, STAGING_NAMESPACE_HEX_CHARS,
    STAGING_ROOT_MARKER, STAGING_SCHEMA, UPLOAD_STAGING_DIR,
};
pub use staging::{
    download_staging_root, ensure_private_staging_directory, initialize_owned_staging_root,
    remove_interrupted_transfers, restore_staging_root, upload_staging_root,
    validate_private_staging_file, OwnedStagingRoot, PAYLOAD, SET_ASIDE,
};
#[cfg(unix)]
pub use unix_staging::names_in_folder;

/// Encode an admitted absolute path for a pathname-based Windows API without
/// depending on the process manifest or the host's long-path policy. This is
/// lexical conversion only: it does not follow links or replace caller pins.
#[cfg(target_os = "windows")]
pub fn windows_absolute_path_wide(path: &Path) -> Result<Vec<u16>> {
    use std::{os::windows::ffi::OsStrExt, path::Prefix};

    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(DesktopError::UnsafePath(
            "Windows API path must be absolute without parent traversal".to_string(),
        ));
    }
    if path.as_os_str().encode_wide().any(|unit| unit == 0) {
        return Err(DesktopError::UnsafePath(
            "Windows API path contains a NUL".to_string(),
        ));
    }
    // Normalize ordinary Win32 separators and dot components before adding
    // the verbatim prefix, whose parser deliberately performs no expansion.
    let absolute = std::path::absolute(path)?;
    let wide = absolute.as_os_str().encode_wide().collect::<Vec<_>>();
    let mut extended = match absolute.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => r"\\?\".encode_utf16().chain(wide).collect::<Vec<_>>(),
            Prefix::UNC(_, _) => r"\\?\UNC\"
                .encode_utf16()
                .chain(wide.into_iter().skip(2))
                .collect(),
            Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _) | Prefix::Verbatim(_) => wide,
            _ => {
                return Err(DesktopError::UnsafePath(
                    "Windows API path uses an unsupported device namespace".to_string(),
                ));
            }
        },
        _ => {
            return Err(DesktopError::UnsafePath(
                "Windows API path has no absolute namespace".to_string(),
            ));
        }
    };
    extended.push(0);
    Ok(extended)
}

/// The path of `item` in the folder `root`, letter by letter. Windows reads an ordinary
/// path in its own way: it leaves out a dot or a space at the end of a name and takes
/// `nul` for a device. An item can have such a name all the same, from Linux or an
/// archive, and by an ordinary path Windows finds another item or none.
pub(crate) fn exact_path(root: &Path, item: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    let root = {
        use std::os::windows::ffi::OsStringExt;
        let mut root = windows_absolute_path_wide(root)?;
        root.pop();
        PathBuf::from(OsString::from_wide(&root))
    };
    Ok(root.join(item))
}

pub const PAIR_MARKER_FILE: &str = ".shellx-drive-pair.json";
