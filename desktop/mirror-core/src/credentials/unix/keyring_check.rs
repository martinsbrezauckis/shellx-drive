//! Whether this computer can keep a sign-in at all. Linux only.

use super::credential_error;
use crate::{DesktopError, Result};

const CHECK_SERVICE: &str = "com.shellx.drive.desktop.check";

/// Save and remove a test value before the server is asked for a session. A
/// session whose token cannot be saved stays open on the server, and neither
/// another try nor Cancel can end it. A desktop that signs in by itself has no
/// default keyring until some app makes one. macOS and Windows always have one.
pub fn ensure_linux_keyring_works() -> Result<()> {
    let check = || {
        let entry = keyring::Entry::new(CHECK_SERVICE, "check")?;
        entry.set_password("check")?;
        entry.delete_credential()
    };
    check().map_err(|error| unusable_keyring(&error))
}

fn unusable_keyring(error: &keyring::Error) -> DesktopError {
    let what = match error {
        // What the Secret Service answers for a default keyring that does not exist.
        keyring::Error::NoStorageAccess(reason)
            if reason.to_string().contains("result not returned") =>
        {
            "no default keyring"
        }
        keyring::Error::NoStorageAccess(_) => "the keyring stays locked",
        _ => "no keyring service answers",
    };
    credential_error(format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers as measured on Ubuntu 26.04 with keyring 4.1.6.
    #[test]
    fn a_keyring_that_cannot_be_used_says_what_to_do() {
        let refused = |answer: &str| keyring::Error::NoStorageAccess(answer.into());
        for (error, words) in [
            (
                refused("SS error: result not returned from SS API"),
                ["no default keyring", "Password keyring"],
            ),
            (
                refused("SS error: prompt dismissed"),
                ["is locked", "Unlock it"],
            ),
            (
                keyring::Error::NoDefaultStore,
                ["No keyring service", "GNOME Keyring"],
            ),
        ] {
            let text = unusable_keyring(&error).for_person();
            assert!(words.iter().all(|word| text.contains(word)), "{text}");
            assert!(text.ends_with("Then sign in again."), "{text}");
        }
    }
}
