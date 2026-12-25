//! What a story needs from the system: rights, links, a rename that never replaces,
//! and a process that kills itself. The rest of the stories is the same everywhere.

use std::{
    ffi::CString,
    fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, MetadataExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
};

use shellx_drive_desktop_core::{
    DesktopState, DirectoryIdentity, FakeCredentialStore, PairMarker, StateStore,
};

use crate::{
    application::{unix_uninstall::remote::retire_remote_credentials_from, Runtime},
    platform::unix::filesystem::UnixRootGuard,
};

/// What curl needs besides the address and the certificate.
pub(super) const CURL: &[&str] = &[];

/// Whether a person can give an item here this name.
pub(super) fn may_be_here(_name: &str) -> bool {
    true
}

/// Never over another item, also not over one that has just come from Drive.
pub(super) fn rename_new(from: &Path, to: &Path) -> bool {
    let name = |path: &Path| CString::new(path.as_os_str().as_bytes()).unwrap();
    let (from, to) = (name(from), name(to));
    let (from, to) = (from.as_ptr(), to.as_ptr());
    #[cfg(target_os = "linux")]
    let renamed = {
        let here = libc::AT_FDCWD;
        unsafe { libc::syscall(libc::SYS_renameat2, here, from, here, to, 1) }
    };
    #[cfg(target_os = "macos")]
    let renamed = unsafe { libc::renamex_np(from, to, libc::RENAME_EXCL) };
    renamed == 0
}

/// Nobody may read this item any more.
pub(in crate::application) fn close(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).ok();
}

/// The usual rights of a file or a folder again.
pub(in crate::application) fn open(path: &Path) {
    let folder = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let mode = if folder { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).ok();
}

/// Here no program can lock a file for others, so nobody may read it at all.
pub(super) fn lock(path: &Path) -> Option<fs::File> {
    close(path);
    None
}

pub(super) fn unlock(_: Option<fs::File>, path: &Path) {
    open(path);
}

pub(super) fn is_closed(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.mode() & 0o700 == 0)
}

/// A link at `at` that leads to `target`.
pub(super) fn link(target: &Path, at: &Path) -> io::Result<()> {
    symlink(target, at)
}

pub(super) fn remove_link(at: &Path) -> io::Result<()> {
    fs::remove_file(at)
}

/// How many names this file has.
pub(super) fn names_of(path: &Path) -> u64 {
    fs::symlink_metadata(path).map_or(0, |metadata| metadata.nlink())
}

/// The process ends here, without a last word.
pub(super) fn kill_myself() {
    unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
}

pub(super) fn was_killed(status: ExitStatus) -> bool {
    status.signal() == Some(libc::SIGKILL)
}

/// Which folder a new location is, as the app sees it.
pub(in crate::application) fn identity_of(folder: &Path) -> DirectoryIdentity {
    let guard = UnixRootGuard::acquire(folder, None).unwrap();
    guard.identity().clone()
}

/// The app's own mark in a location.
pub(in crate::application) fn mark(folder: &Path, marker: &PairMarker) {
    let guard = UnixRootGuard::acquire(folder, None).unwrap();
    guard.write_or_recognize_pair_marker(marker).unwrap();
}

/// What Remove server does in Drive, before it changes anything here.
pub(super) async fn sign_out(
    store: StateStore,
    mut state: DesktopState,
    saved: FakeCredentialStore,
) -> shellx_drive_desktop_core::Result<()> {
    let none = FakeCredentialStore::default();
    retire_remote_credentials_from(&store, &mut state, &saved, &none, false).await
}

/// What the app does before every pass and every answer.
pub(super) async fn begin(runtime: &Runtime) -> shellx_drive_desktop_core::Result<()> {
    #[cfg(target_os = "linux")]
    use crate::application::linux::roots as system;
    #[cfg(target_os = "macos")]
    use crate::application::macos::pairing as system;
    system::refresh_authorized_roots(runtime).await
}
