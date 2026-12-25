//! Physical Windows identity guard for configured desktop sync roots.

use std::{fs, io::ErrorKind, mem::size_of, os::windows::io::AsRawHandle, path::Path};

use shellx_drive_desktop_core::{
    is_open_elsewhere, DesktopError, DesktopState, PairMarker, Result as CoreResult,
    WindowsDirectoryIdentity,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileIdInfo, GetFileInformationByHandleEx, FILE_ID_INFO,
};

use super::pair_marker;
use super::transfer_execution::{look_at_absolute_directory_chain, pin_absolute_directory_chain};

pub(super) struct PairRootGuard {
    pub(super) required_identity: WindowsDirectoryIdentity,
    pub(super) _chains: Vec<DirectoryIdentityChain>,
}

pub(super) struct DirectoryIdentityChain {
    pub(super) path: std::path::PathBuf,
    pub(super) identities: Vec<WindowsDirectoryIdentity>,
    _handles: Vec<fs::File>,
}

/// Pin every available configured root and reject physical equality or
/// containment. The selected/new root is mandatory; an absent inactive root
/// is harmless until it becomes available, when every action checks again.
/// So is one that this account may not open.
pub(super) fn guard_configured_pair_roots(
    state: &DesktopState,
    required_root: &Path,
) -> CoreResult<PairRootGuard> {
    let mut roots = state
        .pairs()
        .map(|pair| pair.local_root.clone())
        .collect::<Vec<_>>();
    if !roots.iter().any(|root| root == required_root) {
        roots.push(required_root.to_path_buf());
    }
    let mut chains = Vec::with_capacity(roots.len());
    for root in roots {
        let required = root == required_root;
        let chain = match required {
            true => open_identity_chain(&root).map_err(|error| about_location(&root, error)),
            false => identities_of(&root),
        };
        match chain {
            Ok(chain) => chains.push(chain),
            Err(DesktopError::Io(error))
                if !required
                    && matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::PermissionDenied
                    ) => {}
            Err(error) => return Err(error),
        }
    }
    reject_overlapping_chains(&chains)?;
    let required_identity = chains
        .iter()
        .find(|chain| chain.path == required_root)
        .and_then(|chain| chain.identities.last())
        .cloned()
        .ok_or_else(|| missing_root_identity("selected"))?;
    if let Some(pair) = state.pairs().find(|pair| pair.local_root == required_root) {
        verify_expected_root(
            required_root,
            &required_identity,
            pair.local_root_identity.as_ref(),
            &PairMarker::from(pair),
        )?;
    }
    Ok(PairRootGuard {
        required_identity,
        _chains: chains,
    })
}

/// None when the exact folder is gone or another one now has its path. Nothing
/// of the removed connection is left there then, and the path stays untouched.
pub(super) fn guard_disconnected_pair_root(
    root: &Path,
    marker: &PairMarker,
) -> CoreResult<Option<PairRootGuard>> {
    let chain = match open_identity_chain(root) {
        Err(DesktopError::Io(error)) if error.kind() == ErrorKind::NotFound => return Ok(None),
        chain => chain?,
    };
    let required_identity = chain
        .identities
        .last()
        .cloned()
        .ok_or_else(|| missing_root_identity("disconnected"))?;
    let expected = marker.local_root_identity.as_ref();
    if expected.is_some_and(|expected| expected != &required_identity) {
        return Ok(None);
    }
    verify_expected_identity(root, &required_identity, expected)?;
    pair_marker::require_exact_or_absent(root, marker)?;
    Ok(Some(PairRootGuard {
        required_identity,
        _chains: vec![chain],
    }))
}

pub(super) fn missing_root_identity(kind: &str) -> DesktopError {
    DesktopError::InvalidState(format!("the {kind} Drive root has no Windows identity"))
}

fn verify_expected_root(
    root: &Path,
    current: &WindowsDirectoryIdentity,
    expected: Option<&WindowsDirectoryIdentity>,
    marker: &PairMarker,
) -> CoreResult<()> {
    verify_expected_identity(root, current, expected)?;
    pair_marker::require_exact(root, marker)
}

pub(super) fn verify_expected_identity(
    root: &Path,
    current: &WindowsDirectoryIdentity,
    expected: Option<&WindowsDirectoryIdentity>,
) -> CoreResult<()> {
    let expected = expected.ok_or_else(|| {
        DesktopError::InvalidState(
            "this Drive location predates physical root binding; pair the folder again".to_string(),
        )
    })?;
    if current != expected {
        return Err(DesktopError::UnsafePath(format!(
            "the configured Drive folder was replaced: {}",
            root.display()
        )));
    }
    Ok(())
}

/// The person has several locations, and the others are all right.
fn about_location(root: &Path, error: DesktopError) -> DesktopError {
    match error {
        DesktopError::Io(error) if is_open_elsewhere(&error) => {
            DesktopError::InUse(root.to_path_buf())
        }
        DesktopError::Io(error) if error.kind() == ErrorKind::PermissionDenied => {
            DesktopError::InvalidState(format!(
                "This computer did not let ShellX Drive open \u{201c}{}\u{201d}. Check who may open it, then try again.",
                root.display()
            ))
        }
        error => error,
    }
}

pub(super) fn open_identity_chain(path: &Path) -> CoreResult<DirectoryIdentityChain> {
    identity_chain(path, pin_absolute_directory_chain(path)?)
}

/// Which folders these are. That may be asked also when another program has one of them
/// open and shares it with nobody, or when this account may not list it.
fn identities_of(path: &Path) -> CoreResult<DirectoryIdentityChain> {
    match open_identity_chain(path) {
        Err(DesktopError::Io(error))
            if is_open_elsewhere(&error) || error.kind() == ErrorKind::PermissionDenied =>
        {
            identity_chain(path, look_at_absolute_directory_chain(path)?)
        }
        chain => chain,
    }
}

fn identity_chain(path: &Path, handles: Vec<fs::File>) -> CoreResult<DirectoryIdentityChain> {
    let identities = handles
        .iter()
        .map(directory_identity)
        .collect::<CoreResult<Vec<_>>>()?;
    Ok(DirectoryIdentityChain {
        path: path.to_path_buf(),
        identities,
        _handles: handles,
    })
}

/// Compare native physical ancestry across independent connection containers.
/// No-follow handles remain live for the complete comparison.
pub(crate) fn validate_connection_folder_identity(
    candidate: &Path,
    reserved: &Path,
) -> CoreResult<()> {
    let candidate = identities_of(candidate)?;
    let reserved = match identities_of(reserved) {
        Ok(chain) => chain,
        Err(DesktopError::Io(error)) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    reject_overlapping_chains(&[candidate, reserved])
}

pub(super) fn directory_identity(file: &fs::File) -> CoreResult<WindowsDirectoryIdentity> {
    let mut info = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(DesktopError::Io(std::io::Error::last_os_error()));
    }
    Ok(WindowsDirectoryIdentity::windows(
        info.VolumeSerialNumber,
        info.FileId.Identifier,
    ))
}

fn reject_overlapping_chains(chains: &[DirectoryIdentityChain]) -> CoreResult<()> {
    for (index, left) in chains.iter().enumerate() {
        let left_root = left
            .identities
            .last()
            .ok_or_else(|| missing_root_identity("configured"))?;
        for right in chains.iter().skip(index + 1) {
            let right_root = right
                .identities
                .last()
                .ok_or_else(|| missing_root_identity("configured"))?;
            if right.identities.contains(left_root) || left.identities.contains(right_root) {
                return Err(DesktopError::InvalidState(format!(
                    "configured local Drive folders resolve to the same or nested Windows directory: {} and {}",
                    left.path.display(),
                    right.path.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "pair_root_identity_tests.rs"]
mod tests;
