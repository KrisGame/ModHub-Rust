use serde::Serialize;
use tauri::ipc::{InvokeBody, Request};

use crate::error::AppError;

#[derive(Debug, Serialize)]
pub(crate) struct AppInfo {
    name: String,
    version: String,
    platform: &'static str,
    architecture: &'static str,
}

#[tauri::command]
pub(crate) fn get_app_info<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    request: Request<'_>,
) -> Result<AppInfo, AppError> {
    if !matches!(
        request.body(),
        InvokeBody::Json(body) if body.as_object().is_some_and(|args| args.is_empty())
    ) {
        return Err(AppError::invalid_request("get_app_info"));
    }

    let package = app.package_info();
    Ok(AppInfo {
        name: package.name.clone(),
        version: package.version.to_string(),
        platform: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
    })
}
