//! Per-user Unix desktop process lease.
//!
//! `flock` is attached to the open descriptor and released by the kernel when
//! the process exits. The lock lives in the same owner-private state boundary
//! as credential cleanup metadata, so another user cannot pre-create it.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use shellx_drive_desktop_core::{
    private_state_directory, validate_private_staging_file, DesktopError, Result as CoreResult,
};

const INSTANCE_LEASE_FILE: &str = "desktop-instance-v1.lock";
/// How long a starting app waits for another one that is closing.
const CLOSING_APP_WAIT: Duration = Duration::from_secs(10);

pub(crate) struct UnixDesktopInstanceLease {
    _file: fs::File,
}

impl UnixDesktopInstanceLease {
    /// `Ok(None)` means another process owns the current user's lease.
    pub(crate) fn acquire() -> CoreResult<Option<Self>> {
        Self::acquire_at(&lease_file_path(&private_state_directory()?))
    }

    /// For the start of the app. After an update the new app starts while the
    /// old one is still closing, and is not a second copy because of that. A
    /// running app that answers is no closing one, so nobody waits for it.
    pub(crate) fn acquire_at_start(
        running_app_answers: impl FnMut() -> bool,
    ) -> CoreResult<Option<Self>> {
        Self::acquire_within(
            &lease_file_path(&private_state_directory()?),
            CLOSING_APP_WAIT,
            running_app_answers,
        )
    }

    fn acquire_within(
        path: &Path,
        wait: Duration,
        mut running_app_answers: impl FnMut() -> bool,
    ) -> CoreResult<Option<Self>> {
        let end = Instant::now() + wait;
        loop {
            let lease = Self::acquire_at(path)?;
            if lease.is_some() || running_app_answers() || Instant::now() >= end {
                return Ok(lease);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn acquire_at(path: &Path) -> CoreResult<Option<Self>> {
        use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};

        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        validate_private_staging_file(&file)?;
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            Ok(Some(Self { _file: file }))
        } else {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
                Ok(None)
            } else {
                Err(DesktopError::Io(error))
            }
        }
    }
}

fn lease_file_path(private_state_directory: &Path) -> PathBuf {
    private_state_directory.join(INSTANCE_LEASE_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn lease_is_namespaced_under_the_private_state_directory() {
        assert_eq!(
            lease_file_path(Path::new("/private/state")),
            Path::new("/private/state").join(INSTANCE_LEASE_FILE)
        );
    }

    #[test]
    fn second_same_user_lease_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let private = directory.path().join("private");
        shellx_drive_desktop_core::ensure_private_staging_directory(&private).unwrap();
        let path = lease_file_path(&private);
        let _first = UnixDesktopInstanceLease::acquire_at(&path)
            .unwrap()
            .unwrap();
        assert!(UnixDesktopInstanceLease::acquire_at(&path)
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_starting_app_waits_for_the_one_that_is_closing() {
        let directory = tempfile::tempdir().unwrap();
        let private = directory.path().join("private");
        shellx_drive_desktop_core::ensure_private_staging_directory(&private).unwrap();
        let path = lease_file_path(&private);
        let closing = UnixDesktopInstanceLease::acquire_at(&path)
            .unwrap()
            .unwrap();
        let short = Duration::from_millis(120);
        assert!(
            UnixDesktopInstanceLease::acquire_within(&path, short, || false)
                .unwrap()
                .is_none()
        );
        let closed = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(closing);
        });
        assert!(
            UnixDesktopInstanceLease::acquire_within(&path, CLOSING_APP_WAIT, || false)
                .unwrap()
                .is_some()
        );
        closed.join().unwrap();
    }

    #[test]
    fn a_second_start_ends_as_soon_as_the_running_app_answers() {
        let directory = tempfile::tempdir().unwrap();
        let private = directory.path().join("private");
        shellx_drive_desktop_core::ensure_private_staging_directory(&private).unwrap();
        let path = lease_file_path(&private);
        let acquire = |answers: &mut dyn FnMut() -> bool| {
            UnixDesktopInstanceLease::acquire_within(&path, CLOSING_APP_WAIT, answers).unwrap()
        };
        let running = acquire(&mut || panic!("the lease is free, nobody is asked")).unwrap();
        let begin = Instant::now();
        // While the running app is still starting, it is not on the bus yet.
        let mut asked = 0;
        assert!(acquire(&mut || {
            asked += 1;
            asked == 3
        })
        .is_none());
        assert_eq!(asked, 3);
        assert!(begin.elapsed() < CLOSING_APP_WAIT / 2);
        drop(running);
    }

    #[test]
    fn shared_lease_file_is_rejected_before_locking() {
        let directory = tempfile::tempdir().unwrap();
        let private = directory.path().join("private");
        shellx_drive_desktop_core::ensure_private_staging_directory(&private).unwrap();
        let path = lease_file_path(&private);
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(UnixDesktopInstanceLease::acquire_at(&path).is_err());
    }
}
