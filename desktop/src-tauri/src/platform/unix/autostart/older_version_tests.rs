use std::os::unix::fs::PermissionsExt;

use super::*;

/// Byte for byte what 0.1.14 to 0.1.17 wrote.
fn entry_of_an_older_version(executable: &str) -> String {
    #[cfg(target_os = "linux")]
    return format!("[Desktop Entry]\nType=Application\nName=ShellX Drive\nExec=\"{executable}\"\nX-GNOME-Autostart-enabled=true\nX-ShellX-Drive-Managed=true\n");
    #[cfg(target_os = "macos")]
    return format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>com.shellx.drive.desktop</string><key>ProgramArguments</key><array><string>{executable}</string></array><key>RunAtLoad</key><true/><key>ShellXDriveManaged</key><true/></dict></plist>\n");
}

#[test]
fn the_entry_of_an_older_version_is_taken_over_and_stays_the_only_one() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(AUTOSTART_FILE);
    let private = |contents: &str| {
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    };
    let executable = "/opt/drive/shellx-drive-desktop";
    let new = autostart_contents_for(Path::new(executable)).unwrap();

    private(&entry_of_an_older_version(executable));
    write_private_file(&path, &new).unwrap();
    let written = fs::read_to_string(&path).unwrap();
    assert_eq!(written, new);
    assert_eq!(written.matches(STARTED_AT_LOGIN).count(), 1);
    assert_eq!(written.matches(executable).count(), 1);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);

    let foreign = entry_of_an_older_version(executable).replace(AUTOSTART_OWNERSHIP_MARKER, "");
    private(&foreign);
    assert!(write_private_file(&path, &new).is_err());
    assert!(remove_owned_autostart(&path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), foreign);
}

/// A login start that updates itself ends and starts again. launchd then ends
/// the new one with the old one, unless the entry says that it may stay.
#[cfg(target_os = "macos")]
#[test]
fn the_app_may_start_itself_again_after_a_login_start() {
    let entry = autostart_contents_for(Path::new("/Applications/Drive")).unwrap();
    assert!(
        entry.contains("<string>/Applications/Drive</string><string>--started-at-login</string>")
    );
    assert!(entry.contains("<key>AbandonProcessGroup</key><true/>"));
}
