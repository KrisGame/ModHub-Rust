//! Pure domain model and strict validation for `profile_lockfile` (§4.3, §12.1)
//! and reconciled profile installed snapshots (PROF-02, LOCAL-01).
//!
//! No Tauri, SQLx, or filesystem dependencies live in this module.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    dependencies::{
        graph::Selection,
        resolver::preview::{InstalledOrigin, InstalledRecord, InstalledSnapshot, PinMode},
    },
    profiles::{
        MAX_GAME_VERSION_LEN, MAX_LOADER_VERSION_LEN, ProfileId, ProfileLoader,
        validate_game_version, validate_loader_version,
    },
    providers::{ContentKind, ExternalKey, FileId, ProjectId, Provenance, SourceId, VersionId},
};

pub const LOCKFILE_SCHEMA_VERSION: u32 = 1;
pub const MAX_LOCKFILE_ENTRIES: usize = 2_048;
pub const MAX_LOCKFILE_BYTES: u64 = 4 * 1024 * 1024;
pub const DISABLED_SUFFIX: &str = ".disabled";

const MAX_ENTRY_ID_LEN: usize = 256;
const MAX_REL_PATH_LEN: usize = 512;
const MAX_FILENAME_LEN: usize = 256;
const MAX_VERSION_NUMBER_LEN: usize = 128;
const MAX_API_VERSION_LEN: usize = 64;
const MAX_OFFICIAL_URL_LEN: usize = 2_048;
const MAX_TIMESTAMP_LEN: usize = 64;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LockfileHashes {
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub sha512: Option<String>,
}

impl LockfileHashes {
    pub fn has_any(&self) -> bool {
        self.sha256.is_some() || self.sha1.is_some() || self.sha512.is_some()
    }

    pub fn validate(&self) -> bool {
        self.sha256.as_deref().is_none_or(|h| valid_hex_len(h, 64))
            && self.sha1.as_deref().is_none_or(|h| valid_hex_len(h, 40))
            && self.sha512.as_deref().is_none_or(|h| valid_hex_len(h, 128))
    }

    pub fn matches_actual(
        &self,
        actual_sha256: &str,
        actual_sha1: &str,
        actual_sha512: &str,
    ) -> bool {
        self.sha256
            .as_deref()
            .is_none_or(|expected| expected.eq_ignore_ascii_case(actual_sha256))
            && self
                .sha1
                .as_deref()
                .is_none_or(|expected| expected.eq_ignore_ascii_case(actual_sha1))
            && self
                .sha512
                .as_deref()
                .is_none_or(|expected| expected.eq_ignore_ascii_case(actual_sha512))
    }
}

/// Strictly bounded public provenance allowed inside `lockfile.json`.
/// Never stores raw provider metadata, descriptions, download URLs, or secrets.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LockfileProvenance {
    #[serde(default)]
    pub api_version: Option<String>,
    #[serde(default)]
    pub fetched_at_unix_ms: Option<u64>,
    #[serde(default)]
    pub official_url: Option<String>,
}

impl LockfileProvenance {
    pub fn validate(&self) -> bool {
        if let Some(ref api) = self.api_version
            && !safe_text(api, 1, MAX_API_VERSION_LEN)
        {
            return false;
        }
        if let Some(ref url) = self.official_url
            && !valid_https_url(url)
        {
            return false;
        }
        true
    }

    pub fn to_provider_provenance(&self) -> Provenance {
        Provenance {
            api_version: self.api_version.clone(),
            fetched_at_unix_ms: self.fetched_at_unix_ms,
            official_url: self.official_url.clone(),
            source_metadata: Default::default(),
        }
    }

    pub fn from_provider_provenance(provenance: &Provenance) -> Self {
        Self {
            api_version: provenance
                .api_version
                .as_deref()
                .filter(|api| safe_text(api, 1, MAX_API_VERSION_LEN))
                .map(ToOwned::to_owned),
            fetched_at_unix_ms: provenance.fetched_at_unix_ms,
            official_url: provenance
                .official_url
                .as_deref()
                .filter(|url| valid_https_url(url))
                .map(ToOwned::to_owned),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LockfileEntry {
    pub entry_id: String,
    pub content_kind: ContentKind,
    /// Relative forward-slash path inside `profiles/<uuid>/game/`.
    pub relative_path: String,
    pub filename: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub origin: InstalledOrigin,
    #[serde(default)]
    pub pin: PinMode,
    #[serde(default)]
    pub explicit: bool,
    #[serde(default)]
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub version: Option<VersionId>,
    #[serde(default)]
    pub file: Option<FileId>,
    #[serde(default)]
    pub version_number: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub hashes: LockfileHashes,
    #[serde(default)]
    pub provenance: LockfileProvenance,
    #[serde(default)]
    pub installed_at: Option<String>,
}

fn default_true() -> bool {
    true
}

impl LockfileEntry {
    pub fn selection(&self) -> Option<Selection> {
        let project = self.project.as_ref()?;
        let version = self.version.as_ref()?;
        let file = self.file.as_ref()?;
        Some(Selection {
            project: project.clone(),
            version: version.clone(),
            file: Some(file.clone()),
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileLockfile {
    pub schema_version: u32,
    pub profile_id: ProfileId,
    pub profile_revision: Uuid,
    pub game_version: String,
    pub loader: ProfileLoader,
    #[serde(default)]
    pub loader_version: Option<String>,
    pub generated_at: String,
    #[serde(default)]
    pub entries: Vec<LockfileEntry>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockfileCorruptionReason {
    InvalidJson,
    InvalidSchema,
    ProfileIdMismatch,
    InvalidPath,
    DuplicateEntryId,
    DuplicatePath,
    DuplicateFileId,
    InvalidHash,
    InvalidSourceIds,
    InvalidProvenance,
    LimitExceeded,
    UnsafeFile,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LockfileLoadOutcome {
    Missing,
    Valid(ProfileLockfile),
    UnsupportedVersion { schema_version: u32 },
    Corrupted { reason: LockfileCorruptionReason },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LockfileStatusSummary {
    Missing,
    Valid {
        schema_version: u32,
        profile_revision: Uuid,
        entry_count: usize,
    },
    UnsupportedVersion {
        schema_version: u32,
    },
    Corrupted {
        reason: LockfileCorruptionReason,
    },
}

/// Classification of every observed/tracked content entry in a profile snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstalledEntryStatus {
    /// Tracked in lockfile as managed, enabled, present on disk, and matching hashes/size.
    Managed,
    /// Tracked in lockfile as manual, enabled, present on disk, and matching recorded hashes.
    Manual,
    /// Present on disk but absent from `lockfile.json`.
    Untracked,
    /// Present in lockfile and on disk, but actual bytes/size/enabled state diverged.
    LocallyModified,
    /// Recorded in lockfile but missing from disk.
    Missing,
    /// Disabled content (`.disabled` suffix or disabled lockfile entry present on disk).
    Disabled,
}

/// How reliable the metadata and identity of an installed entry are.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataReliability {
    /// Lockfile hashes verified against disk bytes AND local descriptor parsed cleanly.
    VerifiedLockfileAndLocal,
    /// Lockfile hashes verified against disk bytes (no local mod descriptor expected/found).
    VerifiedLockfileHashOnly,
    /// Parsed from local archive descriptors only (untracked or locally modified file).
    LocalDescriptorOnly,
    /// Lockfile entry has no recorded hashes; disk integrity could not be proven against lockfile.
    UnverifiedLockfileNoHash,
    /// File is missing, corrupted, unsafe, or has no parseable metadata.
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SnapshotWarning {
    LockfileCorrupted { reason: LockfileCorruptionReason },
    LockfileUnsupportedVersion { schema_version: u32 },
    ScanLimitReached { limit: String },
    ConcurrentChangeDetected,
    CorruptArchive { relative_path: String },
    UnsafeArchive { relative_path: String },
    UnreadableFile { relative_path: String },
    FileTooLarge { relative_path: String },
    CaseCollision { relative_path: String },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProfileInstalledEntry {
    pub key: String,
    pub status: InstalledEntryStatus,
    pub content_kind: ContentKind,
    /// Relative path under `profiles/<uuid>/game/` (never a host path).
    pub relative_path: String,
    pub filename: String,
    pub metadata_title: Option<String>,
    pub enabled: bool,
    pub present_on_disk: bool,
    pub in_lockfile: bool,
    pub origin: InstalledOrigin,
    pub pin: PinMode,
    pub explicit: bool,
    pub locally_modified: bool,
    pub metadata_reliability: MetadataReliability,
    pub project: Option<ProjectId>,
    pub version: Option<VersionId>,
    pub file: Option<FileId>,
    pub version_number: Option<String>,
    pub declared_mod_ids: Vec<String>,
    pub size_bytes: Option<u64>,
    pub actual_sha256: Option<String>,
    pub expected_sha256: Option<String>,
    pub provenance: LockfileProvenance,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct SnapshotCounts {
    pub managed: usize,
    pub manual: usize,
    pub untracked: usize,
    pub locally_modified: usize,
    pub missing: usize,
    pub disabled: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProfileInstalledSnapshot {
    pub profile_id: ProfileId,
    pub profile_revision: Uuid,
    pub lockfile: LockfileStatusSummary,
    pub entries: Vec<ProfileInstalledEntry>,
    pub counts: SnapshotCounts,
    pub warnings: Vec<SnapshotWarning>,
    pub complete: bool,
    pub stale: bool,
    pub truncated: bool,
    pub state_fingerprint: String,
}

impl ProfileInstalledSnapshot {
    /// Builds the Resolver `InstalledSnapshot` containing ONLY physically present,
    /// enabled files so missing or disabled entries are never mistaken for active
    /// installed artifacts satisfying dependencies.
    pub fn to_resolver_snapshot(&self) -> InstalledSnapshot {
        let mut records = Vec::new();
        for entry in &self.entries {
            if !entry.present_on_disk || !entry.enabled {
                continue;
            }
            let selection = match (&entry.project, &entry.version, &entry.file) {
                (Some(project), Some(version), Some(file)) => Some(Selection {
                    project: project.clone(),
                    version: version.clone(),
                    file: Some(file.clone()),
                }),
                _ => None,
            };
            records.push(InstalledRecord {
                key: entry.key.clone(),
                selection,
                version_number: entry.version_number.clone(),
                filename: entry.filename.clone(),
                sha256: entry.actual_sha256.clone(),
                in_lockfile: entry.in_lockfile,
                origin: entry.origin,
                pin: entry.pin,
                locally_modified: entry.locally_modified,
                explicit: entry.explicit,
                provenance: entry.provenance.to_provider_provenance(),
            });
        }
        InstalledSnapshot {
            profile_revision: self.profile_revision,
            entries: records,
        }
    }

    /// Computes a deterministic SHA-256 fingerprint across the complete profile
    /// snapshot (including missing, disabled, untracked, lockfile status, and
    /// completeness/staleness flags).
    #[allow(clippy::too_many_arguments)]
    pub fn compute_state_fingerprint(
        profile_id: ProfileId,
        profile_revision: Uuid,
        lockfile: &LockfileStatusSummary,
        entries: &[ProfileInstalledEntry],
        warnings: &[SnapshotWarning],
        complete: bool,
        stale: bool,
        truncated: bool,
    ) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"modhub.profile_snapshot.v1\0");
        hasher.update(profile_id.as_uuid().as_bytes());
        hasher.update(profile_revision.as_bytes());
        hasher.update([u8::from(complete), u8::from(stale), u8::from(truncated)]);
        if let Ok(lock_json) = serde_json::to_vec(lockfile) {
            hasher.update((lock_json.len() as u64).to_le_bytes());
            hasher.update(&lock_json);
        }
        hasher.update((entries.len() as u64).to_le_bytes());
        for entry in entries {
            if let Ok(entry_json) = serde_json::to_vec(entry) {
                hasher.update((entry_json.len() as u64).to_le_bytes());
                hasher.update(&entry_json);
            }
        }
        hasher.update((warnings.len() as u64).to_le_bytes());
        for warning in warnings {
            if let Ok(warn_json) = serde_json::to_vec(warning) {
                hasher.update((warn_json.len() as u64).to_le_bytes());
                hasher.update(&warn_json);
            }
        }
        hex::encode(hasher.finalize())
    }
}

/// Strictly parses and validates a `profile_lockfile` JSON document.
pub fn parse_lockfile_str(raw: &str, expected_profile_id: ProfileId) -> LockfileLoadOutcome {
    if raw.len() as u64 > MAX_LOCKFILE_BYTES {
        return LockfileLoadOutcome::Corrupted {
            reason: LockfileCorruptionReason::LimitExceeded,
        };
    }

    // Peek `schema_version` first so unsupported future schemas are reported clearly.
    let raw_value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(_) => {
            return LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::InvalidJson,
            };
        }
    };
    let Some(obj) = raw_value.as_object() else {
        return LockfileLoadOutcome::Corrupted {
            reason: LockfileCorruptionReason::InvalidSchema,
        };
    };
    let Some(version_u64) = obj
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
    else {
        return LockfileLoadOutcome::Corrupted {
            reason: LockfileCorruptionReason::InvalidSchema,
        };
    };
    let Ok(schema_version) = u32::try_from(version_u64) else {
        return LockfileLoadOutcome::Corrupted {
            reason: LockfileCorruptionReason::InvalidSchema,
        };
    };
    if schema_version == 0 || schema_version > LOCKFILE_SCHEMA_VERSION {
        return LockfileLoadOutcome::UnsupportedVersion { schema_version };
    }

    let lockfile: ProfileLockfile = match serde_json::from_value(raw_value) {
        Ok(parsed) => parsed,
        Err(_) => {
            return LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::InvalidSchema,
            };
        }
    };

    if let Err(reason) = validate_lockfile(&lockfile, expected_profile_id) {
        return LockfileLoadOutcome::Corrupted { reason };
    }

    LockfileLoadOutcome::Valid(lockfile)
}

pub fn validate_lockfile(
    lockfile: &ProfileLockfile,
    expected_profile_id: ProfileId,
) -> Result<(), LockfileCorruptionReason> {
    if lockfile.schema_version != LOCKFILE_SCHEMA_VERSION {
        return Err(LockfileCorruptionReason::InvalidSchema);
    }
    if lockfile.profile_id != expected_profile_id {
        return Err(LockfileCorruptionReason::ProfileIdMismatch);
    }
    if lockfile.profile_revision.get_version() != Some(uuid::Version::Random) {
        return Err(LockfileCorruptionReason::InvalidSchema);
    }
    if lockfile.game_version.len() > MAX_GAME_VERSION_LEN
        || validate_game_version(&lockfile.game_version, "lockfile").is_err()
    {
        return Err(LockfileCorruptionReason::InvalidSchema);
    }
    if lockfile
        .loader_version
        .as_ref()
        .is_some_and(|v| v.len() > MAX_LOADER_VERSION_LEN)
        || validate_loader_version(lockfile.loader, lockfile.loader_version.clone(), "lockfile")
            .is_err()
    {
        return Err(LockfileCorruptionReason::InvalidSchema);
    }
    if !safe_text(&lockfile.generated_at, 1, MAX_TIMESTAMP_LEN) {
        return Err(LockfileCorruptionReason::InvalidSchema);
    }
    if lockfile.entries.len() > MAX_LOCKFILE_ENTRIES {
        return Err(LockfileCorruptionReason::LimitExceeded);
    }

    let mut seen_ids = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    let mut seen_base_paths = BTreeSet::new();
    let mut seen_file_ids = BTreeSet::new();
    for entry in &lockfile.entries {
        if !safe_text(&entry.entry_id, 1, MAX_ENTRY_ID_LEN) {
            return Err(LockfileCorruptionReason::InvalidSchema);
        }
        if !seen_ids.insert(entry.entry_id.as_str()) {
            return Err(LockfileCorruptionReason::DuplicateEntryId);
        }
        validate_lockfile_relative_path(
            &entry.relative_path,
            &entry.content_kind,
            &entry.filename,
            entry.enabled,
        )?;
        let folded_path = entry.relative_path.to_ascii_lowercase();
        if !seen_paths.insert(folded_path.clone()) {
            return Err(LockfileCorruptionReason::DuplicatePath);
        }
        // Reject conflicting enabled + disabled entries targeting the same base file path.
        let base_folded = strip_disabled_suffix(&entry.relative_path)
            .map(str::to_ascii_lowercase)
            .unwrap_or(folded_path);
        if !seen_base_paths.insert(base_folded) {
            return Err(LockfileCorruptionReason::DuplicatePath);
        }
        if !validate_entry_source_ids(entry) {
            return Err(LockfileCorruptionReason::InvalidSourceIds);
        }
        if let Some(ref file) = entry.file
            && !seen_file_ids.insert(file.clone())
        {
            return Err(LockfileCorruptionReason::DuplicateFileId);
        }
        if let Some(ref version_number) = entry.version_number
            && !safe_text(version_number, 1, MAX_VERSION_NUMBER_LEN)
        {
            return Err(LockfileCorruptionReason::InvalidSchema);
        }
        if !entry.hashes.validate() {
            return Err(LockfileCorruptionReason::InvalidHash);
        }
        if !entry.provenance.validate() {
            return Err(LockfileCorruptionReason::InvalidProvenance);
        }
        if let Some(ref ts) = entry.installed_at
            && !safe_text(ts, 1, MAX_TIMESTAMP_LEN)
        {
            return Err(LockfileCorruptionReason::InvalidSchema);
        }
    }

    Ok(())
}

/// Validates that a lockfile relative path is strictly contained inside one of
/// the supported content subdirectories of `profiles/<uuid>/game/`.
pub fn validate_lockfile_relative_path(
    relative_path: &str,
    kind: &ContentKind,
    filename: &str,
    enabled: bool,
) -> Result<(), LockfileCorruptionReason> {
    if relative_path.is_empty()
        || relative_path.len() > MAX_REL_PATH_LEN
        || filename.is_empty()
        || filename.len() > MAX_FILENAME_LEN
        || relative_path.starts_with('/')
        || relative_path.ends_with('/')
        || relative_path.contains('\\')
        || relative_path.contains("//")
        || relative_path.chars().any(char::is_control)
    {
        return Err(LockfileCorruptionReason::InvalidPath);
    }

    let segments: Vec<&str> = relative_path.split('/').collect();
    if segments.iter().any(|seg| !is_safe_path_component(seg)) {
        return Err(LockfileCorruptionReason::InvalidPath);
    }

    let valid_layout = match kind {
        ContentKind::Mod => segments.len() == 2 && segments[0] == "mods",
        ContentKind::ResourcePack => segments.len() == 2 && segments[0] == "resourcepacks",
        ContentKind::ShaderPack => segments.len() == 2 && segments[0] == "shaderpacks",
        ContentKind::DataPack => {
            segments.len() == 4
                && segments[0] == "saves"
                && !segments[1].is_empty()
                && segments[2] == "datapacks"
        }
        _ => false,
    };
    if !valid_layout {
        return Err(LockfileCorruptionReason::InvalidPath);
    }

    if segments.last().copied() != Some(filename) {
        return Err(LockfileCorruptionReason::InvalidPath);
    }
    if enabled != !is_disabled_filename(filename) {
        return Err(LockfileCorruptionReason::InvalidPath);
    }
    Ok(())
}

pub fn is_disabled_filename(filename: &str) -> bool {
    filename.len() > DISABLED_SUFFIX.len()
        && filename
            .get(filename.len() - DISABLED_SUFFIX.len()..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(DISABLED_SUFFIX))
}

pub fn strip_disabled_suffix(path: &str) -> Option<&str> {
    if is_disabled_filename(path) {
        path.get(..path.len() - DISABLED_SUFFIX.len())
    } else {
        None
    }
}

pub fn is_safe_path_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.trim() == name
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '<' | '>' | '|' | '"')
        })
        && !matches!(
            name.split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase()
                .as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        )
}

fn validate_entry_source_ids(entry: &LockfileEntry) -> bool {
    let valid_key = |key: &ExternalKey| {
        let s = key.as_str();
        !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
    };
    let valid_source = |id: &SourceId| match id {
        SourceId::Modrinth(k) | SourceId::Local(k) => valid_key(k),
        SourceId::Curseforge(_) => true,
    };

    if let Some(ref project) = entry.project
        && !valid_source(&project.0)
    {
        return false;
    }
    if let Some(ref version) = entry.version {
        if !valid_source(&version.0) {
            return false;
        }
        let Some(ref project) = entry.project else {
            return false;
        };
        if project.0.source() != version.0.source() {
            return false;
        }
    }
    if let Some(ref file) = entry.file {
        if !valid_source(&file.version.0) || !valid_key(&file.external_file) {
            return false;
        }
        let Some(ref version) = entry.version else {
            return false;
        };
        if file.version != *version {
            return false;
        }
    }
    true
}

fn valid_hex_len(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_text(value: &str, min: usize, max: usize) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && value.len() >= min
        && value.len() <= max
        && !value.chars().any(char::is_control)
}

fn valid_https_url(url: &str) -> bool {
    if url.is_empty()
        || url.len() > MAX_OFFICIAL_URL_LEN
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains('\\')
    {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    matches!(
        authority.to_ascii_lowercase().as_str(),
        "modrinth.com" | "www.modrinth.com" | "curseforge.com" | "www.curseforge.com"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_lockfile(profile_id: ProfileId) -> serde_json::Value {
        json!({
            "schema_version": 1,
            "profile_id": profile_id,
            "profile_revision": Uuid::new_v4(),
            "game_version": "1.21.1",
            "loader": "fabric",
            "loader_version": "0.16.4",
            "generated_at": "2026-12-10T10:00:00Z",
            "entries": [
                {
                    "entry_id": "entry-sodium",
                    "content_kind": "mod",
                    "relative_path": "mods/sodium-0.6.0.jar",
                    "filename": "sodium-0.6.0.jar",
                    "enabled": true,
                    "origin": "managed",
                    "pin": "version",
                    "explicit": true,
                    "project": { "source": "modrinth", "id": "AANobbMI" },
                    "version": { "source": "modrinth", "id": "ver-060" },
                    "file": {
                        "version": { "source": "modrinth", "id": "ver-060" },
                        "external_file": "sodium-0.6.0.jar"
                    },
                    "version_number": "0.6.0",
                    "size_bytes": 1024,
                    "hashes": {
                        "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    },
                    "provenance": {
                        "api_version": "v2",
                        "fetched_at_unix_ms": 1700000000000u64,
                        "official_url": "https://modrinth.com/mod/sodium"
                    },
                    "installed_at": "2026-12-10T10:00:00Z"
                }
            ]
        })
    }

    #[test]
    fn valid_lockfile_parses_and_supports_all_content_buckets() {
        let profile_id = ProfileId::generate();
        let mut doc = sample_lockfile(profile_id);
        doc["entries"].as_array_mut().unwrap().extend([
            json!({
                "entry_id": "entry-rp",
                "content_kind": "resource_pack",
                "relative_path": "resourcepacks/faithful.zip",
                "filename": "faithful.zip",
                "enabled": true,
                "origin": "manual",
                "pin": "none",
                "explicit": true
            }),
            json!({
                "entry_id": "entry-sp",
                "content_kind": "shader_pack",
                "relative_path": "shaderpacks/iris-shader.zip.disabled",
                "filename": "iris-shader.zip.disabled",
                "enabled": false,
                "origin": "managed",
                "pin": "file",
                "explicit": true
            }),
            json!({
                "entry_id": "entry-dp",
                "content_kind": "data_pack",
                "relative_path": "saves/MyWorld/datapacks/terralith.zip",
                "filename": "terralith.zip",
                "enabled": true,
                "origin": "managed",
                "pin": "none",
                "explicit": false
            }),
        ]);
        let raw = serde_json::to_string(&doc).unwrap();
        let parsed = parse_lockfile_str(&raw, profile_id);
        match parsed {
            LockfileLoadOutcome::Valid(lock) => assert_eq!(lock.entries.len(), 4),
            other => panic!("expected valid lockfile, got {other:?}"),
        }
    }

    #[test]
    fn rejects_absolute_traversal_reserved_and_mismatched_paths() {
        let profile_id = ProfileId::generate();
        for bad_path in [
            "/etc/passwd",
            "C:/Users/evil.jar",
            "C:\\Users\\evil.jar",
            "mods/../evil.jar",
            "mods/sub/evil.jar",
            "mods/CON.jar",
            "mods/evil.jar:ads",
            "config/options.txt",
            "saves/../mods/evil.jar",
            "saves/MyWorld/datapacks/nested/evil.zip",
        ] {
            let mut doc = sample_lockfile(profile_id);
            doc["entries"][0]["relative_path"] = json!(bad_path);
            doc["entries"][0]["filename"] = json!(bad_path.rsplit('/').next().unwrap_or("x"));
            let raw = serde_json::to_string(&doc).unwrap();
            assert_eq!(
                parse_lockfile_str(&raw, profile_id),
                LockfileLoadOutcome::Corrupted {
                    reason: LockfileCorruptionReason::InvalidPath
                },
                "path {bad_path} must be rejected"
            );
        }
    }

    #[test]
    fn distinguishes_unsupported_version_and_corrupted_lockfile() {
        let profile_id = ProfileId::generate();
        let mut future = sample_lockfile(profile_id);
        future["schema_version"] = json!(99);
        future["future_unknown_field"] = json!(true);
        assert_eq!(
            parse_lockfile_str(&serde_json::to_string(&future).unwrap(), profile_id),
            LockfileLoadOutcome::UnsupportedVersion { schema_version: 99 }
        );

        // Wrong profile_id
        let other = ProfileId::generate();
        assert_eq!(
            parse_lockfile_str(
                &serde_json::to_string(&sample_lockfile(other)).unwrap(),
                profile_id
            ),
            LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::ProfileIdMismatch
            }
        );

        // Unknown / forbidden field
        let mut extra = sample_lockfile(profile_id);
        extra["entries"][0]["source_metadata"] = json!({"raw": "forbidden"});
        assert_eq!(
            parse_lockfile_str(&serde_json::to_string(&extra).unwrap(), profile_id),
            LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::InvalidSchema
            }
        );

        // M5: Untrusted official_url host rejected
        let mut phishing = sample_lockfile(profile_id);
        phishing["entries"][0]["provenance"]["official_url"] = json!("https://evil.example/mod");
        assert_eq!(
            parse_lockfile_str(&serde_json::to_string(&phishing).unwrap(), profile_id),
            LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::InvalidProvenance
            }
        );

        // H2: `enabled: false` without `.disabled` suffix rejected
        let mut hidden_active = sample_lockfile(profile_id);
        hidden_active["entries"][0]["enabled"] = json!(false);
        assert_eq!(
            parse_lockfile_str(&serde_json::to_string(&hidden_active).unwrap(), profile_id),
            LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::InvalidPath
            }
        );

        // H2: Duplicate FileId across entries rejected
        let mut dup_file = sample_lockfile(profile_id);
        let mut second = dup_file["entries"][0].clone();
        second["entry_id"] = json!("entry-sodium-dup");
        second["relative_path"] = json!("mods/sodium-copy.jar");
        second["filename"] = json!("sodium-copy.jar");
        dup_file["entries"].as_array_mut().unwrap().push(second);
        assert_eq!(
            parse_lockfile_str(&serde_json::to_string(&dup_file).unwrap(), profile_id),
            LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::DuplicateFileId
            }
        );

        // H2: Conflicting enabled + disabled base paths rejected
        let mut conflicting = sample_lockfile(profile_id);
        conflicting["entries"].as_array_mut().unwrap().push(json!({
            "entry_id": "entry-sodium-disabled",
            "content_kind": "mod",
            "relative_path": "mods/sodium-0.6.0.jar.disabled",
            "filename": "sodium-0.6.0.jar.disabled",
            "enabled": false,
            "origin": "managed",
            "pin": "none",
            "explicit": true
        }));
        assert_eq!(
            parse_lockfile_str(&serde_json::to_string(&conflicting).unwrap(), profile_id),
            LockfileLoadOutcome::Corrupted {
                reason: LockfileCorruptionReason::DuplicatePath
            }
        );
    }
}
