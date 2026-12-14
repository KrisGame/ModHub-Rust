#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod activity_ipc;
mod app_info;
mod app_paths;
mod catalog;
mod catalog_ipc;
mod downloads_manager;
mod drafts_ipc;
mod install_engine;
mod jobs_ipc;
mod local_lookup;
mod preview;
mod preview_ipc;
mod profile_watcher;
mod profiles_ipc;
mod settings_ipc;
mod storage;
mod update_manager;
mod updates_ipc;

use std::sync::atomic::{AtomicU8, Ordering};

use crate::{
    app_paths::AppPaths, downloads_manager::DownloadManager, error::AppError,
    install_engine::InstallEngine, storage::Storage,
};
use modhub::downloads::DOWNLOAD_CHANGED_EVENT;
use modhub::error;
use modhub::install::{INSTALL_CHANGED_EVENT, RECOVERY_CHANGED_EVENT};
use modhub::jobs::{CHANGED_EVENT, JobManager};
use serde::Serialize;
use tauri::{Emitter, EventTarget, Manager, RunEvent};

type StorageState = Result<Storage, AppError>;
type DownloadManagerState = Option<DownloadManager>;
type InstallEngineState = Option<InstallEngine>;

fn with_commands<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.invoke_handler(tauri::generate_handler![
        activity_ipc::get_activity_snapshot,
        activity_ipc::control_activity_download,
        activity_ipc::cancel_activity_install,
        app_info::get_app_info,
        settings_ipc::get_settings,
        settings_ipc::save_settings,
        jobs_ipc::list_jobs,
        jobs_ipc::get_job,
        jobs_ipc::cancel_job,
        catalog_ipc::start_catalog_search,
        catalog_ipc::next_catalog_page,
        catalog_ipc::list_catalog_categories,
        catalog_ipc::cancel_catalog_search,
        catalog_ipc::read_project_view,
        catalog_ipc::start_project_view,
        catalog_ipc::close_project_view,
        catalog_ipc::open_project_link,
        preview_ipc::preview_installation,
        preview_ipc::apply_installation,
        preview_ipc::cancel_installation,
        preview_ipc::cancel_installation_preview,
        preview_ipc::verify_preview_freshness,
        drafts_ipc::get_build_draft,
        drafts_ipc::save_build_draft,
        drafts_ipc::delete_build_draft,
        drafts_ipc::get_profile_snapshot,
        drafts_ipc::list_profile_worlds,
        drafts_ipc::import_local_content,
        drafts_ipc::preview_content_activity,
        drafts_ipc::set_content_activity,
        drafts_ipc::watch_profile_content,
        local_lookup::identify_local_content,
        profiles_ipc::list_profiles,
        profiles_ipc::get_profile,
        profiles_ipc::create_profile,
        profiles_ipc::update_profile,
        profiles_ipc::clone_profile,
        profiles_ipc::archive_profile,
        profiles_ipc::restore_profile,
        profiles_ipc::delete_profile,
        updates_ipc::check_profile_updates,
        updates_ipc::plan_profile_updates,
        updates_ipc::apply_profile_updates,
        updates_ipc::preview_profile_migration,
        updates_ipc::apply_profile_migration,
        updates_ipc::cancel_profile_plan,
        updates_ipc::list_profile_backups
    ])
}

fn forward_main_events<R: tauri::Runtime, T: Serialize + Clone + Send + 'static>(
    app: &tauri::AppHandle<R>,
    event_name: &'static str,
    mut events: tokio::sync::broadcast::Receiver<T>,
) -> tauri::async_runtime::JoinHandle<()> {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if app
                        .emit_to(EventTarget::webview_window("main"), event_name, event)
                        .is_err()
                    {
                        tracing::warn!(event_name, "Failed to deliver window event");
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

struct Shutdown {
    phase: AtomicU8,
    job_events: tauri::async_runtime::JoinHandle<()>,
    download_events: Option<tauri::async_runtime::JoinHandle<()>>,
    install_events: Option<tauri::async_runtime::JoinHandle<()>>,
    recovery_events: Option<tauri::async_runtime::JoinHandle<()>>,
}

async fn drain_jobs_and_close_storage(jobs: &JobManager, storage: &StorageState) {
    jobs.shutdown().await;
    if let Ok(storage) = storage {
        storage.close().await;
    }
}

fn main() {
    if tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(false)
        .try_init()
        .is_err()
    {
        eprintln!("ModHub diagnostic subscriber could not be initialized");
    }
    let builder = tauri::Builder::default().plugin(
        tauri_plugin_opener::Builder::new()
            .open_js_links_on_click(false)
            .build(),
    );
    with_commands(builder)
        .setup(|app| {
            let storage = AppPaths::resolve(app)
                .and_then(|paths| tauri::async_runtime::block_on(Storage::open(&paths)));
            let jobs = JobManager::new();
            let job_events = forward_main_events(app.handle(), CHANGED_EVENT, jobs.subscribe());
            let mut download_events = None;
            let mut install_events = None;
            let mut recovery_events = None;
            let downloads: DownloadManagerState = match &storage {
                Ok(st) => match DownloadManager::new(st.clone(), jobs.clone()) {
                    Ok(dm) => {
                        if tauri::async_runtime::block_on(dm.recover_on_startup(false)).is_err() {
                            tracing::warn!("Download queue recovery on startup failed");
                        }
                        download_events = Some(forward_main_events(
                            app.handle(),
                            DOWNLOAD_CHANGED_EVENT,
                            dm.subscribe(),
                        ));
                        Some(dm)
                    }
                    Err(_) => {
                        tracing::warn!("DownloadManager could not be initialized");
                        None
                    }
                },
                Err(_) => None,
            };
            let install_engine: InstallEngineState = match (&storage, &downloads) {
                (Ok(st), Some(dm)) => {
                    match InstallEngine::new(st.clone(), dm.clone(), jobs.clone()) {
                        Ok(engine) => {
                            install_events = Some(forward_main_events(
                                app.handle(),
                                INSTALL_CHANGED_EVENT,
                                engine.subscribe(),
                            ));
                            recovery_events = Some(forward_main_events(
                                app.handle(),
                                RECOVERY_CHANGED_EVENT,
                                engine.subscribe_recovery(),
                            ));
                            if tauri::async_runtime::block_on(engine.recover_on_startup()).is_err()
                            {
                                tracing::warn!("Install crash recovery on startup failed");
                            }
                            if tauri::async_runtime::block_on(dm.resume_recovered_queue()).is_err()
                            {
                                tracing::warn!("Download queue resume after recovery failed");
                            }
                            Some(engine)
                        }
                        Err(_) => {
                            tracing::warn!("InstallEngine could not be initialized");
                            None
                        }
                    }
                }
                _ => {
                    if let Some(dm) = &downloads
                        && tauri::async_runtime::block_on(dm.resume_recovered_queue()).is_err()
                    {
                        tracing::warn!("Download queue resume failed");
                    }
                    None
                }
            };
            app.manage::<StorageState>(storage);
            app.manage::<DownloadManagerState>(downloads);
            app.manage::<InstallEngineState>(install_engine);
            app.manage(jobs);
            app.manage(catalog::Catalog::new(None));
            app.manage(preview::PreviewService::new());
            app.manage(update_manager::UpdateService::new());
            app.manage(Shutdown {
                phase: AtomicU8::new(0),
                job_events,
                download_events,
                install_events,
                recovery_events,
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build ModHub")
        .run(|app, event| {
            if let RunEvent::ExitRequested { api, code, .. } = event {
                let shutdown = app.state::<Shutdown>();
                if shutdown.phase.load(Ordering::Acquire) == 2 {
                    return;
                }
                api.prevent_exit();
                if shutdown
                    .phase
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Ok(storage) = app.state::<StorageState>().inner() {
                        storage.profile_watcher().shutdown().await;
                    }
                    if let Some(ie) = app.state::<InstallEngineState>().inner() {
                        ie.shutdown().await;
                    }
                    if let Some(dm) = app.state::<DownloadManagerState>().inner() {
                        dm.begin_shutdown();
                    }
                    app.state::<preview::PreviewService>()
                        .shutdown(app.state::<JobManager>().inner());
                    app.state::<update_manager::UpdateService>().shutdown();
                    app.state::<catalog::Catalog>().shutdown().await;
                    drain_jobs_and_close_storage(
                        app.state::<JobManager>().inner(),
                        app.state::<StorageState>().inner(),
                    )
                    .await;
                    let shutdown = app.state::<Shutdown>();
                    shutdown.job_events.abort();
                    if let Some(handle) = &shutdown.download_events {
                        handle.abort();
                    }
                    if let Some(handle) = &shutdown.install_events {
                        handle.abort();
                    }
                    if let Some(handle) = &shutdown.recovery_events {
                        handle.abort();
                    }
                    shutdown.phase.store(2, Ordering::Release);
                    app.exit(code.unwrap_or(0));
                });
            }
        });
}

#[cfg(test)]
mod tests {
    mod shutdown;

    use std::path::Path;

    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder};
    use tauri::webview::InvokeRequest;
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    fn request(command: &str, body: serde_json::Value) -> InvokeRequest {
        let url = if cfg!(target_os = "windows") {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        };
        InvokeRequest {
            cmd: command.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: url.parse().unwrap(),
            body: InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        }
    }

    fn app_info_request() -> InvokeRequest {
        request("get_app_info", serde_json::json!({}))
    }

    #[test]
    fn catalog_ipc_validates_payload_and_scope() {
        use serde_json::json;
        use tauri::Manager;

        let root = tempfile::tempdir().unwrap();
        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        app.manage(super::catalog::Catalog::new(None));
        let window = |label| {
            WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
                .data_directory(root.path().join(label))
                .build()
                .unwrap()
        };
        let main = window("main");
        let other = window("other");
        let id = uuid::Uuid::new_v4();
        let start = json!({
            "query": {"requestId":id, "query":"fixture", "sources":["modrinth","modrinth"]},
            "channel":"__CHANNEL__:2"
        });
        let error =
            get_ipc_response(&main, request("start_catalog_search", start.clone())).unwrap_err();
        assert_eq!(error["code"], "INVALID_REQUEST");
        assert!(!error.to_string().contains("fixture"));
        let cancel = json!({"requestId":id});
        assert!(get_ipc_response(&main, request("cancel_catalog_search", cancel.clone())).is_ok());
        let unsafe_link = json!({"url":"file:///fixture"});
        let error =
            get_ipc_response(&main, request("open_project_link", unsafe_link.clone())).unwrap_err();
        assert_eq!(error["code"], "INVALID_REQUEST");
        let close_project = json!({"view":id});
        let project_start = json!({"view":id,"project":{"source":"local","id":"fixture"}});
        assert!(
            get_ipc_response(&main, request("start_project_view", project_start.clone())).is_ok()
        );
        assert!(
            get_ipc_response(&main, request("close_project_view", close_project.clone())).is_ok()
        );
        let stale = json!({"request":{"action":"overview","view":id}});
        let error = get_ipc_response(&main, request("read_project_view", stale)).unwrap_err();
        assert_eq!(error["code"], "PROVIDER_CANCELLED");
        let mut valid = start;
        valid["query"]["sources"] = json!(["local"]);
        for (command, payload) in [
            ("start_catalog_search", valid),
            (
                "next_catalog_page",
                json!({"requestId":id,"source":"modrinth","page":2}),
            ),
            ("list_catalog_categories", json!({"source":"local"})),
            ("cancel_catalog_search", cancel),
            (
                "read_project_view",
                json!({"request":{"action":"versions","view":id,"offset":0}}),
            ),
            ("close_project_view", close_project),
            ("start_project_view", project_start),
            ("open_project_link", unsafe_link),
        ] {
            assert!(get_ipc_response(&other, request(command, payload.clone())).is_err());
            let mut remote = request(command, payload);
            remote.url = "https://example.invalid".parse().unwrap();
            assert!(get_ipc_response(&main, remote).is_err());
        }
        tauri::async_runtime::block_on(app.state::<super::catalog::Catalog>().shutdown());
    }

    #[test]
    fn preview_ipc_validates_payload_and_scope() {
        use serde_json::json;
        use tauri::Manager;

        let root = tempfile::tempdir().unwrap();
        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        let jobs = modhub::jobs::JobManager::new();
        let paths = super::app_paths::AppPaths::from_root(root.path()).unwrap();
        let storage = tauri::async_runtime::block_on(super::storage::Storage::open(&paths));
        app.manage(jobs.clone());
        app.manage::<super::StorageState>(storage);
        app.manage(super::catalog::Catalog::new(None));
        app.manage(super::preview::PreviewService::new());
        let window = |label| {
            WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
                .data_directory(root.path().join(label))
                .build()
                .unwrap()
        };
        let main = window("main");
        let other = window("other");
        let id = uuid::Uuid::new_v4();

        app.manage::<super::InstallEngineState>(None);
        // Unknown field rejected
        let unknown_field = json!({
            "request": {
                "revision": id,
                "game_version": "1.21.1",
                "loader": "fabric",
                "roots": [],
                "extra": true
            }
        });
        let err =
            get_ipc_response(&main, request("preview_installation", unknown_field)).unwrap_err();
        assert_eq!(err["code"], "INVALID_REQUEST");

        // Untrusted frontend `installed_snapshot` assertion is rejected
        let forged_installed = json!({
            "request": {
                "revision": id,
                "game_version": "1.21.1",
                "loader": "fabric",
                "roots": [],
                "installed_snapshot": {
                    "profile_revision": id,
                    "entries": []
                }
            }
        });
        let err =
            get_ipc_response(&main, request("preview_installation", forged_installed)).unwrap_err();
        assert_eq!(err["code"], "INVALID_REQUEST");

        // Cancel preview accepts valid v4 UUID and rejects nil UUID
        let cancel_ok = json!({ "revision": id });
        assert!(
            get_ipc_response(
                &main,
                request("cancel_installation_preview", cancel_ok.clone())
            )
            .is_ok()
        );
        let cancel_bad = json!({ "revision": uuid::Uuid::nil() });
        let err = get_ipc_response(&main, request("cancel_installation_preview", cancel_bad))
            .unwrap_err();
        assert_eq!(err["code"], "INVALID_REQUEST");

        // Verify freshness rejects malformed fingerprint
        let bad_fresh = json!({
            "request": {
                "expected": {
                    "revision": id,
                    "profile_revision": uuid::Uuid::nil(),
                    "snapshot_fingerprint": "not-a-sha256"
                },
                "request": {
                    "revision": id,
                    "game_version": "1.21.1",
                    "loader": "fabric",
                    "roots": []
                }
            }
        });
        let err = get_ipc_response(
            &main,
            request("verify_preview_freshness", bad_fresh.clone()),
        )
        .unwrap_err();
        assert_eq!(err["code"], "INVALID_REQUEST");

        let forged =
            json!({"plan_id":id,"profile_id":id,"url":"https://example.invalid","path":"anything"});
        for command in ["apply_installation", "cancel_installation"] {
            assert!(get_ipc_response(&main, request(command, forged.clone())).is_err());
        }
        // Installation commands also require the local main window.
        for (command, payload) in [
            (
                "preview_installation",
                json!({"request": {"revision": id, "game_version": "1.21.1", "loader": "fabric", "roots": []}}),
            ),
            ("cancel_installation_preview", cancel_ok),
            ("apply_installation", forged.clone()),
            ("cancel_installation", forged),
            ("verify_preview_freshness", bad_fresh),
        ] {
            assert!(get_ipc_response(&other, request(command, payload.clone())).is_err());
            let mut remote = request(command, payload);
            remote.url = "https://example.invalid".parse().unwrap();
            assert!(get_ipc_response(&main, remote).is_err());
        }

        tauri::async_runtime::block_on(async {
            app.state::<super::preview::PreviewService>()
                .shutdown(&jobs);
            app.state::<super::catalog::Catalog>().shutdown().await;
            jobs.shutdown().await;
            if let Ok(storage) = app.state::<super::StorageState>().inner() {
                storage.close().await;
            }
        });
    }

    #[test]
    fn drafts_and_snapshot_ipc_validates_payload_and_scope() {
        use serde_json::json;
        use tauri::Manager;

        let root = tempfile::tempdir().unwrap();
        let paths = super::app_paths::AppPaths::from_root(root.path()).unwrap();
        let storage = tauri::async_runtime::block_on(super::storage::Storage::open(&paths));
        assert!(storage.is_ok());

        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        app.manage::<super::StorageState>(storage);
        app.manage(super::preview::PreviewService::new());
        let window = |label| {
            WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
                .data_directory(root.path().join(label))
                .build()
                .unwrap()
        };
        let main = window("main");
        let other = window("other");

        let invoke_ok = |cmd: &str, payload: serde_json::Value| -> serde_json::Value {
            get_ipc_response(&main, request(cmd, payload))
                .unwrap()
                .deserialize()
                .unwrap()
        };

        // Create a profile via IPC
        let created = invoke_ok(
            "create_profile",
            json!({
                "profile": {
                    "name": "Snapshot IPC Profile",
                    "game_version": "1.21.1",
                    "loader": "fabric",
                    "loader_version": "0.16.4"
                }
            }),
        );
        let profile_id = created["id"].as_str().unwrap().to_owned();

        // Empty draft returns not_found
        let initial = invoke_ok("get_build_draft", json!({ "profile_id": profile_id }));
        assert_eq!(initial["status"], "not_found");

        // Confirmations and raw provider metadata are rejected on save_build_draft
        let bad_confirm = get_ipc_response(
            &main,
            request(
                "save_build_draft",
                json!({
                    "draft": {
                        "profile_id": profile_id,
                        "draft_revision": uuid::Uuid::new_v4(),
                        "game_version": "1.21.1",
                        "loader": "fabric",
                        "confirmations": []
                    }
                }),
            ),
        )
        .unwrap_err();
        assert_eq!(bad_confirm["code"], "INVALID_REQUEST");

        // Save, read, snapshot, and delete via IPC
        let draft_rev = uuid::Uuid::new_v4();
        let saved = invoke_ok(
            "save_build_draft",
            json!({
                "draft": {
                    "profile_id": profile_id,
                    "draft_revision": draft_rev,
                    "game_version": "1.21.1",
                    "loader": "fabric",
                    "selections": [{
                        "project": { "source": "modrinth", "id": "sodium" },
                        "version": { "source": "modrinth", "id": "v1" },
                        "pin": "version"
                    }]
                }
            }),
        );
        assert_eq!(saved["schema_version"], 1);
        assert_eq!(saved["profile_revision"], created["revision"]);

        for expected in [json!(null), json!(uuid::Uuid::new_v4()), json!(draft_rev)] {
            let stale = json!({"expected":{"revision":expected},"draft":{"profile_id":profile_id,"draft_revision":draft_rev,"game_version":"1.21.1","loader":"fabric","selections":[]}});
            assert!(get_ipc_response(&main, request("save_build_draft", stale)).is_err());
        }
        let loaded = invoke_ok("get_build_draft", json!({ "profile_id": profile_id }));
        assert_eq!(loaded["status"], "loaded");
        assert_eq!(loaded["draft"]["selections"], saved["selections"]);
        assert_eq!(loaded["recalculation_required"], true);
        assert_eq!(loaded["profile_revision_changed"], false);

        let snap = invoke_ok("get_profile_snapshot", json!({ "profile_id": profile_id }));
        assert_eq!(snap["profile_id"], profile_id);
        assert_eq!(snap["complete"], true);
        assert_eq!(snap["stale"], false);
        assert_eq!(snap["lockfile"]["status"], "missing");

        let deleted = invoke_ok("delete_build_draft", json!({ "profile_id": profile_id }));
        assert_eq!(deleted["deleted"], true);

        // Non-main window and remote origin denied for all 4 new commands
        let dummy = uuid::Uuid::new_v4();
        for (command, payload) in [
            ("get_build_draft", json!({ "profile_id": dummy })),
            (
                "save_build_draft",
                json!({
                    "draft": {
                        "draft_revision": dummy,
                        "game_version": "1.21.1",
                        "loader": "fabric"
                    }
                }),
            ),
            ("delete_build_draft", json!({ "profile_id": dummy })),
            ("get_profile_snapshot", json!({ "profile_id": dummy })),
        ] {
            assert!(get_ipc_response(&other, request(command, payload.clone())).is_err());
            let mut remote = request(command, payload);
            remote.url = "https://example.invalid".parse().unwrap();
            assert!(get_ipc_response(&main, remote).is_err());
        }

        if let Ok(storage) = app.state::<super::StorageState>().inner() {
            tauri::async_runtime::block_on(storage.close());
        }
    }

    #[test]
    fn profiles_ipc_validates_payload_and_scope() {
        use serde_json::json;
        use tauri::Manager;

        let root = tempfile::tempdir().unwrap();
        let paths = super::app_paths::AppPaths::from_root(root.path()).unwrap();
        let storage = tauri::async_runtime::block_on(super::storage::Storage::open(&paths));
        assert!(storage.is_ok());

        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        app.manage::<super::StorageState>(storage);
        app.manage(super::preview::PreviewService::new());
        let window = |label| {
            WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
                .data_directory(root.path().join(label))
                .build()
                .unwrap()
        };
        let main = window("main");
        let other = window("other");

        let invoke_ok = |cmd: &str, payload: serde_json::Value| -> serde_json::Value {
            get_ipc_response(&main, request(cmd, payload))
                .unwrap()
                .deserialize()
                .unwrap()
        };

        let created = invoke_ok(
            "create_profile",
            json!({
                "profile": {
                    "name": "IPC Fabric",
                    "game_version": "1.21.1",
                    "loader": "fabric",
                    "loader_version": "0.16.4"
                }
            }),
        );
        let id = created["id"].as_str().unwrap().to_owned();
        let rev = created["revision"].as_str().unwrap().to_owned();
        assert_eq!(created["state"], "draft");

        // Changing game_version via update_profile is rejected (deny_unknown_fields)
        let bad_update = get_ipc_response(
            &main,
            request(
                "update_profile",
                json!({
                    "profile": {
                        "id": id,
                        "expected_revision": rev,
                        "game_version": "1.20.1"
                    }
                }),
            ),
        )
        .unwrap_err();
        assert_eq!(bad_update["code"], "INVALID_REQUEST");

        let listed = invoke_ok("list_profiles", json!({}));
        assert_eq!(listed.as_array().unwrap().len(), 1);
        let fetched = invoke_ok("get_profile", json!({ "id": id }));
        assert_eq!(fetched["name"], "IPC Fabric");

        let archived = invoke_ok(
            "archive_profile",
            json!({ "request": { "id": id, "expected_revision": rev } }),
        );
        assert_eq!(archived["state"], "archived");
        let rev2 = archived["revision"].as_str().unwrap().to_owned();

        let restored = invoke_ok(
            "restore_profile",
            json!({ "request": { "id": id, "expected_revision": rev2 } }),
        );
        assert_eq!(restored["state"], "draft");
        let rev3 = restored["revision"].as_str().unwrap().to_owned();

        let mut copy = json!({ "request": { "source_id": id, "name": "IPC Clone" } });
        let missing = get_ipc_response(&main, request("clone_profile", copy.clone())).unwrap_err();
        assert_eq!(missing["code"], "INVALID_REQUEST");
        copy["request"]["expected_revision"] = json!(rev2);
        let stale = get_ipc_response(&main, request("clone_profile", copy.clone())).unwrap_err();
        assert_eq!(stale["code"], "PROFILE_REVISION_MISMATCH");
        assert_eq!(
            invoke_ok("list_profiles", json!({}))
                .as_array()
                .unwrap()
                .len(),
            1
        );
        copy["request"]["expected_revision"] = json!(rev3);
        let cloned = invoke_ok("clone_profile", copy);
        assert_ne!(cloned["id"], id);

        let deleted = invoke_ok(
            "delete_profile",
            json!({ "request": { "id": id, "expected_revision": rev3, "confirm": true } }),
        );
        assert_eq!(deleted["id"], id);

        let dummy_id = uuid::Uuid::new_v4();
        let dummy_rev = uuid::Uuid::new_v4();
        for (command, payload) in [
            ("list_profiles", json!({})),
            ("get_profile", json!({ "id": dummy_id })),
            (
                "create_profile",
                json!({ "profile": { "name": "X", "game_version": "1.21.1", "loader": "vanilla" } }),
            ),
            (
                "update_profile",
                json!({ "profile": { "id": dummy_id, "expected_revision": dummy_rev } }),
            ),
            (
                "clone_profile",
                json!({ "request": { "source_id": dummy_id, "expected_revision": dummy_rev, "name": "Y" } }),
            ),
            (
                "archive_profile",
                json!({ "request": { "id": dummy_id, "expected_revision": dummy_rev } }),
            ),
            (
                "restore_profile",
                json!({ "request": { "id": dummy_id, "expected_revision": dummy_rev } }),
            ),
            (
                "delete_profile",
                json!({ "request": { "id": dummy_id, "expected_revision": dummy_rev, "confirm": true } }),
            ),
        ] {
            assert!(get_ipc_response(&other, request(command, payload.clone())).is_err());
            let mut remote = request(command, payload);
            remote.url = "https://example.invalid".parse().unwrap();
            assert!(get_ipc_response(&main, remote).is_err());
        }

        if let Ok(storage) = app.state::<super::StorageState>().inner() {
            tauri::async_runtime::block_on(storage.close());
        }
    }

    #[test]
    fn jobs_ipc_validates_scope_and_uses_real_registry() {
        use modhub::jobs::{JobManager, JobOutcome};
        use serde_json::json;
        use tauri::Manager;
        use tauri::async_runtime::block_on;

        let root = tempfile::tempdir().unwrap();
        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        let jobs = JobManager::new();
        app.manage(jobs.clone());
        let main = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
            .data_directory(root.path().join("main"))
            .build()
            .unwrap();
        let other = WebviewWindowBuilder::new(&app, "other", WebviewUrl::default())
            .data_directory(root.path().join("other"))
            .build()
            .unwrap();
        let read = |command, args| {
            get_ipc_response(&main, request(command, args))
                .unwrap()
                .deserialize::<serde_json::Value>()
                .unwrap()
        };
        assert_eq!(
            read("list_jobs", json!({})),
            json!({"sequence": 0, "jobs": []})
        );
        let id = block_on(async {
            jobs.start(|context| async move {
                context.cancelled().await;
                Ok(JobOutcome::Cancelled)
            })
            .unwrap()
        });
        let args = json!({"jobId": id});
        assert_eq!(read("get_job", args.clone())["id"], json!(id));
        for (command, payload) in [
            ("list_jobs", json!({})),
            ("get_job", args.clone()),
            ("cancel_job", args.clone()),
        ] {
            assert!(get_ipc_response(&other, request(command, payload.clone())).is_err());
            let mut remote = request(command, payload);
            remote.url = "https://example.invalid".parse().unwrap();
            assert!(get_ipc_response(&main, remote).is_err());
        }
        assert_eq!(read("get_job", args.clone())["state"]["status"], "running");
        let invalid = get_ipc_response(&main, request("cancel_job", json!({"jobId": "invalid"})))
            .unwrap_err();
        assert_eq!(invalid["code"], "INVALID_REQUEST");
        assert_eq!(invalid["params"], json!({}));
        assert_eq!(read("cancel_job", args.clone()), "requested");
        block_on(jobs.shutdown());
        assert_eq!(
            read("get_job", args.clone())["state"]["status"],
            "cancelled"
        );
        assert_eq!(read("cancel_job", args), "already_finished");
    }

    #[test]
    fn activity_ipc_validates_window_scope_and_exact_arguments() {
        use serde_json::json;
        use tauri::Manager;
        use tauri::async_runtime::block_on;

        let root = tempfile::tempdir().unwrap();
        let paths = super::AppPaths::from_root(root.path()).unwrap();
        let storage = block_on(super::Storage::open(&paths)).unwrap();
        let jobs = modhub::jobs::JobManager::new();
        let downloads = super::DownloadManager::new(storage.clone(), jobs.clone()).unwrap();
        let engine =
            super::InstallEngine::new(storage.clone(), downloads.clone(), jobs.clone()).unwrap();
        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        app.manage(jobs);
        app.manage::<super::StorageState>(Ok(storage));
        app.manage::<super::DownloadManagerState>(Some(downloads));
        app.manage::<super::InstallEngineState>(Some(engine));
        let window = |label| {
            WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
                .data_directory(root.path().join(label))
                .build()
                .unwrap()
        };
        let main = window("main");
        let other = window("other");
        let result = get_ipc_response(&main, request("get_activity_snapshot", json!({})))
            .unwrap()
            .deserialize::<serde_json::Value>()
            .unwrap();
        assert_eq!(result["downloads"]["items"], json!([]));
        assert_eq!(result["installs"], json!([]));
        assert_eq!(result["recovery"]["profiles"], json!([]));
        let id = uuid::Uuid::new_v4();
        for (command, args) in [
            ("get_activity_snapshot", json!({})),
            (
                "control_activity_download",
                json!({"id": id, "action": "pause"}),
            ),
            ("cancel_activity_install", json!({"id": id})),
        ] {
            assert!(get_ipc_response(&other, request(command, args.clone())).is_err());
            let mut remote = request(command, args.clone());
            remote.url = "https://example.invalid".parse().unwrap();
            assert!(get_ipc_response(&main, remote).is_err());
            let mut unexpected = args;
            unexpected["url"] = json!("https://example.invalid");
            let error = get_ipc_response(&main, request(command, unexpected)).unwrap_err();
            assert_eq!(error["code"], "INVALID_REQUEST");
        }
        let invalid = get_ipc_response(
            &main,
            request(
                "control_activity_download",
                json!({"id": id, "action": "remove_from_history"}),
            ),
        )
        .unwrap_err();
        assert_eq!(invalid["code"], "INVALID_REQUEST");
    }

    #[test]
    fn settings_ipc_validates_payload_and_scope() {
        use serde_json::json;
        use tauri::Manager;
        use tauri::async_runtime::block_on;

        let root = tempfile::tempdir().unwrap();
        let paths = super::AppPaths::from_root(root.path()).unwrap();
        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        app.manage::<super::StorageState>(block_on(super::Storage::open(&paths)));
        let window = |label| {
            WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
                .data_directory(root.path().join(label))
                .build()
                .unwrap()
        };
        let main = window("main");
        let other = window("other");
        let read = || request("get_settings", json!({}));
        let save = || request("save_settings", json!({ "settings": { "theme": "dark" } }));
        let response = |req| {
            get_ipc_response(&main, req)
                .unwrap()
                .deserialize::<serde_json::Value>()
                .unwrap()
        };
        assert_eq!(
            response(read()),
            json!({ "theme": "system", "language": "system" })
        );
        for invalid in [
            request("get_settings", json!({ "key": "opaque-test-value" })),
            request("save_settings", json!({})),
            request("save_settings", json!([{ "theme": "dark" }])),
            request("save_settings", json!({ "settings": ["dark"] })),
            request("save_settings", json!({ "settings": { "theme": "other" } })),
            request(
                "save_settings",
                json!({ "settings": { "theme": "dark", "language": "fr" } }),
            ),
            request(
                "save_settings",
                json!({ "settings": { "theme": "dark", "language": null } }),
            ),
            request(
                "save_settings",
                json!({ "settings": { "theme": "dark", "unknown": "opaque-test-value" } }),
            ),
            request(
                "save_settings",
                json!({ "settings": { "theme": "dark" }, "unknown": true }),
            ),
        ] {
            let error = get_ipc_response(&main, invalid).unwrap_err();
            assert_eq!(error["code"], "INVALID_REQUEST");
            assert_eq!(error["params"], json!({}));
            assert!(!error.to_string().contains("opaque-test-value"));
        }
        for denied in [read(), save()] {
            assert!(get_ipc_response(&other, denied).is_err());
        }
        for mut denied in [read(), save()] {
            denied.url = "https://example.invalid".parse().unwrap();
            assert!(get_ipc_response(&main, denied).is_err());
        }
        assert_eq!(
            response(read()),
            json!({ "theme": "system", "language": "system" })
        );
        assert_eq!(
            response(save()),
            json!({ "theme": "dark", "language": "system" })
        );
        assert_eq!(
            response(read()),
            json!({ "theme": "dark", "language": "system" })
        );
        block_on(
            app.state::<super::StorageState>()
                .inner()
                .as_ref()
                .unwrap()
                .close(),
        );
    }

    #[test]
    fn app_info_is_available_only_to_the_main_window() {
        let app = super::with_commands(mock_builder())
            .build(tauri::generate_context!())
            .unwrap();
        let data_directory = Path::new(env!("OUT_DIR")).join("test-webview");
        let main = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
            .data_directory(data_directory.join("main"))
            .build()
            .unwrap();
        let other = WebviewWindowBuilder::new(&app, "other", WebviewUrl::default())
            .data_directory(data_directory.join("other"))
            .build()
            .unwrap();

        let info = get_ipc_response(&main, app_info_request())
            .unwrap()
            .deserialize::<serde_json::Value>()
            .unwrap();
        assert_eq!(
            info,
            serde_json::json!({
                "name": "ModHub",
                "version": env!("CARGO_PKG_VERSION"),
                "platform": std::env::consts::OS,
                "architecture": std::env::consts::ARCH,
            })
        );
        let mut invalid = app_info_request();
        invalid.body = InvokeBody::Json(serde_json::json!({ "unexpected": "opaque-test-value" }));
        let response = get_ipc_response(&main, invalid).unwrap_err();
        let id = response["correlation_id"].as_str().unwrap();
        assert!(
            id.strip_prefix("ipc-")
                .and_then(|n| n.parse::<u64>().ok())
                .is_some()
        );
        assert_eq!(
            response,
            serde_json::json!({
                "code": "INVALID_REQUEST",
                "message_key": "error.invalid_request",
                "params": {},
                "retryable": false,
                "correlation_id": id,
            })
        );
        let error = get_ipc_response(&other, app_info_request()).unwrap_err();
        assert!(
            error
                .as_str()
                .is_some_and(|text| text.contains("not allowed")),
            "expected Tauri to deny get_app_info for another window, got {error}"
        );
    }
}
