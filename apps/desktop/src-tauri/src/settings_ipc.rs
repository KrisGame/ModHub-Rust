use serde::Deserialize;
use tauri::State;
use tauri::ipc::{InvokeBody, Request};

use crate::StorageState;
use crate::error::AppError;
use crate::storage::settings::{Settings, SettingsUpdate};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    settings: SettingsUpdate,
}

#[tauri::command]
pub(crate) async fn get_settings(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Settings, AppError> {
    if !matches!(
        request.body(),
        InvokeBody::Json(body) if body.as_object().is_some_and(|args| args.is_empty())
    ) {
        return Err(AppError::invalid_request("get_settings"));
    }
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.settings().read().await
}

#[tauri::command]
pub(crate) async fn save_settings(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Settings, AppError> {
    let InvokeBody::Json(body) = request.body() else {
        return Err(AppError::invalid_request("save_settings"));
    };
    if !body.is_object()
        || !body
            .get("settings")
            .is_some_and(serde_json::Value::is_object)
    {
        return Err(AppError::invalid_request("save_settings"));
    }
    let args =
        SaveArgs::deserialize(body).map_err(|_| AppError::invalid_request("save_settings"))?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.settings().save(args.settings).await
}
