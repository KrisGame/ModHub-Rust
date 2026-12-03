#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_info;

fn with_commands<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.invoke_handler(tauri::generate_handler![app_info::get_app_info])
}

fn main() {
    with_commands(tauri::Builder::default())
        .run(tauri::generate_context!())
        .expect("failed to run ModHub");
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder};
    use tauri::webview::InvokeRequest;
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    fn app_info_request() -> InvokeRequest {
        let url = if cfg!(target_os = "windows") {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        };
        InvokeRequest {
            cmd: "get_app_info".into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: url.parse().unwrap(),
            body: InvokeBody::default(),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        }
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
        let error = get_ipc_response(&other, app_info_request()).unwrap_err();
        assert!(
            error
                .as_str()
                .is_some_and(|text| text.contains("not allowed")),
            "expected Tauri to deny get_app_info for another window, got {error}"
        );
    }
}
