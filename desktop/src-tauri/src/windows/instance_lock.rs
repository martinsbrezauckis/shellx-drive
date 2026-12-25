//! Cross-process admission for state and Credential Manager mutations.

use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use shellx_drive_desktop_core::{
    private_state_directory, validate_private_staging_file, Result as CoreResult,
};

use windows_sys::Win32::{
    Foundation::{ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE},
    Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL, WRITE_DAC, WRITE_OWNER},
};

const INSTANCE_LEASE_FILE: &str = "desktop-instance-v1.lock";
/// An app that is still starting hears a second start only a moment later.
const STARTING_APP_WAIT: Duration = Duration::from_secs(10);

/// Holding this no-share handle serializes every state and credential mutation
/// across terminal sessions for the same Windows user. Its protected parent
/// prevents a different user from pre-creating this admission object.
pub(super) struct DesktopInstanceLease {
    _file: fs::File,
}

impl DesktopInstanceLease {
    /// For the start of the app: ends as soon as the running app has answered.
    pub(super) fn acquire_at_start(
        mut running_app_answers: impl FnMut() -> bool,
    ) -> CoreResult<Option<Self>> {
        let end = Instant::now() + STARTING_APP_WAIT;
        loop {
            let lease = Self::acquire()?;
            if lease.is_some() || running_app_answers() || Instant::now() >= end {
                return Ok(lease);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// `Ok(None)` means a same-user process in any Windows session owns the
    /// lease. Windows closes the held file handle if that process crashes.
    pub(super) fn acquire() -> CoreResult<Option<Self>> {
        let path = lease_file_path(&private_state_directory()?);
        let file = match open_no_share_lease(&path) {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        if let Err(error) = validate_private_staging_file(&file) {
            drop(file);
            return Err(error);
        }
        Ok(Some(Self { _file: file }))
    }
}

fn lease_file_path(private_state_directory: &Path) -> PathBuf {
    private_state_directory.join(INSTANCE_LEASE_FILE)
}

fn open_no_share_lease(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | READ_CONTROL | WRITE_DAC | WRITE_OWNER)
        .create(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_file_is_stably_namespaced_under_private_state() {
        assert_eq!(
            lease_file_path(Path::new("C:/private-state")),
            Path::new("C:/private-state").join(INSTANCE_LEASE_FILE)
        );
    }

    #[test]
    fn another_process_cannot_acquire_the_same_user_lease() {
        const CHILD: &str = "SHELLX_DRIVE_INSTANCE_LOCK_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert!(DesktopInstanceLease::acquire().unwrap().is_none());
            return;
        }
        let _lease = DesktopInstanceLease::acquire().unwrap().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "application::windows::instance_lock::tests::another_process_cannot_acquire_the_same_user_lease",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child stdout: {}\nchild stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        // With another name of this test nothing would run, and that is a success, too.
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}
