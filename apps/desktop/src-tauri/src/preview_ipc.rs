use serde::Deserialize;
use tauri::ipc::{InvokeBody, Request};
use tauri::{AppHandle, Manager, Runtime, State};
use uuid::Uuid;

use crate::{
    InstallEngineState, StorageState,
    catalog::Catalog,
    error::AppError,
    preview::{
        FreshnessCheckDto, InstallPlanDto, PreviewRequest, PreviewService, VerifyFreshnessRequest,
    },
};
use modhub::jobs::JobManager;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewArgs {
    #[serde(default)]
    pins: Option<Vec<crate::preview::PinModeDto>>,
    request: PreviewRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelPreviewArgs {
    revision: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyFreshnessArgs {
    request: VerifyFreshnessRequest,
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
pub(crate) async fn preview_installation<R: Runtime>(
    app: AppHandle<R>,
    preview: State<'_, PreviewService>,
    catalog: State<'_, Catalog>,
    storage: State<'_, StorageState>,
    jobs: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<InstallPlanDto, AppError> {
    let args: PreviewArgs = parse(request, "preview_installation")?;
    if let Some(profile_id) = args.request.profile_id
        && let Some(engine_state) = app.try_state::<InstallEngineState>()
        && let Some(engine) = engine_state.inner()
    {
        engine.recover_profile(profile_id).await?;
    }
    let providers = catalog.preview_providers();
    let memberships = catalog.preview_memberships();
    let storage = storage.inner().as_ref().ok().cloned();
    if let Some(pins) = args.pins {
        return preview
            .run_workspace(
                args.request,
                providers,
                memberships,
                storage,
                jobs.inner(),
                Some(pins),
            )
            .await;
    }
    preview
        .run_preview(args.request, providers, memberships, storage, jobs.inner())
        .await
}

#[tauri::command]
pub(crate) fn cancel_installation_preview(
    preview: State<'_, PreviewService>,
    jobs: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<(), AppError> {
    let args: CancelPreviewArgs = parse(request, "cancel_installation_preview")?;
    if args.revision.get_version() != Some(uuid::Version::Random) {
        return Err(AppError::invalid_request("cancel_installation_preview"));
    }
    preview.cancel(args.revision, jobs.inner());
    Ok(())
}

#[tauri::command]
pub(crate) async fn verify_preview_freshness(
    preview: State<'_, PreviewService>,
    catalog: State<'_, Catalog>,
    storage: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<FreshnessCheckDto, AppError> {
    let args: VerifyFreshnessArgs = parse(request, "verify_preview_freshness")?;
    let memberships = catalog.preview_memberships();
    let storage = storage.inner().as_ref().ok();
    preview
        .verify_freshness(args.request, &memberships, storage)
        .await
}

#[tauri::command]
pub(crate) async fn apply_installation(
    preview: State<'_, PreviewService>,
    catalog: State<'_, Catalog>,
    engine: State<'_, InstallEngineState>,
    request: Request<'_>,
) -> Result<modhub::install::InstallTransactionView, AppError> {
    let args: crate::preview::ApplyArgs = parse(request, "apply_installation")?;
    let engine = engine.inner().as_ref().ok_or_else(|| {
        AppError::new(
            crate::error::ErrorCode::StorageUnavailable,
            "apply_installation",
        )
    })?;
    preview
        .apply(args, engine, catalog.preview_memberships())
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelInstallArgs {
    plan_id: Uuid,
    transaction_id: modhub::install::InstallTransactionId,
}

#[tauri::command]
pub(crate) async fn cancel_installation(
    preview: State<'_, PreviewService>,
    storage: State<'_, StorageState>,
    engine: State<'_, InstallEngineState>,
    request: Request<'_>,
) -> Result<bool, AppError> {
    let args: CancelInstallArgs = parse(request, "cancel_installation")?;
    let store = storage.inner().as_ref().map_err(Clone::clone)?;
    let record = store.install().get_transaction(args.transaction_id).await?;
    Ok(record.state.is_cancellable()
        && preview.matches_run(args.plan_id, record.profile_id, record.source_revision)
        && engine
            .inner()
            .as_ref()
            .is_some_and(|engine| engine.cancel_transaction(args.transaction_id)))
}
