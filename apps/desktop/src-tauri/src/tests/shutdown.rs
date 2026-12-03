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
