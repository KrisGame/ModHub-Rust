use std::{
    collections::{BTreeSet, VecDeque},
    io::Read,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use modhub::providers::{
    ContentProvider, ExternalKey, File, FileHash, FileId, HashAlgorithm, ProjectId, Source,
    SourceError, SourceId, curseforge::FINGERPRINT_ALGORITHM,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    StorageState,
    error::{AppError, ErrorCode},
    install_engine::MAX_IMPORT_BYTES,
    storage::Storage,
};

const OP: &str = "identify_local_content";
const TTL: Duration = Duration::from_secs(300);
const MAX_CACHE_ENTRIES: usize = 64;
static CACHE: Mutex<VecDeque<(String, Instant, LookupResult)>> = Mutex::new(VecDeque::new());
static LOOKUP: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IdentifyLocalRequest {
    pub(crate) profile_id: Uuid,
    pub(crate) entry_key: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LookupResult {
    pub(crate) source: Source,
    pub(crate) confidence: &'static str,
    pub(crate) project: Option<ProjectId>,
    pub(crate) file: Option<FileId>,
}

struct Fingerprints {
    size: u64,
    sha256: String,
    sha1: String,
    sha512: String,
    curseforge: u32,
}

#[tauri::command]
pub(crate) async fn identify_local_content(
    state: tauri::State<'_, StorageState>,
    catalog: tauri::State<'_, crate::catalog::Catalog>,
    preview: tauri::State<'_, crate::preview::PreviewService>,
    request: tauri::ipc::Request<'_>,
) -> Result<Vec<LookupResult>, AppError> {
    let request: IdentifyLocalRequest = crate::drafts_ipc::parse(request, OP)?;
    let storage = state.inner().as_ref().map_err(Clone::clone)?;
    let _permit = LOOKUP
        .try_acquire()
        .map_err(|_| AppError::new(ErrorCode::ProviderRateLimited, OP))?;
    identify(
        storage,
        request,
        &catalog.preview_providers(),
        preview.child_cancellation_token(),
    )
    .await
}

async fn identify(
    storage: &Storage,
    request: IdentifyLocalRequest,
    providers: &[Arc<dyn ContentProvider>],
    cancel: CancellationToken,
) -> Result<Vec<LookupResult>, AppError> {
    let snapshots = storage.profile_snapshots();
    let resolved = snapshots
        .scan_profile(request.profile_id, cancel.clone())
        .await?;
    if resolved.snapshot.stale {
        return Err(AppError::new(ErrorCode::PlanStale, OP));
    }
    let entry = resolved
        .snapshot
        .entries
        .into_iter()
        .find(|entry| entry.key == request.entry_key)
        .ok_or_else(|| AppError::invalid_request(OP))?;
    let expected_hash = entry
        .actual_sha256
        .ok_or_else(|| AppError::new(ErrorCode::LocalReadFailed, OP))?;
    let paths = storage.paths().clone();
    let profile = resolved.profile.id;
    let read_cancel = cancel.clone();
    let fingerprints = tauri::async_runtime::spawn_blocking(move || {
        let file = paths.open_profile_content_file(profile, &entry.relative_path)?;
        calculate(file, &read_cancel)
    })
    .await
    .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))??;
    if fingerprints.sha256 != expected_hash {
        return Err(AppError::new(ErrorCode::PlanStale, OP));
    }
    let mut results = Vec::new();
    for source in [Source::Modrinth, Source::Curseforge] {
        let result = if let Some(provider) = providers.iter().find(|item| item.source() == source) {
            lookup(provider.as_ref(), &fingerprints, cancel.clone()).await?
        } else {
            unknown(source, "unavailable")
        };
        results.push(result);
    }
    if !snapshots
        .verify_consistency(&resolved.anchor, &cancel)
        .await?
    {
        return Err(AppError::new(ErrorCode::PlanStale, OP));
    }
    Ok(results)
}

async fn lookup(
    provider: &dyn ContentProvider,
    fingerprints: &Fingerprints,
    cancel: CancellationToken,
) -> Result<LookupResult, AppError> {
    let source = provider.source();
    if source == Source::Modrinth {
        let mut cache = CACHE.lock().unwrap();
        cache.retain(|(_, queried, _)| queried.elapsed() < TTL);
        if let Some((_, _, result)) = cache
            .iter()
            .find(|(sha, _, result)| sha == &fingerprints.sha256 && result.source == source)
        {
            return Ok(result.clone());
        }
    }
    let (algorithm, digest) = match source {
        Source::Modrinth => (HashAlgorithm::Sha512, fingerprints.sha512.clone()),
        Source::Curseforge => (
            HashAlgorithm::Other(FINGERPRINT_ALGORITHM.to_owned()),
            fingerprints.curseforge.to_string(),
        ),
        Source::Local => return Ok(unknown(source, "unavailable")),
    };
    let digest = ExternalKey::try_from(digest).map_err(|_| AppError::invalid_request(OP))?;
    let result = match provider
        .resolve_hash(FileHash { algorithm, digest }, cancel)
        .await
    {
        Ok(files) => classify(source, &files, fingerprints),
        Err(SourceError::NotFound) => unknown(source, "unknown"),
        Err(SourceError::Cancelled) => return Err(AppError::new(ErrorCode::ProviderCancelled, OP)),
        Err(_) => return Ok(unknown(source, "unavailable")),
    };
    if source == Source::Modrinth {
        let mut cache = CACHE.lock().unwrap();
        if cache.len() >= MAX_CACHE_ENTRIES {
            cache.pop_front();
        }
        cache.push_back((fingerprints.sha256.clone(), Instant::now(), result.clone()));
    }
    Ok(result)
}

fn classify(source: Source, files: &[File], fingerprints: &Fingerprints) -> LookupResult {
    let mut exact = BTreeSet::new();
    let mut projects = BTreeSet::new();
    let mut candidates = BTreeSet::new();
    for item in files
        .iter()
        .filter(|item| item.id.version.0.source() == source)
    {
        let metadata = item.provenance.source_metadata.get("project_id");
        let project = match source {
            Source::Modrinth => metadata
                .and_then(|id| id.as_str())
                .and_then(|id| ExternalKey::try_from(id.to_owned()).ok())
                .map(|id| ProjectId(SourceId::Modrinth(id))),
            Source::Curseforge => metadata
                .and_then(|id| id.as_u64())
                .and_then(|id| u32::try_from(id).ok())
                .and_then(std::num::NonZeroU32::new)
                .map(|id| ProjectId(SourceId::Curseforge(id))),
            Source::Local => None,
        };
        if let Some(project) = project.clone() {
            projects.insert(project);
        }
        let hashes = item.hashes.as_deref().unwrap_or_default();
        let mut confirmed = false;
        let mut mismatch = item
            .size_bytes
            .is_some_and(|size| size != fingerprints.size);
        for hash in hashes {
            let expected = match hash.algorithm {
                HashAlgorithm::Sha1 => &fingerprints.sha1,
                HashAlgorithm::Sha512 => &fingerprints.sha512,
                _ => continue,
            };
            let matches = expected.eq_ignore_ascii_case(hash.digest.as_str());
            confirmed |= matches;
            mismatch |= !matches;
        }
        if confirmed && !mismatch {
            exact.insert(item.id.clone());
            candidates.insert((item.id.clone(), project));
        }
    }
    if exact.len() == 1 && candidates.len() == 1 {
        let (file, project) = candidates.into_iter().next().unwrap();
        return LookupResult {
            source,
            confidence: "exact_file",
            project,
            file: Some(file),
        };
    }
    if projects.len() == 1 {
        return LookupResult {
            source,
            confidence: "probable_project",
            project: projects.into_iter().next(),
            file: None,
        };
    }
    unknown(source, "unknown")
}

fn unknown(source: Source, confidence: &'static str) -> LookupResult {
    LookupResult {
        source,
        confidence,
        project: None,
        file: None,
    }
}

fn calculate(mut file: impl Read, cancel: &CancellationToken) -> Result<Fingerprints, AppError> {
    let mut filtered = Vec::new();
    let mut sha1 = sha1::Sha1::new();
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut size = 0;
    let mut buffer = [0; 32 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }
        let read = file
            .read(&mut buffer)
            .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))?;
        if read == 0 {
            break;
        }
        size += read;
        if size > MAX_IMPORT_BYTES {
            return Err(AppError::new(ErrorCode::LocalLimitExceeded, OP));
        }
        let bytes = &buffer[..read];
        sha1.update(bytes);
        sha256.update(bytes);
        sha512.update(bytes);
        filtered.extend(
            bytes
                .iter()
                .copied()
                .filter(|byte| !matches!(byte, 9 | 10 | 13 | 32)),
        );
    }
    Ok(Fingerprints {
        size: size as u64,
        sha256: hex::encode(sha256.finalize()),
        sha1: hex::encode(sha1.finalize()),
        sha512: hex::encode(sha512.finalize()),
        curseforge: murmur2(&filtered),
    })
}

fn murmur2(bytes: &[u8]) -> u32 {
    const MULTIPLIER: u32 = 0x5bd1e995;
    let mut hash = 1 ^ bytes.len() as u32;
    let (blocks, tail) = bytes.as_chunks::<4>();
    for block in blocks {
        let word = u32::from_le_bytes(*block).wrapping_mul(MULTIPLIER);
        hash = hash.wrapping_mul(MULTIPLIER) ^ (word ^ (word >> 24)).wrapping_mul(MULTIPLIER);
    }
    if !tail.is_empty() {
        let mut word = [0; 4];
        word[..tail.len()].copy_from_slice(tail);
        hash = (hash ^ u32::from_le_bytes(word)).wrapping_mul(MULTIPLIER);
    }
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(MULTIPLIER);
    hash ^ (hash >> 15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_requires_byte_hash_evidence_for_a_file_id() {
        let local = calculate(&b"local bytes"[..], &CancellationToken::new()).unwrap();
        let mut file = File {
            id: FileId {
                version: modhub::providers::VersionId(SourceId::Curseforge(1.try_into().unwrap())),
                external_file: ExternalKey::try_from("1".to_owned()).unwrap(),
            },
            filename: "mod.jar".into(),
            size_bytes: Some(local.size),
            hashes: None,
            primary: None,
            provenance: Default::default(),
            download: modhub::providers::DownloadAccess::Blocked,
        };
        file.provenance
            .source_metadata
            .insert("project_id".into(), serde_json::json!(42));
        let probable = classify(Source::Curseforge, std::slice::from_ref(&file), &local);
        assert_eq!(probable.confidence, "probable_project");
        assert!(probable.file.is_none());
        file.hashes = Some(vec![FileHash {
            algorithm: HashAlgorithm::Sha1,
            digest: ExternalKey::try_from(local.sha1.clone()).unwrap(),
        }]);
        let exact = classify(Source::Curseforge, std::slice::from_ref(&file), &local);
        assert_eq!(exact.confidence, "exact_file");
        file.hashes = None;
        let mut other = file.clone();
        other
            .provenance
            .source_metadata
            .insert("project_id".into(), serde_json::json!(43));
        assert_eq!(
            classify(Source::Curseforge, &[file, other], &local).confidence,
            "unknown"
        );
        assert_eq!(
            classify(Source::Curseforge, &[], &local).confidence,
            "unknown"
        );
        let normalized = calculate(&b"local\r\n\t  bytes"[..], &CancellationToken::new()).unwrap();
        assert_eq!(local.curseforge, normalized.curseforge);
        assert_ne!(local.sha256, normalized.sha256);
    }
}
