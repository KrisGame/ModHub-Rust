use modhub::profiles::{
    CloneProfileInput, CreateProfileInput, DeleteProfileInput, DeleteProfileResult, Profile,
    ProfileRevisionInput, ProfileState, UpdateProfileInput,
};
use serde::Deserialize;
use tauri::ipc::{InvokeBody, Request};
use tauri::{AppHandle, Manager, Runtime, State};
use uuid::Uuid;

use crate::error::AppError;
use crate::{InstallEngineState, StorageState};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    include_archived: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetArgs {
    id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArgs {
    profile: CreateProfileInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    profile: UpdateProfileInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloneArgs {
    request: CloneProfileInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransitionArgs {
    request: ProfileRevisionInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    request: DeleteProfileInput,
    #[serde(default)]
    confirm_recovery_loss: bool,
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
pub(crate) async fn list_profiles(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Vec<Profile>, AppError> {
    let args: ListArgs = parse(request, "list_profiles")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.profiles().list(args.include_archived).await
}

#[tauri::command]
pub(crate) async fn get_profile<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Profile, AppError> {
    let args: GetArgs = parse(request, "get_profile")?;
    if let Some(engine_state) = app.try_state::<InstallEngineState>()
        && let Some(engine) = engine_state.inner()
    {
        let _ = engine.recover_profile(args.id).await;
    }
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.profiles().get(args.id).await
}

#[tauri::command]
pub(crate) async fn create_profile(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Profile, AppError> {
    let args: CreateArgs = parse(request, "create_profile")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.profiles().create(args.profile).await
}

#[tauri::command]
pub(crate) async fn update_profile(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Profile, AppError> {
    let args: UpdateArgs = parse(request, "update_profile")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.profiles().update(args.profile).await
}

#[tauri::command]
pub(crate) async fn clone_profile(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Profile, AppError> {
    let args: CloneArgs = parse(request, "clone_profile")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage.profiles().clone_profile(args.request).await
}

#[tauri::command]
pub(crate) async fn archive_profile(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Profile, AppError> {
    let args: TransitionArgs = parse(request, "archive_profile")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage
        .profiles()
        .transition_state(
            args.request.id,
            args.request.expected_revision,
            ProfileState::Archived,
            "archive_profile",
        )
        .await
}

#[tauri::command]
pub(crate) async fn restore_profile(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<Profile, AppError> {
    let args: TransitionArgs = parse(request, "restore_profile")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    storage
        .profiles()
        .restore(args.request.id, args.request.expected_revision)
        .await
}

#[tauri::command]
pub(crate) async fn delete_profile(
    state: State<'_, StorageState>,
    request: Request<'_>,
) -> Result<DeleteProfileResult, AppError> {
    let args: DeleteArgs = parse(request, "delete_profile")?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    if args.confirm_recovery_loss {
        storage
            .profiles()
            .delete_profile_with_recovery_confirmation(args.request, true)
            .await
    } else {
        storage.profiles().delete_profile(args.request).await
    }
}
