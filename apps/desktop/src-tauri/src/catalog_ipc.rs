use serde::Deserialize;
use tauri::ipc::{InvokeBody, JavaScriptChannelId, Request};
use tauri::{State, Webview};
use uuid::Uuid;

use crate::{
    catalog::{Catalog, CategoryOption, Query, Update},
    error::AppError,
};
use modhub::providers::Source;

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
    let channel = args.channel.channel_on::<R, Update>(webview);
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
