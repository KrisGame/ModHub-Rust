use super::*;
use crate::matching::{EvidenceKind, EvidenceOrigin};
use crate::providers::ProjectId;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

async fn open(path: &std::path::Path) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .pragma("secure_delete", "ON")
                .busy_timeout(std::time::Duration::from_secs(3))
                .journal_mode(SqliteJournalMode::Wal),
        )
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

fn local_pair() -> ProjectPair {
    let id = |ch: &str| {
        ProjectId(SourceId::Local(
            format!("sha256:{}", ch.repeat(64)).try_into().unwrap(),
        ))
    };
    (id("a"), id("b")).try_into().unwrap()
}

fn inputs<'a>(pair: &'a ProjectPair, evidence: &'a [MatchingEvidence]) -> DecisionInputs<'a> {
    DecisionInputs {
        pair,
        kind: KindContext::Shared,
        evidence,
        provenance: Provenance::AuthorizedLocalArtifacts,
        availability: Availability::Fresh,
    }
}

fn observation(pair: &ProjectPair, kind: EvidenceKind) -> MatchingEvidence {
    let origin = |project: &ProjectId| EvidenceOrigin {
        project: project.clone(),
        artifact: None,
        observed_at_unix_ms: None,
    };
    MatchingEvidence {
        kind,
        left: origin(&pair.0),
        right: origin(&pair.1),
    }
}

fn ticket(value: Reservation) -> Box<Ticket> {
    match value {
        Reservation::Evaluate(ticket) => ticket,
        _ => panic!("expected evaluation ticket"),
    }
}

async fn count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM matching_decisions")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn capacity_evicts_oldest_reservation_and_cleanup_removes_expired_rows() {
    tauri::async_runtime::block_on(async {
        let root = tempfile::tempdir().unwrap();
        let pool = open(&root.path().join("test.db")).await;
        let cache = DecisionStorage::new(&pool);
        let cancel = CancellationToken::new();
        let pair = local_pair();
        let first = ticket(cache.reserve(inputs(&pair, &[]), &cancel).await.unwrap());
        sqlx::query(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?)
             INSERT INTO matching_decisions
             SELECT zeroblob(32), CAST(printf('%032d', i) AS BLOB), zeroblob(16), zeroblob(32),
                    ?, ?, unixepoch() + 7200, NULL, NULL FROM n",
        )
        .bind(CAPACITY - 1)
        .bind(ALGORITHM)
        .bind(POLICY)
        .execute(&pool)
        .await
        .unwrap();
        let other_pair = (
            local_pair().0,
            ProjectId(SourceId::Local(
                format!("sha256:{}", "c".repeat(64)).try_into().unwrap(),
            )),
        )
            .try_into()
            .unwrap();
        let next = ticket(
            cache
                .reserve(inputs(&other_pair, &[]), &cancel)
                .await
                .unwrap(),
        );
        assert_eq!(count(&pool).await, CAPACITY);
        assert_eq!(
            cache.evaluate_and_store(&first, &cancel).await.unwrap(),
            None
        );
        assert_eq!(
            cache.evaluate_and_store(&next, &cancel).await.unwrap(),
            Some(Decision::Insufficient)
        );
        sqlx::query("UPDATE matching_decisions SET expires = 1")
            .execute(&pool)
            .await
            .unwrap();
        cache.cleanup(&cancel).await.unwrap();
        assert_eq!(count(&pool).await, 0);
        pool.close().await;
    });
}

#[test]
fn decisions_reopen_symmetrically_and_age_without_duplicate_rows() {
    tauri::async_runtime::block_on(async {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("test.db");
        let pool = open(&path).await;
        let cache = DecisionStorage::new(&pool);
        let cancel = CancellationToken::new();
        let pair = local_pair();
        let evidence = [observation(&pair, EvidenceKind::VerifiedProjectIdentity)];
        let request = ticket(
            cache
                .reserve(inputs(&pair, &evidence), &cancel)
                .await
                .unwrap(),
        );
        for _ in 0..2 {
            assert_eq!(
                cache.evaluate_and_store(&request, &cancel).await.unwrap(),
                Some(Decision::Confirmed)
            );
        }
        assert_eq!(count(&pool).await, 1);
        pool.close().await;
        let pool = open(&path).await;
        let cache = DecisionStorage::new(&pool);
        let reversed = (pair.1.clone(), pair.0.clone()).try_into().unwrap();
        let mut updated = evidence[0].clone();
        std::mem::swap(&mut updated.left, &mut updated.right);
        updated.left.observed_at_unix_ms = Some(2);
        assert!(matches!(
            cache
                .reserve(inputs(&reversed, &[updated]), &cancel)
                .await
                .unwrap(),
            Reservation::Hit(Decision::Confirmed)
        ));
        for sql in [
            "UPDATE matching_decisions SET decision = 2",
            "UPDATE matching_decisions SET algorithm = algorithm + 1",
            "UPDATE matching_decisions SET expires = 1",
            "UPDATE matching_decisions SET expires = expires + 3600",
            "UPDATE matching_decisions SET policy = policy + 1",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
            let request = ticket(
                cache
                    .reserve(inputs(&pair, &evidence), &cancel)
                    .await
                    .unwrap(),
            );
            assert_eq!(
                cache.evaluate_and_store(&request, &cancel).await.unwrap(),
                Some(Decision::Confirmed)
            );
        }
        pool.close().await;
    });
}

#[test]
fn late_writes_lose_to_new_evidence_outage_removal_and_revocation() {
    tauri::async_runtime::block_on(async {
        let root = tempfile::tempdir().unwrap();
        let pool = open(&root.path().join("test.db")).await;
        let cache = DecisionStorage::new(&pool);
        let cancel = CancellationToken::new();
        let pair = local_pair();
        let positive = observation(&pair, EvidenceKind::VerifiedProjectIdentity);
        let original = [positive.clone()];
        let conflict = [
            positive,
            observation(&pair, EvidenceKind::ConflictingCrossLinks),
        ];
        let old = ticket(
            cache
                .reserve(inputs(&pair, &original), &cancel)
                .await
                .unwrap(),
        );
        let new = ticket(
            cache
                .reserve(inputs(&pair, &conflict), &cancel)
                .await
                .unwrap(),
        );
        assert_eq!(cache.evaluate_and_store(&old, &cancel).await.unwrap(), None);
        assert_eq!(
            cache.evaluate_and_store(&new, &cancel).await.unwrap(),
            Some(Decision::Contradiction)
        );
        for (availability, reason) in [
            (
                Availability::TemporarilyUnavailable,
                Skip::TemporarilyUnavailable,
            ),
            (Availability::Removed, Skip::Removed),
        ] {
            let request = ticket(
                cache
                    .reserve(inputs(&pair, &original), &cancel)
                    .await
                    .unwrap(),
            );
            assert!(
                matches!(cache.reserve(DecisionInputs { availability, ..inputs(&pair, &original) }, &cancel).await.unwrap(), Reservation::Skip(skip) if skip == reason)
            );
            assert_eq!(
                cache.evaluate_and_store(&request, &cancel).await.unwrap(),
                None
            );
        }
        let request = ticket(
            cache
                .reserve(inputs(&pair, &original), &cancel)
                .await
                .unwrap(),
        );
        cache.set_local_retention(false, &cancel).await.unwrap();
        assert_eq!(count(&pool).await, 0);
        assert!(matches!(
            cache
                .reserve(inputs(&pair, &original), &cancel)
                .await
                .unwrap(),
            Reservation::Skip(Skip::Policy)
        ));
        cache.set_local_retention(true, &cancel).await.unwrap();
        assert_eq!(
            cache.evaluate_and_store(&request, &cancel).await.unwrap(),
            None
        );

        let request = ticket(
            cache
                .reserve(inputs(&pair, &original), &cancel)
                .await
                .unwrap(),
        );
        let other_pool = pool.clone();
        let other_pair = pair.clone();
        let invalidation = tokio::spawn(async move {
            DecisionStorage::new(&other_pool)
                .invalidate(&other_pair, &CancellationToken::new())
                .await
        });
        cache.evaluate_and_store(&request, &cancel).await.unwrap();
        invalidation.await.unwrap().unwrap();
        assert_eq!(count(&pool).await, 0);
        assert_eq!(
            cache.evaluate_and_store(&request, &cancel).await.unwrap(),
            None
        );
        pool.close().await;
    });
}

#[test]
fn cancellation_and_sqlite_failure_leave_no_partially_committed_decision() {
    tauri::async_runtime::block_on(async {
        let root = tempfile::tempdir().unwrap();
        let pool = open(&root.path().join("test.db")).await;
        let cache = DecisionStorage::new(&pool);
        let cancel = CancellationToken::new();
        let blocked = CancellationToken::new();
        let pair = local_pair();
        let request = ticket(cache.reserve(inputs(&pair, &[]), &cancel).await.unwrap());
        blocked.cancel();
        assert!(cache.evaluate_and_store(&request, &blocked).await.is_err());
        sqlx::query(
            "CREATE TRIGGER reject_decision BEFORE UPDATE OF decision ON matching_decisions
             BEGIN SELECT RAISE(ABORT, 'fixture failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(cache.evaluate_and_store(&request, &cancel).await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(decision) FROM matching_decisions")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        sqlx::query("DROP TRIGGER reject_decision")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            cache.evaluate_and_store(&request, &cancel).await.unwrap(),
            Some(Decision::Insufficient)
        );
        pool.close().await;
    });
}

#[test]
fn remote_and_operation_only_inputs_never_reach_sqlite_or_wal() {
    tauri::async_runtime::block_on(async {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("test.db");
        let pool = open(&path).await;
        let cache = DecisionStorage::new(&pool);
        let cancel = CancellationToken::new();
        let pair = local_pair();
        let sentinel = "synthetic-modrinth-identity-for-disk-test";
        for remote in [
            SourceId::Curseforge(987654321.try_into().unwrap()),
            SourceId::Modrinth(sentinel.to_string().try_into().unwrap()),
        ] {
            let mixed = (pair.0.clone(), ProjectId(remote)).try_into().unwrap();
            assert!(matches!(
                cache.reserve(inputs(&mixed, &[]), &cancel).await.unwrap(),
                Reservation::Skip(Skip::Policy)
            ));
        }
        assert!(matches!(
            cache
                .reserve(
                    DecisionInputs {
                        provenance: Provenance::OperationOnly,
                        ..inputs(&pair, &[])
                    },
                    &cancel
                )
                .await
                .unwrap(),
            Reservation::Skip(Skip::Policy)
        ));
        assert_eq!(count(&pool).await, 0);
        for entry in std::fs::read_dir(root.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            for value in [sentinel.as_bytes(), b"987654321", &[0xaa; 32]] {
                assert!(!bytes.windows(value.len()).any(|window| window == value));
            }
        }
        pool.close().await;
    });
}

#[test]
fn revocation_clears_live_wal_and_preserves_settings() {
    tauri::async_runtime::block_on(async {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("test.db");
        let wal = root.path().join("test.db-wal");
        let pool = open(&path).await;
        let cache = DecisionStorage::new(&pool);
        let cancel = CancellationToken::new();
        let pair = local_pair();
        let request = ticket(cache.reserve(inputs(&pair, &[]), &cancel).await.unwrap());
        cache.evaluate_and_store(&request, &cancel).await.unwrap();
        assert!(
            std::fs::read(&wal)
                .unwrap()
                .windows(32)
                .any(|w| w == [0xaa; 32])
        );
        sqlx::query("INSERT INTO settings (key, value_json) VALUES ('theme', '\"dark\"')")
            .execute(&pool)
            .await
            .unwrap();
        cache.set_local_retention(false, &cancel).await.unwrap();
        assert_eq!(count(&pool).await, 0);
        assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
        assert!(
            !std::fs::read(&path)
                .unwrap()
                .windows(32)
                .any(|w| w == [0xaa; 32])
        );
        let theme: String =
            sqlx::query_scalar("SELECT value_json FROM settings WHERE key = 'theme'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(theme, "\"dark\"");
        pool.close().await;
    });
}
