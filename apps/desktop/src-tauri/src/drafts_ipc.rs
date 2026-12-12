use modhub::{
    drafts::{DraftLoadOutcome, PersistentDraft, SaveDraftInput},
    lockfile::ProfileInstalledSnapshot,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::{InvokeBody, Request};
use tauri::{AppHandle, Emitter, EventTarget, Manager, Runtime, State};
use uuid::Uuid;

use crate::{
    InstallEngineState, StorageState,
    app_paths::worlds::ProfileWorlds,
    catalog::Catalog,
    error::{AppError, ErrorCode},
    install_engine::{
        ActivityPreview, ActivityRequest, ImportLocalRequest, ImportLocalResult, MAX_IMPORT_BYTES,
        SetActivityRequest,
    },
    preview::PreviewService,
    profile_watcher::ContentChange,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftScopeArgs {
    #[serde(default)]
    profile_id: Option<Uuid>,
}

#[tauri::command]
pub(crate) async fn preview_content_activity(
    state: State<'_, InstallEngineState>,
    catalog: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<ActivityPreview, AppError> {
    const OP: &str = "preview_content_activity";
    let args: ActivityRequest = parse(request, OP)?;
    let engine = state
        .inner()
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, OP))?;
    engine
        .preview_content_activity(
            args,
            &catalog.preview_providers(),
            &catalog.preview_memberships(),
        )
        .await
}

#[tauri::command]
pub(crate) async fn set_content_activity(
    state: State<'_, InstallEngineState>,
    catalog: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<modhub::install::InstallTransactionView, AppError> {
    const OP: &str = "set_content_activity";
    let args: SetActivityRequest = parse(request, OP)?;
    let engine = state
        .inner()
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, OP))?;
    engine
        .set_content_activity(
            args,
            &catalog.preview_providers(),
            &catalog.preview_memberships(),
        )
        .await
}

#[tauri::command]
pub(crate) async fn watch_profile_content<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Option<ContentChange>, AppError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct WatchArgs {
        profile_id: Option<Uuid>,
        watch_id: Option<Uuid>,
    }
    let args: WatchArgs = parse(request, "watch_profile_content")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    let profile = match args.profile_id {
        Some(profile_id) => storage.profiles().get(profile_id).await?,
        None => {
            if let Some(watch_id) = args.watch_id {
                storage.profile_watcher().stop_watch(watch_id);
            } else {
                storage.profile_watcher().stop();
            }
            return Ok(None);
        }
    };
    storage
        .profile_watcher()
        .start(storage.paths().clone(), profile.id, move |event| {
            let _ = app.emit_to(
                EventTarget::webview_window("main"),
                "profile:content_changed",
                event,
            );
        })
        .map(Some)
}

#[tauri::command]
pub(crate) async fn import_local_content(
    state: State<'_, InstallEngineState>,
    request: Request<'_>,
) -> Result<ImportLocalResult, AppError> {
    const OP: &str = "import_local_content";
    static IMPORT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err(AppError::invalid_request(OP));
    };
    if bytes.is_empty() || bytes.len() > MAX_IMPORT_BYTES {
        return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
    }
    let header = request
        .headers()
        .get("x-modhub-import")
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() <= 4_096)
        .ok_or_else(|| AppError::invalid_request(OP))?;
    let args: ImportLocalRequest =
        serde_json::from_str(header).map_err(|_| AppError::invalid_request(OP))?;
    let engine = state
        .inner()
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, OP))?;
    let _permit = IMPORT
        .try_acquire()
        .map_err(|_| AppError::new(ErrorCode::ProfileLocked, OP))?;
    engine.import_local_content(args, bytes.clone()).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedDraft {
    revision: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveDraftArgs {
    expected: Option<ExpectedDraft>,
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

pub(crate) fn parse<T: serde::de::DeserializeOwned>(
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
pub(crate) async fn list_profile_worlds(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<ProfileWorlds, AppError> {
    const OP: &str = "list_profile_worlds";
    let args: ProfileSnapshotArgs = parse(request, OP)?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    let profile = storage.profiles().get(args.profile_id).await?;
    let paths = storage.paths().clone();
    tauri::async_runtime::spawn_blocking(move || paths.list_profile_worlds(profile.id))
        .await
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))?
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
    match args.expected {
        Some(expected) => {
            storage
                .drafts()
                .save_checked(args.draft, Some(expected.revision))
                .await
        }
        None => storage.drafts().save(args.draft).await,
    }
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
