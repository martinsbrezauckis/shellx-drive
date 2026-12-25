//! What the rule about the closed window asks the servers.

use shellx_drive_desktop_core::DesktopError;

use super::*;

const EMAIL: &str = "work@example.test";

fn pause(runtime: &Runtime) {
    let mut state = runtime.coordinator.snapshot();
    let mut operation = runtime.coordinator.begin_lifecycle_operation().unwrap();
    state.paused = true;
    operation.finish_state(state);
}

#[test]
fn a_server_counts_as_connected_until_it_is_removed() {
    let harness = Harness::fresh();
    assert!(!harness.manager.has_connected_server());
    harness.preferences();
    let id = harness.add("Work", EMAIL);
    assert!(!harness.manager.has_connected_server(), "only signed in");
    harness.pair(&id, EMAIL, "work-root");
    assert!(harness.manager.has_connected_server());

    let runtime = harness.manager.resolve(Some(&id)).unwrap();
    pause(&runtime);
    assert!(harness.manager.has_connected_server(), "paused");
    let account = SessionIdentity::credential_key_for("https://drive.example.test", EMAIL);
    runtime.platform.credentials().delete(&account).unwrap();
    assert!(harness.manager.has_connected_server(), "without a sign-in");
}

#[test]
fn only_a_missing_sign_in_needs_the_person() {
    let harness = Harness::fresh();
    harness.preferences();
    let id = harness.add("Work", EMAIL);
    let sign_in = || harness.manager.sign_ins()[0].1;
    assert_eq!(sign_in(), SignIn::Unknown, "still being set up");
    harness.pair(&id, EMAIL, "work-root");
    harness.manager.complete_connection(&id).unwrap();
    assert_eq!(sign_in(), SignIn::Fine);

    let runtime = harness.manager.resolve(Some(&id)).unwrap();
    let account = SessionIdentity::credential_key_for("https://drive.example.test", EMAIL);
    runtime.platform.credentials().delete(&account).unwrap();
    assert_eq!(sign_in(), SignIn::Missing);
    assert_eq!(harness.manager.sign_ins()[0].0, id);
    pause(&runtime);
    assert_eq!(sign_in(), SignIn::Unknown, "paused by the person");
}

#[test]
fn a_server_that_is_being_removed_asks_for_no_sign_in() {
    let harness = Harness::fresh();
    harness.preferences();
    let id = harness.add("Work", EMAIL);
    harness.pair(&id, EMAIL, "work-root");
    harness.manager.complete_connection(&id).unwrap();
    let runtime = harness.manager.resolve(Some(&id)).unwrap();
    let account = SessionIdentity::credential_key_for("https://drive.example.test", EMAIL);
    runtime.platform.credentials().delete(&account).unwrap();
    assert_eq!(harness.manager.sign_ins()[0].1, SignIn::Missing);
    // Before the cleanup has written anything of its own.
    harness.manager.mark_removing(&id).unwrap();
    assert_eq!(harness.manager.sign_ins()[0].1, SignIn::Unknown);
}

struct LockedStore;

impl CredentialStore for LockedStore {
    fn get(&self, _: &str) -> CoreResult<Option<String>> {
        Err(DesktopError::Credential("the keyring stays locked".into()))
    }
    fn set(&self, _: &str, _: &str) -> CoreResult<()> {
        Err(DesktopError::Credential("the keyring stays locked".into()))
    }
    fn delete(&self, _: &str) -> CoreResult<()> {
        Err(DesktopError::Credential("the keyring stays locked".into()))
    }
}

struct LockedPlatform(LockedStore);

impl crate::platform::PlatformServices for LockedPlatform {
    fn credentials(&self) -> &dyn CredentialStore {
        &self.0
    }
    fn desktop_agent_credentials(&self) -> &dyn CredentialStore {
        &self.0
    }
    fn desktop_agent_disconnect_credentials(&self) -> &dyn CredentialStore {
        &self.0
    }
    fn set_launch_at_login(&self, _: bool) -> CoreResult<()> {
        Ok(())
    }
    fn open_local_root(&self, _: &Path) -> CoreResult<()> {
        Ok(())
    }
    fn open_drive_url(&self, _: &str) -> CoreResult<()> {
        Ok(())
    }
}

/// After a login the password store of many Linux desktops opens later than the
/// app starts. The status says "Needs sign-in" then, but a sign-in would not help.
#[test]
fn a_locked_password_store_does_not_ask_for_a_new_sign_in() {
    let directory = tempfile::tempdir().unwrap();
    let mut state = DesktopState::default();
    state
        .configure_pair(pair(directory.path().join("root"), EMAIL))
        .unwrap();
    let runtime = Runtime::from_loaded_state(
        Box::new(LockedPlatform(LockedStore)),
        StateStore::new(directory.path().join("state.json")),
        state,
    );
    assert_eq!(runtime.view().status, "needs_reconnect");
    assert_eq!(runtime.sign_in(), SignIn::Unknown);
}
