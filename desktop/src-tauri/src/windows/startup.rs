//! Durable Windows launch-at-sign-in registration and update recovery.

use super::*;
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

const STARTUP_VALUE: &str = "ShellX Drive Desktop";
const STARTUP_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

fn startup_command(executable: &Path) -> String {
    let word = super::super::background::STARTED_AT_LOGIN;
    format!("\"{}\" {word}", executable.display())
}

pub(crate) fn set_windows_startup(enabled: bool) -> CoreResult<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (run, _) = hkcu.create_subkey(STARTUP_KEY).map_err(DesktopError::Io)?;
    if enabled {
        let executable = std::env::current_exe().map_err(DesktopError::Io)?;
        run.set_value(STARTUP_VALUE, &startup_command(&executable))
            .map_err(DesktopError::Io)?;
    } else {
        match run.delete_value(STARTUP_VALUE) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(DesktopError::Io(error)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_start_carries_its_word_behind_the_quoted_program() {
        assert_eq!(
            startup_command(Path::new("C:\\Program Files\\Drive\\drive.exe")),
            "\"C:\\Program Files\\Drive\\drive.exe\" --started-at-login"
        );
    }
}
