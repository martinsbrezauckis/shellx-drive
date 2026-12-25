//! The same as `system.rs` for Windows, where a program can also hold a file or a
//! folder so that others cannot read, replace or rename it.

use std::{
    fs, io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

use shellx_drive_desktop_core::{
    DesktopState, DirectoryIdentity, FakeCredentialStore, PairMarker, StateStore,
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        GetFileInformationByHandle, MoveFileExW, BY_HANDLE_FILE_INFORMATION,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Threading::{GetCurrentProcess, TerminateProcess},
};

use super::super::{
    disconnect_retirement::retire_stored_credentials_for_disconnect, pair_marker,
    pair_root_identity, root_sync,
};
use crate::application::{runtime::tests::TestPlatform, Runtime};

/// The test server has a certificate of its own.
pub(super) const CURL: &[&str] = &["--ssl-no-revoke"];

const KILLED: u32 = 9;

/// Explorer refuses these names.
pub(super) fn may_be_here(name: &str) -> bool {
    !matches!(name, "CON" | "d." | "a:b" | "nul.txt")
}

pub(super) fn rename_new(from: &Path, to: &Path) -> bool {
    let wide = |path: &Path| {
        let path = path.as_os_str().encode_wide();
        path.chain([0]).collect::<Vec<_>>()
    };
    let (from, to) = (wide(from), wide(to));
    unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) != 0 }
}

fn icacls(path: &Path, change: &[&str]) {
    let mut command = Command::new("icacls.exe");
    let done = command.arg(path).args(change).output().unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// Nobody may read this item any more.
pub(in crate::application) fn close(path: &Path) {
    icacls(path, &["/deny", "*S-1-1-0:(F)"]);
}

pub(in crate::application) fn open(path: &Path) {
    if is_closed(path) {
        icacls(path, &["/remove:d", "*S-1-1-0"]);
    }
}

pub(super) fn is_closed(path: &Path) -> bool {
    let opened = match path.is_dir() {
        true => fs::read_dir(path).map(|_| ()),
        false => fs::File::open(path).map(|_| ()),
    };
    opened.is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
}

/// A junction, which everybody may make. It leads to a folder.
pub(super) fn link(target: &Path, at: &Path) -> io::Result<()> {
    // To this program a slash in a path begins an option.
    let [at, target] = [at, target].map(|path| path.components().collect::<PathBuf>());
    let mut command = Command::new("cmd.exe");
    let made = command
        .args(["/d", "/c", "mklink", "/J"])
        .args([at, target]);
    match made.output()?.status.success() {
        true => Ok(()),
        false => Err(io::ErrorKind::AlreadyExists.into()),
    }
}

pub(super) fn remove_link(at: &Path) -> io::Result<()> {
    fs::remove_dir(at)
}

pub(super) fn names_of(path: &Path) -> u64 {
    let mut about = BY_HANDLE_FILE_INFORMATION::default();
    let file = fs::OpenOptions::new().access_mode(0).open(path);
    let known = file.is_ok_and(
        |file| unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut about) } != 0,
    );
    if known {
        u64::from(about.nNumberOfLinks)
    } else {
        0
    }
}

pub(super) fn kill_myself() {
    unsafe { TerminateProcess(GetCurrentProcess(), KILLED) };
}

/// By itself or by the story, see `Child::kill`. A test that fails ends with 101.
pub(super) fn was_killed(status: ExitStatus) -> bool {
    matches!(status.code(), Some(1 | 9))
}

pub(in crate::application) fn identity_of(folder: &Path) -> DirectoryIdentity {
    let chain = pair_root_identity::open_identity_chain(folder).unwrap();
    chain.identities.last().unwrap().clone()
}

pub(in crate::application) fn mark(folder: &Path, marker: &PairMarker) {
    pair_marker::write_or_recognize(folder, marker).unwrap();
}

/// What Remove server does in Drive, before it changes anything here.
pub(super) async fn sign_out(
    store: StateStore,
    mut state: DesktopState,
    saved: FakeCredentialStore,
) -> shellx_drive_desktop_core::Result<()> {
    let platform = Box::new(TestPlatform(saved));
    let runtime = Runtime::from_loaded_state(platform, store, state.clone());
    retire_stored_credentials_for_disconnect(&runtime, &mut state, None).await
}

/// What the app does before every pass and every answer.
pub(super) async fn begin(runtime: &Runtime) -> shellx_drive_desktop_core::Result<()> {
    root_sync::refresh_authorized_roots(runtime).await
}

/// Another program has this item open, as long as the answer lives.
pub(super) fn hold(path: &Path, others_may: usize) -> Option<fs::File> {
    let mut open = fs::OpenOptions::new();
    open.read(true).share_mode(MANNERS[others_may]);
    open.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    open.open(path).ok()
}

/// Everybody can still open the file, but reading it fails.
pub(super) fn lock(path: &Path) -> Option<fs::File> {
    let file = fs::File::open(path).unwrap();
    file.lock().unwrap();
    Some(file)
}

pub(super) fn unlock(locked: Option<fs::File>, _: &Path) {
    drop(locked);
}

/// What such a program permits: nothing, as some editors do; reading, as Word does;
/// writing too, as most programs do; and everything, as a virus scanner does.
pub(super) const MANNERS: [u32; 4] = [
    0,
    FILE_SHARE_READ,
    FILE_SHARE_READ | FILE_SHARE_WRITE,
    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
];
