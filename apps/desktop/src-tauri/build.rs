fn main() {
    println!("cargo:rerun-if-changed=migrations");
    let attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "get_app_info",
            "get_settings",
            "save_settings",
            "list_jobs",
            "get_job",
            "cancel_job",
            "start_catalog_search",
            "cancel_catalog_search",
        ]));
    tauri_build::try_build(attributes).expect("failed to configure the ModHub application");
}
