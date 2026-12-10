use std::sync::Arc;
use std::time::Duration;

use modhub::jobs::{JobManager, JobOutcome};
use serde_json::{json, to_value};
use tokio::sync::oneshot;

use crate::{AppPaths, Storage, drain_jobs_and_close_storage};

#[test]
fn shutdown_drains_job_using_sqlite_before_closing_storage() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(dir.path()).unwrap();

    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async {
            let storage = Arc::new(Ok(Storage::open(&paths).await.unwrap()));
            let jobs = JobManager::new();
            let (started, ready) = oneshot::channel();
            let job_storage = Arc::clone(&storage);
            let id = jobs
                .start(|job| async move {
                    started.send(()).unwrap();
                    job.cancelled().await;
                    let update =
                        serde_json::from_value(json!({"theme": "dark", "language": "en"})).unwrap();
                    job_storage
                        .as_ref()
                        .as_ref()
                        .unwrap()
                        .settings()
                        .save(update)
                        .await?;
                    Ok(JobOutcome::Cancelled)
                })
                .unwrap();
            ready.await.unwrap();

            drain_jobs_and_close_storage(&jobs, &storage).await;
            assert_eq!(
                to_value(jobs.get(id).unwrap()).unwrap()["state"]["status"],
                "cancelled"
            );
            let closed = storage
                .as_ref()
                .as_ref()
                .unwrap()
                .settings()
                .read()
                .await
                .unwrap_err();
            assert_eq!(to_value(closed).unwrap()["code"], "SETTINGS_READ_FAILED");

            let reopened = Storage::open(&paths).await.unwrap();
            assert_eq!(
                to_value(reopened.settings().read().await.unwrap()).unwrap(),
                json!({"theme": "dark", "language": "en"})
            );
            reopened.close().await;
        })
        .await
        .expect("shutdown must complete");
    });
}

#[test]
fn shutdown_preserves_inflight_download_for_restart_recovery() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use modhub::downloads::{
        DownloadKind, DownloadRequest, DownloadSource, DownloadState, ExpectedHashes, UrlPolicy,
    };
    use modhub::providers::{DownloadAccess, ExternalKey, FileId, SourceId, VersionId};

    use crate::downloads_manager::{AppPathsDiskSpaceChecker, DownloadConfig, DownloadManager};

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_root(dir.path()).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (first_chunk_sent_tx, first_chunk_sent_rx) = std::sync::mpsc::channel();
    let (release_server_tx, release_server_rx) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\n\r\nhello",
            );
            let _ = stream.flush();
            let _ = first_chunk_sent_tx.send(());
            let _ = release_server_rx.recv_timeout(Duration::from_secs(5));
        }
    });

    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async {
            let storage = Arc::new(Ok(Storage::open(&paths).await.unwrap()));
            let jobs = JobManager::new();
            let config = DownloadConfig {
                url_policy: UrlPolicy {
                    allow_loopback_http: true,
                    extra_allowed_hosts: vec!["127.0.0.1".into()],
                    max_redirects: 3,
                },
                ..Default::default()
            };
            let dm = DownloadManager::with_config(
                storage.as_ref().as_ref().unwrap().clone(),
                jobs.clone(),
                config,
                Arc::new(AppPathsDiskSpaceChecker),
            )
            .unwrap();

            let outcome = dm
                .enqueue(DownloadRequest {
                    parent_job_id: None,
                    kind: DownloadKind::Mod,
                    pool: None,
                    priority: 0,
                    source: DownloadSource::Modrinth,
                    project_id: None,
                    version_id: None,
                    file_id: Some(FileId {
                        version: VersionId(SourceId::Modrinth(
                            ExternalKey::try_from("SHUT0001".to_owned()).unwrap(),
                        )),
                        external_file: ExternalKey::try_from("shut.jar".to_owned()).unwrap(),
                    }),
                    filename: "shut.jar".into(),
                    expected_size: Some(100),
                    expected_hashes: ExpectedHashes::default(),
                    access: DownloadAccess::Direct {
                        url: format!("http://127.0.0.1:{port}/shut.jar"),
                    },
                })
                .await
                .unwrap();

            first_chunk_sent_rx
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;

            dm.begin_shutdown();
            drain_jobs_and_close_storage(&jobs, &storage).await;
            let _ = release_server_tx.send(());

            let reopened = Storage::open(&paths).await.unwrap();
            let row = reopened.downloads().get(outcome.item.id).await.unwrap();
            assert_eq!(row.state, DownloadState::Queued);
            assert_eq!(row.bytes_downloaded, 5);
            assert_eq!(row.etag.as_deref(), Some("\"v1\""));
            reopened.close().await;
        })
        .await
        .expect("shutdown download test must complete");
    });
}
