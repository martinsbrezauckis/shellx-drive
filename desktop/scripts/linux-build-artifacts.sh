#!/usr/bin/env bash
# Sourced only by linux-sign-candidate.sh after it has admitted an exact Git
# archive. It checks the Linux-native shell before any build tool or signer
# receives control. This static contract is not installed-user acceptance.
set -euo pipefail

linux_runtime_contract_require() {
  local file="$1" needle="$2" missing="$3"
  [[ -f "$file" ]] \
    || linux_release_fail "Linux desktop shared-runtime contract is not complete: missing ${missing}"
  grep -Fq -- "$needle" "$file" \
    || linux_release_fail "Linux desktop shared-runtime contract is not complete: ${missing}"
}

linux_desktop_runtime_contract() {
  local source_root="$1"
  local main="$source_root/desktop/src-tauri/src/main.rs"
  local shell="$source_root/desktop/src-tauri/src/application/linux/shell.rs"
  local linux_module="$source_root/desktop/src-tauri/src/application/linux/mod.rs"
  local sync="$source_root/desktop/src-tauri/src/application/linux/sync.rs"
  local unix_sync="$source_root/desktop/src-tauri/src/application/unix_sync.rs"
  local all_roots="$source_root/desktop/src-tauri/src/application/unix_sync/all_roots.rs"
  local local_side="$source_root/desktop/src-tauri/src/application/unix_sync/local_side.rs"
  local steps="$source_root/desktop/mirror-core/src/steps"
  local replacement="$source_root/desktop/src-tauri/src/platform/unix/filesystem/mutation/linux.rs"
  linux_runtime_contract_require "$main" '#[cfg(target_os = "linux")]' "main.rs does not admit Linux"
  linux_runtime_contract_require "$shell" 'UnixDesktopInstanceLease::acquire' "Linux shell is not the native entry point"
  linux_runtime_contract_require "$source_root/desktop/mirror-core/src/credentials/unix.rs" 'LinuxCredentialStore' "Secret Service credential adapter is missing"
  linux_runtime_contract_require "$shell" 'UnixDesktopInstanceLease' "single-instance adapter is missing"
  linux_runtime_contract_require "$source_root/desktop/src-tauri/src/platform/unix.rs" 'set_unix_launch_at_login' "per-user autostart adapter is missing"
  linux_runtime_contract_require "$shell" 'run_uninstall_cleanup_with_lease' "fail-closed uninstall cleanup is missing"
  linux_runtime_contract_require "$source_root/desktop/src-tauri/src/application/unix_uninstall/remote.rs" 'PendingLinuxCredentialStore' "pending Secret Service cleanup is missing"
  linux_runtime_contract_require "$source_root/desktop/src-tauri/src/application/unix_uninstall.rs" 'remove_owned_launch_at_login' "owned autostart cleanup is missing"
  linux_runtime_contract_require "$source_root/desktop/src-tauri/src/platform/unix/autostart.rs" 'select_stable_executable' "AppImage autostart admission is missing"
  linux_runtime_contract_require "$source_root/desktop/src-tauri/src/platform/unix/autostart/executable.rs" '.mount_' "AppImage autostart safety is missing"

  # Reconciliation may be split into focused modules, but the package gate must
  # retain the complete route from Tauri command admission to descriptor-bound
  # terminal mutations.  Do not replace these with a broad text search: each
  # edge is explicit so moving one requires a deliberate contract update.
  linux_runtime_contract_require "$source_root/desktop/src-tauri/src/application.rs" 'mod unix_sync;' "the shared pass is not admitted"
  linux_runtime_contract_require "$unix_sync" 'mod local_side;' "the guarded folder of a location is not admitted"
  linux_runtime_contract_require "$linux_module" 'mod sync;' "Linux sync command module is not admitted"
  linux_runtime_contract_require "$unix_sync" 'pub(super) use all_roots::reconcile_all_roots;' "all-root reconciliation module is not admitted"
  linux_runtime_contract_require "$sync" 'unix_sync::reconcile_all_roots,' "sync command does not select all-root reconciliation"
  linux_runtime_contract_require "$sync" 'reconcile_all_roots(runtime, &mut run, recheck).await' "sync command does not invoke all-root reconciliation"
  linux_runtime_contract_require "$all_roots" 'HeldLocation::hold(&pair, run.known_files())' "a pass does not hold the folder of its location"
  linux_runtime_contract_require "$all_roots" 'sync_location(' "all-root reconciliation does not run the shared pass"
  linux_runtime_contract_require "$all_roots" '&mut cycle_budget,' "all-root reconciliation does not share its cycle budget"
  linux_runtime_contract_require "$all_roots" '&mut local_reads,' "all-root reconciliation does not share its local-read budget"
  linux_runtime_contract_require "$local_side" 'UnixRootGuard::acquire' "a location is not held by a descriptor-bound root guard"
  linux_runtime_contract_require "$local_side" 'require_exact_pair_marker' "a location is not verified by its marker"
  linux_runtime_contract_require "$local_side" 'guard.publish_staged_file' "download publication bypasses the descriptor-bound root guard"
  linux_runtime_contract_require "$local_side" '.prepare_staged_file_replacement(' "replacement publication bypasses private guarded recovery"
  linux_runtime_contract_require "$local_side" 'ready.publish(' "prepared replacement is not published through its guarded exchange"
  linux_runtime_contract_require "$local_side" 'guard.move_entry_noreplace' "local moves bypass the descriptor-bound root guard"
  linux_runtime_contract_require "$local_side" '.publish_staged_entry_noreplace(' "reviewed restore bypasses atomic no-replace publication"
  linux_runtime_contract_require "$replacement" 'rename_exchange_at' "replacement publication lacks an atomic native exchange"
  linux_runtime_contract_require "$steps.rs" 'mod moves;' "move execution module is not admitted"
  linux_runtime_contract_require "$steps/location.rs" 'execute_actions(' "the shared pass does not route actions through its steps"
  linux_runtime_contract_require "$steps/download.rs" 'download_is_still_current(' "replacement publication lacks a fresh remote witness"
  linux_runtime_contract_require "$steps/moves.rs" 'here.name_in_the_way(' "local moves omit Windows-compatible destination collision checks"
  linux_runtime_contract_require "$steps/moves.rs" 'folder_remote_witness_matches(' "folder moves omit their terminal remote subtree witness"
  linux_runtime_contract_require "$steps/moves.rs" 'mapping.is_taken(' "remote moves omit destination collision checks"
  linux_runtime_contract_require "$steps/moves.rs" '.move_remote_file' "remote moves bypass the revision-checked server contract"
  linux_runtime_contract_require "$steps/answers/restore.rs" 'reviewed_remote_subtree_matches_baseline' "reviewed folder restore is not bound to the complete remote subtree"
  linux_runtime_contract_require "$all_roots" 'run.finalize_all_roots_state' "inactive-root failures are not surfaced after the all-root cycle"
}

linux_build_signed_artifacts() {
  local source_root="$1" output="$2" appimage_dir deb_dir appimage deb version
  : "${TOOL_TAURI_CLI:?controller must admit tauri-cli}"
  : "${TOOL_INSTALL:?controller must admit install}"
  : "${TOOL_FIND:?controller must admit find}"
  linux_desktop_runtime_contract "$source_root"
  (cd -- "$source_root/desktop"
    CARGO_TARGET_DIR="$output/build-target" SIGN=1 APPIMAGETOOL_FORCE_SIGN=1 SIGN_KEY="$SHELLX_DRIVE_LINUX_RELEASE_KEY_FINGERPRINT" \
      "$TOOL_TAURI_CLI" build --features desktop-shell \
        --config "$GENERATED_TAURI_CONFIG" --bundles deb,appimage)
  appimage_dir="$output/build-target/release/bundle/appimage"
  deb_dir="$output/build-target/release/bundle/deb"
  mapfile -t appimages < <("$TOOL_FIND" "$appimage_dir" -maxdepth 1 -type f -name '*.AppImage' -print)
  mapfile -t debs < <("$TOOL_FIND" "$deb_dir" -maxdepth 1 -type f -name '*.deb' -print)
  [[ ${#appimages[@]} == 1 && ${#debs[@]} == 1 ]] \
    || linux_release_fail "Tauri must produce exactly one AppImage and one Debian package"
  appimage="${appimages[0]}"
  deb="${debs[0]}"
  linux_release_require_regular "$appimage" "AppImage"
  linux_release_require_regular "$deb" "Debian package"
  version="$("$TOOL_NODE" -e 'const fs = require("node:fs"); const v = JSON.parse(fs.readFileSync("/dev/fd/110", "utf8")).version; if (typeof v !== "string" || !/^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?$/.test(v)) process.exit(1); process.stdout.write(v);')" \
    || linux_release_fail "admitted desktop version is invalid"
  # The final signer authenticates these names after package signing. Reusing
  # Tauri's earlier .sig would both omit this identity and precede dpkg-sig.
  "$TOOL_INSTALL" -m 0700 -- "$appimage" "$output/ShellX_Drive_${version}_amd64.AppImage"
  "$TOOL_INSTALL" -m 0600 -- "$deb" "$output/shellx-drive_${version}_amd64.deb"
}
