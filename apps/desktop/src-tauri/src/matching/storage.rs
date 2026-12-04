//! A bounded SQLite cache for explicitly authorized local-only decisions.
//! Other inputs are evaluated by the caller within the originating operation.

use std::num::NonZeroU64;

use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqlitePool, Transaction};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::evaluation::{MAX_OBSERVATIONS, Rule, VERSION, canonicalize, evaluate, valid};
use super::{Assessment, MatchingEvidence, ProjectPair, candidates::KindContext};
use crate::{
    error::{AppError, ErrorCode},
    providers::SourceId,
};

const POLICY: i64 = 1;
const ALGORITHM: i64 = VERSION.get() as i64;
const TTL_SECONDS: i64 = 3_600;
const CAPACITY: i64 = 1_024;

/// This classification must come from the trusted evidence collector. Local
/// identities alone cannot establish that the observations were local.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    AuthorizedLocalArtifacts,
    OperationOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Availability {
    Fresh,
    TemporarilyUnavailable,
    Removed,
}

/// A reduced explanation. Raw observations, filenames and upstream payloads
/// are omitted. The original evaluation remains available to the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i64)]
pub enum Decision {
    Confirmed = 1,
    HighConfidence = 2,
    Insufficient = 3,
    Contradiction = 4,
    ConflictingSignals = 5,
    Distinct = 6,
}

impl Decision {
    pub fn status(self) -> Assessment {
        match self {
            Self::Confirmed => Assessment::Confirmed,
            Self::HighConfidence => Assessment::HighConfidence,
            Self::Insufficient => Assessment::InsufficientEvidence,
            Self::Contradiction | Self::ConflictingSignals => Assessment::Ambiguous,
            Self::Distinct => Assessment::Rejected,
        }
    }

    fn decode(value: i64) -> Option<Self> {
        Some(match value {
            1 => Self::Confirmed,
            2 => Self::HighConfidence,
            3 => Self::Insufficient,
            4 => Self::Contradiction,
            5 => Self::ConflictingSignals,
            6 => Self::Distinct,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Skip {
    Policy,
    TemporarilyUnavailable,
    Removed,
}

pub enum Reservation {
    Hit(Decision),
    Evaluate(Box<Ticket>),
    Skip(Skip),
}

pub struct Ticket {
    key: LocalPair,
    generation: Uuid,
    expires: i64,
    fingerprint: [u8; 32],
    pair: ProjectPair,
    kind: KindContext,
    evidence: Vec<MatchingEvidence>,
}

pub struct DecisionInputs<'a> {
    pub pair: &'a ProjectPair,
    pub kind: KindContext,
    pub evidence: &'a [MatchingEvidence],
    pub provenance: Provenance,
    pub availability: Availability,
}

struct LocalPair([u8; 32], [u8; 32]);

impl LocalPair {
    fn checked(pair: &ProjectPair) -> Option<Self> {
        let decode = |id: &crate::providers::ProjectId| {
            let SourceId::Local(key) = &id.0 else {
                return None;
            };
            let hex = key.as_str().strip_prefix("sha256:")?;
            if hex.bytes().any(|byte| byte.is_ascii_uppercase()) {
                return None;
            }
            let mut digest = [0; 32];
            hex::decode_to_slice(hex, &mut digest).ok()?;
            Some(digest)
        };
        Some(Self(decode(&pair.0)?, decode(&pair.1)?))
    }
}

pub struct DecisionStorage<'a> {
    pool: &'a SqlitePool,
}

type StoreResult<T> = Result<T, AppError>;

impl<'a> DecisionStorage<'a> {
    pub fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    /// Begin with the current evidence snapshot. The reservation is exclusive:
    /// any later reservation, removal or policy change supersedes its ticket.
    /// A hit bypasses evaluation. Callers must still collect current evidence.
    pub async fn reserve(
        &self,
        inputs: DecisionInputs<'_>,
        cancel: &CancellationToken,
    ) -> StoreResult<Reservation> {
        check_cancel(cancel)?;
        if inputs.provenance != Provenance::AuthorizedLocalArtifacts
            || inputs.availability != Availability::Fresh
        {
            self.invalidate(inputs.pair, cancel).await?;
            return Ok(Reservation::Skip(match inputs.availability {
                Availability::Fresh => Skip::Policy,
                Availability::TemporarilyUnavailable => Skip::TemporarilyUnavailable,
                Availability::Removed => Skip::Removed,
            }));
        }
        let Some(key) = LocalPair::checked(inputs.pair) else {
            return Ok(Reservation::Skip(Skip::Policy));
        };
        let Some((fingerprint, evidence)) = snapshot(&inputs) else {
            self.invalidate(inputs.pair, cancel).await?;
            return Ok(Reservation::Skip(Skip::Policy));
        };
        let mut tx = self.begin(cancel).await?;
        if !allowed(&mut tx).await? {
            return Ok(Reservation::Skip(Skip::Policy));
        }
        let existing: Option<(i64, Vec<u8>, Vec<u8>, i64)> = sqlx::query_as(
            "SELECT decision, generation, seal, expires FROM matching_decisions
             WHERE left_digest = ? AND right_digest = ? AND fingerprint = ?
               AND algorithm = ? AND policy = ? AND expires > unixepoch() AND decision IS NOT NULL",
        )
        .bind(key.0.as_slice())
        .bind(key.1.as_slice())
        .bind(fingerprint.as_slice())
        .bind(ALGORITHM)
        .bind(POLICY)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?;
        if let Some((code, generation, seal, expires)) = existing
            && let Some(hit) = Decision::decode(code)
            && seal == decision_seal(&key, &generation, &fingerprint, expires, hit)
        {
            check_cancel(cancel)?;
            return Ok(Reservation::Hit(hit));
        }
        purge(&mut tx).await?;
        let generation = Uuid::new_v4();
        let expires: i64 = sqlx::query_scalar("SELECT unixepoch() + ?")
            .bind(TTL_SECONDS)
            .fetch_one(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query("INSERT INTO matching_decisions VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL)
            ON CONFLICT(left_digest, right_digest) DO UPDATE SET
                generation = excluded.generation, fingerprint = excluded.fingerprint,
                algorithm = excluded.algorithm, policy = excluded.policy, expires = excluded.expires, decision = NULL, seal = NULL")
            .bind(key.0.as_slice()).bind(key.1.as_slice()).bind(generation.as_bytes().as_slice())
            .bind(fingerprint.as_slice()).bind(ALGORITHM).bind(POLICY).bind(expires)
            .execute(&mut *tx).await.map_err(database_error)?;
        sqlx::query(
            "DELETE FROM matching_decisions WHERE (left_digest, right_digest) IN (
            SELECT left_digest, right_digest FROM matching_decisions
            WHERE NOT (left_digest = ? AND right_digest = ?)
            ORDER BY expires, left_digest, right_digest
            LIMIT max(0, (SELECT count(*) FROM matching_decisions) - ?)
        )",
        )
        .bind(key.0.as_slice())
        .bind(key.1.as_slice())
        .bind(CAPACITY)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        commit(tx, cancel).await?;
        Ok(Reservation::Evaluate(Box::new(Ticket {
            key,
            generation,
            expires,
            fingerprint,
            pair: inputs.pair.clone(),
            kind: inputs.kind,
            evidence,
        })))
    }

    /// Returns None for an expired, evicted or invalidated reservation.
    /// Repeating the same successful commit is harmless and does not renew TTL.
    pub async fn evaluate_and_store(
        &self,
        ticket: &Ticket,
        cancel: &CancellationToken,
    ) -> StoreResult<Option<Decision>> {
        check_cancel(cancel)?;
        let result = evaluate(&ticket.pair, NonZeroU64::MIN, ticket.kind, &ticket.evidence)
            .expect("validated observation count");
        let decision = match result.rule {
            Rule::Contradiction => Decision::Contradiction,
            Rule::ConflictingSignals => Decision::ConflictingSignals,
            Rule::DistinctProject => Decision::Distinct,
            Rule::VerifiedProjectIdentity => Decision::Confirmed,
            Rule::CorroboratedRepository => Decision::HighConfidence,
            Rule::InsufficientEvidence => Decision::Insufficient,
        };
        let mut tx = self.begin(cancel).await?;
        let seal = decision_seal(
            &ticket.key,
            ticket.generation.as_bytes(),
            &ticket.fingerprint,
            ticket.expires,
            decision,
        );
        let result = sqlx::query("UPDATE matching_decisions SET decision = ?, seal = ?
            WHERE left_digest = ? AND right_digest = ? AND generation = ? AND fingerprint = ?
              AND algorithm = ? AND policy = ? AND expires = ? AND expires > unixepoch()
              AND EXISTS (SELECT 1 FROM matching_retention WHERE singleton = 1 AND local_enabled = 1)")
            .bind(decision as i64).bind(seal.as_slice()).bind(ticket.key.0.as_slice()).bind(ticket.key.1.as_slice())
            .bind(ticket.generation.as_bytes().as_slice()).bind(ticket.fingerprint.as_slice())
            .bind(ALGORITHM).bind(POLICY).bind(ticket.expires).execute(&mut *tx).await.map_err(database_error)?;
        commit(tx, cancel).await?;
        Ok((result.rows_affected() == 1).then_some(decision))
    }

    pub async fn invalidate(
        &self,
        pair: &ProjectPair,
        cancel: &CancellationToken,
    ) -> StoreResult<()> {
        let Some(key) = LocalPair::checked(pair) else {
            return Ok(());
        };
        let mut tx = self.begin(cancel).await?;
        sqlx::query("DELETE FROM matching_decisions WHERE left_digest = ? AND right_digest = ?")
            .bind(key.0.as_slice())
            .bind(key.1.as_slice())
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        commit(tx, cancel).await
    }

    /// A source-policy revocation must apply to all connections, including
    /// pending reservations. Re-enabling starts with a clean cache.
    pub async fn set_local_retention(
        &self,
        enabled: bool,
        cancel: &CancellationToken,
    ) -> StoreResult<()> {
        let mut tx = self.begin(cancel).await?;
        sqlx::query("UPDATE matching_retention SET local_enabled = ? WHERE singleton = 1")
            .bind(enabled)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        if !enabled {
            sqlx::query("DELETE FROM matching_decisions")
                .execute(&mut *tx)
                .await
                .map_err(database_error)?;
        }
        commit(tx, cancel).await?;
        if !enabled {
            self.checkpoint().await?;
        }
        Ok(())
    }

    pub async fn cleanup(&self, cancel: &CancellationToken) -> StoreResult<()> {
        let mut tx = self.begin(cancel).await?;
        let enabled = allowed(&mut tx).await?;
        purge(&mut tx).await?;
        commit(tx, cancel).await?;
        if !enabled {
            self.checkpoint().await?;
        }
        Ok(())
    }

    // Outside the transaction so WAL truncation can take its own lock. A busy
    // checkpoint reports a retryable cleanup obligation via a subsequent call.
    // Retention remains disabled even when this housekeeping step fails.
    async fn checkpoint(&self) -> StoreResult<()> {
        let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(self.pool)
            .await
            .map_err(database_error)?;
        if busy != 0 {
            return Err(AppError::storage(ErrorCode::StorageUnavailable));
        }
        Ok(())
    }

    async fn begin(&self, cancel: &CancellationToken) -> StoreResult<Transaction<'a, Sqlite>> {
        cancel
            .run_until_cancelled(self.pool.begin_with("BEGIN IMMEDIATE"))
            .await
            .ok_or_else(cancelled)?
            .map_err(database_error)
    }
}

fn decision_seal(
    key: &LocalPair,
    generation: &[u8],
    fingerprint: &[u8; 32],
    expires: i64,
    decision: Decision,
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(key.0);
    digest.update(key.1);
    digest.update(generation);
    digest.update(fingerprint);
    digest.update(ALGORITHM.to_be_bytes());
    digest.update(POLICY.to_be_bytes());
    digest.update(expires.to_be_bytes());
    digest.update([decision as u8]);
    digest.finalize().into()
}

fn snapshot(inputs: &DecisionInputs<'_>) -> Option<([u8; 32], Vec<MatchingEvidence>)> {
    if inputs.evidence.len() > MAX_OBSERVATIONS {
        return None;
    }
    let mut evidence = Vec::with_capacity(inputs.evidence.len());
    for item in inputs.evidence {
        if !valid(item, inputs.pair) || !bounded_observation(item) {
            return None;
        }
        let mut item = canonicalize(item, inputs.pair);
        item.left.observed_at_unix_ms = None;
        item.right.observed_at_unix_ms = None;
        evidence.push(item);
    }
    evidence.sort_unstable();
    evidence.dedup();
    let kind = match inputs.kind {
        KindContext::Unknown => 0,
        KindContext::Shared => 1,
        KindContext::Disjoint => 2,
    };
    let bytes = serde_json::to_vec(&(kind, &evidence)).ok()?;
    Some((Sha256::digest(bytes).into(), evidence))
}

fn bounded_observation(item: &MatchingEvidence) -> bool {
    use super::Artifact;
    if matches!(
        &item.kind,
        super::EvidenceKind::IncompatibleKind {
            left: crate::providers::ContentKind::Other(_),
            ..
        } | super::EvidenceKind::IncompatibleKind {
            right: crate::providers::ContentKind::Other(_),
            ..
        }
    ) {
        return false;
    }
    [&item.left, &item.right].iter().all(|origin| {
        let version = match &origin.artifact {
            None => return true,
            Some(Artifact::Version(version)) => version,
            Some(Artifact::File(file)) if file.external_file.as_str().len() <= 512 => &file.version,
            Some(Artifact::File(_)) => return false,
        };
        // LocalProvider scopes its version to the same content digest.
        version.0 == origin.project.0
    })
}

async fn allowed(tx: &mut Transaction<'_, Sqlite>) -> StoreResult<bool> {
    sqlx::query_scalar("SELECT local_enabled FROM matching_retention WHERE singleton = 1")
        .fetch_one(&mut **tx)
        .await
        .map_err(database_error)
}

async fn purge(tx: &mut Transaction<'_, Sqlite>) -> StoreResult<()> {
    sqlx::query("DELETE FROM matching_decisions WHERE algorithm != ? OR policy != ? OR expires <= unixepoch()
        OR NOT EXISTS (SELECT 1 FROM matching_retention WHERE singleton = 1 AND local_enabled = 1)")
        .bind(ALGORITHM).bind(POLICY).execute(&mut **tx).await.map_err(database_error)?;
    Ok(())
}

async fn commit(tx: Transaction<'_, Sqlite>, cancel: &CancellationToken) -> StoreResult<()> {
    check_cancel(cancel)?;
    tx.commit().await.map_err(database_error)
}

fn check_cancel(cancel: &CancellationToken) -> StoreResult<()> {
    if cancel.is_cancelled() {
        Err(cancelled())
    } else {
        Ok(())
    }
}

fn cancelled() -> AppError {
    AppError::new(ErrorCode::ProviderCancelled, "matching_storage")
}

fn database_error(_: sqlx::Error) -> AppError {
    AppError::storage(ErrorCode::StorageUnavailable)
}

#[cfg(test)]
mod tests;
