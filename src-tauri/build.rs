fn main() {
    // macOS ties a keychain item's access list to the app's code signature. An
    // ad-hoc signed build (no Developer ID) gets a new signature on every build,
    // so the keychain would ask for the login password again and again. Those
    // builds keep the vault key in a private file instead (see store.rs).
    println!("cargo:rustc-check-cfg=cfg(ironline_unsigned_mac)");
    println!("cargo:rerun-if-env-changed=APPLE_SIGNING_IDENTITY");
    let identity = std::env::var("APPLE_SIGNING_IDENTITY").unwrap_or_default();
    let signed = !identity.trim().is_empty() && identity.trim() != "-";
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") && !signed {
        println!("cargo:rustc-cfg=ironline_unsigned_mac");
    }
    // Declaring the app's commands makes them subject to capabilities, which is
    // required for the UI's origin (http://127.0.0.1:42917, see local_server.rs):
    // Tauri only lets a non-tauri:// origin call commands a capability grants.
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(&["ipc_invoke", "ipc_send"])),
    )
    .expect("tauri build script failed");
}
