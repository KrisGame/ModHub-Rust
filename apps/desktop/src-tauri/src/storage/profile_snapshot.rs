//! Read-only profile installed snapshot builder combining `ProfileService`,
//! `AppPaths`, `profile_lockfile`, and `LocalProvider::inspect_files`.
//!
//! Strictly read-only: never mutates any file in `profiles/<uuid>/` or SQLite.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use modhub::{
    dependencies::{
        DependencyObservation,
        compatibility::{Metadata as CompatMetadata, Subject},
        resolver::preview::{InstalledOrigin, PinMode},
    },
    error::{AppError, ErrorCode},
    lockfile::{
        InstalledEntryStatus, LockfileCorruptionReason, LockfileEntry, LockfileLoadOutcome,
        LockfileProvenance, LockfileStatusSummary, MetadataReliability, ProfileInstalledEntry,
        ProfileInstalledSnapshot, SnapshotCounts, SnapshotWarning, is_disabled_filename,
        parse_lockfile_str, strip_disabled_suffix,
    },
    profiles::{Profile, ProfileId, ProfileLockRegistry, ProfileState},
    providers::{
        ContentKind, SourceError,
        local::{
            LocalFileFailureKind, LocalFileInspection, LocalMetadataStatus, LocalProvider,
            LocalScanLimitReason, LocalScanLimits, LocalScanOutcome,
        },
    },
};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    app_paths::{
        AppPaths, ContentEnumLimits, DiscoveredContentFile, LockfileQuickStat, LockfileReadBytes,
    },
    profile_watcher::ProfileWatcher,
    storage::profiles::ProfileService,
};

const PROFILE_SCAN_PAGE_FILES: usize = 64;
const PROFILE_SCAN_PAGE_BYTES: u64 = 512 * 1024 * 1024;
const PROFILE_SCAN_OPERATION_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ProfileScanOptions {
    pub(crate) enum_limits: ContentEnumLimits,
    pub(crate) local_limits: LocalScanLimits,
}

impl Default for ProfileScanOptions {
    fn default() -> Self {
        Self {
            enum_limits: ContentEnumLimits::default(),
            local_limits: LocalScanLimits {
                max_files: modhub::lockfile::MAX_LOCKFILE_ENTRIES,
                max_total_bytes: PROFILE_SCAN_OPERATION_BYTES,
                ..LocalScanLimits::default()
            },
        }
    }
}

/// Captured pre-scan state used to verify that neither the profile revision,
/// lockfile, nor game directory contents changed during scanning or planning.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProfileConsistencyAnchor {
    pub(crate) profile_id: ProfileId,
    pub(crate) profile_revision: Uuid,
    pub(crate) lockfile_stat: LockfileQuickStat,
    pub(crate) listing: Vec<(String, u64, Option<u128>)>,
    pub(crate) enum_limits: ContentEnumLimits,
    watch_generation: Option<(Uuid, u64)>,
}

pub(crate) struct ResolvedProfileSnapshot {
    pub(crate) profile: Profile,
    pub(crate) snapshot: ProfileInstalledSnapshot,
    pub(crate) anchor: ProfileConsistencyAnchor,
    pub(crate) local_metadata: BTreeMap<Subject, Vec<CompatMetadata>>,
    pub(crate) local_observations: Vec<DependencyObservation>,
    pub(crate) project_kinds: BTreeMap<modhub::providers::ProjectId, ContentKind>,
}

pub(crate) struct ProfileSnapshotService<'a> {
    pool: &'a SqlitePool,
    paths: &'a AppPaths,
    locks: &'a ProfileLockRegistry,
    watcher: &'a ProfileWatcher,
}

impl<'a> ProfileSnapshotService<'a> {
    pub(crate) fn new(
        pool: &'a SqlitePool,
        paths: &'a AppPaths,
        locks: &'a ProfileLockRegistry,
        watcher: &'a ProfileWatcher,
    ) -> Self {
        Self {
            pool,
            paths,
            locks,
            watcher,
        }
    }

    pub(crate) async fn scan_profile(
        &self,
        profile_id: Uuid,
        cancel: CancellationToken,
    ) -> Result<ResolvedProfileSnapshot, AppError> {
        self.scan_profile_with_options(profile_id, ProfileScanOptions::default(), cancel)
            .await
    }

    pub(crate) async fn scan_profile_with_options(
        &self,
        profile_id: Uuid,
        options: ProfileScanOptions,
        cancel: CancellationToken,
    ) -> Result<ResolvedProfileSnapshot, AppError> {
        self.scan_internal(profile_id, options, cancel, None).await
    }

    #[cfg(test)]
    pub(crate) async fn scan_profile_with_hook<F>(
        &self,
        profile_id: Uuid,
        options: ProfileScanOptions,
        cancel: CancellationToken,
        before_inspect: F,
    ) -> Result<ResolvedProfileSnapshot, AppError>
    where
        F: FnOnce() + Send + 'static,
    {
        self.scan_internal(profile_id, options, cancel, Some(Box::new(before_inspect)))
            .await
    }

    /// Re-verifies that SQLite `profile.revision`, `lockfile.json`, and the
    /// enumerated content files still match `anchor` (returns `Ok(true)` if
    /// consistent, `Ok(false)` if a concurrent modification occurred).
    pub(crate) async fn verify_consistency(
        &self,
        anchor: &ProfileConsistencyAnchor,
        cancel: &CancellationToken,
    ) -> Result<bool, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::ProviderCancelled,
                "scan_profile_snapshot",
            ));
        }
        let profile = match ProfileService::new(self.pool, self.paths, self.locks)
            .get(anchor.profile_id.as_uuid())
            .await
        {
            Ok(p) => p,
            Err(_) => return Ok(false),
        };
        if profile.revision != anchor.profile_revision || profile.state.is_busy() {
            return Ok(false);
        }

        let paths = self.paths.clone();
        let pid = anchor.profile_id;
        let enum_limits = anchor.enum_limits;
        let cancel_clone = cancel.clone();
        let (lock_stat, enum_res) = tauri::async_runtime::spawn_blocking(move || {
            let lock_stat = paths.stat_profile_lockfile(pid)?;
            let enum_res = paths.enumerate_profile_content(pid, enum_limits, &cancel_clone)?;
            Ok::<_, AppError>((lock_stat, enum_res))
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, "scan_profile_snapshot"))??;

        if lock_stat != anchor.lockfile_stat {
            return Ok(false);
        }
        let post_listing = listing_signature(&enum_res.files);
        Ok(post_listing == anchor.listing
            && self.watcher.generation(anchor.profile_id) == anchor.watch_generation)
    }

    async fn scan_internal(
        &self,
        profile_id_raw: Uuid,
        options: ProfileScanOptions,
        cancel: CancellationToken,
        before_inspect: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<ResolvedProfileSnapshot, AppError> {
        const OP: &str = "scan_profile_snapshot";
        if cancel.is_cancelled() {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }
        let profile_id = ProfileId::from_uuid(profile_id_raw)?;
        let watch_generation = self.watcher.generation(profile_id);
        let profile = ProfileService::new(self.pool, self.paths, self.locks)
            .get(profile_id.as_uuid())
            .await?;
        if profile.state == ProfileState::Deleting {
            return Err(AppError::new(ErrorCode::ProfileInvalidState, OP));
        }
        if profile.state.is_busy() {
            return Err(AppError::new(ErrorCode::ProfileLocked, OP));
        }

        // Phase 1: verify isolated profile dirs, read lockfile.json (no-follow),
        // and enumerate content files on a blocking thread.
        let paths = self.paths.clone();
        let enum_cancel = cancel.clone();
        let enum_limits = options.enum_limits;
        let (lockfile_read, enum_res) = tauri::async_runtime::spawn_blocking(move || {
            let lockfile_read = paths.read_profile_lockfile_bytes(profile_id)?;
            let enum_res =
                paths.enumerate_profile_content(profile_id, enum_limits, &enum_cancel)?;
            Ok::<_, AppError>((lockfile_read, enum_res))
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))??;

        if cancel.is_cancelled() {
            return Err(AppError::new(ErrorCode::ProviderCancelled, OP));
        }

        let mut warnings: Vec<SnapshotWarning> = Vec::new();
        let mut complete = true;
        let mut stale = false;
        let mut truncated = enum_res.truncated;

        if let Some(reason) = enum_res.limit_reason {
            complete = false;
            warnings.push(SnapshotWarning::ScanLimitReached {
                limit: reason.to_owned(),
            });
        }

        let (lockfile_stat_before, lockfile_outcome) = match lockfile_read {
            LockfileReadBytes::Missing => (
                LockfileQuickStat {
                    exists: false,
                    size_bytes: None,
                    modified_ns: None,
                    sha256: None,
                },
                LockfileLoadOutcome::Missing,
            ),
            LockfileReadBytes::TooLarge => {
                complete = false;
                warnings.push(SnapshotWarning::LockfileCorrupted {
                    reason: LockfileCorruptionReason::LimitExceeded,
                });
                (
                    LockfileQuickStat {
                        exists: true,
                        size_bytes: None,
                        modified_ns: None,
                        sha256: None,
                    },
                    LockfileLoadOutcome::Corrupted {
                        reason: LockfileCorruptionReason::LimitExceeded,
                    },
                )
            }
            LockfileReadBytes::ConcurrentChange => {
                complete = false;
                stale = true;
                push_unique_warning(&mut warnings, SnapshotWarning::ConcurrentChangeDetected);
                (
                    LockfileQuickStat {
                        exists: true,
                        size_bytes: None,
                        modified_ns: None,
                        sha256: None,
                    },
                    LockfileLoadOutcome::Missing,
                )
            }
            LockfileReadBytes::Loaded {
                bytes,
                size_bytes,
                modified_ns,
                sha256,
            } => {
                let stat = LockfileQuickStat {
                    exists: true,
                    size_bytes: Some(size_bytes),
                    modified_ns,
                    sha256: Some(sha256),
                };
                let outcome = match std::str::from_utf8(&bytes) {
                    Ok(text) => parse_lockfile_str(text, profile_id),
                    Err(_) => LockfileLoadOutcome::Corrupted {
                        reason: LockfileCorruptionReason::InvalidJson,
                    },
                };
                match &outcome {
                    LockfileLoadOutcome::Corrupted { reason } => {
                        complete = false;
                        warnings.push(SnapshotWarning::LockfileCorrupted { reason: *reason });
                    }
                    LockfileLoadOutcome::UnsupportedVersion { schema_version } => {
                        complete = false;
                        warnings.push(SnapshotWarning::LockfileUnsupportedVersion {
                            schema_version: *schema_version,
                        });
                    }
                    LockfileLoadOutcome::Valid(_) | LockfileLoadOutcome::Missing => {}
                }
                (stat, outcome)
            }
        };

        let pre_listing = listing_signature(&enum_res.files);
        let mut discovered_by_folded: BTreeMap<String, &DiscoveredContentFile> = BTreeMap::new();
        for file in &enum_res.files {
            let folded = file.relative_path.to_ascii_lowercase();
            if discovered_by_folded.insert(folded, file).is_some() {
                complete = false;
                push_unique_warning(
                    &mut warnings,
                    SnapshotWarning::CaseCollision {
                        relative_path: file.relative_path.clone(),
                    },
                );
            }
        }

        if let Some(hook) = before_inspect {
            hook();
        }

        // Phase 2: inspect discovered files through `LocalProvider::inspect_files`
        // using a verified step-by-step no-follow `cap_std::fs::Dir` handle.
        let scan_outcome = if enum_res.files.is_empty() {
            LocalScanOutcome::default()
        } else {
            let open_paths = self.paths.clone();
            let root_dir = tauri::async_runtime::spawn_blocking(move || {
                open_paths.open_verified_profile_game_dir(profile_id)
            })
            .await
            .map_err(|_| AppError::new(ErrorCode::LocalReadFailed, OP))??;
            inspect_content_pages(root_dir, &enum_res.files, options.local_limits, &cancel)
                .await
                .map_err(|err| map_local_source_error(err, OP))?
        };

        if scan_outcome.truncated {
            truncated = true;
            complete = false;
            let limit = match scan_outcome.limit_reason {
                Some(LocalScanLimitReason::MaxFiles) => "max_files",
                Some(LocalScanLimitReason::MaxTotalBytes) => "max_total_bytes",
                None => "scan_limit",
            };
            warnings.push(SnapshotWarning::ScanLimitReached {
                limit: limit.to_owned(),
            });
        }

        let mut failed_paths: BTreeMap<String, LocalFileFailureKind> = BTreeMap::new();
        for failure in &scan_outcome.failures {
            let rel = normalize_rel_path(&failure.relative_path);
            failed_paths.insert(rel.to_ascii_lowercase(), failure.kind.clone());
            complete = false;
            match failure.kind {
                LocalFileFailureKind::ConcurrentModification => {
                    stale = true;
                    push_unique_warning(&mut warnings, SnapshotWarning::ConcurrentChangeDetected);
                }
                LocalFileFailureKind::FileTooLarge => {
                    warnings.push(SnapshotWarning::FileTooLarge { relative_path: rel });
                }
                LocalFileFailureKind::ReadFailed => {
                    warnings.push(SnapshotWarning::UnreadableFile { relative_path: rel });
                }
            }
        }

        let anchor = ProfileConsistencyAnchor {
            profile_id,
            profile_revision: profile.revision,
            lockfile_stat: lockfile_stat_before,
            listing: pre_listing,
            enum_limits,
            watch_generation,
        };

        // Phase 3: post-scan consistency check across SQLite, lockfile.json, and game/.
        if !stale {
            let consistent = self.verify_consistency(&anchor, &cancel).await?;
            if !consistent {
                stale = true;
                complete = false;
                push_unique_warning(&mut warnings, SnapshotWarning::ConcurrentChangeDetected);
            }
        }

        // Phase 4: reconcile actual inspected files against lockfile entries.
        let mut inspected_by_folded: BTreeMap<String, (String, &LocalFileInspection)> =
            BTreeMap::new();
        for item in &scan_outcome.files {
            let rel = normalize_rel_path(&item.relative_path);
            if let Some(disc) = discovered_by_folded.get(&rel.to_ascii_lowercase())
                && (disc.size_bytes != item.size_bytes || disc.modified_ns != item.modified_ns)
            {
                stale = true;
                complete = false;
                push_unique_warning(&mut warnings, SnapshotWarning::ConcurrentChangeDetected);
            }
            match item.metadata_status {
                LocalMetadataStatus::CorruptArchive
                | LocalMetadataStatus::MetadataLimitExceeded => {
                    warnings.push(SnapshotWarning::CorruptArchive {
                        relative_path: rel.clone(),
                    });
                }
                LocalMetadataStatus::UnsafeArchive => {
                    complete = false;
                    warnings.push(SnapshotWarning::UnsafeArchive {
                        relative_path: rel.clone(),
                    });
                }
                LocalMetadataStatus::Parsed | LocalMetadataStatus::NoDescriptor => {}
            }
            inspected_by_folded.insert(rel.to_ascii_lowercase(), (rel, item));
        }

        let mut entries: Vec<ProfileInstalledEntry> = Vec::new();
        let mut matched_folded: BTreeSet<String> = BTreeSet::new();
        let mut local_metadata: BTreeMap<Subject, Vec<CompatMetadata>> = BTreeMap::new();
        let mut local_observations: Vec<DependencyObservation> = Vec::new();
        let mut project_kinds: BTreeMap<modhub::providers::ProjectId, ContentKind> =
            BTreeMap::new();

        let lockfile_summary = match &lockfile_outcome {
            LockfileLoadOutcome::Missing => LockfileStatusSummary::Missing,
            LockfileLoadOutcome::UnsupportedVersion { schema_version } => {
                LockfileStatusSummary::UnsupportedVersion {
                    schema_version: *schema_version,
                }
            }
            LockfileLoadOutcome::Corrupted { reason } => {
                LockfileStatusSummary::Corrupted { reason: *reason }
            }
            LockfileLoadOutcome::Valid(lock) => LockfileStatusSummary::Valid {
                schema_version: lock.schema_version,
                profile_revision: lock.profile_revision,
                entry_count: lock.entries.len(),
            },
        };

        if let LockfileLoadOutcome::Valid(ref lockfile) = lockfile_outcome {
            // Pass 1: exact relative path matches first so no alternate match steals an exact entry.
            let mut resolved_indices: BTreeSet<usize> = BTreeSet::new();
            for (idx, lock_entry) in lockfile.entries.iter().enumerate() {
                let exact_folded = lock_entry.relative_path.to_ascii_lowercase();
                if !matched_folded.contains(&exact_folded)
                    && let Some((actual_rel, inspected)) = inspected_by_folded.get(&exact_folded)
                {
                    matched_folded.insert(exact_folded);
                    resolved_indices.insert(idx);
                    let built = build_matched_entry(
                        lock_entry,
                        actual_rel,
                        inspected,
                        false,
                        &mut local_metadata,
                        &mut local_observations,
                        &mut project_kinds,
                    );
                    entries.push(built);
                }
            }

            // Pass 2: alternate `.disabled` / re-enabled matches, truncated/failed disk files, or missing.
            for (idx, lock_entry) in lockfile.entries.iter().enumerate() {
                if resolved_indices.contains(&idx) {
                    continue;
                }
                let exact_folded = lock_entry.relative_path.to_ascii_lowercase();
                let alt_disabled_folded =
                    format!("{}.disabled", lock_entry.relative_path).to_ascii_lowercase();
                let alt_enabled_folded =
                    strip_disabled_suffix(&lock_entry.relative_path).map(str::to_ascii_lowercase);

                if lock_entry.enabled
                    && !matched_folded.contains(&alt_disabled_folded)
                    && let Some((actual_rel, inspected)) =
                        inspected_by_folded.get(&alt_disabled_folded)
                {
                    matched_folded.insert(alt_disabled_folded);
                    let built = build_matched_entry(
                        lock_entry,
                        actual_rel,
                        inspected,
                        true,
                        &mut local_metadata,
                        &mut local_observations,
                        &mut project_kinds,
                    );
                    entries.push(built);
                } else if !lock_entry.enabled
                    && let Some(ref enabled_folded) = alt_enabled_folded
                    && !matched_folded.contains(enabled_folded)
                    && let Some((actual_rel, inspected)) = inspected_by_folded.get(enabled_folded)
                {
                    matched_folded.insert(enabled_folded.clone());
                    let built = build_matched_entry(
                        lock_entry,
                        actual_rel,
                        inspected,
                        true,
                        &mut local_metadata,
                        &mut local_observations,
                        &mut project_kinds,
                    );
                    entries.push(built);
                } else if let Some((matched_key, disc, toggled)) = find_uninspected_disk_match(
                    lock_entry,
                    &exact_folded,
                    &alt_disabled_folded,
                    alt_enabled_folded.as_deref(),
                    &discovered_by_folded,
                    &matched_folded,
                ) {
                    // File existed on disk during enumeration, but was skipped due to
                    // scan truncation or per-file failure (e.g., too large / unreadable).
                    matched_folded.insert(matched_key.clone());
                    let failed = failed_paths.contains_key(&matched_key);
                    let filename = disc
                        .relative_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&disc.relative_path)
                        .to_owned();
                    let enabled = !is_disabled_filename(&filename);
                    let size_mismatch = lock_entry
                        .size_bytes
                        .is_some_and(|expected| expected != disc.size_bytes);
                    let locally_modified = failed || toggled || size_mismatch;
                    let status = if !enabled {
                        InstalledEntryStatus::Disabled
                    } else if locally_modified {
                        InstalledEntryStatus::LocallyModified
                    } else if lock_entry.origin == InstalledOrigin::Managed {
                        InstalledEntryStatus::Managed
                    } else {
                        InstalledEntryStatus::Manual
                    };
                    if let Some(ref project) = lock_entry.project {
                        project_kinds.insert(project.clone(), lock_entry.content_kind.clone());
                    }
                    entries.push(ProfileInstalledEntry {
                        key: lock_entry.entry_id.clone(),
                        status,
                        content_kind: lock_entry.content_kind.clone(),
                        relative_path: disc.relative_path.clone(),
                        filename,
                        metadata_title: None,
                        enabled,
                        present_on_disk: true,
                        in_lockfile: true,
                        origin: lock_entry.origin,
                        pin: lock_entry.pin,
                        explicit: lock_entry.explicit,
                        locally_modified,
                        metadata_reliability: MetadataReliability::Unavailable,
                        project: lock_entry.project.clone(),
                        version: lock_entry.version.clone(),
                        file: lock_entry.file.clone(),
                        version_number: sanitize_version_number(
                            lock_entry.version_number.as_deref(),
                        ),
                        declared_mod_ids: Vec::new(),
                        size_bytes: Some(disc.size_bytes),
                        actual_sha256: None,
                        expected_sha256: lock_entry.hashes.sha256.clone(),
                        provenance: lock_entry.provenance.clone(),
                    });
                } else {
                    // Truly absent from disk: never treat lockfile presence as proof of existence.
                    if let Some(ref project) = lock_entry.project {
                        project_kinds.insert(project.clone(), lock_entry.content_kind.clone());
                    }
                    entries.push(ProfileInstalledEntry {
                        key: lock_entry.entry_id.clone(),
                        status: InstalledEntryStatus::Missing,
                        content_kind: lock_entry.content_kind.clone(),
                        relative_path: lock_entry.relative_path.clone(),
                        filename: lock_entry.filename.clone(),
                        metadata_title: None,
                        enabled: lock_entry.enabled,
                        present_on_disk: false,
                        in_lockfile: true,
                        origin: lock_entry.origin,
                        pin: lock_entry.pin,
                        explicit: lock_entry.explicit,
                        locally_modified: false,
                        metadata_reliability: MetadataReliability::Unavailable,
                        project: lock_entry.project.clone(),
                        version: lock_entry.version.clone(),
                        file: lock_entry.file.clone(),
                        version_number: sanitize_version_number(
                            lock_entry.version_number.as_deref(),
                        ),
                        declared_mod_ids: Vec::new(),
                        size_bytes: lock_entry.size_bytes,
                        actual_sha256: None,
                        expected_sha256: lock_entry.hashes.sha256.clone(),
                        provenance: lock_entry.provenance.clone(),
                    });
                }
            }
        }

        // Remaining physical files on disk not matched to any lockfile entry -> Untracked / Disabled.
        for (folded, disc) in &discovered_by_folded {
            if matched_folded.contains(folded) {
                continue;
            }
            let filename = disc
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&disc.relative_path)
                .to_owned();
            let enabled = !is_disabled_filename(&filename);
            let status = if enabled {
                InstalledEntryStatus::Untracked
            } else {
                InstalledEntryStatus::Disabled
            };
            let key = bounded_untracked_key(&disc.relative_path);

            if let Some((_, inspected)) = inspected_by_folded.get(folded) {
                let metadata_reliability = match inspected.metadata_status {
                    LocalMetadataStatus::Parsed => MetadataReliability::LocalDescriptorOnly,
                    _ => MetadataReliability::Unavailable,
                };
                let version_number = sanitize_version_number(
                    inspected
                        .version
                        .as_ref()
                        .and_then(|v| v.version_number.as_deref()),
                );
                entries.push(ProfileInstalledEntry {
                    key,
                    status,
                    content_kind: disc.kind.clone(),
                    relative_path: disc.relative_path.clone(),
                    filename,
                    metadata_title: local_title(inspected),
                    enabled,
                    present_on_disk: true,
                    in_lockfile: false,
                    origin: InstalledOrigin::Unknown,
                    pin: PinMode::None,
                    explicit: false,
                    locally_modified: false,
                    metadata_reliability,
                    project: None,
                    version: None,
                    file: None,
                    version_number,
                    declared_mod_ids: inspected.declared_mod_ids.clone(),
                    size_bytes: Some(inspected.size_bytes),
                    actual_sha256: Some(inspected.sha256.clone()),
                    expected_sha256: None,
                    provenance: LockfileProvenance::default(),
                });
            } else {
                entries.push(ProfileInstalledEntry {
                    key,
                    status,
                    content_kind: disc.kind.clone(),
                    relative_path: disc.relative_path.clone(),
                    filename,
                    metadata_title: None,
                    enabled,
                    present_on_disk: true,
                    in_lockfile: false,
                    origin: InstalledOrigin::Unknown,
                    pin: PinMode::None,
                    explicit: false,
                    locally_modified: false,
                    metadata_reliability: MetadataReliability::Unavailable,
                    project: None,
                    version: None,
                    file: None,
                    version_number: None,
                    declared_mod_ids: Vec::new(),
                    size_bytes: Some(disc.size_bytes),
                    actual_sha256: None,
                    expected_sha256: None,
                    provenance: LockfileProvenance::default(),
                });
            }
        }

        entries.sort_by(|a, b| {
            a.relative_path
                .cmp(&b.relative_path)
                .then_with(|| a.key.cmp(&b.key))
        });

        let mut counts = SnapshotCounts::default();
        for entry in &entries {
            match entry.status {
                InstalledEntryStatus::Managed => counts.managed += 1,
                InstalledEntryStatus::Manual => counts.manual += 1,
                InstalledEntryStatus::Untracked => counts.untracked += 1,
                InstalledEntryStatus::LocallyModified => counts.locally_modified += 1,
                InstalledEntryStatus::Missing => counts.missing += 1,
                InstalledEntryStatus::Disabled => counts.disabled += 1,
            }
        }

        let state_fingerprint = ProfileInstalledSnapshot::compute_state_fingerprint(
            profile_id,
            profile.revision,
            &lockfile_summary,
            &entries,
            &warnings,
            complete,
            stale,
            truncated,
        );
        let state_fingerprint = if let Some((watch_id, generation)) = watch_generation {
            let mut digest = Sha256::new();
            digest.update(state_fingerprint.as_bytes());
            digest.update(watch_id.as_bytes());
            digest.update(generation.to_le_bytes());
            hex::encode(digest.finalize())
        } else {
            state_fingerprint
        };

        let snapshot = ProfileInstalledSnapshot {
            profile_id,
            profile_revision: profile.revision,
            lockfile: lockfile_summary,
            entries,
            counts,
            warnings,
            complete,
            stale,
            truncated,
            state_fingerprint,
        };

        Ok(ResolvedProfileSnapshot {
            profile,
            snapshot,
            anchor,
            local_metadata,
            local_observations,
            project_kinds,
        })
    }
}

async fn inspect_content_pages(
    root: cap_std::fs::Dir,
    files: &[DiscoveredContentFile],
    limits: LocalScanLimits,
    cancel: &CancellationToken,
) -> Result<LocalScanOutcome, SourceError> {
    let mut outcome = LocalScanOutcome::default();
    let mut remaining_bytes = limits.max_total_bytes;
    let mut offset = 0;
    let end = files.len().min(limits.max_files);
    while offset < end {
        if cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        let page_budget = remaining_bytes.min(PROFILE_SCAN_PAGE_BYTES);
        let mut estimated_bytes = 0u64;
        let mut paths = Vec::new();
        for file in files[offset..end].iter().take(PROFILE_SCAN_PAGE_FILES) {
            // Oversized files are rejected by LocalProvider before reading bytes.
            let size = if file.size_bytes <= limits.max_file_bytes {
                file.size_bytes
            } else {
                0
            };
            estimated_bytes = estimated_bytes.saturating_add(size);
            if estimated_bytes > page_budget && !paths.is_empty() {
                break;
            }
            paths.push(PathBuf::from(&file.relative_path));
        }
        offset += paths.len();
        let page = LocalProvider::inspect_files(
            root.try_clone().map_err(|_| SourceError::LocalReadFailed)?,
            paths,
            LocalScanLimits {
                max_files: PROFILE_SCAN_PAGE_FILES,
                max_total_bytes: page_budget,
                ..limits
            },
            cancel.clone(),
        )
        .await?;
        for file in &page.files {
            remaining_bytes -= file.size_bytes;
        }
        outcome.files.extend(page.files);
        outcome.failures.extend(page.failures);
        if page.truncated {
            outcome.truncated = true;
            outcome.limit_reason = page.limit_reason;
            return Ok(outcome);
        }
    }
    if end < files.len() {
        outcome.truncated = true;
        outcome.limit_reason = Some(LocalScanLimitReason::MaxFiles);
    }
    Ok(outcome)
}

fn build_matched_entry(
    lock_entry: &LockfileEntry,
    actual_rel_path: &str,
    inspected: &LocalFileInspection,
    enabled_toggled_externally: bool,
    local_metadata: &mut BTreeMap<Subject, Vec<CompatMetadata>>,
    local_observations: &mut Vec<DependencyObservation>,
    project_kinds: &mut BTreeMap<modhub::providers::ProjectId, ContentKind>,
) -> ProfileInstalledEntry {
    let filename = actual_rel_path
        .rsplit('/')
        .next()
        .unwrap_or(actual_rel_path)
        .to_owned();
    // Active state on disk is determined by the physical filename: any non-.disabled
    // file will be loaded by Minecraft and must never be hidden from the Resolver.
    let enabled = !is_disabled_filename(&filename);
    let hashes_present = lock_entry.hashes.has_any();
    let hash_matches =
        lock_entry
            .hashes
            .matches_actual(&inspected.sha256, &inspected.sha1, &inspected.sha512);
    let size_matches = lock_entry
        .size_bytes
        .is_none_or(|expected| expected == inspected.size_bytes);
    let locally_modified = !hash_matches
        || !size_matches
        || enabled_toggled_externally
        || (enabled != lock_entry.enabled);

    let status = if !enabled {
        InstalledEntryStatus::Disabled
    } else if locally_modified {
        InstalledEntryStatus::LocallyModified
    } else {
        match lock_entry.origin {
            InstalledOrigin::Managed => InstalledEntryStatus::Managed,
            InstalledOrigin::Manual => InstalledEntryStatus::Manual,
            InstalledOrigin::Unknown => InstalledEntryStatus::Untracked,
        }
    };

    let metadata_reliability = match inspected.metadata_status {
        LocalMetadataStatus::CorruptArchive
        | LocalMetadataStatus::UnsafeArchive
        | LocalMetadataStatus::MetadataLimitExceeded => MetadataReliability::Unavailable,
        LocalMetadataStatus::Parsed => {
            if locally_modified {
                MetadataReliability::LocalDescriptorOnly
            } else if hashes_present {
                MetadataReliability::VerifiedLockfileAndLocal
            } else {
                MetadataReliability::UnverifiedLockfileNoHash
            }
        }
        LocalMetadataStatus::NoDescriptor => {
            if locally_modified {
                MetadataReliability::Unavailable
            } else if hashes_present {
                MetadataReliability::VerifiedLockfileHashOnly
            } else {
                MetadataReliability::UnverifiedLockfileNoHash
            }
        }
    };

    let local_version_number = sanitize_version_number(
        inspected
            .version
            .as_ref()
            .and_then(|v| v.version_number.as_deref()),
    );
    let version_number = if locally_modified {
        local_version_number
    } else {
        sanitize_version_number(lock_entry.version_number.as_deref()).or(local_version_number)
    };

    if let Some(ref project) = lock_entry.project {
        project_kinds.insert(project.clone(), lock_entry.content_kind.clone());
        local_metadata
            .entry(Subject::Project(project.clone()))
            .or_default()
            .push(CompatMetadata {
                kind: Some(lock_entry.content_kind.clone()),
                ..Default::default()
            });
    }

    if enabled
        && let (Some(project), Some(_version), Some(file)) =
            (&lock_entry.project, &lock_entry.version, &lock_entry.file)
    {
        if !inspected.declared_mod_ids.is_empty() {
            local_metadata
                .entry(Subject::File(file.clone()))
                .or_default()
                .push(CompatMetadata {
                    kind: Some(lock_entry.content_kind.clone()),
                    mod_ids: Some(inspected.declared_mod_ids.clone()),
                    ..Default::default()
                });
        }
        if locally_modified
            && inspected.metadata_status == LocalMetadataStatus::Parsed
            && let (Some(local_proj), Some(local_ver)) = (&inspected.project, &inspected.version)
        {
            for dep in &inspected.dependencies {
                if let Ok(mut obs) =
                    DependencyObservation::from_provider(&local_proj.id, &local_ver.id, dep.clone())
                {
                    obs.origin.project = project.clone();
                    obs.origin.artifact = Some(modhub::matching::Artifact::File(file.clone()));
                    local_observations.push(obs);
                }
            }
        }
    }

    ProfileInstalledEntry {
        key: lock_entry.entry_id.clone(),
        status,
        content_kind: lock_entry.content_kind.clone(),
        relative_path: actual_rel_path.to_owned(),
        filename,
        metadata_title: local_title(inspected),
        enabled,
        present_on_disk: true,
        in_lockfile: true,
        origin: lock_entry.origin,
        pin: lock_entry.pin,
        explicit: lock_entry.explicit,
        locally_modified,
        metadata_reliability,
        project: lock_entry.project.clone(),
        version: lock_entry.version.clone(),
        file: lock_entry.file.clone(),
        version_number,
        declared_mod_ids: inspected.declared_mod_ids.clone(),
        size_bytes: Some(inspected.size_bytes),
        actual_sha256: Some(inspected.sha256.clone()),
        expected_sha256: lock_entry.hashes.sha256.clone(),
        provenance: lock_entry.provenance.clone(),
    }
}

fn find_uninspected_disk_match<'a>(
    lock_entry: &LockfileEntry,
    exact_folded: &str,
    alt_disabled_folded: &str,
    alt_enabled_folded: Option<&str>,
    discovered_by_folded: &BTreeMap<String, &'a DiscoveredContentFile>,
    matched_folded: &BTreeSet<String>,
) -> Option<(String, &'a DiscoveredContentFile, bool)> {
    if !matched_folded.contains(exact_folded)
        && let Some(disc) = discovered_by_folded.get(exact_folded)
    {
        return Some((exact_folded.to_owned(), *disc, false));
    }
    if lock_entry.enabled
        && !matched_folded.contains(alt_disabled_folded)
        && let Some(disc) = discovered_by_folded.get(alt_disabled_folded)
    {
        return Some((alt_disabled_folded.to_owned(), *disc, true));
    }
    if !lock_entry.enabled
        && let Some(enabled_folded) = alt_enabled_folded
        && !matched_folded.contains(enabled_folded)
        && let Some(disc) = discovered_by_folded.get(enabled_folded)
    {
        return Some((enabled_folded.to_owned(), *disc, true));
    }
    None
}

fn bounded_untracked_key(relative_path: &str) -> String {
    let direct = format!("untracked:{relative_path}");
    if direct.len() <= 512 {
        direct
    } else {
        let digest = hex::encode(Sha256::digest(relative_path.as_bytes()));
        format!("untracked:sha256:{digest}")
    }
}

fn sanitize_version_number(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
        .map(str::to_owned)
}

fn local_title(inspection: &LocalFileInspection) -> Option<String> {
    let title = inspection.project.as_ref()?.title.trim();
    (!title.is_empty() && title.len() <= 256 && !title.chars().any(char::is_control))
        .then(|| title.to_owned())
}

fn listing_signature(files: &[DiscoveredContentFile]) -> Vec<(String, u64, Option<u128>)> {
    files
        .iter()
        .map(|f| (f.relative_path.clone(), f.size_bytes, f.modified_ns))
        .collect()
}

fn normalize_rel_path(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn push_unique_warning(warnings: &mut Vec<SnapshotWarning>, warning: SnapshotWarning) {
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}

fn map_local_source_error(error: SourceError, op: &'static str) -> AppError {
    match error {
        SourceError::Cancelled => AppError::new(ErrorCode::ProviderCancelled, op),
        SourceError::Forbidden | SourceError::InvalidRequest => {
            AppError::new(ErrorCode::PathInvalid, op)
        }
        SourceError::UnsafeArchive => AppError::new(ErrorCode::UnsafeArchive, op),
        SourceError::LocalLimitExceeded => AppError::new(ErrorCode::LocalLimitExceeded, op),
        _ => AppError::new(ErrorCode::LocalReadFailed, op),
    }
}

#[cfg(test)]
mod tests;
