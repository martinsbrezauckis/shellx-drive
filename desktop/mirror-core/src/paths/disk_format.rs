//! Whether a disk can hold a local Drive folder at all.
//!
//! The hidden work folder has to stay private to the person. FAT32 and exFAT
//! keep no rights, so every sync there would stop at that folder. It is said
//! before anything is made in the folder that the person chose.

use std::path::Path;

use crate::{DesktopError, Result};

#[cfg(target_os = "windows")]
const SUITABLE: &str = "NTFS";
#[cfg(target_os = "macos")]
const SUITABLE: &str = "APFS";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const SUITABLE: &str = "ext4";

pub fn ensure_disk_can_sync(folder: &Path) -> Result<()> {
    unsuitable_format(folder).map_or(Ok(()), |format| Err(refusal(folder, &format)))
}

fn refusal(folder: &Path, format: &str) -> DesktopError {
    DesktopError::InvalidState(format!(
        "\u{201c}{}\u{201d} is on a disk with the {format} format. ShellX Drive cannot sync there. Choose a folder on a disk with the {SUITABLE} format.",
        folder.display()
    ))
}

/// Nothing when the disk is fine or does not tell: the checks that follow decide.
#[cfg(target_os = "windows")]
fn unsuitable_format(folder: &Path) -> Option<String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeInformationByHandleW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    // winnt.h; windows-sys has it only in a module that nothing else here needs.
    const FILE_PERSISTENT_ACLS: u32 = 8;
    let open = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .ok()?;
    let mut flags = 0;
    let mut name = [0_u16; 64];
    let answered = unsafe {
        GetVolumeInformationByHandleW(
            open.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if answered == 0 || flags & FILE_PERSISTENT_ACLS != 0 {
        return None;
    }
    let length = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..length]))
}

#[cfg(unix)]
fn unsuitable_format(folder: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut disk: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut disk) } != 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    let format = match unsafe { std::ffi::CStr::from_ptr(disk.f_fstypename.as_ptr()) }.to_bytes() {
        b"msdos" => "FAT32",
        b"exfat" => "exFAT",
        _ => return None,
    };
    // The numbers of linux/magic.h.
    #[cfg(not(target_os = "macos"))]
    let format = match disk.f_type as i64 {
        0x4d44 => "FAT32",
        0x2011_bab0 => "exFAT",
        _ => return None,
    };
    Some(format.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_without_rights_is_named_with_its_format() {
        let text = refusal(Path::new("/media/usb/Drive"), "FAT32").for_person();
        assert!(
            text.starts_with(
                "\u{201c}/media/usb/Drive\u{201d} is on a disk with the FAT32 format."
            ),
            "{text}"
        );
        assert!(text.contains(SUITABLE) && !text.contains("user"), "{text}");
    }

    #[test]
    fn an_ordinary_folder_and_one_that_is_gone_are_left_to_the_other_checks() {
        let folder = tempfile::tempdir().unwrap();
        ensure_disk_can_sync(folder.path()).unwrap();
        ensure_disk_can_sync(&folder.path().join("gone")).unwrap();
    }
}
