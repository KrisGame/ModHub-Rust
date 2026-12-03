fn main() {
    println!("cargo:rerun-if-changed=migrations");
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(&["get_app_info"]));
    tauri_build::try_build(attributes).expect("failed to configure the ModHub application");
}
