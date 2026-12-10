use modhub::{
    drafts::{DraftLoadOutcome, PersistentDraft, SaveDraftInput},
    lockfile::ProfileInstalledSnapshot,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::{InvokeBody, Request};
use tauri::{AppHandle, Manager, Runtime, State};
use uuid::Uuid;

use crate::{InstallEngineState, StorageState, error::AppError, preview::PreviewService};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftScopeArgs {
    #[serde(default)]
    profile_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveDraftArgs {
    draft: SaveDraftInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileSnapshotArgs {
    profile_id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct DeleteDraftResult {
    pub(crate) deleted: bool,
}

fn parse<T: serde::de::DeserializeOwned>(
    request: Request<'_>,
    command: &'static str,
) -> Result<T, AppError> {
    match request.body() {
        InvokeBody::Json(body) if body.is_object() => {
            T::deserialize(body).map_err(|_| AppError::invalid_request(command))
        }
        _ => Err(AppError::invalid_request(command)),
    }
}

#[tauri::command]
pub(crate) async fn get_build_draft(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<DraftLoadOutcome, AppError> {
    let args: DraftScopeArgs = parse(request, "get_build_draft")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.drafts().get(args.profile_id).await
}

#[tauri::command]
pub(crate) async fn save_build_draft(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<PersistentDraft, AppError> {
    let args: SaveDraftArgs = parse(request, "save_build_draft")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.drafts().save(args.draft).await
}

#[tauri::command]
pub(crate) async fn delete_build_draft(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<DeleteDraftResult, AppError> {
    let args: DraftScopeArgs = parse(request, "delete_build_draft")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    let deleted = storage.drafts().delete(args.profile_id).await?;
    Ok(DeleteDraftResult { deleted })
}

#[tauri::command]
pub(crate) async fn get_profile_snapshot<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, StorageState>,
    preview: State<'_, PreviewService>,
    request: Request<'_>,
) -> Result<ProfileInstalledSnapshot, AppError> {
    let args: ProfileSnapshotArgs = parse(request, "get_profile_snapshot")?;
    if let Some(engine_state) = app.try_state::<InstallEngineState>()
        && let Some(engine) = engine_state.inner()
    {
        engine.recover_profile(args.profile_id).await?;
    }
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    let resolved = storage
        .profile_snapshots()
        .scan_profile(args.profile_id, preview.child_cancellation_token())
        .await?;
    Ok(resolved.snapshot)
}
