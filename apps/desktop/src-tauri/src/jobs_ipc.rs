use modhub::jobs::{CancelResult, JobId, JobList, JobManager, JobSnapshot};
use serde::Deserialize;
use tauri::State;
use tauri::ipc::{InvokeBody, Request};

use crate::error::AppError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct JobArgs {
    job_id: JobId,
}

fn job_id(request: &Request<'_>, command: &'static str) -> Result<JobId, AppError> {
    if let InvokeBody::Json(body) = request.body()
        && body.is_object()
        && let Ok(args) = JobArgs::deserialize(body)
        && args.job_id.get_version() == Some(uuid::Version::Random)
        && args.job_id.get_variant() == uuid::Variant::RFC4122
    {
        return Ok(args.job_id);
    }
    Err(AppError::invalid_request(command))
}

#[tauri::command]
pub(crate) fn list_jobs(
    state: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<JobList, AppError> {
    if !matches!(
        request.body(),
        InvokeBody::Json(body) if body.as_object().is_some_and(|args| args.is_empty())
    ) {
        return Err(AppError::invalid_request("list_jobs"));
    }
    Ok(state.list())
}

#[tauri::command]
pub(crate) fn get_job(
    state: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<JobSnapshot, AppError> {
    state.get(job_id(&request, "get_job")?)
}

#[tauri::command]
pub(crate) fn cancel_job(
    state: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<CancelResult, AppError> {
    state.cancel(job_id(&request, "cancel_job")?)
}
