//! Exact, non-secret pairing-marker lifecycle below a selected root descriptor.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use shellx_drive_desktop_core::{
    ensure_single_linked_regular_file, folder_of_another_connection, folder_without_marker,
    DesktopError, DirectoryIdentity, PairMarker, PairMarkerDisposition, Result as CoreResult,
};

use super::{
    descriptor::{create_regular_file_at, open_regular_file_at, unlink_at},
    UnixRootGuard,
};

pub(super) const PAIR_MARKER_FILE: &str = ".shellx-drive-pair.json";
const MAX_MARKER_BYTES: u64 = 64 * 1024;
static NEXT_MARKER_TEMP: AtomicU64 = AtomicU64::new(0);

pub(super) fn write_or_recognize(
    guard: &UnixRootGuard,
    marker: &PairMarker,
) -> CoreResult<PairMarkerDisposition> {
    if let Some(existing) = read_marker(&guard.root)? {
        return if existing == *marker {
            Ok(PairMarkerDisposition::ExistingIdentical)
        } else {
            Err(folder_of_another_connection(&guard.path))
        };
    }
    let bytes = serde_json::to_vec(marker)?;
    if bytes.len() as u64 > MAX_MARKER_BYTES {
        return Err(DesktopError::InvalidState(
            "pair marker exceeds its size limit".to_string(),
        ));
    }
    let temporary = OsString::from(format!(
        ".shellx-drive-pair.{}.{}.next",
        std::process::id(),
        NEXT_MARKER_TEMP.fetch_add(1, Ordering::AcqRel)
    ));
    let result = (|| {
        let mut file = create_regular_file_at(&guard.root, &temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        super::descriptor::link_at(
            &guard.root,
            &temporary,
            &guard.root,
            OsStr::new(PAIR_MARKER_FILE),
        )?;
        unlink_at(&guard.root, &temporary)
    })();
    if result.is_err() {
        let _ = unlink_at(&guard.root, &temporary);
    }
    result.map(|()| PairMarkerDisposition::Created)
}

pub(super) fn require_exact(guard: &UnixRootGuard, marker: &PairMarker) -> CoreResult<()> {
    match read_marker(&guard.root)? {
        Some(existing) if existing == *marker => Ok(()),
        Some(_) => Err(folder_of_another_connection(&guard.path)),
        None => Err(folder_without_marker(&guard.path)),
    }
}

pub(super) fn remove_exact(folder: &fs::File, marker: &PairMarker) -> CoreResult<bool> {
    match read_marker(folder)? {
        None => Ok(false),
        Some(existing) if existing == *marker => {
            unlink_at(folder, OsStr::new(PAIR_MARKER_FILE))?;
            Ok(true)
        }
        Some(_) => Err(DesktopError::UnsafePath(
            "the pair marker belongs to another Drive location, so it was not removed".to_string(),
        )),
    }
}

/// Whether this open folder holds the marker of a pairing with this identity.
/// One that cannot be read proves nothing.
pub(super) fn is_for(folder: &fs::File, identity: &DirectoryIdentity) -> bool {
    let marker = read_marker(folder).ok().flatten();
    marker.is_some_and(|marker| marker.local_root_identity.as_ref() == Some(identity))
}

fn read_marker(root: &fs::File) -> CoreResult<Option<PairMarker>> {
    let mut file = match open_regular_file_at(root, OsStr::new(PAIR_MARKER_FILE)) {
        Ok(file) => file,
        Err(DesktopError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    ensure_single_linked_regular_file(&file, Path::new(PAIR_MARKER_FILE))?;
    let size = file.metadata()?.len();
    if size > MAX_MARKER_BYTES {
        return Err(DesktopError::UnsafePath(
            "pair marker exceeds its size limit".to_string(),
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    Read::by_ref(&mut file)
        .take(MAX_MARKER_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MARKER_BYTES {
        return Err(DesktopError::UnsafePath(
            "pair marker exceeds its size limit".to_string(),
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| DesktopError::UnsafePath("pair marker is malformed".to_string()))
}
