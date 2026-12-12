//! Comprehensive automated tests for DownloadManager against a local TCP HTTP
//! test server, SQLite persistence, and `AppPaths` filesystem security
//! (§11.1–11.2, DL-01–04, SEC-02/06).

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use modhub::{
    downloads::{
        DownloadAction, DownloadKind, DownloadPool, DownloadRequest, DownloadSource, DownloadState,
        ExpectedHashes, IntegrityLevel, RetryPolicy, UrlPolicy,
    },
    error::ErrorCode,
    jobs::{JobManager, JobOutcome},
    providers::{DownloadAccess, ExternalKey, FileId, SourceId, VersionId},
};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use super::*;

#[derive(Clone)]
struct FixedDiskSpace(Arc<AtomicU64>);

impl DiskSpaceChecker for FixedDiskSpace {
    fn available_bytes(&self, _paths: &AppPaths) -> Result<u64, AppError> {
        Ok(self.0.load(Ordering::Acquire))
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
struct RecordedRequest {
    raw: String,
    path: String,
    range: Option<String>,
    if_range: Option<String>,
}

type CustomHandler = Arc<dyn Fn(&RecordedRequest, &mut TcpStream) + Send + Sync + 'static>;

enum ScriptAction {
    Static {
        status: u16,
        headers: String,
        body: Vec<u8>,
        delay: Duration,
    },
    Custom(CustomHandler),
}

struct TestHttpServer {
    port: u16,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl TestHttpServer {
    fn start(actions: Vec<ScriptAction>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let queue = Arc::new(Mutex::new(VecDeque::from(actions)));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let q = Arc::clone(&queue);
        let reqs = Arc::clone(&requests);
        let st = Arc::clone(&stop);

        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !st.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let q = Arc::clone(&q);
                        let reqs = Arc::clone(&reqs);
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let Some(req) = read_http_request(&mut stream) else {
                                return;
                            };
                            reqs.lock().unwrap().push(req.clone());
                            let action = q.lock().unwrap().pop_front();
                            match action {
                                Some(ScriptAction::Static {
                                    status,
                                    headers,
                                    body,
                                    delay,
                                }) => {
                                    if !delay.is_zero() {
                                        thread::sleep(delay);
                                    }
                                    let head = format!(
                                        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                                        body.len()
                                    );
                                    let _ = stream.write_all(head.as_bytes());
                                    let _ = stream.write_all(&body);
                                    let _ = stream.flush();
                                    let _ = stream.shutdown(Shutdown::Write);
                                }
                                Some(ScriptAction::Custom(handler)) => {
                                    handler(&req, &mut stream);
                                }
                                None => {
                                    let _ = stream.write_all(
                                        b"HTTP/1.1 500 Exhausted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                    );
                                    let _ = stream.shutdown(Shutdown::Write);
                                }
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(4));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            requests,
            stop,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut reader = BufReader::new(stream);
    let mut raw = String::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) if line == "\r\n" => break,
            Ok(_) => raw.push_str(&line),
        }
    }
    if raw.is_empty() {
        return None;
    }
    let first_line = raw.lines().next().unwrap_or_default();
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_owned();
    let mut range = None;
    let mut if_range = None;
    for line in raw.lines().skip(1) {
        if let Some((name, val)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("range") {
                range = Some(val.trim().to_owned());
            } else if name.eq_ignore_ascii_case("if-range") {
                if_range = Some(val.trim().to_owned());
            }
        }
    }
    Some(RecordedRequest {
        raw,
        path,
        range,
        if_range,
    })
}

fn static_ok(body: &[u8], etag: Option<&str>, accept_ranges: bool) -> ScriptAction {
    let mut headers = String::new();
    if accept_ranges {
        headers.push_str("Accept-Ranges: bytes\r\n");
    } else {
        headers.push_str("Accept-Ranges: none\r\n");
    }
    if let Some(etag) = etag {
        headers.push_str(&format!("ETag: {etag}\r\n"));
    }
    ScriptAction::Static {
        status: 200,
        headers,
        body: body.to_vec(),
        delay: Duration::ZERO,
    }
}

fn static_status(status: u16, extra_headers: &str, body: &[u8]) -> ScriptAction {
    ScriptAction::Static {
        status,
        headers: extra_headers.to_owned(),
        body: body.to_vec(),
        delay: Duration::ZERO,
    }
}

fn hashes_for(data: &[u8]) -> ExpectedHashes {
    ExpectedHashes {
        sha256: Some(hex::encode(Sha256::digest(data))),
        sha1: Some(hex::encode(Sha1::digest(data))),
        sha512: Some(hex::encode(Sha512::digest(data))),
    }
}

fn test_config(port: u16) -> DownloadConfig {
    let _ = port;
    DownloadConfig {
        max_concurrent_artifacts: 3,
        max_concurrent_icons: 2,
        max_queue_items: 64,
        max_artifact_bytes: 32 * 1024 * 1024,
        max_cache_bytes: 64 * 1024 * 1024,
        min_free_disk_margin: 1024,
        request_timeout: Duration::from_secs(5),
        progress_event_interval: Duration::from_millis(50),
        progress_persist_interval: Duration::from_millis(50),
        progress_persist_bytes: 16 * 1024,
        url_policy: UrlPolicy {
            allow_loopback_http: true,
            extra_allowed_hosts: vec!["127.0.0.1".into()],
            max_redirects: 3,
        },
        retry_policy: RetryPolicy {
            max_retries: 3,
            base_delay: Duration::from_millis(15),
            max_delay: Duration::from_millis(80),
            max_retry_after: Duration::from_secs(2),
        },
    }
}

fn modrinth_request(
    url: String,
    filename: &str,
    size: Option<u64>,
    hashes: ExpectedHashes,
) -> DownloadRequest {
    DownloadRequest {
        parent_job_id: None,
        kind: DownloadKind::Mod,
        pool: Some(DownloadPool::Artifact),
        priority: 10,
        source: DownloadSource::Modrinth,
        project_id: None,
        version_id: None,
        file_id: Some(FileId {
            version: VersionId(SourceId::Modrinth(
                ExternalKey::try_from("VERS0001".to_owned()).unwrap(),
            )),
            external_file: ExternalKey::try_from(filename.to_owned()).unwrap(),
        }),
        filename: filename.to_owned(),
        expected_size: size,
        expected_hashes: hashes,
        access: DownloadAccess::Direct { url },
    }
}

async fn setup_manager(
    root: &std::path::Path,
    config: DownloadConfig,
    disk: Arc<dyn DiskSpaceChecker>,
) -> (Storage, JobManager, DownloadManager) {
    let paths = AppPaths::from_root(root).unwrap();
    let storage = Storage::open(&paths).await.unwrap();
    let jobs = JobManager::new();
    let dm = DownloadManager::with_config(storage.clone(), jobs.clone(), config, disk).unwrap();
    (storage, jobs, dm)
}

fn run_async(fut: impl std::future::Future<Output = ()>) {
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(15), fut)
            .await
            .expect("download manager test timed out");
    });
}

#[test]
fn streaming_download_verifies_hashes_and_publishes_to_cache() {
    let payload = vec![b'M'; 128 * 1024];
    let expected = hashes_for(&payload);
    let server = TestHttpServer::start(vec![static_ok(&payload, Some("\"v1\""), true)]);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let (storage, jobs, dm) = setup_manager(
            dir.path(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .await;
        let mut events = dm.subscribe();

        let enqueued = dm
            .enqueue(modrinth_request(
                server.url("/mod.jar"),
                "mod.jar",
                Some(payload.len() as u64),
                expected.clone(),
            ))
            .await
            .unwrap();
        assert!(!enqueued.deduplicated);
        assert!(!enqueued.cache_hit);

        let finished = dm
            .wait_for_download(enqueued.item.id, enqueued.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(finished.state, DownloadState::Completed);
        assert_eq!(
            finished.integrity_level,
            IntegrityLevel::VerifiedExpectedHash
        );
        assert_eq!(finished.progress.bytes_downloaded, payload.len() as u64);
        assert_eq!(finished.progress.percent, Some(100));
        assert_eq!(
            finished.artifact_sha256.as_deref(),
            expected.sha256.as_deref()
        );

        // .part removed, verified file exists in cache/artifacts
        assert!(
            storage
                .paths()
                .stat_download_part(enqueued.item.id)
                .unwrap()
                .is_none()
        );
        let mut cached = dm
            .read_verified_cached_artifact(
                finished.artifact_sha256.as_deref().unwrap(),
                &expected,
                Some(payload.len() as u64),
            )
            .await
            .unwrap()
            .expect("cached file must exist and pass verification");
        let mut read_back = Vec::new();
        cached.read_to_end(&mut read_back).unwrap();
        assert_eq!(read_back, payload);

        // Ensure events were received and monotonically sequenced
        let mut prev_seq = 0;
        while let Ok(ev) = events.try_recv() {
            assert!(ev.sequence > prev_seq);
            prev_seq = ev.sequence;
        }
        assert!(prev_seq > 0);

        // Subsequent enqueue hits verified cache without touching HTTP server
        let hit = dm
            .enqueue(modrinth_request(
                server.url("/mod.jar"),
                "mod.jar",
                Some(payload.len() as u64),
                expected,
            ))
            .await
            .unwrap();
        assert!(hit.cache_hit);
        assert_eq!(hit.item.state, DownloadState::Completed);
        assert_eq!(server.recorded().len(), 1);

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn concurrent_downloads_and_low_priority_icon_pool_progress_bounded() {
    let active_now = Arc::new(AtomicUsize::new(0));
    let peak_active = Arc::new(AtomicUsize::new(0));
    let payloads: Arc<Vec<Vec<u8>>> =
        Arc::new((0..5).map(|i| vec![b'A' + i as u8; 16 * 1024]).collect());
    let mut actions = Vec::new();
    for _ in 0..5 {
        let active = Arc::clone(&active_now);
        let peak = Arc::clone(&peak_active);
        let payloads = Arc::clone(&payloads);
        actions.push(ScriptAction::Custom(Arc::new(move |req, stream| {
            let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
            peak.fetch_max(cur, Ordering::AcqRel);
            thread::sleep(Duration::from_millis(60));
            let idx = req
                .path
                .strip_prefix("/item-")
                .and_then(|s| s.strip_suffix(".jar"))
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let data = &payloads[idx];
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(data);
            let _ = stream.shutdown(Shutdown::Write);
            active.fetch_sub(1, Ordering::AcqRel);
        })));
    }

    let server = TestHttpServer::start(actions);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let mut cfg = test_config(server.port);
        cfg.max_concurrent_artifacts = 2;
        cfg.max_concurrent_icons = 1;
        let (storage, jobs, dm) =
            setup_manager(dir.path(), cfg, Arc::new(AppPathsDiskSpaceChecker)).await;

        let mut handles = Vec::new();
        for (i, payload) in payloads.iter().enumerate() {
            let mut req = modrinth_request(
                server.url(&format!("/item-{i}.jar")),
                &format!("item-{i}.jar"),
                Some(payload.len() as u64),
                hashes_for(payload),
            );
            if i == 4 {
                req.kind = DownloadKind::Icon;
                req.pool = Some(DownloadPool::Icon);
            }
            let out = dm.enqueue(req).await.unwrap();
            handles.push((out.item.id, out.waiter_id.unwrap()));
        }

        // Single JobManager slot manages the entire download queue
        assert!(dm.runner_job_id().is_some());

        for (id, waiter) in handles {
            let done = dm.wait_for_download(id, waiter).await.unwrap();
            assert_eq!(done.state, DownloadState::Completed);
        }

        // At most 2 artifacts + 1 icon = 3 concurrent HTTP connections
        assert!(peak_active.load(Ordering::Acquire) <= 3);
        assert_eq!(server.recorded().len(), 5);

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn deduplication_joins_same_download_and_cancels_waiters_independently() {
    let payload = b"shared-artifact-payload".to_vec();
    let hashes = hashes_for(&payload);
    let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let data = payload.clone();

    let server =
        TestHttpServer::start(vec![ScriptAction::Custom(Arc::new(move |_req, stream| {
            let _ = gate_rx.lock().unwrap().recv_timeout(Duration::from_secs(3));
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&data);
            let _ = stream.shutdown(Shutdown::Write);
        }))]);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let (storage, jobs, dm) = setup_manager(
            dir.path(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .await;

        let req1 = modrinth_request(
            server.url("/shared.jar"),
            "shared.jar",
            Some(payload.len() as u64),
            hashes.clone(),
        );
        let req2 = req1.clone();

        let out1 = dm.enqueue(req1).await.unwrap();
        let out2 = dm.enqueue(req2).await.unwrap();
        assert_eq!(out1.item.id, out2.item.id);
        assert!(!out1.deduplicated);
        assert!(out2.deduplicated);

        let w1 = out1.waiter_id.unwrap();
        let w2 = out2.waiter_id.unwrap();
        assert_ne!(w1, w2);

        // Cancel consumer 1's wait only; consumer 2 must still complete!
        assert!(dm.cancel_waiter(out1.item.id, w1));
        let err1 = dm.wait_for_download(out1.item.id, w1).await.unwrap_err();
        assert_eq!(
            serde_json::to_value(err1).unwrap()["code"],
            "PROVIDER_CANCELLED"
        );

        let _ = gate_tx.send(());
        let ok2 = dm.wait_for_download(out2.item.id, w2).await.unwrap();
        assert_eq!(ok2.state, DownloadState::Completed);
        assert_eq!(server.recorded().len(), 1);

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn pause_resume_with_valid_range_and_cancel_cleanup_work() {
    let full = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".to_vec();
    let hashes = hashes_for(&full);
    let (first_sent_tx, first_sent_rx) = std::sync::mpsc::channel();
    let (drop_first_tx, drop_first_rx) = std::sync::mpsc::channel();
    let drop_first_rx = Arc::new(Mutex::new(drop_first_rx));

    let first_part = full[..10].to_vec();
    let rest_part = full[10..].to_vec();
    let total_len = full.len();

    let server = TestHttpServer::start(vec![
        // Attempt 1: send 10 bytes and hold connection open until paused
        ScriptAction::Custom(Arc::new(move |_req, stream| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nAccept-Ranges: bytes\r\nETag: \"strong-v1\"\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&first_part);
            let _ = stream.flush();
            let _ = first_sent_tx.send(());
            let _ = drop_first_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3));
            let _ = stream.shutdown(Shutdown::Both);
        })),
        // Attempt 2: expect Range: bytes=10- and If-Range: "strong-v1", reply 206
        move_206(rest_part, 10, total_len, "\"strong-v1\""),
    ]);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let (storage, jobs, dm) = setup_manager(
            dir.path(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .await;

        let out = dm
            .enqueue(modrinth_request(
                server.url("/resumable.jar"),
                "resumable.jar",
                Some(total_len as u64),
                hashes.clone(),
            ))
            .await
            .unwrap();

        first_sent_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let paused = dm.pause(out.item.id).await.unwrap();
        let _ = drop_first_tx.send(());
        assert_eq!(paused.state, DownloadState::Paused);
        assert_eq!(paused.progress.bytes_downloaded, 10);
        assert_eq!(
            paused.available_actions,
            vec![DownloadAction::Resume, DownloadAction::Cancel]
        );

        let resumed = dm.resume(out.item.id).await.unwrap();
        assert_eq!(resumed.state, DownloadState::Queued);

        let done = dm
            .wait_for_download(out.item.id, out.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(done.state, DownloadState::Completed);
        assert_eq!(done.integrity_level, IntegrityLevel::VerifiedExpectedHash);

        let reqs = server.recorded();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].range.as_deref(), Some("bytes=10-"));
        assert_eq!(reqs[1].if_range.as_deref(), Some("\"strong-v1\""));

        // Now test deterministic cancel mid-stream + retry after cancel
        let (c_sent_tx, c_sent_rx) = std::sync::mpsc::channel();
        let (c_rel_tx, c_rel_rx) = std::sync::mpsc::channel();
        let c_rel_rx = Arc::new(Mutex::new(c_rel_rx));
        let server2 = TestHttpServer::start(vec![
            ScriptAction::Custom(Arc::new(move |_req, stream| {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello");
                let _ = stream.flush();
                let _ = c_sent_tx.send(());
                let _ = c_rel_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3));
                let _ = stream.shutdown(Shutdown::Both);
            })),
            static_ok(b"retry-body", None, false),
        ]);
        let req_cancel = modrinth_request(
            server2.url("/cancelme.jar"),
            "cancelme.jar",
            None,
            hashes_for(b"retry-body"),
        );
        let out2 = dm.enqueue_pinned(req_cancel).await.unwrap();
        c_sent_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        dm.control_from_activity(out2.item.id, DownloadAction::Cancel)
            .await
            .unwrap();
        let _ = c_rel_tx.send(());
        assert_eq!(
            dm.get(out2.item.id).await.unwrap().state,
            DownloadState::Cancelled
        );
        assert!(
            storage
                .paths()
                .stat_download_part(out2.item.id)
                .unwrap()
                .is_none()
        );
        assert!(
            dm.control_from_activity(out2.item.id, DownloadAction::Retry)
                .await
                .is_err()
        );
        let waiter = out2.waiter_id.unwrap();
        assert_eq!(
            dm.wait_for_download(out2.item.id, waiter)
                .await
                .unwrap()
                .state,
            DownloadState::Cancelled
        );
        for _ in 0..100 {
            if !dm
                .0
                .runtime
                .lock()
                .unwrap()
                .items
                .contains_key(&out2.item.id)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        dm.control_from_activity(out2.item.id, DownloadAction::Retry)
            .await
            .unwrap();
        for _ in 0..100 {
            if dm.get(out2.item.id).await.unwrap().state.is_terminal() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let retried = dm.get(out2.item.id).await.unwrap();
        assert_eq!(retried.state, DownloadState::Completed);
        let sha256 = retried.artifact_sha256.unwrap();
        let store = storage.downloads();
        assert!(store.set_cache_pin(&"0".repeat(64), 1).await.is_err());
        store.set_cache_pin(&sha256, 1).await.unwrap();
        dm.cancel_pinned_waiter_and_unpin(out2.item.id, waiter)
            .await;
        let cache = store
            .find_cache_candidate(Some(&sha256), None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cache.pin_count, 1);
        store.set_cache_pin(&sha256, -1).await.unwrap();

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

fn move_206(body: Vec<u8>, start: usize, total: usize, etag: &'static str) -> ScriptAction {
    ScriptAction::Custom(Arc::new(move |_req, stream| {
        let end = start + body.len() - 1;
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\nETag: {etag}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&body);
        let _ = stream.shutdown(Shutdown::Write);
    }))
}

#[test]
fn recovery_after_restart_reconciles_part_removes_orphans_and_resumes() {
    let full = b"RESTART_RECOVERY_PAYLOAD_123456".to_vec();
    let hashes = hashes_for(&full);
    let server = TestHttpServer::start(vec![move_206(full[8..].to_vec(), 8, full.len(), "\"r1\"")]);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let paths = AppPaths::from_root(dir.path()).unwrap();
        let storage = Storage::open(&paths).await.unwrap();
        let jobs = JobManager::new();
        let dm = DownloadManager::with_config(
            storage.clone(),
            jobs.clone(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .unwrap();

        // Simulate a crashed mid-download row in SQLite + partial .part on disk + orphan .part
        let dl_id = DownloadId::generate();
        let orphan_id = DownloadId::generate();
        let part_rel = dl_id.part_rel_path();
        {
            let (mut file, _) = paths.open_download_part_for_write(dl_id, true).unwrap();
            file.write_all(&full[..8]).unwrap();
            let (mut orphan, _) = paths.open_download_part_for_write(orphan_id, true).unwrap();
            orphan.write_all(b"orphan").unwrap();
        }
        sqlx::query(
            "INSERT INTO downloads (
                id, kind, source, dedup_key, target_url, filename, state,
                bytes_downloaded, expected_size, total_bytes,
                expected_sha256, etag, supports_range, part_rel_path
            ) VALUES (?, 'mod', 'modrinth', 'recover-key', ?, 'recover.jar', 'downloading', 999, ?, ?, ?, '\"r1\"', 1, ?)",
        )
        .bind(dl_id.as_hyphenated())
        .bind(server.url("/recover.jar"))
        .bind(full.len() as i64)
        .bind(full.len() as i64)
        .bind(hashes.sha256.as_deref())
        .bind(&part_rel)
        .execute(storage.pool_for_test())
        .await
        .unwrap();

        let recovered = dm.recover_on_startup(true).await.unwrap();
        assert_eq!(recovered, 1);
        // Orphan .part must be removed on recovery
        assert!(paths.stat_download_part(orphan_id).unwrap().is_none());

        // Wait for resumed download to complete
        for _ in 0..80 {
            let view = dm.get(dl_id).await.unwrap();
            if view.state == DownloadState::Completed {
                assert_eq!(view.integrity_level, IntegrityLevel::VerifiedExpectedHash);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(dm.get(dl_id).await.unwrap().state, DownloadState::Completed);
        assert_eq!(server.recorded()[0].range.as_deref(), Some("bytes=8-"));

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn etag_change_200_instead_of_206_416_and_unsupported_range_restart_cleanly() {
    let old_bytes = b"OLD_VERSION_BYTES_1234".to_vec();
    let new_bytes = b"NEW_VERSION_BYTES_5678".to_vec();
    let new_hashes = hashes_for(&new_bytes);
    let (sent_tx, sent_rx) = std::sync::mpsc::channel();
    let (rel_tx, rel_rx) = std::sync::mpsc::channel();
    let rel_rx = Arc::new(Mutex::new(rel_rx));

    // Scenario A: ETag changes from "v1" -> "v2" on 206 -> must NOT merge, must restart from 0
    let server = TestHttpServer::start(vec![
        ScriptAction::Custom(Arc::new({
            let first = old_bytes[..8].to_vec();
            let total = old_bytes.len();
            move |_req, stream| {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&first);
                let _ = stream.flush();
                let _ = sent_tx.send(());
                let _ = rel_rx.lock().unwrap().recv_timeout(Duration::from_secs(3));
                let _ = stream.shutdown(Shutdown::Both);
            }
        })),
        // On resume, server returns 206 with CHANGED ETag "v2" -> client must reject & restart from 0
        move_206(old_bytes[8..].to_vec(), 8, old_bytes.len(), "\"v2\""),
        // Fresh attempt from 0 gets new_bytes
        static_ok(&new_bytes, Some("\"v2\""), true),
    ]);

    let dir = tempfile::tempdir().unwrap();
    run_async(async {
        let (storage, jobs, dm) = setup_manager(
            dir.path(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .await;

        let out = dm
            .enqueue(modrinth_request(
                server.url("/etag-change.jar"),
                "etag-change.jar",
                Some(new_bytes.len() as u64),
                new_hashes.clone(),
            ))
            .await
            .unwrap();
        sent_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        dm.pause(out.item.id).await.unwrap();
        let _ = rel_tx.send(());
        dm.resume(out.item.id).await.unwrap();

        let done = dm
            .wait_for_download(out.item.id, out.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(done.state, DownloadState::Completed);
        assert_eq!(
            done.artifact_sha256.as_deref(),
            new_hashes.sha256.as_deref()
        );
        assert_eq!(server.recorded().len(), 3);
        assert_eq!(server.recorded()[2].range, None);

        // Scenario B: 200 OK instead of 206 + 416 Range Not Satisfiable + Accept-Ranges: none
        let b2 = b"FRESH_200_AND_416_BODY".to_vec();
        let h2 = hashes_for(&b2);
        let server2 = TestHttpServer::start(vec![
            // First: 416
            static_status(416, "Content-Range: bytes */10\r\n", b""),
            // Second: 200 OK with Accept-Ranges: none (must never attempt Range)
            static_ok(&b2, Some("W/\"weak\""), false),
        ]);
        let out2 = dm
            .enqueue(modrinth_request(
                server2.url("/range-edge.jar"),
                "range-edge.jar",
                Some(b2.len() as u64),
                h2,
            ))
            .await
            .unwrap();
        let done2 = dm
            .wait_for_download(out2.item.id, out2.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(done2.state, DownloadState::Completed);
        assert!(!done2.supports_range);
        assert_eq!(server2.recorded().len(), 2);

        // Scenario C: server ignores Range on resume and returns 200 OK instead of 206,
        // plus Scenario D: truncated 200 body retries and succeeds.
        let b3 = b"TRUNCATED_THEN_200_ON_RESUME".to_vec();
        let h3 = hashes_for(&b3);
        let server3 = TestHttpServer::start(vec![
            // Attempt 1: advertise Content-Length = b3.len(), Accept-Ranges: bytes, ETag "t1",
            // but drop connection after only 9 bytes (truncated response!)
            ScriptAction::Custom(Arc::new({
                let partial = b3[..9].to_vec();
                let total = b3.len();
                move |_req, stream| {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nETag: \"t1\"\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&partial);
                    let _ = stream.shutdown(Shutdown::Both);
                }
            })),
            // Attempt 2: client sends Range: bytes=9-, server ignores Range and returns 200 OK full body!
            // Client must truncate .part to 0 and NOT merge!
            static_ok(&b3, Some("\"t1\""), true),
        ]);
        let out3 = dm
            .enqueue(modrinth_request(
                server3.url("/trunc-200.jar"),
                "trunc-200.jar",
                Some(b3.len() as u64),
                h3,
            ))
            .await
            .unwrap();
        let done3 = dm
            .wait_for_download(out3.item.id, out3.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(done3.state, DownloadState::Completed);
        assert_eq!(done3.retry_count, 1);
        assert_eq!(server3.recorded().len(), 2);
        assert_eq!(server3.recorded()[1].range.as_deref(), Some("bytes=9-"));

        // Verify Adaptive Spatial UI snapshot reflects all completed items cleanly
        let snap = dm.snapshot().await.unwrap();
        assert_eq!(snap.summary.completed_count, 3);
        assert_eq!(snap.summary.active_count, 0);
        assert_eq!(snap.summary.overall_percent, Some(100));

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn retries_transient_and_retry_after_but_stops_on_permanent_http_errors() {
    let payload = b"recovered-after-429-and-503".to_vec();
    let hashes = hashes_for(&payload);
    let server = TestHttpServer::start(vec![
        static_status(503, "", b"busy"),
        static_status(429, "Retry-After: 0\r\n", b"slow down"),
        static_ok(&payload, Some("\"ok\""), true),
        // Permanent 404 (must NOT retry)
        static_status(404, "", b"missing"),
        // Permanent 403 (must NOT retry)
        static_status(403, "", b"denied"),
        // Huge Retry-After > max_retry_after (must fail without sleeping 3600s)
        static_status(429, "Retry-After: 3600\r\n", b"long wait"),
    ]);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let (storage, jobs, dm) = setup_manager(
            dir.path(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .await;

        let ok_out = dm
            .enqueue(modrinth_request(
                server.url("/flaky.jar"),
                "flaky.jar",
                Some(payload.len() as u64),
                hashes.clone(),
            ))
            .await
            .unwrap();
        let ok_res = dm
            .wait_for_download(ok_out.item.id, ok_out.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(ok_res.state, DownloadState::Completed);
        assert_eq!(ok_res.retry_count, 2);

        let not_found = dm
            .enqueue(modrinth_request(
                server.url("/missing.jar"),
                "missing.jar",
                None,
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let nf_res = dm
            .wait_for_download(not_found.item.id, not_found.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(nf_res.state, DownloadState::Failed);
        assert_eq!(nf_res.retry_count, 0);
        assert_eq!(
            nf_res.failure.as_ref().unwrap().code,
            ErrorCode::ProviderNotFound
        );

        let denied = dm
            .enqueue(modrinth_request(
                server.url("/denied.jar"),
                "denied.jar",
                None,
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let d_res = dm
            .wait_for_download(denied.item.id, denied.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(d_res.state, DownloadState::Failed);
        assert_eq!(d_res.retry_count, 0);
        assert_eq!(
            d_res.failure.as_ref().unwrap().code,
            ErrorCode::ProviderAccessDenied
        );

        let long_ra = dm
            .enqueue(modrinth_request(
                server.url("/rate.jar"),
                "rate.jar",
                None,
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let lr_res = dm
            .wait_for_download(long_ra.item.id, long_ra.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(lr_res.state, DownloadState::Failed);
        assert_eq!(
            lr_res.failure.as_ref().unwrap().code,
            ErrorCode::ProviderRateLimited
        );

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn hash_mismatch_size_mismatch_unverified_fingerprint_and_corrupted_cache() {
    let actual = b"authentic-bytes-here".to_vec();
    let actual2 = b"distinct-verified-bytes".to_vec();
    let bad_hashes = hashes_for(b"different-bytes-here");
    let good_hashes = hashes_for(&actual);
    let good_hashes2 = hashes_for(&actual2);

    let server = TestHttpServer::start(vec![
        // 1: hash mismatch
        static_ok(&actual, None, false),
        // 2: size mismatch
        static_ok(&actual, None, false),
        // 3: no expected hashes -> LocalFingerprintOnly (NOT VerifiedExpectedHash!)
        static_ok(&actual, None, false),
        // 4: good download to populate cache, then corrupt cache on disk, then 5: re-download
        static_ok(&actual2, None, false),
        static_ok(&actual2, None, false),
    ]);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let (storage, jobs, dm) = setup_manager(
            dir.path(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .await;

        // 1. Hash mismatch -> HASH_MISMATCH, NOT published to cache
        let bad = dm
            .enqueue(modrinth_request(
                server.url("/badhash.jar"),
                "badhash.jar",
                Some(actual.len() as u64),
                bad_hashes,
            ))
            .await
            .unwrap();
        let bad_done = dm
            .wait_for_download(bad.item.id, bad.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(bad_done.state, DownloadState::Failed);
        assert_eq!(
            bad_done.failure.as_ref().unwrap().code,
            ErrorCode::HashMismatch
        );
        assert_eq!(bad_done.artifact_sha256, None);
        assert!(
            storage
                .paths()
                .stat_download_part(bad.item.id)
                .unwrap()
                .is_none()
        );

        // 2. Size mismatch
        let wrong_size = dm
            .enqueue(modrinth_request(
                server.url("/badsize.jar"),
                "badsize.jar",
                Some(actual.len() as u64 + 10),
                good_hashes.clone(),
            ))
            .await
            .unwrap();
        let ws_done = dm
            .wait_for_download(wrong_size.item.id, wrong_size.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(ws_done.state, DownloadState::Failed);
        assert_eq!(
            ws_done.failure.as_ref().unwrap().code,
            ErrorCode::HashMismatch
        );

        // 3. No expected hash -> LocalFingerprintOnly (never claims verified!)
        let no_hash = dm
            .enqueue(modrinth_request(
                server.url("/unverified.jar"),
                "unverified.jar",
                Some(actual.len() as u64),
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let nh_done = dm
            .wait_for_download(no_hash.item.id, no_hash.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(nh_done.state, DownloadState::Completed);
        assert_eq!(
            nh_done.integrity_level,
            IntegrityLevel::LocalFingerprintOnly
        );

        // 4. Populate verified cache, corrupt cached file on disk, then re-request
        let verified = dm
            .enqueue(modrinth_request(
                server.url("/good.jar"),
                "good.jar",
                Some(actual2.len() as u64),
                good_hashes2.clone(),
            ))
            .await
            .unwrap();
        let v_done = dm
            .wait_for_download(verified.item.id, verified.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(v_done.state, DownloadState::Completed);
        assert_eq!(v_done.integrity_level, IntegrityLevel::VerifiedExpectedHash);
        let sha = v_done.artifact_sha256.clone().unwrap();

        let bin_path = storage
            .paths()
            .artifact_cache_dir()
            .join(&sha[..2])
            .join(format!("{sha}.bin"));
        std::fs::write(&bin_path, b"corrupted-cache-data").unwrap();

        // Reading cache detects corruption and purges it
        assert!(
            dm.read_verified_cached_artifact(&sha, &good_hashes2, Some(actual2.len() as u64))
                .await
                .unwrap()
                .is_none()
        );

        // Re-enqueueing downloads fresh copy instead of trusting corrupted cache
        let redownload = dm
            .enqueue(modrinth_request(
                server.url("/good2.jar"),
                "good2.jar",
                Some(actual2.len() as u64),
                good_hashes2,
            ))
            .await
            .unwrap();
        assert!(!redownload.cache_hit);
        let rd_done = dm
            .wait_for_download(redownload.item.id, redownload.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(rd_done.state, DownloadState::Completed);
        assert_eq!(std::fs::read(&bin_path).unwrap(), actual2);

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn disk_full_restricted_source_untrusted_url_redirect_and_cache_lru_eviction() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestHttpServer::start(vec![
        // Redirect to untrusted loopback/evil host (with allow_loopback_http = false tested below,
        // and here redirect to disallowed host)
        static_status(
            302,
            "Location: https://evil.example.invalid/bad.jar\r\n",
            b"",
        ),
        // Too many redirects
        static_status(302, "Location: /hop1\r\n", b""),
        static_status(302, "Location: /hop2\r\n", b""),
        static_status(302, "Location: /hop3\r\n", b""),
        static_status(302, "Location: /hop4\r\n", b""),
        // Small payloads for cache LRU eviction test
        static_ok(b"AAAA", None, false),
        static_ok(b"BBBB", None, false),
    ]);

    run_async(async {
        let disk = Arc::new(FixedDiskSpace(Arc::new(AtomicU64::new(100))));
        let mut cfg = test_config(server.port);
        cfg.max_cache_bytes = 5;
        cfg.min_free_disk_margin = 50;
        let (storage, jobs, dm) = setup_manager(dir.path(), cfg, disk.clone()).await;

        // 1. Restricted CurseForge Manual / Blocked must NEVER auto-download
        let manual = DownloadRequest {
            parent_job_id: None,
            kind: DownloadKind::Mod,
            pool: None,
            priority: 0,
            source: DownloadSource::Curseforge,
            project_id: None,
            version_id: None,
            file_id: Some(FileId {
                version: VersionId(SourceId::Curseforge(555.try_into().unwrap())),
                external_file: ExternalKey::try_from("cf.jar".to_owned()).unwrap(),
            }),
            filename: "cf.jar".into(),
            expected_size: Some(100),
            expected_hashes: ExpectedHashes::default(),
            access: DownloadAccess::Manual {
                official_url: "https://www.curseforge.com/minecraft/mc-mods/example".into(),
            },
        };
        let err = dm.enqueue(manual).await.unwrap_err();
        assert_eq!(
            serde_json::to_value(err).unwrap()["code"],
            "FILE_RESTRICTED"
        );

        // 2. Disk full pre-flight check (available=100 < 200+50)
        let too_big = dm
            .enqueue(modrinth_request(
                server.url("/big.jar"),
                "big.jar",
                Some(200),
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let df_done = dm
            .wait_for_download(too_big.item.id, too_big.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(df_done.state, DownloadState::Failed);
        assert_eq!(df_done.failure.as_ref().unwrap().code, ErrorCode::DiskFull);

        // Restore plenty of disk space for remaining checks
        disk.0.store(100 * 1024 * 1024, Ordering::Release);

        // 3. Untrusted redirect target rejected without connecting to evil host
        let redir_bad = dm
            .enqueue(modrinth_request(
                server.url("/redir-bad.jar"),
                "redir-bad.jar",
                None,
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let rb_done = dm
            .wait_for_download(redir_bad.item.id, redir_bad.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(rb_done.state, DownloadState::Failed);

        // 4. Too many redirects rejected
        let redir_loop = dm
            .enqueue(modrinth_request(
                server.url("/hop0"),
                "loop.jar",
                None,
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let rl_done = dm
            .wait_for_download(redir_loop.item.id, redir_loop.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(rl_done.state, DownloadState::Failed);

        // 5. Cache LRU eviction respects pin_count and max_cache_bytes = 5
        let a_out = dm
            .enqueue(modrinth_request(
                server.url("/a.jar"),
                "a.jar",
                Some(4),
                hashes_for(b"AAAA"),
            ))
            .await
            .unwrap();
        let a_done = dm
            .wait_for_download(a_out.item.id, a_out.waiter_id.unwrap())
            .await
            .unwrap();
        let a_sha = a_done.artifact_sha256.unwrap();
        dm.set_cache_pin(&a_sha, 1).await.unwrap();

        let b_out = dm
            .enqueue(modrinth_request(
                server.url("/b.jar"),
                "b.jar",
                Some(4),
                hashes_for(b"BBBB"),
            ))
            .await
            .unwrap();
        let b_done = dm
            .wait_for_download(b_out.item.id, b_out.waiter_id.unwrap())
            .await
            .unwrap();
        let b_sha = b_done.artifact_sha256.unwrap();
        // Because A is pinned, total is 8 > 5, B (unpinned) gets evicted while A stays!
        assert!(
            storage
                .paths()
                .open_cached_artifact_for_read(&a_sha)
                .unwrap()
                .is_some()
        );
        assert!(
            storage
                .paths()
                .open_cached_artifact_for_read(&b_sha)
                .unwrap()
                .is_none()
        );

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn path_traversal_junction_protection_and_resource_limits() {
    let dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    let server = TestHttpServer::start(vec![static_ok(b"small", None, false)]);

    run_async(async {
        let mut cfg = test_config(server.port);
        cfg.max_queue_items = 1;
        cfg.max_artifact_bytes = 10;
        let (storage, jobs, dm) =
            setup_manager(dir.path(), cfg, Arc::new(AppPathsDiskSpaceChecker)).await;

        // 1. Path traversal / Windows reserved names in filename rejected
        for bad_name in ["../evil.jar", "sub/evil.jar", "CON", "aux.jar"] {
            let err = dm
                .enqueue(modrinth_request(
                    server.url("/x.jar"),
                    bad_name,
                    Some(5),
                    ExpectedHashes::default(),
                ))
                .await
                .unwrap_err();
            assert_eq!(
                serde_json::to_value(err).unwrap()["code"],
                "INVALID_REQUEST"
            );
        }

        // 2. Exceeding max_artifact_bytes rejected cleanly
        let over_limit = dm
            .enqueue(modrinth_request(
                server.url("/huge.jar"),
                "huge.jar",
                Some(100),
                ExpectedHashes::default(),
            ))
            .await
            .unwrap();
        let ol_done = dm
            .wait_for_download(over_limit.item.id, over_limit.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(ol_done.state, DownloadState::Failed);
        assert_eq!(
            ol_done.failure.as_ref().unwrap().code,
            ErrorCode::LocalLimitExceeded
        );

        // 3. Windows NTFS junction at staging/downloads is rejected with PATH_INVALID
        #[cfg(windows)]
        {
            let staging = dir.path().join("staging");
            std::fs::create_dir_all(&staging).unwrap();
            let junction_path = staging.join("downloads");
            let status = std::process::Command::new("pwsh")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &format!(
                        "New-Item -ItemType Junction -Path '{}' -Target '{}' | Out-Null",
                        junction_path.display(),
                        target_dir.path().display()
                    ),
                ])
                .status()
                .unwrap();
            assert!(status.success());
            let err = storage.paths().prepare_download_staging_dir().unwrap_err();
            assert_eq!(serde_json::to_value(err).unwrap()["code"], "PATH_INVALID");
        }

        // 4. JobManager capacity respected when 2 other jobs occupy JobManager
        let occupied_jobs = JobManager::new();
        let (rel, wait) = tokio::sync::oneshot::channel::<()>();
        let hold = Arc::new(tokio::sync::Notify::new());
        let hold1 = Arc::clone(&hold);
        let hold2 = Arc::clone(&hold);
        let _j1 = occupied_jobs
            .start(move |j| async move {
                j.cancelled().await;
                hold1.notified().await;
                Ok(JobOutcome::Cancelled)
            })
            .unwrap();
        let _j2 = occupied_jobs
            .start(move |j| async move {
                j.cancelled().await;
                hold2.notified().await;
                Ok(JobOutcome::Cancelled)
            })
            .unwrap();
        let _ = rel.send(());
        drop(wait);
        let dm_full = DownloadManager::with_config(
            storage.clone(),
            occupied_jobs.clone(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .unwrap();
        let cap_err = dm_full
            .enqueue(modrinth_request(
                server.url("/cap.jar"),
                "cap.jar",
                Some(5),
                ExpectedHashes::default(),
            ))
            .await
            .unwrap_err();
        assert_eq!(
            serde_json::to_value(cap_err).unwrap()["code"],
            "JOB_CAPACITY"
        );
        // Rolled back: no leftover queued zombie row after JOB_CAPACITY
        assert_eq!(dm_full.snapshot().await.unwrap().summary.queued_count, 0);
        hold.notify_waiters();
        occupied_jobs.shutdown().await;

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[test]
fn q3_regressions_corrupted_full_part_and_paused_dedup_explicit_resume() {
    let payload = b"Q3_REGRESSION_VALID_ARTIFACT".to_vec();
    let hashes = hashes_for(&payload);
    let (sent_tx, sent_rx) = std::sync::mpsc::channel();
    let (rel_tx, rel_rx) = std::sync::mpsc::channel();
    let rel_rx = Arc::new(Mutex::new(rel_rx));

    let server = TestHttpServer::start(vec![
        // For corrupted full-length .part test: serves fresh payload
        static_ok(&payload, Some("\"q3-1\""), true),
    ]);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let paths = AppPaths::from_root(dir.path()).unwrap();
        let storage = Storage::open(&paths).await.unwrap();
        let jobs = JobManager::new();
        let dm = DownloadManager::with_config(
            storage.clone(),
            jobs.clone(),
            test_config(server.port),
            Arc::new(AppPathsDiskSpaceChecker),
        )
        .unwrap();

        // 1. Pre-existing corrupted .part of exact expected_size transitions Verifying -> Preparing -> Downloading -> Completed
        let dl_id = DownloadId::generate();
        let part_rel = dl_id.part_rel_path();
        {
            let (mut f, _) = paths.open_download_part_for_write(dl_id, true).unwrap();
            f.write_all(&vec![b'X'; payload.len()]).unwrap();
        }
        sqlx::query(
            "INSERT INTO downloads (
                id, kind, source, dedup_key, target_url, filename, state,
                bytes_downloaded, expected_size, total_bytes,
                expected_sha256, part_rel_path
            ) VALUES (?, 'mod', 'modrinth', 'corrupt-full-part', ?, 'q3.jar', 'queued', ?, ?, ?, ?, ?)",
        )
        .bind(dl_id.as_hyphenated())
        .bind(server.url("/q3-1.jar"))
        .bind(payload.len() as i64)
        .bind(payload.len() as i64)
        .bind(payload.len() as i64)
        .bind(hashes.sha256.as_deref())
        .bind(&part_rel)
        .execute(storage.pool_for_test())
        .await
        .unwrap();

        assert_eq!(dm.recover_on_startup(true).await.unwrap(), 1);
        for _ in 0..80 {
            let v = dm.get(dl_id).await.unwrap();
            if v.state == DownloadState::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let completed = dm.get(dl_id).await.unwrap();
        assert_eq!(completed.state, DownloadState::Completed);

        // 2. A new consumer respects the pause and resumes with the same artifact.
        let payload2 = b"Q3_PAUSED_DEDUP_SECOND_FILE!".to_vec();
        let hashes2 = hashes_for(&payload2);
        let server2 = TestHttpServer::start(vec![
            ScriptAction::Custom(Arc::new({
                let first = payload2[..8].to_vec();
                let total = payload2.len();
                let (s_tx, s_rx) = (sent_tx.clone(), rel_rx.clone());
                move |_req, stream| {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nETag: \"q3-p\"\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&first);
                    let _ = stream.flush();
                    let _ = s_tx.send(());
                    let _ = s_rx.lock().unwrap().recv_timeout(Duration::from_secs(3));
                    let _ = stream.shutdown(Shutdown::Both);
                }
            })),
            move_206(payload2[8..].to_vec(), 8, payload2.len(), "\"q3-p\""),
        ]);

        let req_p = modrinth_request(
            server2.url("/q3-paused.jar"),
            "q3-paused.jar",
            Some(payload2.len() as u64),
            hashes2,
        );
        let out1 = dm.enqueue(req_p.clone()).await.unwrap();
        sent_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        dm.control_from_activity(out1.item.id, DownloadAction::Pause)
            .await
            .unwrap();
        let _ = rel_tx.send(());
        assert_eq!(
            dm.get(out1.item.id).await.unwrap().state,
            DownloadState::Paused
        );

        let out2 = dm.enqueue(req_p).await.unwrap();
        assert!(out2.deduplicated);
        assert_eq!(out2.item.id, out1.item.id);
        assert_eq!(out2.item.state, DownloadState::Paused);
        assert!(
            !out2
                .item
                .available_actions
                .contains(&DownloadAction::Cancel)
        );
        assert!(
            dm.control_from_activity(out2.item.id, DownloadAction::Cancel)
                .await
                .is_err()
        );
        dm.control_from_activity(out2.item.id, DownloadAction::Resume)
            .await
            .unwrap();
        let done2 = dm
            .wait_for_download(out2.item.id, out2.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(done2.state, DownloadState::Completed);

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}

#[cfg(windows)]
fn process_memory_bytes() -> Option<(u64, u64)> {
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }
    let mut counters = std::mem::MaybeUninit::<ProcessMemoryCountersEx>::zeroed();
    // SAFETY: valid struct pointer and size for the current process handle.
    let ok = unsafe {
        let ptr = counters.as_mut_ptr();
        (*ptr).cb = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), ptr, (*ptr).cb)
    };
    if ok == 0 {
        None
    } else {
        let c = unsafe { counters.assume_init() };
        Some((c.working_set_size as u64, c.private_usage as u64))
    }
}

#[test]
#[ignore]
fn measure_streaming_download_memory_and_concurrency_overhead() {
    const STREAM_BYTES: usize = 32 * 1024 * 1024;
    const CONCURRENT_FILES: usize = 4;
    const CONCURRENT_FILE_BYTES: usize = 8 * 1024 * 1024;

    let chunk = vec![0x5Au8; 64 * 1024];
    let mut sha256 = Sha256::new();
    for _ in 0..(STREAM_BYTES / chunk.len()) {
        sha256.update(&chunk);
    }
    let stream_hashes = ExpectedHashes {
        sha256: Some(hex::encode(sha256.finalize())),
        sha1: None,
        sha512: None,
    };

    let conc_chunks: Arc<Vec<(Vec<u8>, String)>> = Arc::new(
        (0..CONCURRENT_FILES)
            .map(|i| {
                let c = vec![0x10 + i as u8; 64 * 1024];
                let mut h = Sha256::new();
                for _ in 0..(CONCURRENT_FILE_BYTES / c.len()) {
                    h.update(&c);
                }
                (c, hex::encode(h.finalize()))
            })
            .collect(),
    );

    let mut actions = Vec::new();
    actions.push(ScriptAction::Custom(Arc::new({
        let chunk = chunk.clone();
        move |_req, stream| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {STREAM_BYTES}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            for _ in 0..(STREAM_BYTES / chunk.len()) {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
            }
            let _ = stream.shutdown(Shutdown::Write);
        }
    })));
    for _ in 0..CONCURRENT_FILES {
        actions.push(ScriptAction::Custom(Arc::new({
            let conc_chunks = Arc::clone(&conc_chunks);
            move |req, stream| {
                let idx = req
                    .path
                    .strip_prefix("/conc-")
                    .and_then(|s| s.strip_suffix(".jar"))
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                let c = &conc_chunks[idx].0;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {CONCURRENT_FILE_BYTES}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                for _ in 0..(CONCURRENT_FILE_BYTES / c.len()) {
                    if stream.write_all(c).is_err() {
                        break;
                    }
                }
                let _ = stream.shutdown(Shutdown::Write);
            }
        })));
    }

    let server = TestHttpServer::start(actions);
    let dir = tempfile::tempdir().unwrap();

    run_async(async {
        let mut cfg = test_config(server.port);
        cfg.max_artifact_bytes = 64 * 1024 * 1024;
        cfg.max_cache_bytes = 128 * 1024 * 1024;
        let (storage, jobs, dm) =
            setup_manager(dir.path(), cfg, Arc::new(AppPathsDiskSpaceChecker)).await;

        #[cfg(windows)]
        let (ws_before, priv_before) = process_memory_bytes().unwrap_or((0, 0));

        let t0 = Instant::now();
        let out = dm
            .enqueue(modrinth_request(
                server.url("/stream32m.jar"),
                "stream32m.jar",
                Some(STREAM_BYTES as u64),
                stream_hashes,
            ))
            .await
            .unwrap();
        let done = dm
            .wait_for_download(out.item.id, out.waiter_id.unwrap())
            .await
            .unwrap();
        assert_eq!(done.state, DownloadState::Completed);
        let single_elapsed = t0.elapsed();

        #[cfg(windows)]
        let (ws_after_stream, priv_after_stream) = process_memory_bytes().unwrap_or((0, 0));

        let t1 = Instant::now();
        let mut waiters = Vec::new();
        for (i, (_, conc_hash)) in conc_chunks.iter().enumerate() {
            let o = dm
                .enqueue(modrinth_request(
                    server.url(&format!("/conc-{i}.jar")),
                    &format!("conc-{i}.jar"),
                    Some(CONCURRENT_FILE_BYTES as u64),
                    ExpectedHashes {
                        sha256: Some(conc_hash.clone()),
                        sha1: None,
                        sha512: None,
                    },
                ))
                .await
                .unwrap();
            waiters.push((o.item.id, o.waiter_id.unwrap()));
        }
        for (id, w) in waiters {
            let res = dm.wait_for_download(id, w).await.unwrap();
            assert_eq!(res.state, DownloadState::Completed);
        }
        let conc_elapsed = t1.elapsed();

        #[cfg(windows)]
        {
            let (ws_after_conc, priv_after_conc) = process_memory_bytes().unwrap_or((0, 0));
            println!(
                "DOWNLOAD_MEASURE single_32mib_ms={:.2} concurrent_4x8mib_ms={:.2} ws_before_kib={} ws_after_stream_kib={} ws_after_conc_kib={} priv_before_kib={} priv_after_stream_kib={} priv_after_conc_kib={}",
                single_elapsed.as_secs_f64() * 1000.0,
                conc_elapsed.as_secs_f64() * 1000.0,
                ws_before / 1024,
                ws_after_stream / 1024,
                ws_after_conc / 1024,
                priv_before / 1024,
                priv_after_stream / 1024,
                priv_after_conc / 1024,
            );
            // Streaming 32 MiB must NOT buffer the 32 MiB payload in private RAM.
            assert!(priv_after_stream.saturating_sub(priv_before) < 16 * 1024 * 1024);
        }

        dm.begin_shutdown();
        jobs.shutdown().await;
        storage.close().await;
    });
}
