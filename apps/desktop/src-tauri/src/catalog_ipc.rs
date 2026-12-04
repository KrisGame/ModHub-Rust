use serde::Deserialize;
use tauri::ipc::{InvokeBody, JavaScriptChannelId, Request};
use tauri::{AppHandle, State, Webview};
use tauri_plugin_opener::OpenerExt;
use uuid::Uuid;

use crate::{
    catalog::{
        Catalog, CategoryOption, Event, Query,
        project_view::{ProjectData, ProjectRequest, safe_project_link},
    },
    error::{AppError, ErrorCode},
};
use modhub::providers::{ProjectId, Source};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    query: Query,
    channel: JavaScriptChannelId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Cancel {
    request_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Next {
    request_id: Uuid,
    source: Source,
    page: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Categories {
    source: Source,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectAccess {
    request: ProjectRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectStart {
    view: Uuid,
    project: ProjectId,
}

#[tauri::command]
pub(crate) fn start_project_view(
    state: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<(), AppError> {
    let args: ProjectStart = parse(request, "start_project_view")?;
    state.start_project_view(args.view, args.project)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectClose {
    view: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectLink {
    url: String,
}

#[tauri::command]
pub(crate) async fn read_project_view(
    state: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<ProjectData, AppError> {
    let args: ProjectAccess = parse(request, "read_project_view")?;
    state.read_project_view(args.request).await
}

#[tauri::command]
pub(crate) fn close_project_view(
    state: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<(), AppError> {
    let args: ProjectClose = parse(request, "close_project_view")?;
    state.close_project_view(args.view);
    Ok(())
}

#[tauri::command]
pub(crate) fn open_project_link<R: tauri::Runtime>(
    app: AppHandle<R>,
    request: Request<'_>,
) -> Result<(), AppError> {
    let args: ProjectLink = parse(request, "open_project_link")?;
    let url = safe_project_link(&args.url)
        .ok_or_else(|| AppError::invalid_request("open_project_link"))?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|_| AppError::new(ErrorCode::ProviderUnavailable, "open_project_link"))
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
pub(crate) fn start_catalog_search<R: tauri::Runtime>(
    state: State<'_, Catalog>,
    webview: Webview<R>,
    request: Request<'_>,
) -> Result<(), AppError> {
    let args: Start = parse(request, "start_catalog_search")?;
    let channel = args.channel.channel_on::<R, Event>(webview);
    state.start(
        args.query,
        Box::new(move |update| channel.send(update).is_ok()),
    )
}

#[tauri::command]
pub(crate) fn cancel_catalog_search(
    state: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<(), AppError> {
    let args: Cancel = parse(request, "cancel_catalog_search")?;
    state.cancel(args.request_id);
    Ok(())
}

#[tauri::command]
pub(crate) fn next_catalog_page(
    state: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<bool, AppError> {
    let args: Next = parse(request, "next_catalog_page")?;
    Ok(state.next(args.request_id, args.source, args.page))
}

#[tauri::command]
pub(crate) async fn list_catalog_categories(
    state: State<'_, Catalog>,
    request: Request<'_>,
) -> Result<Vec<CategoryOption>, AppError> {
    let args: Categories = parse(request, "list_catalog_categories")?;
    state.categories(args.source).await
}
