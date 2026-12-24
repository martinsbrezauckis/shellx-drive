fn main() {
    // A clean Windows PC has no Visual C++ runtime (VCRUNTIME140.dll), so link it
    // into the program. Set here so that every build route gets it.
    #[cfg(feature = "desktop-shell")]
    {
        std::env::set_var("STATIC_VCRUNTIME", "true");
        tauri_build::build();
    }
}
