//! Pure domain model, state machine, URL/redirect security policy, HTTP Range/ETag
//! validation, retry backoff calculation, integrity classification, and Adaptive
//! Spatial UI state DTOs for the Download Manager (§11.1–11.2, DL-01–04).
//!
//! No Tauri, SQLx, or filesystem dependencies live in this module.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    error::{AppError, ErrorCode},
    lockfile::is_safe_path_component,
    providers::{DownloadAccess, FileHash, FileId, HashAlgorithm, ProjectId, Source, VersionId},
};

pub const DOWNLOAD_CHANGED_EVENT: &str = "download:changed";
pub const MAX_DOWNLOAD_URL_LEN: usize = 2_048;
pub const MAX_DOWNLOAD_FILENAME_LEN: usize = 256;
pub const MAX_ETAG_LEN: usize = 512;
pub const MAX_LAST_MODIFIED_LEN: usize = 128;
pub const MAX_REDIRECTS_DEFAULT: usize = 5;

const MODRINTH_CDN_HOSTS: [&str; 1] = ["cdn.modrinth.com"];
const CURSEFORGE_CDN_HOSTS: [&str; 3] = [
    "edge.forgecdn.net",
    "mediafilez.forgecdn.net",
    "media.forgecdn.net",
];
const MOJANG_HOSTS: [&str; 5] = [
    "piston-meta.mojang.com",
    "piston-data.mojang.com",
    "resources.download.minecraft.net",
    "libraries.minecraft.net",
    "launcher.mojang.com",
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct DownloadId(Uuid);

impl DownloadId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(uuid: Uuid) -> Result<Self, AppError> {
        if uuid.get_version() != Some(uuid::Version::Random) {
            return Err(AppError::invalid_request("download_id"));
        }
        Ok(Self(uuid))
    }

    pub fn parse_str(value: &str) -> Result<Self, AppError> {
        let uuid = Uuid::parse_str(value).map_err(|_| AppError::invalid_request("download_id"))?;
        Self::from_uuid(uuid)
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }

    pub fn as_hyphenated(self) -> String {
        self.0.hyphenated().to_string()
    }

    /// Relative path inside `staging/`. Never derived from untrusted filenames.
    pub fn part_rel_path(self) -> String {
        format!("downloads/{}.part", self.as_hyphenated())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct WaiterId(Uuid);

impl WaiterId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadKind {
    Mod,
    ResourcePack,
    ShaderPack,
    DataPack,
    World,
    Modpack,
    Library,
    Asset,
    Java,
    Icon,
    Other,
}

impl DownloadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::ResourcePack => "resource_pack",
            Self::ShaderPack => "shader_pack",
            Self::DataPack => "data_pack",
            Self::World => "world",
            Self::Modpack => "modpack",
            Self::Library => "library",
            Self::Asset => "asset",
            Self::Java => "java",
            Self::Icon => "icon",
            Self::Other => "other",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "mod" => Ok(Self::Mod),
            "resource_pack" => Ok(Self::ResourcePack),
            "shader_pack" => Ok(Self::ShaderPack),
            "data_pack" => Ok(Self::DataPack),
            "world" => Ok(Self::World),
            "modpack" => Ok(Self::Modpack),
            "library" => Ok(Self::Library),
            "asset" => Ok(Self::Asset),
            "java" => Ok(Self::Java),
            "icon" => Ok(Self::Icon),
            "other" => Ok(Self::Other),
            _ => Err(AppError::new(
                ErrorCode::DownloadStorageFailed,
                "download_read",
            )),
        }
    }

    pub fn default_pool(self) -> DownloadPool {
        match self {
            Self::Icon => DownloadPool::Icon,
            _ => DownloadPool::Artifact,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPool {
    Artifact,
    Icon,
}

impl DownloadPool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Artifact => "artifact",
            Self::Icon => "icon",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "artifact" => Ok(Self::Artifact),
            "icon" => Ok(Self::Icon),
            _ => Err(AppError::new(
                ErrorCode::DownloadStorageFailed,
                "download_read",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadSource {
    Modrinth,
    Curseforge,
    Local,
    Mojang,
    Other,
}

impl DownloadSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Modrinth => "modrinth",
            Self::Curseforge => "curseforge",
            Self::Local => "local",
            Self::Mojang => "mojang",
            Self::Other => "other",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "modrinth" => Ok(Self::Modrinth),
            "curseforge" => Ok(Self::Curseforge),
            "local" => Ok(Self::Local),
            "mojang" => Ok(Self::Mojang),
            "other" => Ok(Self::Other),
            _ => Err(AppError::new(
                ErrorCode::DownloadStorageFailed,
                "download_read",
            )),
        }
    }
}

impl From<Source> for DownloadSource {
    fn from(value: Source) -> Self {
        match value {
            Source::Modrinth => Self::Modrinth,
            Source::Curseforge => Self::Curseforge,
            Source::Local => Self::Local,
        }
    }
}

/// Complete Download Manager state machine (§11.1).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Queued,
    Preparing,
    Downloading,
    Verifying,
    Staged,
    Committing,
    Completed,
    Paused,
    WaitingForUser,
    RetryWait,
    Cancelled,
    Failed,
    Recovering,
}

impl DownloadState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Preparing => "preparing",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Staged => "staged",
            Self::Committing => "committing",
            Self::Completed => "completed",
            Self::Paused => "paused",
            Self::WaitingForUser => "waiting_for_user",
            Self::RetryWait => "retry_wait",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Recovering => "recovering",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "queued" => Ok(Self::Queued),
            "preparing" => Ok(Self::Preparing),
            "downloading" => Ok(Self::Downloading),
            "verifying" => Ok(Self::Verifying),
            "staged" => Ok(Self::Staged),
            "committing" => Ok(Self::Committing),
            "completed" => Ok(Self::Completed),
            "paused" => Ok(Self::Paused),
            "waiting_for_user" => Ok(Self::WaitingForUser),
            "retry_wait" => Ok(Self::RetryWait),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            "recovering" => Ok(Self::Recovering),
            _ => Err(AppError::new(
                ErrorCode::DownloadStorageFailed,
                "download_read",
            )),
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }

    pub fn is_active_pipeline(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Preparing
                | Self::Downloading
                | Self::Verifying
                | Self::Staged
                | Self::Committing
                | Self::RetryWait
                | Self::Recovering
        )
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next {
            return true;
        }
        match self {
            Self::Queued => matches!(
                next,
                Self::Preparing
                    | Self::Paused
                    | Self::Cancelled
                    | Self::Failed
                    | Self::WaitingForUser
                    | Self::Recovering
            ),
            Self::Preparing => matches!(
                next,
                Self::Downloading
                    | Self::Verifying
                    | Self::Completed
                    | Self::Paused
                    | Self::RetryWait
                    | Self::WaitingForUser
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recovering
            ),
            Self::Downloading => matches!(
                next,
                Self::Verifying
                    | Self::Paused
                    | Self::RetryWait
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recovering
            ),
            Self::Verifying => matches!(
                next,
                Self::Staged | Self::Preparing | Self::Cancelled | Self::Failed | Self::Recovering
            ),
            Self::Staged => matches!(
                next,
                Self::Committing
                    | Self::Completed
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recovering
            ),
            Self::Committing => matches!(next, Self::Completed | Self::Failed | Self::Recovering),
            Self::Paused => matches!(next, Self::Queued | Self::Cancelled | Self::Recovering),
            Self::RetryWait => matches!(
                next,
                Self::Queued
                    | Self::Preparing
                    | Self::Paused
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recovering
            ),
            Self::WaitingForUser => {
                matches!(next, Self::Queued | Self::Cancelled | Self::Failed)
            }
            Self::Recovering => matches!(
                next,
                Self::Queued | Self::Paused | Self::Failed | Self::Cancelled
            ),
            Self::Failed | Self::Cancelled => matches!(next, Self::Queued),
            Self::Completed => false,
        }
    }

    pub fn available_actions(self, error_retryable: bool) -> Vec<DownloadAction> {
        match self {
            Self::Queued | Self::Preparing | Self::Downloading | Self::RetryWait => {
                vec![DownloadAction::Pause, DownloadAction::Cancel]
            }
            Self::Verifying | Self::Staged | Self::Recovering => vec![DownloadAction::Cancel],
            Self::Committing => vec![],
            Self::Paused => vec![DownloadAction::Resume, DownloadAction::Cancel],
            Self::WaitingForUser => vec![DownloadAction::OpenOfficialPage, DownloadAction::Cancel],
            Self::Failed => {
                let mut actions = Vec::new();
                if error_retryable {
                    actions.push(DownloadAction::Retry);
                }
                actions.push(DownloadAction::RemoveFromHistory);
                actions
            }
            Self::Cancelled => vec![DownloadAction::Retry, DownloadAction::RemoveFromHistory],
            Self::Completed => vec![DownloadAction::RemoveFromHistory],
        }
    }
}

/// Strictly distinguishes externally verified integrity from locally computed
/// fingerprints (which do NOT prove authenticity or match an expected hash).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityLevel {
    None,
    LocalFingerprintOnly,
    VerifiedExpectedHash,
}

impl IntegrityLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::LocalFingerprintOnly => "local_fingerprint_only",
            Self::VerifiedExpectedHash => "verified_expected_hash",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "none" => Ok(Self::None),
            "local_fingerprint_only" => Ok(Self::LocalFingerprintOnly),
            "verified_expected_hash" => Ok(Self::VerifiedExpectedHash),
            _ => Err(AppError::new(
                ErrorCode::DownloadStorageFailed,
                "download_read",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    NetworkTimeout,
    NetworkError,
    RateLimited,
    NotFound,
    AccessDenied,
    DistributionRestricted,
    ManualDownloadRequired,
    UntrustedUrl,
    InvalidRedirect,
    RangeUnsupported,
    RepresentationChanged,
    TruncatedResponse,
    HashMismatch,
    SizeMismatch,
    DiskFull,
    PathInvalid,
    ResourceLimitExceeded,
    Cancelled,
    Internal,
}

impl FailureReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NetworkTimeout => "network_timeout",
            Self::NetworkError => "network_error",
            Self::RateLimited => "rate_limited",
            Self::NotFound => "not_found",
            Self::AccessDenied => "access_denied",
            Self::DistributionRestricted => "distribution_restricted",
            Self::ManualDownloadRequired => "manual_download_required",
            Self::UntrustedUrl => "untrusted_url",
            Self::InvalidRedirect => "invalid_redirect",
            Self::RangeUnsupported => "range_unsupported",
            Self::RepresentationChanged => "representation_changed",
            Self::TruncatedResponse => "truncated_response",
            Self::HashMismatch => "hash_mismatch",
            Self::SizeMismatch => "size_mismatch",
            Self::DiskFull => "disk_full",
            Self::PathInvalid => "path_invalid",
            Self::ResourceLimitExceeded => "resource_limit_exceeded",
            Self::Cancelled => "cancelled",
            Self::Internal => "internal",
        }
    }

    pub fn parse_db(value: &str) -> Option<Self> {
        match value {
            "network_timeout" => Some(Self::NetworkTimeout),
            "network_error" => Some(Self::NetworkError),
            "rate_limited" => Some(Self::RateLimited),
            "not_found" => Some(Self::NotFound),
            "access_denied" => Some(Self::AccessDenied),
            "distribution_restricted" => Some(Self::DistributionRestricted),
            "manual_download_required" => Some(Self::ManualDownloadRequired),
            "untrusted_url" => Some(Self::UntrustedUrl),
            "invalid_redirect" => Some(Self::InvalidRedirect),
            "range_unsupported" => Some(Self::RangeUnsupported),
            "representation_changed" => Some(Self::RepresentationChanged),
            "truncated_response" => Some(Self::TruncatedResponse),
            "hash_mismatch" => Some(Self::HashMismatch),
            "size_mismatch" => Some(Self::SizeMismatch),
            "disk_full" => Some(Self::DiskFull),
            "path_invalid" => Some(Self::PathInvalid),
            "resource_limit_exceeded" => Some(Self::ResourceLimitExceeded),
            "cancelled" => Some(Self::Cancelled),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedHashes {
    pub sha256: Option<String>,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
}

impl ExpectedHashes {
    pub fn has_any(&self) -> bool {
        self.sha256.is_some() || self.sha1.is_some() || self.sha512.is_some()
    }

    pub fn from_provider_hashes(hashes: &[FileHash]) -> Result<Self, AppError> {
        let mut out = Self::default();
        for hash in hashes {
            let raw = hash.digest.as_str().trim();
            match &hash.algorithm {
                HashAlgorithm::Sha1 => {
                    out.sha1 = Some(canonical_hex(raw, 40)?);
                }
                HashAlgorithm::Sha512 => {
                    out.sha512 = Some(canonical_hex(raw, 128)?);
                }
                HashAlgorithm::Other(algo) if algo.eq_ignore_ascii_case("sha256") => {
                    out.sha256 = Some(canonical_hex(raw, 64)?);
                }
                HashAlgorithm::Md5 | HashAlgorithm::Other(_) => {}
            }
        }
        Ok(out)
    }

    pub fn validate(&self) -> Result<Self, AppError> {
        Ok(Self {
            sha256: self
                .sha256
                .as_deref()
                .map(|v| canonical_hex(v, 64))
                .transpose()?,
            sha1: self
                .sha1
                .as_deref()
                .map(|v| canonical_hex(v, 40))
                .transpose()?,
            sha512: self
                .sha512
                .as_deref()
                .map(|v| canonical_hex(v, 128))
                .transpose()?,
        })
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

fn canonical_hex(value: &str, expected_len: usize) -> Result<String, AppError> {
    if value.len() != expected_len || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_request("expected_hash"));
    }
    Ok(value.to_ascii_lowercase())
}

#[derive(Clone, Debug)]
pub struct DownloadRequest {
    pub parent_job_id: Option<Uuid>,
    pub kind: DownloadKind,
    pub pool: Option<DownloadPool>,
    pub priority: i32,
    pub source: DownloadSource,
    pub project_id: Option<ProjectId>,
    pub version_id: Option<VersionId>,
    pub file_id: Option<FileId>,
    pub filename: String,
    pub expected_size: Option<u64>,
    pub expected_hashes: ExpectedHashes,
    pub access: DownloadAccess,
}

#[derive(Clone, Debug)]
pub struct ValidatedDownloadRequest {
    pub parent_job_id: Option<Uuid>,
    pub kind: DownloadKind,
    pub pool: DownloadPool,
    pub priority: i32,
    pub source: DownloadSource,
    pub dedup_key: String,
    pub source_project_id: Option<String>,
    pub source_version_id: Option<String>,
    pub source_file_id: Option<String>,
    pub target_url: Url,
    pub filename: String,
    pub expected_size: Option<u64>,
    pub expected_hashes: ExpectedHashes,
}

#[derive(Clone, Debug)]
pub struct UrlPolicy {
    pub allow_loopback_http: bool,
    pub extra_allowed_hosts: Vec<String>,
    pub max_redirects: usize,
}

impl Default for UrlPolicy {
    fn default() -> Self {
        Self {
            allow_loopback_http: false,
            extra_allowed_hosts: Vec::new(),
            max_redirects: MAX_REDIRECTS_DEFAULT,
        }
    }
}

impl UrlPolicy {
    pub fn validate_initial_url(
        &self,
        source: DownloadSource,
        raw: &str,
    ) -> Result<Url, (ErrorCode, FailureReason)> {
        let parsed = self.validate_common_url(source, raw, false)?;
        // Never persist query strings in SQLite target_url (protects against temporary secret query params).
        if parsed.query().is_some() {
            return Err((ErrorCode::InvalidRequest, FailureReason::UntrustedUrl));
        }
        Ok(parsed)
    }

    pub fn validate_redirect_url(
        &self,
        source: DownloadSource,
        current: &Url,
        location: &str,
    ) -> Result<Url, (ErrorCode, FailureReason)> {
        if location.len() > MAX_DOWNLOAD_URL_LEN
            || location.bytes().any(|b| b.is_ascii_control() || b == b'\\')
        {
            return Err((ErrorCode::InvalidRequest, FailureReason::InvalidRedirect));
        }
        let resolved = current
            .join(location)
            .map_err(|_| (ErrorCode::InvalidRequest, FailureReason::InvalidRedirect))?;
        // Never downgrade HTTPS to HTTP.
        if current.scheme() == "https" && resolved.scheme() != "https" {
            return Err((ErrorCode::InvalidRequest, FailureReason::InvalidRedirect));
        }
        self.validate_common_url(source, resolved.as_str(), true)
            .map_err(|(code, _)| (code, FailureReason::InvalidRedirect))
    }

    fn validate_common_url(
        &self,
        source: DownloadSource,
        raw: &str,
        allow_query: bool,
    ) -> Result<Url, (ErrorCode, FailureReason)> {
        if raw.is_empty()
            || raw.len() > MAX_DOWNLOAD_URL_LEN
            || raw.bytes().any(|b| b.is_ascii_control() || b == b'\\')
        {
            return Err((ErrorCode::InvalidRequest, FailureReason::UntrustedUrl));
        }
        let url = Url::parse(raw)
            .map_err(|_| (ErrorCode::InvalidRequest, FailureReason::UntrustedUrl))?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err((ErrorCode::InvalidRequest, FailureReason::UntrustedUrl));
        }
        if !allow_query && url.query().is_some() {
            return Err((ErrorCode::InvalidRequest, FailureReason::UntrustedUrl));
        }
        let host = url
            .host_str()
            .ok_or((ErrorCode::InvalidRequest, FailureReason::UntrustedUrl))?;

        let is_loopback_http =
            self.allow_loopback_http && url.scheme() == "http" && host == "127.0.0.1";
        if !is_loopback_http && (url.scheme() != "https" || url.port().is_some()) {
            return Err((ErrorCode::InvalidRequest, FailureReason::UntrustedUrl));
        }

        if !self.is_host_allowed(source, host) {
            return Err((ErrorCode::FileRestricted, FailureReason::UntrustedUrl));
        }

        if let Ok(ip) = host.parse::<IpAddr>() {
            if !(self.allow_loopback_http && ip.is_loopback()) && !is_public_ip(ip) {
                return Err((ErrorCode::FileRestricted, FailureReason::UntrustedUrl));
            }
        } else if !self.allow_loopback_http && is_local_hostname(host) {
            return Err((ErrorCode::FileRestricted, FailureReason::UntrustedUrl));
        }

        Ok(url)
    }

    pub fn is_host_allowed(&self, source: DownloadSource, host: &str) -> bool {
        let lower = host.to_ascii_lowercase();
        if self
            .extra_allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&lower))
        {
            return true;
        }
        match source {
            DownloadSource::Modrinth => MODRINTH_CDN_HOSTS.contains(&lower.as_str()),
            DownloadSource::Curseforge => CURSEFORGE_CDN_HOSTS.contains(&lower.as_str()),
            DownloadSource::Mojang => MOJANG_HOSTS.contains(&lower.as_str()),
            DownloadSource::Local | DownloadSource::Other => false,
        }
    }
}

pub fn is_local_hostname(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".localdomain")
        || !lower.contains('.')
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    !(v4.is_unspecified()
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
        || v4.is_documentation()
        // 100.64.0.0/10 CGNAT
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
        // 198.18.0.0/15 benchmarking
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        // 240.0.0.0/4 reserved
        || octets[0] >= 240)
}

fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_public_ipv4(mapped);
    }
    let segs = v6.segments();
    !(v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_multicast()
        // Unique local fc00::/7
        || (segs[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfe80
        // Documentation 2001:db8::/32
        || (segs[0] == 0x2001 && segs[1] == 0x0db8))
}

/// Validates and normalizes an incoming download request before enqueueing.
pub fn validate_download_request(
    request: DownloadRequest,
    url_policy: &UrlPolicy,
) -> Result<ValidatedDownloadRequest, AppError> {
    const OP: &str = "validate_download_request";
    if let Some(parent) = request.parent_job_id
        && parent.get_version() != Some(uuid::Version::Random)
    {
        return Err(AppError::invalid_request(OP));
    }
    let filename = sanitize_display_filename(&request.filename)?;
    let expected_hashes = request.expected_hashes.validate()?;

    if request.source == DownloadSource::Local {
        return Err(AppError::new(ErrorCode::FileRestricted, OP));
    }

    match (&request.source, &request.file_id) {
        (DownloadSource::Modrinth, Some(fid)) if fid.version.0.source() == Source::Modrinth => {}
        (DownloadSource::Curseforge, Some(fid)) if fid.version.0.source() == Source::Curseforge => {
        }
        (DownloadSource::Modrinth | DownloadSource::Curseforge, _)
            if request.kind != DownloadKind::Icon =>
        {
            return Err(AppError::invalid_request(OP));
        }
        _ => {}
    }

    if let (Some(pid), DownloadSource::Modrinth) = (&request.project_id, &request.source)
        && pid.0.source() != Source::Modrinth
    {
        return Err(AppError::invalid_request(OP));
    }
    if let (Some(pid), DownloadSource::Curseforge) = (&request.project_id, &request.source)
        && pid.0.source() != Source::Curseforge
    {
        return Err(AppError::invalid_request(OP));
    }
    if let (Some(vid), DownloadSource::Modrinth) = (&request.version_id, &request.source)
        && vid.0.source() != Source::Modrinth
    {
        return Err(AppError::invalid_request(OP));
    }
    if let (Some(vid), DownloadSource::Curseforge) = (&request.version_id, &request.source)
        && vid.0.source() != Source::Curseforge
    {
        return Err(AppError::invalid_request(OP));
    }

    let raw_url = match &request.access {
        DownloadAccess::Direct { url } => url.as_str(),
        DownloadAccess::Manual { .. } | DownloadAccess::Blocked | DownloadAccess::Unknown => {
            return Err(AppError::new(ErrorCode::FileRestricted, OP));
        }
    };

    let target_url = url_policy
        .validate_initial_url(request.source, raw_url)
        .map_err(|(code, _)| AppError::new(code, OP))?;

    let pool = request.pool.unwrap_or_else(|| request.kind.default_pool());
    let priority = match pool {
        DownloadPool::Icon => request.priority.clamp(-10, 0),
        DownloadPool::Artifact => request.priority.clamp(-10, 100),
    };

    let source_project_id = request.project_id.as_ref().map(|p| format_source_id(&p.0));
    let source_version_id = request.version_id.as_ref().map(|v| format_source_id(&v.0));
    let source_file_id = request.file_id.as_ref().map(|f| {
        format!(
            "{}:{}",
            format_source_id(&f.version.0),
            f.external_file.as_str()
        )
    });

    let dedup_key = compute_dedup_key(
        request.source,
        request.kind,
        source_file_id.as_deref(),
        target_url.as_str(),
        &expected_hashes,
    );

    Ok(ValidatedDownloadRequest {
        parent_job_id: request.parent_job_id,
        kind: request.kind,
        pool,
        priority,
        source: request.source,
        dedup_key,
        source_project_id,
        source_version_id,
        source_file_id,
        target_url,
        filename,
        expected_size: request.expected_size,
        expected_hashes,
    })
}

fn format_source_id(id: &crate::providers::SourceId) -> String {
    match id {
        crate::providers::SourceId::Modrinth(k) => format!("modrinth:{}", k.as_str()),
        crate::providers::SourceId::Curseforge(n) => format!("curseforge:{n}"),
        crate::providers::SourceId::Local(k) => format!("local:{}", k.as_str()),
    }
}

fn compute_dedup_key(
    source: DownloadSource,
    kind: DownloadKind,
    source_file_id: Option<&str>,
    target_url: &str,
    hashes: &ExpectedHashes,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(kind.as_str().as_bytes());
    hasher.update(b"\0");
    if let Some(fid) = source_file_id {
        hasher.update(fid.as_bytes());
    }
    hasher.update(b"\0");
    hasher.update(target_url.as_bytes());
    hasher.update(b"\0");
    if let Some(h) = &hashes.sha256 {
        hasher.update(h.as_bytes());
    }
    hasher.update(b"\0");
    if let Some(h) = &hashes.sha512 {
        hasher.update(h.as_bytes());
    }
    hasher.update(b"\0");
    if let Some(h) = &hashes.sha1 {
        hasher.update(h.as_bytes());
    }
    format!("dl:{}", hex::encode(hasher.finalize()))
}

pub fn sanitize_display_filename(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_DOWNLOAD_FILENAME_LEN
        || !is_safe_path_component(trimmed)
    {
        return Err(AppError::invalid_request("download_filename"));
    }
    Ok(trimmed.to_owned())
}

/// Content-addressed relative path inside `cache/artifacts/`.
pub fn artifact_cache_rel_path(sha256: &str) -> Result<String, AppError> {
    let canonical = canonical_hex(sha256, 64)?;
    Ok(format!("sha256/{}/{}.bin", &canonical[..2], canonical))
}

/// Checks RFC 9110 §8.8.3 strong ETag suitability for `If-Range` / byte-range combining.
/// Weak ETags (`W/"..."`) MUST NOT be used for combining partial responses.
pub fn is_strong_etag(etag: &str) -> bool {
    let trimmed = etag.trim();
    trimmed.len() >= 2
        && trimmed.len() <= MAX_ETAG_LEN
        && !trimmed.starts_with("W/")
        && !trimmed.starts_with("w/")
        && trimmed.starts_with('"')
        && trimmed.ends_with('"')
        && !trimmed.bytes().any(|b| b.is_ascii_control())
}

pub fn sanitize_last_modified(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_LAST_MODIFIED_LEN
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentRange {
    Satisfied {
        start: u64,
        end: u64,
        complete_length: Option<u64>,
    },
    Unsatisfied {
        complete_length: Option<u64>,
    },
}

pub fn parse_content_range(header_value: &str) -> Option<ContentRange> {
    let trimmed = header_value.trim();
    let rest = trimmed.strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let complete_length = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    if range_part.trim() == "*" {
        return Some(ContentRange::Unsatisfied { complete_length });
    }
    let (start_str, end_str) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let end = end_str.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    if let Some(total) = complete_length
        && end >= total
    {
        return None;
    }
    Some(ContentRange::Satisfied {
        start,
        end,
        complete_length,
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PartialCheckOutcome {
    Append {
        expected_body_len: u64,
        total_len: Option<u64>,
    },
    RestartFromZero,
}

/// Validates a `206 Partial Content` response before appending to a `.part` file.
#[allow(clippy::too_many_arguments)]
pub fn validate_partial_response(
    expected_offset: u64,
    stored_etag: Option<&str>,
    stored_last_modified: Option<&str>,
    expected_total_bytes: Option<u64>,
    response_etag: Option<&str>,
    response_last_modified: Option<&str>,
    content_range_header: Option<&str>,
    content_length_header: Option<u64>,
) -> PartialCheckOutcome {
    if let Some(saved_etag) = stored_etag {
        let Some(resp_etag) = response_etag else {
            return PartialCheckOutcome::RestartFromZero;
        };
        if !is_strong_etag(resp_etag) || saved_etag != resp_etag.trim() {
            return PartialCheckOutcome::RestartFromZero;
        }
    } else if let Some(resp_etag) = response_etag
        && !is_strong_etag(resp_etag)
    {
        return PartialCheckOutcome::RestartFromZero;
    }

    if let Some(saved_lm) = stored_last_modified {
        if stored_etag.is_none() && response_last_modified.is_none() {
            return PartialCheckOutcome::RestartFromZero;
        }
        if let Some(resp_lm) = response_last_modified
            && saved_lm != resp_lm.trim()
        {
            return PartialCheckOutcome::RestartFromZero;
        }
    }

    let Some(cr_raw) = content_range_header else {
        return PartialCheckOutcome::RestartFromZero;
    };
    let Some(ContentRange::Satisfied {
        start,
        end,
        complete_length,
    }) = parse_content_range(cr_raw)
    else {
        return PartialCheckOutcome::RestartFromZero;
    };

    if start != expected_offset {
        return PartialCheckOutcome::RestartFromZero;
    }

    if let (Some(expected_total), Some(actual_total)) = (expected_total_bytes, complete_length)
        && expected_total != actual_total
    {
        return PartialCheckOutcome::RestartFromZero;
    }

    let Some(range_len) = end.checked_sub(start).and_then(|d| d.checked_add(1)) else {
        return PartialCheckOutcome::RestartFromZero;
    };

    if let Some(cl) = content_length_header
        && cl != range_len
    {
        return PartialCheckOutcome::RestartFromZero;
    }

    PartialCheckOutcome::Append {
        expected_body_len: range_len,
        total_len: complete_length.or(expected_total_bytes),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(15),
            max_retry_after: Duration::from_secs(60),
        }
    }
}

impl RetryPolicy {
    pub fn compute_delay(
        &self,
        retry_index: u32,
        retry_after: Option<Duration>,
        jitter_seed: u64,
    ) -> Option<Duration> {
        if retry_index >= self.max_retries {
            return None;
        }
        if let Some(ra) = retry_after {
            if ra > self.max_retry_after {
                return None;
            }
            let jitter_ms = jitter_seed % 50;
            return Some(ra.saturating_add(Duration::from_millis(jitter_ms)));
        }
        let exp = self
            .base_delay
            .saturating_mul(1_u32.checked_shl(retry_index.min(10)).unwrap_or(1024));
        let capped = exp.min(self.max_delay);
        let max_jitter_ms = (capped.as_millis() as u64 / 4).max(1);
        let jitter_ms = jitter_seed % max_jitter_ms;
        Some(
            capped
                .saturating_add(Duration::from_millis(jitter_ms))
                .min(self.max_delay),
        )
    }
}

// ============================================================================
// Adaptive Spatial UI Typed Download State Model (§7, §11.1, §19.2)
// Reusable across compact download bar, full downloads page, profile page,
// and contextual sidebar.
// ============================================================================

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadAction {
    Pause,
    Resume,
    Cancel,
    Retry,
    RemoveFromHistory,
    OpenOfficialPage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct DownloadProgress {
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub indeterminate: bool,
}

impl DownloadProgress {
    pub fn new(bytes_downloaded: u64, total_bytes: Option<u64>, state: DownloadState) -> Self {
        match total_bytes {
            None => Self {
                bytes_downloaded,
                total_bytes: None,
                percent: None,
                indeterminate: true,
            },
            Some(0) => Self {
                bytes_downloaded,
                total_bytes: Some(0),
                percent: if state == DownloadState::Completed {
                    Some(100)
                } else {
                    Some(0)
                },
                indeterminate: false,
            },
            Some(total) => {
                let pct = ((bytes_downloaded.min(total) as u128 * 100) / total as u128) as u8;
                Self {
                    bytes_downloaded,
                    total_bytes: Some(total),
                    percent: Some(pct.min(100)),
                    indeterminate: false,
                }
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DownloadFailureView {
    pub code: ErrorCode,
    pub reason: FailureReason,
    pub message_key: &'static str,
    pub retryable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DownloadItemView {
    pub id: DownloadId,
    pub parent_job_id: Option<Uuid>,
    pub kind: DownloadKind,
    pub source: DownloadSource,
    pub pool: DownloadPool,
    pub filename: String,
    pub source_project_id: Option<String>,
    pub source_version_id: Option<String>,
    pub source_file_id: Option<String>,
    pub state: DownloadState,
    pub progress: DownloadProgress,
    pub speed_bytes_per_sec: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub integrity_level: IntegrityLevel,
    pub supports_range: bool,
    pub retry_count: u32,
    #[serde(skip_serializing)]
    pub artifact_sha256: Option<String>,
    pub available_actions: Vec<DownloadAction>,
    pub failure: Option<DownloadFailureView>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct DownloadQueueSummary {
    pub total_items: usize,
    pub active_count: usize,
    pub queued_count: usize,
    pub paused_count: usize,
    pub failed_count: usize,
    pub completed_count: usize,
    pub bytes_downloaded: u64,
    pub known_total_bytes: u64,
    pub has_unknown_total: bool,
    pub aggregate_speed_bytes_per_sec: u64,
    pub overall_percent: Option<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DownloadQueueSnapshot {
    pub sequence: u64,
    pub summary: DownloadQueueSummary,
    pub items: Vec<DownloadItemView>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DownloadChangedEvent {
    pub schema_version: u8,
    pub sequence: u64,
    pub timestamp: u64,
    pub entity_id: DownloadId,
    pub item: DownloadItemView,
    pub summary: DownloadQueueSummary,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{ExternalKey, SourceId};

    fn sample_modrinth_file_id() -> FileId {
        FileId {
            version: VersionId(SourceId::Modrinth(
                ExternalKey::try_from("ABCDEF12".to_owned()).unwrap(),
            )),
            external_file: ExternalKey::try_from("sodium.jar".to_owned()).unwrap(),
        }
    }

    #[test]
    fn state_machine_enforces_valid_transitions_and_actions() {
        assert!(DownloadState::Queued.can_transition_to(DownloadState::Preparing));
        assert!(DownloadState::Preparing.can_transition_to(DownloadState::Downloading));
        assert!(DownloadState::Downloading.can_transition_to(DownloadState::Verifying));
        assert!(DownloadState::Verifying.can_transition_to(DownloadState::Staged));
        assert!(DownloadState::Staged.can_transition_to(DownloadState::Committing));
        assert!(DownloadState::Committing.can_transition_to(DownloadState::Completed));
        assert!(!DownloadState::Completed.can_transition_to(DownloadState::Queued));
        assert!(!DownloadState::Queued.can_transition_to(DownloadState::Completed));
        assert!(
            DownloadState::Committing
                .available_actions(false)
                .is_empty()
        );
        assert_eq!(
            DownloadState::Paused.available_actions(false),
            vec![DownloadAction::Resume, DownloadAction::Cancel]
        );
    }

    #[test]
    fn progress_never_treats_unknown_total_as_zero_or_hundred_percent() {
        let unknown = DownloadProgress::new(4096, None, DownloadState::Downloading);
        assert!(unknown.indeterminate);
        assert_eq!(unknown.percent, None);

        let completed_unknown = DownloadProgress::new(4096, None, DownloadState::Completed);
        assert!(completed_unknown.indeterminate);
        assert_eq!(completed_unknown.percent, None);

        let known = DownloadProgress::new(50, Some(200), DownloadState::Downloading);
        assert!(!known.indeterminate);
        assert_eq!(known.percent, Some(25));
    }

    #[test]
    fn url_policy_blocks_manual_blocked_ssrf_and_query_secrets() {
        let policy = UrlPolicy::default();

        // Manual route must never turn into automatic download
        let manual_req = DownloadRequest {
            parent_job_id: None,
            kind: DownloadKind::Mod,
            pool: None,
            priority: 0,
            source: DownloadSource::Curseforge,
            project_id: None,
            version_id: None,
            file_id: Some(FileId {
                version: VersionId(SourceId::Curseforge(123.try_into().unwrap())),
                external_file: ExternalKey::try_from("mod.jar".to_owned()).unwrap(),
            }),
            filename: "mod.jar".into(),
            expected_size: Some(100),
            expected_hashes: ExpectedHashes::default(),
            access: DownloadAccess::Manual {
                official_url: "https://www.curseforge.com/minecraft/mc-mods/sodium".into(),
            },
        };
        let err = validate_download_request(manual_req, &policy).unwrap_err();
        assert_eq!(
            serde_json::to_value(err).unwrap()["code"],
            "FILE_RESTRICTED"
        );

        // SSRF / local URLs / non-HTTPS / query params rejected
        for bad in [
            "http://cdn.modrinth.com/data/a/b.jar",
            "https://127.0.0.1/mod.jar",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.1/mod.jar",
            "https://localhost/mod.jar",
            "file:///C:/Windows/System32/calc.exe",
            "https://cdn.modrinth.com/data/a/b.jar?token=secret",
            "https://evil.example.com/mod.jar",
        ] {
            assert!(
                policy
                    .validate_initial_url(DownloadSource::Modrinth, bad)
                    .is_err(),
                "expected {bad} to be rejected"
            );
        }

        // Valid Modrinth CDN URL accepted
        let valid_req = DownloadRequest {
            parent_job_id: None,
            kind: DownloadKind::Mod,
            pool: None,
            priority: 10,
            source: DownloadSource::Modrinth,
            project_id: None,
            version_id: None,
            file_id: Some(sample_modrinth_file_id()),
            filename: "sodium.jar".into(),
            expected_size: Some(1024),
            expected_hashes: ExpectedHashes {
                sha256: None,
                sha1: Some("A94A8FE5CCB19BA61C4C0873D391E987982FBFD3".into()),
                sha512: None,
            },
            access: DownloadAccess::Direct {
                url: "https://cdn.modrinth.com/data/AANobbMI/versions/ABCDEF12/sodium.jar".into(),
            },
        };
        let validated = validate_download_request(valid_req, &policy).unwrap();
        assert_eq!(
            validated.expected_hashes.sha1.as_deref(),
            Some("a94a8fe5ccb19ba61c4c0873d391e987982fbfd3")
        );
    }

    #[test]
    fn redirect_policy_rejects_downgrade_and_untrusted_hosts() {
        let policy = UrlPolicy::default();
        let current =
            Url::parse("https://cdn.modrinth.com/data/AANobbMI/versions/ABCDEF12/sodium.jar")
                .unwrap();
        assert!(
            policy
                .validate_redirect_url(
                    DownloadSource::Modrinth,
                    &current,
                    "http://cdn.modrinth.com/other.jar"
                )
                .is_err()
        );
        assert!(
            policy
                .validate_redirect_url(
                    DownloadSource::Modrinth,
                    &current,
                    "https://127.0.0.1/other.jar"
                )
                .is_err()
        );
        assert!(
            policy
                .validate_redirect_url(
                    DownloadSource::Modrinth,
                    &current,
                    "https://cdn.modrinth.com/data/AANobbMI/versions/ABCDEF12/sodium.jar?sig=1"
                )
                .is_ok()
        );
    }

    #[test]
    fn partial_response_validation_handles_etag_weak_and_content_range() {
        assert!(!is_strong_etag(r#"W/"abc""#));
        assert!(is_strong_etag(r#""abc""#));

        assert_eq!(
            validate_partial_response(
                100,
                Some(r#""v1""#),
                None,
                Some(250),
                Some(r#""v1""#),
                None,
                Some("bytes 100-249/250"),
                Some(150),
            ),
            PartialCheckOutcome::Append {
                expected_body_len: 150,
                total_len: Some(250)
            }
        );

        // Changed ETag -> restart from zero
        assert_eq!(
            validate_partial_response(
                100,
                Some(r#""v1""#),
                None,
                Some(250),
                Some(r#""v2""#),
                None,
                Some("bytes 100-249/250"),
                Some(150),
            ),
            PartialCheckOutcome::RestartFromZero
        );

        // Mismatched offset -> restart from zero
        assert_eq!(
            validate_partial_response(
                100,
                Some(r#""v1""#),
                None,
                Some(250),
                Some(r#""v1""#),
                None,
                Some("bytes 50-249/250"),
                Some(200),
            ),
            PartialCheckOutcome::RestartFromZero
        );

        // Missing Content-Range -> restart from zero
        assert_eq!(
            validate_partial_response(
                100,
                Some(r#""v1""#),
                None,
                Some(250),
                Some(r#""v1""#),
                None,
                None,
                Some(150),
            ),
            PartialCheckOutcome::RestartFromZero
        );

        // Omitted ETag when stored ETag + Last-Modified existed -> restart from zero
        assert_eq!(
            validate_partial_response(
                100,
                Some(r#""v1""#),
                Some("Wed, 21 Oct 2015 07:28:00 GMT"),
                Some(250),
                None,
                None,
                Some("bytes 100-249/250"),
                Some(150),
            ),
            PartialCheckOutcome::RestartFromZero
        );
    }

    #[test]
    fn retry_policy_respects_bounds_and_retry_after() {
        let policy = RetryPolicy::default();
        let d0 = policy.compute_delay(0, None, 10).unwrap();
        let d1 = policy.compute_delay(1, None, 10).unwrap();
        assert!(d1 >= d0);
        assert!(policy.compute_delay(3, None, 10).is_none());
        assert_eq!(
            policy.compute_delay(0, Some(Duration::from_secs(2)), 5),
            Some(Duration::from_millis(2005))
        );
        assert!(
            policy
                .compute_delay(0, Some(Duration::from_secs(120)), 0)
                .is_none()
        );
    }
}
