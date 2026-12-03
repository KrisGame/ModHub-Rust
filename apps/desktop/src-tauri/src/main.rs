#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_info;
mod app_paths;
mod error;
mod settings_ipc;
mod storage;

use tauri::{Manager, RunEvent};

use crate::{app_paths::AppPaths, error::AppError, storage::Storage};

type StorageState = Result<Storage, AppError>;

fn with_commands<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.invoke_handler(tauri::generate_handler![
        app_info::get_app_info,
        settings_ipc::get_settings,
        settings_ipc::save_settings
    ])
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
    with_commands(tauri::Builder::default())
        .setup(|app| {
            let storage = AppPaths::resolve(app)
                .and_then(|paths| tauri::async_runtime::block_on(Storage::open(&paths)));
            app.manage::<StorageState>(storage);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build ModHub")
        .run(|app, event| {
            if matches!(event, RunEvent::Exit)
                && let Some(state) = app.try_state::<StorageState>()
                && let Ok(storage) = state.inner()
            {
                tauri::async_runtime::block_on(storage.close());
            }
        });
}

#[cfg(test)]
mod tests {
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
        assert_eq!(response(read()), json!({ "theme": "system" }));
        for invalid in [
            request("get_settings", json!({ "key": "opaque-test-value" })),
            request("save_settings", json!({})),
            request("save_settings", json!([{ "theme": "dark" }])),
            request("save_settings", json!({ "settings": ["dark"] })),
            request("save_settings", json!({ "settings": { "theme": "other" } })),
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
        assert_eq!(response(read()), json!({ "theme": "system" }));
        assert_eq!(response(save()), json!({ "theme": "dark" }));
        assert_eq!(response(read()), json!({ "theme": "dark" }));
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
