use serde::Serialize;

#[derive(Debug, Serialize)]
pub(crate) struct AppInfo {
    name: String,
    version: String,
    platform: &'static str,
    architecture: &'static str,
}

#[tauri::command]
pub(crate) fn get_app_info<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> AppInfo {
    let package = app.package_info();
    AppInfo {
        name: package.name.clone(),
        version: package.version.to_string(),
        platform: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
    }
}
