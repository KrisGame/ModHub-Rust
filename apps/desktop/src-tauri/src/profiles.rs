//! Pure domain model, validation, lifecycle state machine, and per-profile
//! concurrency lock registry for ModHub profiles (§12.1).
//!
//! No Tauri, SQLx, or filesystem dependencies live in this module.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{AppError, ErrorCode};

pub const MAX_PROFILE_NAME_LEN: usize = 80;
pub const MAX_PROFILE_DESCRIPTION_LEN: usize = 500;
pub const MAX_PROFILE_SHORT_FIELD_LEN: usize = 128;
pub const MAX_GAME_VERSION_LEN: usize = 64;
pub const MAX_LOADER_VERSION_LEN: usize = 64;
pub const MAX_JVM_ARGS: usize = 32;
pub const MAX_JVM_ARG_LEN: usize = 256;
pub const MIN_JVM_MEMORY_MB: u32 = 256;
pub const MAX_JVM_MEMORY_MB: u32 = 131_072;
pub const MIN_RESOLUTION_WIDTH: u32 = 320;
pub const MAX_RESOLUTION_WIDTH: u32 = 15_360;
pub const MIN_RESOLUTION_HEIGHT: u32 = 240;
pub const MAX_RESOLUTION_HEIGHT: u32 = 8_640;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ProfileId(Uuid);

impl ProfileId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(uuid: Uuid) -> Result<Self, AppError> {
        if uuid.get_version() != Some(uuid::Version::Random) {
            return Err(AppError::invalid_request("profile_id"));
        }
        Ok(Self(uuid))
    }

    pub fn parse_str(value: &str) -> Result<Self, AppError> {
        let uuid = Uuid::parse_str(value).map_err(|_| AppError::invalid_request("profile_id"))?;
        Self::from_uuid(uuid)
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }

    pub fn as_hyphenated(self) -> String {
        self.0.hyphenated().to_string()
    }

    /// Safe relative directory identifier exposed over IPC (never a host path).
    pub fn relative_dir_name(self) -> String {
        format!("profiles/{}", self.as_hyphenated())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileLoader {
    Vanilla,
    Fabric,
    Forge,
    NeoForge,
    Quilt,
}

impl ProfileLoader {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::Fabric => "fabric",
            Self::Forge => "forge",
            Self::NeoForge => "neo_forge",
            Self::Quilt => "quilt",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "vanilla" => Ok(Self::Vanilla),
            "fabric" => Ok(Self::Fabric),
            "forge" => Ok(Self::Forge),
            "neo_forge" => Ok(Self::NeoForge),
            "quilt" => Ok(Self::Quilt),
            _ => Err(AppError::new(
                ErrorCode::ProfileStorageFailed,
                "profile_read",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileState {
    Draft,
    Ready,
    Installing,
    Running,
    NeedsRepair,
    Archived,
    Deleting,
}

impl ProfileState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Ready => "ready",
            Self::Installing => "installing",
            Self::Running => "running",
            Self::NeedsRepair => "needs_repair",
            Self::Archived => "archived",
            Self::Deleting => "deleting",
        }
    }

    pub fn parse_db(value: &str) -> Result<Self, AppError> {
        match value {
            "draft" => Ok(Self::Draft),
            "ready" => Ok(Self::Ready),
            "installing" => Ok(Self::Installing),
            "running" => Ok(Self::Running),
            "needs_repair" => Ok(Self::NeedsRepair),
            "archived" => Ok(Self::Archived),
            "deleting" => Ok(Self::Deleting),
            _ => Err(AppError::new(
                ErrorCode::ProfileStorageFailed,
                "profile_read",
            )),
        }
    }

    /// Active execution / destructive states where conflicting operations are denied (§12.1, PROF-03).
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Installing | Self::Running | Self::Deleting)
    }

    pub fn allows_metadata_update(self) -> bool {
        matches!(self, Self::Draft | Self::Ready | Self::NeedsRepair)
    }

    pub fn allows_clone(self) -> bool {
        matches!(self, Self::Draft | Self::Ready | Self::Archived)
    }

    pub fn allows_delete(self) -> bool {
        !matches!(self, Self::Installing | Self::Running)
    }

    /// Validated lifecycle state transitions (§12.1).
    /// A profile never enters `Ready` automatically on creation or unarchive
    /// until mandatory files are verified.
    pub fn can_transition_to(self, target: Self) -> bool {
        matches!(
            (self, target),
            (
                Self::Draft,
                Self::Installing | Self::Ready | Self::Archived | Self::Deleting,
            ) | (
                Self::Ready,
                Self::Installing
                    | Self::Running
                    | Self::NeedsRepair
                    | Self::Archived
                    | Self::Deleting,
            ) | (
                Self::Installing,
                Self::Ready | Self::Draft | Self::NeedsRepair
            ) | (Self::Running, Self::Ready | Self::NeedsRepair)
                | (
                    Self::NeedsRepair,
                    Self::Installing | Self::Ready | Self::Archived | Self::Deleting,
                )
                | (
                    Self::Archived,
                    Self::Draft | Self::NeedsRepair | Self::Deleting
                )
                | (Self::Deleting, Self::Deleting)
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WindowResolution {
    pub width: u32,
    pub height: u32,
}

impl WindowResolution {
    pub fn validate(self, command: &'static str) -> Result<Self, AppError> {
        if !(MIN_RESOLUTION_WIDTH..=MAX_RESOLUTION_WIDTH).contains(&self.width)
            || !(MIN_RESOLUTION_HEIGHT..=MAX_RESOLUTION_HEIGHT).contains(&self.height)
        {
            return Err(AppError::invalid_request(command));
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Profile {
    pub id: ProfileId,
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub game_version: String,
    pub loader: ProfileLoader,
    pub loader_version: Option<String>,
    pub java_selection: Option<String>,
    pub jvm_memory_mb: Option<u32>,
    pub jvm_args: Vec<String>,
    pub resolution: Option<WindowResolution>,
    pub account_ref: Option<String>,
    pub state: ProfileState,
    pub revision: Uuid,
    pub directory_name: String,
    pub created_at: String,
    pub updated_at: String,
    pub last_played_at: Option<String>,
    pub playtime_seconds: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateProfileInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
    pub game_version: String,
    pub loader: ProfileLoader,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub java_selection: Option<String>,
    #[serde(default)]
    pub jvm_memory_mb: Option<u32>,
    #[serde(default)]
    pub jvm_args: Vec<String>,
    #[serde(default)]
    pub resolution: Option<WindowResolution>,
    #[serde(default)]
    pub account_ref: Option<String>,
}

fn deserialize_patch_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Metadata-only update for an existing profile (§12.1).
/// Changing `game_version` or `loader` is intentionally forbidden here because
/// it requires a dedicated migration plan + backup (MH-E07-07 / PROF-05).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateProfileInput {
    pub id: Uuid,
    pub expected_revision: Uuid,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub icon: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub java_selection: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub jvm_memory_mb: Option<Option<u32>>,
    #[serde(default)]
    pub jvm_args: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub resolution: Option<Option<WindowResolution>>,
    #[serde(default, deserialize_with = "deserialize_patch_option")]
    pub account_ref: Option<Option<String>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloneProfileInput {
    pub source_id: Uuid,
    pub expected_revision: Uuid,
    pub name: String,
    #[serde(default)]
    pub copy_worlds: bool,
    #[serde(default)]
    pub copy_config: bool,
    #[serde(default)]
    pub copy_screenshots: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileRevisionInput {
    pub id: Uuid,
    pub expected_revision: Uuid,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteProfileInput {
    pub id: Uuid,
    pub expected_revision: Uuid,
    pub confirm: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DeleteProfileResult {
    pub id: ProfileId,
    pub directory_name: String,
}

pub fn validate_name(raw: &str, command: &'static str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_PROFILE_NAME_LEN
        || raw.chars().any(char::is_control)
    {
        return Err(AppError::invalid_request(command));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_description(raw: &str, command: &'static str) -> Result<String, AppError> {
    if raw.chars().count() > MAX_PROFILE_DESCRIPTION_LEN
        || raw
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(AppError::invalid_request(command));
    }
    Ok(raw.to_owned())
}

pub fn validate_optional_short(
    value: Option<String>,
    max_len: usize,
    command: &'static str,
) -> Result<Option<String>, AppError> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > max_len
                || raw.chars().any(char::is_control)
            {
                return Err(AppError::invalid_request(command));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

pub fn validate_game_version(raw: &str, command: &'static str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.chars().count() > MAX_GAME_VERSION_LEN
        || raw.chars().any(char::is_control)
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return Err(AppError::invalid_request(command));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_loader_version(
    loader: ProfileLoader,
    version: Option<String>,
    command: &'static str,
) -> Result<Option<String>, AppError> {
    let version = validate_optional_short(version, MAX_LOADER_VERSION_LEN, command)?;
    if let Some(ref v) = version
        && (v == "." || v == ".." || v.contains('/') || v.contains('\\'))
    {
        return Err(AppError::invalid_request(command));
    }
    if loader == ProfileLoader::Vanilla && version.is_some() {
        return Err(AppError::invalid_request(command));
    }
    Ok(version)
}

pub fn validate_jvm_memory(
    memory_mb: Option<u32>,
    command: &'static str,
) -> Result<Option<u32>, AppError> {
    if let Some(mb) = memory_mb
        && !(MIN_JVM_MEMORY_MB..=MAX_JVM_MEMORY_MB).contains(&mb)
    {
        return Err(AppError::invalid_request(command));
    }
    Ok(memory_mb)
}

pub fn validate_jvm_args(
    args: Vec<String>,
    command: &'static str,
) -> Result<Vec<String>, AppError> {
    if args.len() > MAX_JVM_ARGS {
        return Err(AppError::invalid_request(command));
    }
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        let trimmed = arg.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_JVM_ARG_LEN
            || arg.chars().any(char::is_control)
        {
            return Err(AppError::invalid_request(command));
        }
        out.push(trimmed.to_owned());
    }
    Ok(out)
}

pub fn validate_v4_uuid(uuid: Uuid, command: &'static str) -> Result<Uuid, AppError> {
    if uuid.get_version() != Some(uuid::Version::Random) {
        return Err(AppError::invalid_request(command));
    }
    Ok(uuid)
}

/// Process-wide per-profile exclusive lock registry protecting against
/// concurrent conflicting mutations, clones, installs, or deletes on the same
/// profile while allowing operations on independent profiles in parallel.
#[derive(Clone, Default)]
pub struct ProfileLockRegistry {
    locked: Arc<Mutex<HashSet<ProfileId>>>,
}

pub struct ProfileLockGuard {
    registry: Arc<Mutex<HashSet<ProfileId>>>,
    id: ProfileId,
}

impl ProfileLockRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn try_acquire(
        &self,
        id: ProfileId,
        operation: &'static str,
    ) -> Result<ProfileLockGuard, AppError> {
        let mut locked = self.locked.lock().unwrap_or_else(|e| e.into_inner());
        if !locked.insert(id) {
            return Err(AppError::new(ErrorCode::ProfileLocked, operation));
        }
        Ok(ProfileLockGuard {
            registry: Arc::clone(&self.locked),
            id,
        })
    }

    pub fn is_locked(&self, id: ProfileId) -> bool {
        self.locked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&id)
    }
}

impl Drop for ProfileLockGuard {
    fn drop(&mut self) {
        self.registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_state_machine_enforces_lifecycle_and_busy_guards() {
        assert!(ProfileState::Draft.allows_metadata_update());
        assert!(ProfileState::Ready.allows_metadata_update());
        assert!(ProfileState::NeedsRepair.allows_metadata_update());
        assert!(!ProfileState::Running.allows_metadata_update());
        assert!(!ProfileState::Installing.allows_metadata_update());
        assert!(!ProfileState::Archived.allows_metadata_update());
        assert!(!ProfileState::Deleting.allows_metadata_update());

        assert!(ProfileState::Running.is_busy());
        assert!(ProfileState::Installing.is_busy());
        assert!(ProfileState::Deleting.is_busy());
        assert!(!ProfileState::Running.allows_delete());
        assert!(!ProfileState::Installing.allows_delete());
        assert!(!ProfileState::Running.allows_clone());

        // Archived cannot jump straight to Ready without verification
        assert!(!ProfileState::Archived.can_transition_to(ProfileState::Ready));
        assert!(ProfileState::Archived.can_transition_to(ProfileState::Draft));
        assert!(ProfileState::Archived.can_transition_to(ProfileState::NeedsRepair));

        // Running cannot transition directly to Deleting or Archived
        assert!(!ProfileState::Running.can_transition_to(ProfileState::Deleting));
        assert!(!ProfileState::Running.can_transition_to(ProfileState::Archived));
        assert!(ProfileState::Running.can_transition_to(ProfileState::Ready));
    }

    #[test]
    fn validation_rejects_bad_inputs_and_vanilla_loader_version() {
        assert!(ProfileId::from_uuid(Uuid::nil()).is_err());
        assert!(validate_name("   ", "create_profile").is_err());
        assert!(validate_name("bad\0name", "create_profile").is_err());
        assert!(validate_name(&"a".repeat(81), "create_profile").is_err());
        assert!(
            validate_loader_version(ProfileLoader::Vanilla, Some("0.16.0".into()), "create")
                .is_err()
        );
        assert!(
            validate_loader_version(ProfileLoader::Fabric, Some("0.16.0".into()), "create").is_ok()
        );
        assert!(validate_jvm_memory(Some(128), "create").is_err());
        assert!(validate_jvm_memory(Some(4096), "create").is_ok());
        assert!(
            WindowResolution {
                width: 100,
                height: 600
            }
            .validate("create")
            .is_err()
        );
        assert!(validate_game_version("../1.21", "create").is_err());
    }

    #[test]
    fn lock_registry_blocks_same_profile_and_allows_other_profile() {
        let locks = ProfileLockRegistry::new();
        let a = ProfileId::generate();
        let b = ProfileId::generate();

        let guard_a = locks.try_acquire(a, "op1").unwrap();
        assert!(locks.is_locked(a));
        assert!(locks.try_acquire(a, "op2").is_err());
        let guard_b = locks.try_acquire(b, "op3").unwrap();
        assert!(locks.is_locked(b));

        drop(guard_a);
        assert!(!locks.is_locked(a));
        assert!(locks.try_acquire(a, "op4").is_ok());
        drop(guard_b);
    }
}
