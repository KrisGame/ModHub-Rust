//! Pure domain models, validation, and Adaptive Spatial UI DTOs for the
//! Update Manager (DEP-09, §13.3) and Profile Environment Migration (PROF-05).
//!
//! No Tauri, SQLx, HTTP, or filesystem dependencies live in this module.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    dependencies::resolver::preview::{InstalledOrigin, ManualReason, PinMode},
    error::AppError,
    profiles::{ProfileId, ProfileLoader, validate_game_version, validate_loader_version},
    providers::{ContentKind, FileId, ProjectId, ReleaseChannel, Source, VersionId},
};

pub const MAX_UPDATE_ENTRIES: usize = 2_048;
pub const MAX_IGNORED_VERSIONS: usize = 256;
pub const MAX_MIGRATION_DECISIONS: usize = 2_048;
pub const MAX_SHORT_VERSION_LEN: usize = 128;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum UpdateScope {
    Single { entry_key: String },
    Selected { entry_keys: Vec<String> },
    AllEligible,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateProtection {
    None,
    PinnedVersion,
    PinnedFile,
    ManualFile,
    LocallyModified,
    Untracked,
    UnknownOrigin,
    Disabled,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateItemStatus {
    UpdateAvailable,
    UpToDate,
    Pinned,
    ManualFile,
    LocallyModified,
    Untracked,
    Incompatible,
    ManualRoute,
    Indeterminate,
    MetadataUnavailable,
    UnknownOrigin,
    Disabled,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateBlockReason {
    PinnedVersion,
    PinnedFile,
    ManualFile,
    LocallyModified,
    UntrackedFile,
    UnknownOrigin,
    DisabledFile,
    IndeterminateVersionOrder,
    NoCompatibleVersion,
    ManualDownloadRequired,
    MetadataUnavailable,
    SourceExcluded,
    DependencyConflict,
    ReverseDependencyConflict,
    ProfileBusy,
    ProfileNeedsRepair,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct VersionDiffView {
    pub installed_version: Option<String>,
    pub installed_filename: String,
    pub candidate_version: Option<String>,
    pub candidate_filename: String,
    pub candidate_project: ProjectId,
    pub candidate_version_id: VersionId,
    pub candidate_file_id: FileId,
    pub version_order: String,
    pub channel: Option<ReleaseChannel>,
    pub source: Source,
    pub size_bytes: Option<u64>,
    pub official_url: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct UpdateManualRouteView {
    pub file: FileId,
    pub official_url: String,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct UpdateCheckEntry {
    pub entry_key: String,
    pub title: String,
    pub filename: String,
    pub content_kind: ContentKind,
    pub enabled: bool,
    pub origin: InstalledOrigin,
    pub pin: PinMode,
    pub locally_modified: bool,
    pub explicit: bool,
    pub current_project: Option<ProjectId>,
    pub current_version: Option<VersionId>,
    pub current_file: Option<FileId>,
    pub current_version_number: Option<String>,
    pub protection: UpdateProtection,
    pub status: UpdateItemStatus,
    pub block_reason: Option<UpdateBlockReason>,
    pub auto_selectable: bool,
    pub selected_by_default: bool,
    pub candidate: Option<VersionDiffView>,
    pub manual_route: Option<UpdateManualRouteView>,
    pub compatibility_notes: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct UpdateCheckSummary {
    pub total_entries: usize,
    pub available_count: usize,
    pub up_to_date_count: usize,
    pub pinned_count: usize,
    pub protected_count: usize,
    pub incompatible_count: usize,
    pub manual_route_count: usize,
    pub indeterminate_count: usize,
    pub unavailable_count: usize,
    pub unknown_count: usize,
    pub disabled_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProfileUpdateCheckReport {
    pub profile_id: ProfileId,
    pub profile_revision: Uuid,
    pub snapshot_fingerprint: String,
    pub game_version: String,
    pub loader: ProfileLoader,
    pub loader_version: Option<String>,
    pub stale: bool,
    pub complete: bool,
    pub entries: Vec<UpdateCheckEntry>,
    pub summary: UpdateCheckSummary,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct UpdatePlanChangeSummary {
    pub upgrades_count: usize,
    pub replacements_count: usize,
    pub new_dependencies_count: usize,
    pub changed_dependencies_count: usize,
    pub kept_count: usize,
    pub conflict_count: usize,
    pub confirmation_required_count: usize,
    pub manual_route_count: usize,
    pub unavailable_count: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IgnoredVersionEntry {
    pub entry_key: String,
    pub version: VersionId,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum MigrationDecision {
    Auto,
    Keep,
    ReplaceWith {
        project: ProjectId,
        version: VersionId,
        file: Option<FileId>,
    },
    Disable,
    Remove,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationDecisionKind {
    Auto,
    Keep,
    ReplaceWith,
    Disable,
    Remove,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationEntryDecision {
    pub entry_key: String,
    pub decision: MigrationDecision,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationItemStatus {
    Keep,
    Upgrade,
    Downgrade,
    Replace,
    ReplaceWithAlternative,
    ManualRoute,
    ManualResolution,
    Disabled,
    Removed,
    DisabledPreserved,
    Missing,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationReasonCode {
    AlreadyCompatible,
    TargetUpgradeAvailable,
    TargetVersionReplacement,
    TargetDowngradeRequired,
    VerifiedCrossSourceAlternative,
    NoCompatibleVersionForTarget,
    CrossLoaderNotGuaranteed,
    VanillaTargetDisallowsModLoader,
    IndeterminateVersionOrder,
    ManualDownloadRequired,
    MetadataUnavailable,
    ProtectedFileRequiresConfirmation,
    UnknownOriginNeedsReview,
    DisabledByUser,
    RemovedByUser,
    DisabledPreserved,
    MissingFromDisk,
    DependencyConflict,
    ReverseDependencyConflict,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct EnvironmentComparison {
    pub source_game_version: String,
    pub source_loader: ProfileLoader,
    pub source_loader_version: Option<String>,
    pub target_game_version: String,
    pub target_loader: ProfileLoader,
    pub target_loader_version: Option<String>,
    pub game_version_changed: bool,
    pub loader_changed: bool,
    pub loader_version_changed: bool,
    pub cross_loader_transition: bool,
}

impl EnvironmentComparison {
    pub fn validate(
        source_game_version: String,
        source_loader: ProfileLoader,
        source_loader_version: Option<String>,
        target_game_version: &str,
        target_loader: ProfileLoader,
        target_loader_version: Option<&str>,
        op: &'static str,
    ) -> Result<Self, AppError> {
        let target_game_version = validate_game_version(target_game_version, op)?;
        let target_loader_version = validate_loader_version(
            target_loader,
            target_loader_version.map(ToOwned::to_owned),
            op,
        )?;
        let game_version_changed = source_game_version != target_game_version;
        let loader_changed = source_loader != target_loader;
        let loader_version_changed = source_loader_version != target_loader_version;
        if !game_version_changed && !loader_changed && !loader_version_changed {
            return Err(AppError::invalid_request(op));
        }
        Ok(Self {
            source_game_version,
            source_loader,
            source_loader_version,
            target_game_version,
            target_loader,
            target_loader_version,
            game_version_changed,
            loader_changed,
            loader_version_changed,
            cross_loader_transition: loader_changed,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct WorldAndConfigSafetyNotice {
    pub saves_preserved: bool,
    pub config_preserved: bool,
    pub auto_conversion_performed: bool,
    pub backup_required: bool,
    pub world_compatibility_guaranteed: bool,
    pub world_count: usize,
    pub notice_codes: Vec<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MigrationItemAssessment {
    pub entry_key: String,
    pub title: String,
    pub filename: String,
    pub content_kind: ContentKind,
    pub origin: InstalledOrigin,
    pub pin: PinMode,
    pub locally_modified: bool,
    pub status: MigrationItemStatus,
    pub reason_codes: Vec<MigrationReasonCode>,
    pub current_version_number: Option<String>,
    pub target_project: Option<ProjectId>,
    pub target_version: Option<VersionId>,
    pub target_file: Option<FileId>,
    pub target_version_number: Option<String>,
    pub target_filename: Option<String>,
    pub target_source: Option<Source>,
    pub available_decisions: Vec<MigrationDecisionKind>,
    pub chosen_decision: MigrationDecisionKind,
    pub manual_route: Option<UpdateManualRouteView>,
    pub confirmation_required: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct MigrationChangeSummary {
    pub total_entries: usize,
    pub keep_count: usize,
    pub upgrade_count: usize,
    pub downgrade_count: usize,
    pub replace_count: usize,
    pub alternative_count: usize,
    pub disable_count: usize,
    pub remove_count: usize,
    pub manual_resolution_count: usize,
    pub manual_route_count: usize,
    pub disabled_preserved_count: usize,
    pub missing_count: usize,
    pub new_dependencies_count: usize,
    pub changed_dependencies_count: usize,
    pub conflict_count: usize,
    pub confirmation_required_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProfileBackupSummary {
    pub transaction_id: Option<Uuid>,
    pub backup_id: Uuid,
    pub profile_id: ProfileId,
    pub profile_revision: Uuid,
    pub reason: String,
    pub source_game_version: String,
    pub source_loader: ProfileLoader,
    pub source_loader_version: Option<String>,
    pub target_game_version: Option<String>,
    pub target_loader: Option<ProfileLoader>,
    pub target_loader_version: Option<String>,
    pub file_count: u64,
    pub total_bytes: u64,
    pub world_compatibility_guaranteed: bool,
    pub created_at: String,
}

pub fn manual_reason_label(reason: ManualReason) -> &'static str {
    match reason {
        ManualReason::DistributionRestricted => "distribution_restricted",
        ManualReason::SourcePolicyUnverified => "source_policy_unverified",
        ManualReason::DirectUrlMissing => "direct_url_missing",
        ManualReason::DirectUrlRejected => "direct_url_rejected",
        ManualReason::AutomaticDownloadUnavailable => "automatic_download_unavailable",
    }
}

pub fn validate_entry_key(key: &str, op: &'static str) -> Result<String, AppError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err(AppError::invalid_request(op));
    }
    Ok(trimmed.to_owned())
}
