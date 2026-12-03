use std::future::pending;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::*;

fn run(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(8), test)
                .await
                .expect("job test timed out");
        });
}

async fn next(events: &mut broadcast::Receiver<JobChanged>) -> JobChanged {
    events.recv().await.unwrap()
}

fn error_code(error: AppError) -> Value {
    serde_json::to_value(error).unwrap()["code"].clone()
}

#[test]
fn success_failure_and_panics_emit_safe_terminal_states() {
    run(async {
        let jobs = JobManager::new();
        let mut events = jobs.subscribe();
        for expected in [None, Some("JOB_FAILED"), Some("JOB_FAILED")] {
            let panic_worker = expected.is_some() && jobs.list().jobs.len() == 2;
            let id = jobs
                .start(move |_| async move {
                    assert!(!panic_worker, "fixture worker panic");
                    match expected {
                        Some(_) => Err(AppError::new(ErrorCode::JobFailed, "test_job")),
                        None => Ok(JobOutcome::Completed),
                    }
                })
                .unwrap();
            let start = next(&mut events).await;
            let finish = next(&mut events).await;
            assert_eq!(start.entity_id, id);
            assert_eq!(finish.sequence, start.sequence + 1);
            assert!(matches!(start.job.state, JobState::Running));
            let result = jobs.get(id).unwrap().state;
            if let Some(code) = expected {
                let JobState::Failed { error } = result else {
                    panic!("expected failed job")
                };
                let value = serde_json::to_value(error).unwrap();
                assert_eq!(value["code"], code);
                assert_eq!(value["params"], json!({}));
                assert!(!value.to_string().contains("fixture worker panic"));
            } else {
                assert!(matches!(result, JobState::Succeeded));
            }
        }
        jobs.shutdown().await;
    });
}

#[test]
fn progress_is_validated_throttled_and_flushes_the_latest_value() {
    run(async {
        assert_eq!(Percent::new(101), None);
        let jobs = JobManager::new();
        let mut events = jobs.subscribe();
        let (release, wait) = oneshot::channel();
        let id = jobs
            .start(|job| async move {
                for percent in 0..=100 {
                    job.report_progress(JobProgress::Determinate {
                        percent: Percent::new(percent).unwrap(),
                    });
                }
                wait.await.unwrap();
                Ok(JobOutcome::Completed)
            })
            .unwrap();
        let start = next(&mut events).await;
        assert_eq!(start.job.progress, JobProgress::Indeterminate);
        assert_eq!(
            next(&mut events).await.job.progress,
            JobProgress::Determinate {
                percent: Percent(0)
            }
        );
        assert_eq!(
            next(&mut events).await.job.progress,
            JobProgress::Determinate {
                percent: Percent(100)
            }
        );
        assert_eq!(
            jobs.get(id).unwrap().progress,
            JobProgress::Determinate {
                percent: Percent(100)
            }
        );
        assert!(events.try_recv().is_err());
        release.send(()).unwrap();
        assert!(matches!(
            next(&mut events).await.job.state,
            JobState::Succeeded
        ));
        jobs.shutdown().await;
    });
}

#[test]
fn capacity_cancellation_and_shutdown_release_resources() {
    struct Resource(Arc<AtomicBool>);
    impl Drop for Resource {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    run(async {
        let jobs = JobManager::new();
        let mut events = jobs.subscribe();
        let released = Arc::new(AtomicBool::new(false));
        let resource = Resource(released.clone());
        let first = jobs
            .start(|job| async move {
                job.cancelled().await;
                assert!(job.is_cancelled());
                drop(resource);
                Ok(JobOutcome::Cancelled)
            })
            .unwrap();
        let resource = Resource(released.clone());
        let second = jobs
            .start(|_| async move {
                let _resource = resource;
                pending::<Result<JobOutcome, AppError>>().await
            })
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(next(&mut events).await.entity_id, first);
        assert_eq!(next(&mut events).await.entity_id, second);
        assert_eq!(
            error_code(jobs.start(|_| async { unreachable!() }).unwrap_err()),
            "JOB_CAPACITY"
        );
        assert_eq!(jobs.cancel(first).unwrap(), CancelResult::Requested);
        assert_eq!(jobs.cancel(first).unwrap(), CancelResult::AlreadyRequested);
        assert!(matches!(
            next(&mut events).await.job.state,
            JobState::Cancelling
        ));
        assert!(matches!(
            next(&mut events).await.job.state,
            JobState::Cancelled
        ));
        assert!(released.swap(false, Ordering::AcqRel));
        assert_eq!(jobs.cancel(first).unwrap(), CancelResult::AlreadyFinished);
        jobs.shutdown_with_grace(Duration::from_millis(15)).await;
        assert!(released.load(Ordering::Acquire));
        let JobState::Failed { error } = jobs.get(second).unwrap().state else {
            panic!("expected interruption")
        };
        assert_eq!(error_code(error), "JOB_INTERRUPTED");
        assert_eq!(
            error_code(jobs.start(|_| async { unreachable!() }).unwrap_err()),
            "JOB_UNAVAILABLE"
        );
        assert!(jobs.0.tracker.is_empty());
    });
}

#[test]
fn cancellation_racing_completion_keeps_completed_side_effects_successful() {
    run(async {
        let jobs = JobManager::new();
        let mut events = jobs.subscribe();
        for _ in 0..8 {
            let (finish, wait) = oneshot::channel();
            let id = jobs
                .start(|_| async move {
                    wait.await.unwrap();
                    Ok(JobOutcome::Completed)
                })
                .unwrap();
            assert!(matches!(
                next(&mut events).await.job.state,
                JobState::Running
            ));
            let counterpart = jobs.clone();
            let cancel = thread::spawn(move || counterpart.cancel(id).unwrap());
            finish.send(()).unwrap();
            let mut terminal = next(&mut events).await;
            if matches!(terminal.job.state, JobState::Cancelling) {
                terminal = next(&mut events).await;
            }
            assert!(matches!(terminal.job.state, JobState::Succeeded));
            assert!(matches!(
                cancel.join().unwrap(),
                CancelResult::Requested | CancelResult::AlreadyFinished
            ));
        }
        jobs.shutdown().await;
    });
}

#[test]
fn retention_is_bounded_and_eviction_advances_sequence() {
    run(async {
        let jobs = JobManager::new();
        let mut events = jobs.subscribe();
        let mut first = None;
        for _ in 0..=HISTORY_LIMIT {
            let id = jobs.start(|_| async { Ok(JobOutcome::Completed) }).unwrap();
            first.get_or_insert(id);
            next(&mut events).await;
            let terminal = next(&mut events).await;
            if terminal.sequence > (2 * HISTORY_LIMIT) as u64 {
                assert_eq!(terminal.evicted_id, first);
            } else {
                assert_eq!(terminal.evicted_id, None);
            }
        }
        let snapshot = jobs.list();
        assert_eq!(snapshot.jobs.len(), HISTORY_LIMIT);
        assert_eq!(snapshot.sequence, (2 * (HISTORY_LIMIT + 1)) as u64);
        assert_eq!(
            error_code(jobs.get(first.unwrap()).unwrap_err()),
            "JOB_NOT_FOUND"
        );
        jobs.shutdown().await;
    });
}
