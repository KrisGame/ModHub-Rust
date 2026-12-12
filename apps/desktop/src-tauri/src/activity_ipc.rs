use modhub::{
    downloads::{DownloadAction, DownloadItemView, DownloadQueueSummary},
    error::{AppError, ErrorCode},
    install::{
        InstallPhase, InstallTransactionId, InstallTransactionState, InstallTransactionView,
    },
    jobs::{JobId, JobList, JobManager},
    profiles::ProfileId,
};
use serde::{Deserialize, Serialize};
use tauri::{
    State,
    ipc::{InvokeBody, Request},
};

use crate::{
    DownloadManagerState, InstallEngineState, StorageState,
    storage::install::InstallTransactionRecord,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
struct DownloadQueueView {
    summary: DownloadQueueSummary,
    items: Vec<DownloadItemView>,
}

#[derive(Serialize)]
struct InstallActivityView {
    transaction_id: InstallTransactionId,
    profile_id: ProfileId,
    job_id: Option<JobId>,
    phase: InstallPhase,
    state: InstallTransactionState,
    percent: Option<u8>,
    failure: Option<ErrorCode>,
    cancellable: bool,
}

impl From<InstallTransactionView> for InstallActivityView {
    fn from(view: InstallTransactionView) -> Self {
        Self {
            transaction_id: view.transaction_id,
            profile_id: view.profile_id,
            job_id: view.job_id,
            phase: view.phase,
            state: view.state,
            percent: view
                .progress
                .percent
                .filter(|_| !view.progress.indeterminate),
            failure: view.failure.map(|detail| detail.code),
            cancellable: view.cancellable,
        }
    }
}

impl From<InstallTransactionRecord> for InstallActivityView {
    fn from(record: InstallTransactionRecord) -> Self {
        Self {
            transaction_id: record.id,
            profile_id: record.profile_id,
            job_id: record.job_id,
            phase: record.state.phase(),
            state: record.state,
            percent: None,
            failure: record.error_code,
            cancellable: false,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct ActivitySnapshot {
    downloads: Option<DownloadQueueView>,
    installs: Vec<InstallActivityView>,
    download_links: Vec<(InstallTransactionId, modhub::downloads::DownloadId)>,
    recovery: Option<modhub::install::RecoveryActivitySnapshot>,
    jobs: JobList,
    coordinator_jobs: [Option<JobId>; 2],
}

fn parse<T: serde::de::DeserializeOwned>(
    request: &Request<'_>,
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
pub(crate) async fn get_activity_snapshot(
    downloads: State<'_, DownloadManagerState>,
    engine: State<'_, InstallEngineState>,
    storage: State<'_, StorageState>,
    jobs: State<'_, JobManager>,
    request: Request<'_>,
) -> Result<ActivitySnapshot, AppError> {
    if !matches!(request.body(), InvokeBody::Json(body) if body.as_object().is_some_and(|args| args.is_empty()))
    {
        return Err(AppError::invalid_request("get_activity_snapshot"));
    }
    let download_manager = downloads.inner().as_ref();
    let queue = if let Some(manager) = download_manager {
        let queue = manager.snapshot().await?;
        Some(DownloadQueueView {
            summary: queue.summary,
            items: queue.items,
        })
    } else {
        None
    };
    let install_engine = engine.inner().as_ref();
    let (live_views, live_links) = install_engine
        .map(|engine| engine.activity_snapshot())
        .unwrap_or_default();
    let mut live: BTreeMap<_, _> = live_views
        .into_iter()
        .map(|view| (view.transaction_id, view))
        .collect();
    let mut installs: Vec<InstallActivityView> = Vec::new();
    let mut download_links = BTreeSet::new();
    if let Ok(storage) = storage.inner() {
        let journal = storage.install();
        let records = journal.list_activity().await?;
        for record in records {
            let view = live.remove(&record.id);
            installs.push(match view {
                Some(progress) if progress.state == record.state => progress.into(),
                _ => record.into(),
            });
        }
        download_links.extend(journal.list_activity_downloads().await?);
    }
    let transactions: BTreeSet<_> = installs.iter().map(|view| view.transaction_id).collect();
    let download_ids: BTreeSet<_> = queue
        .iter()
        .flat_map(|queue| queue.items.iter().map(|item| item.id))
        .collect();
    download_links.extend(live_links);
    download_links.retain(|(transaction, download)| {
        transactions.contains(transaction) && download_ids.contains(download)
    });
    let mut recovery = install_engine.map(|engine| engine.recovery_snapshot());
    if let Some(snapshot) = &mut recovery {
        for profile in &mut snapshot.profiles {
            profile.progress.current_item = None;
            if let Some(failure) = &mut profile.failure {
                failure.blocked_reason = None;
            }
        }
    }
    Ok(ActivitySnapshot {
        downloads: queue,
        installs,
        download_links: download_links.into_iter().collect(),
        recovery,
        jobs: jobs.list(),
        coordinator_jobs: [
            download_manager.and_then(|manager| manager.active_runner_id()),
            install_engine.and_then(|engine| engine.activity_job_id()),
        ],
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum ControlAction {
    Pause,
    Resume,
    Cancel,
    Retry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlArgs {
    id: String,
    action: ControlAction,
}

#[tauri::command]
pub(crate) async fn control_activity_download(
    downloads: State<'_, DownloadManagerState>,
    request: Request<'_>,
) -> Result<(), AppError> {
    const COMMAND: &str = "control_activity_download";
    let args: ControlArgs = parse(&request, COMMAND)?;
    let id = modhub::downloads::DownloadId::parse_str(&args.id)?;
    let action = match args.action {
        ControlAction::Pause => DownloadAction::Pause,
        ControlAction::Resume => DownloadAction::Resume,
        ControlAction::Cancel => DownloadAction::Cancel,
        ControlAction::Retry => DownloadAction::Retry,
    };
    downloads
        .inner()
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, COMMAND))?
        .control_from_activity(id, action)
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    id: String,
}

#[tauri::command]
pub(crate) async fn cancel_activity_install(
    engine: State<'_, InstallEngineState>,
    request: Request<'_>,
) -> Result<(), AppError> {
    const COMMAND: &str = "cancel_activity_install";
    let args: CancelArgs = parse(&request, COMMAND)?;
    let id = InstallTransactionId::parse_str(&args.id)?;
    engine
        .inner()
        .as_ref()
        .ok_or_else(|| AppError::new(ErrorCode::StorageUnavailable, COMMAND))?
        .cancel_activity_transaction(id)
        .await
}
