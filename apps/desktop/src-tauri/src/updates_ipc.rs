use modhub::{
    install::InstallTransactionView,
    jobs::JobManager,
    updates::{ProfileBackupSummary, ProfileUpdateCheckReport},
};
use serde::Deserialize;
use tauri::{
    AppHandle, Manager, Runtime, State,
    ipc::{InvokeBody, Request},
};
use uuid::Uuid;

use crate::{
    InstallEngineState, StorageState,
    catalog::Catalog,
    error::{AppError, ErrorCode},
    update_manager::{
        ApplyPlannedActionRequest, CheckUpdatesRequest, PlanUpdatesRequest,
        ProfileMigrationPreviewDto, ProfileMigrationRequest, UpdatePlanPreviewDto, UpdateService,
    },
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckUpdatesArgs {
    request: CheckUpdatesRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanUpdatesArgs {
    request: PlanUpdatesRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyPlannedArgs {
    request: ApplyPlannedActionRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileMigrationArgs {
    request: ProfileMigrationRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelPlanArgs {
    revision: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListBackupsArgs {
    profile_id: Uuid,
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

async fn recover_if_available<R: Runtime>(
    app: &AppHandle<R>,
    profile_id: Uuid,
) -> Result<(), AppError> {
    if let Some(engine_state) = app.try_state::<InstallEngineState>()
        && let Some(engine) = engine_state.inner()
    {
        engine.recover_profile(profile_id).await?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn check_profile_updates<R: Runtime>(
    app: AppHandle<R>,
    updates: State<'_, UpdateService>,
    catalog: State<'_, Catalog>,
    storage: State<'_, StorageState>,
    jobs: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<ProfileUpdateCheckReport, AppError> {
    const OP: &str = "check_profile_updates";
    let args: CheckUpdatesArgs = parse(request, OP)?;
    recover_if_available(&app, args.request.profile_id).await?;
    let storage = storage.inner().as_ref().map_err(Clone::clone)?;
    updates
        .check_profile_updates(
            args.request,
            catalog.preview_providers(),
            catalog.preview_memberships(),
            storage,
            jobs.inner(),
        )
        .await
}

#[tauri::command]
pub(crate) async fn plan_profile_updates<R: Runtime>(
    app: AppHandle<R>,
    updates: State<'_, UpdateService>,
    catalog: State<'_, Catalog>,
    storage: State<'_, StorageState>,
    jobs: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<UpdatePlanPreviewDto, AppError> {
    const OP: &str = "plan_profile_updates";
    let args: PlanUpdatesArgs = parse(request, OP)?;
    recover_if_available(&app, args.request.profile_id).await?;
    let storage = storage.inner().as_ref().map_err(Clone::clone)?;
    updates
        .plan_profile_updates(
            args.request,
            catalog.preview_providers(),
            catalog.preview_memberships(),
            storage,
            jobs.inner(),
        )
        .await
}

#[tauri::command]
pub(crate) async fn apply_profile_updates(
    updates: State<'_, UpdateService>,
    engine: State<'_, InstallEngineState>,
    request: Request<'_>,
) -> Result<InstallTransactionView, AppError> {
    const OP: &str = "apply_profile_updates";
    let args: ApplyPlannedArgs = parse(request, OP)?;
    let engine = engine
        .inner()
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, OP))?;
    updates.apply_profile_updates(args.request, engine).await
}

#[tauri::command]
pub(crate) async fn preview_profile_migration<R: Runtime>(
    app: AppHandle<R>,
    updates: State<'_, UpdateService>,
    catalog: State<'_, Catalog>,
    storage: State<'_, StorageState>,
    jobs: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<ProfileMigrationPreviewDto, AppError> {
    const OP: &str = "preview_profile_migration";
    let args: ProfileMigrationArgs = parse(request, OP)?;
    recover_if_available(&app, args.request.profile_id).await?;
    let storage = storage.inner().as_ref().map_err(Clone::clone)?;
    updates
        .preview_profile_migration(
            args.request,
            catalog.preview_providers(),
            catalog.preview_memberships(),
            storage,
            jobs.inner(),
        )
        .await
}

#[tauri::command]
pub(crate) async fn apply_profile_migration(
    updates: State<'_, UpdateService>,
    engine: State<'_, InstallEngineState>,
    request: Request<'_>,
) -> Result<InstallTransactionView, AppError> {
    const OP: &str = "apply_profile_migration";
    let args: ApplyPlannedArgs = parse(request, OP)?;
    let engine = engine
        .inner()
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, OP))?;
    updates.apply_profile_migration(args.request, engine).await
}

#[tauri::command]
pub(crate) fn cancel_profile_plan(
    updates: State<'_, UpdateService>,
    request: Request<'_>,
) -> Result<(), AppError> {
    const OP: &str = "cancel_profile_plan";
    let args: CancelPlanArgs = parse(request, OP)?;
    if args.revision.get_version() != Some(uuid::Version::Random) {
        return Err(AppError::invalid_request(OP));
    }
    updates.cancel_plan(args.revision);
    Ok(())
}

#[tauri::command]
pub(crate) async fn list_profile_backups(
    updates: State<'_, UpdateService>,
    storage: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Vec<ProfileBackupSummary>, AppError> {
    const OP: &str = "list_profile_backups";
    let args: ListBackupsArgs = parse(request, OP)?;
    let storage = storage.inner().as_ref().map_err(Clone::clone)?;
    updates.list_profile_backups(args.profile_id, storage).await
}
