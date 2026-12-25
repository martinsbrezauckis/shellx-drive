//! How the app writes the files it keeps from one run to the next.

use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::Duration,
};

use crate::{DesktopError, Result};

/// Every saved file of this folder is written this way, with the same rights.
/// After a power cut it is still there only when the disk was waited for.
pub(crate) fn replace_file(path: &Path, bytes: &[u8], wait_for_disk: bool) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        DesktopError::InvalidState("state path has no parent directory".to_string())
    })?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".shellx-drive-state-")
        .suffix(".next")
        .tempfile_in(parent)?;
    temporary.write_all(bytes)?;
    if wait_for_disk {
        temporary.as_file().sync_all()?;
    }
    let mut next = Some(temporary);
    while_held(|| {
        let temporary = next.take().ok_or(io::ErrorKind::NotFound)?;
        temporary.persist(path).map(drop).map_err(|error| {
            next = Some(error.file);
            error.error
        })
    })?;
    Ok(())
}

/// Together 300 ms and no more: the state is saved while the coordinator is
/// locked.
const WAITS: [Duration; 5] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
    Duration::from_millis(150),
];

/// On Windows a virus scanner or a backup program that looks into a file keeps
/// others from replacing it, and some keep them from reading it. That is over in a
/// moment, so `step` is tried again. The other systems have no such error.
pub(crate) fn while_held<T>(step: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    repeat(cfg!(windows), std::thread::sleep, step)
}

fn repeat<T>(
    windows: bool,
    mut wait: impl FnMut(Duration),
    mut step: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    for time in WAITS {
        match step() {
            Err(error) if windows && is_held(&error) => wait(time),
            done => return done,
        }
    }
    step()
}

/// ERROR_ACCESS_DENIED, the answer when an open file is to be replaced,
/// ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
fn is_held(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(test)]
#[path = "saved_file_tests.rs"]
pub(crate) mod tests;
