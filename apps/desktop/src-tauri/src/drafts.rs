//! Pure domain model and strict validation for persistent installation drafts
//! (BUILD-03, BUILD-04).
//!
//! Stores ONLY user-authored selection IDs, policies, explicit relationship
//! choices, pins, removals, and environment parameters. Never persists
//! forbidden provider metadata, derived matching evidence, secrets, or
//! pre-approved confirmations across restarts.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    dependencies::{
        RelationContext, RelationKind, RelationOrigin, RelationTarget,
        compatibility::Side,
        resolver::preview::{ChannelPolicy, PinMode, RelationshipChoice, RemovalRequest},
    },
    error::AppError,
    lockfile::is_safe_path_component,
    matching::Artifact,
    profiles::{ProfileId, validate_game_version, validate_v4_uuid},
    providers::{
        ContentKind, ExternalKey, FileId, GameVersion, Loader, ProjectId, Source, SourceId,
        VersionId,
    },
};

pub const DRAFT_SCHEMA_VERSION: u32 = 1;
pub const MAX_DRAFT_PAYLOAD_BYTES: usize = 256 * 1024;
pub const MAX_DRAFT_SELECTIONS: usize = 64;
pub const MAX_DRAFT_RELATIONSHIP_CHOICES: usize = 64;
pub const MAX_DRAFT_PINS: usize = 256;
pub const MAX_DRAFT_REMOVALS: usize = 64;

const MAX_SHORT_TEXT: usize = 128;
const MAX_CONSTRAINT_TEXT: usize = 512;
const MAX_KEY_TEXT: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DraftScope {
    Standalone,
    Profile(ProfileId),
}

impl DraftScope {
    pub fn from_optional_uuid(profile_id: Option<Uuid>) -> Result<Self, AppError> {
        match profile_id {
            None => Ok(Self::Standalone),
            Some(id) => Ok(Self::Profile(ProfileId::from_uuid(id)?)),
        }
    }

    pub fn scope_key(self) -> String {
        match self {
            Self::Standalone => "standalone".to_owned(),
            Self::Profile(id) => format!("profile:{}", id.as_hyphenated()),
        }
    }

    pub fn profile_id(self) -> Option<ProfileId> {
        match self {
            Self::Standalone => None,
            Self::Profile(id) => Some(id),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftSide {
    Client,
    Server,
}

impl From<DraftSide> for Side {
    fn from(value: DraftSide) -> Self {
        match value {
            DraftSide::Client => Side::Client,
            DraftSide::Server => Side::Server,
        }
    }
}

impl From<Side> for DraftSide {
    fn from(value: Side) -> Self {
        match value {
            Side::Client => DraftSide::Client,
            Side::Server => DraftSide::Server,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftSelectionRecord {
    pub project: ProjectId,
    pub version: VersionId,
    #[serde(default)]
    pub file: Option<FileId>,
    #[serde(default)]
    pub kind: Option<ContentKind>,
    #[serde(default)]
    pub pin: PinMode,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftPolicy {
    #[serde(default)]
    pub channels: ChannelPolicy,
    #[serde(default)]
    pub allowed_sources: Option<Vec<Source>>,
    #[serde(default)]
    pub preferred_source: Option<Source>,
    #[serde(default)]
    pub allow_source_alternatives: bool,
    #[serde(default)]
    pub replace_compatible_installed: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    deny_unknown_fields,
    tag = "scope",
    content = "id",
    rename_all = "snake_case"
)]
pub enum DraftArtifactRef {
    Version(VersionId),
    File(FileId),
}

impl From<DraftArtifactRef> for Artifact {
    fn from(value: DraftArtifactRef) -> Self {
        match value {
            DraftArtifactRef::Version(id) => Artifact::Version(id),
            DraftArtifactRef::File(id) => Artifact::File(id),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRelationOrigin {
    pub project: ProjectId,
    #[serde(default)]
    pub artifact: Option<DraftArtifactRef>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRelationTarget {
    #[serde(default)]
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub artifact: Option<DraftArtifactRef>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub declared_mod_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRelationContext {
    #[serde(default)]
    pub game_versions: Option<Vec<String>>,
    #[serde(default)]
    pub loaders: Option<Vec<Loader>>,
    #[serde(default)]
    pub version_constraint: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftRelationKind {
    Required,
    Optional,
    Recommended,
    Incompatible,
    Embedded,
    Addon,
    Dependent,
    Mention,
    Ambiguous,
    NotRequired,
    Unknown(String),
}

impl From<DraftRelationKind> for RelationKind {
    fn from(value: DraftRelationKind) -> Self {
        match value {
            DraftRelationKind::Required => Self::Required,
            DraftRelationKind::Optional => Self::Optional,
            DraftRelationKind::Recommended => Self::Recommended,
            DraftRelationKind::Incompatible => Self::Incompatible,
            DraftRelationKind::Embedded => Self::Embedded,
            DraftRelationKind::Addon => Self::Addon,
            DraftRelationKind::Dependent => Self::Dependent,
            DraftRelationKind::Mention => Self::Mention,
            DraftRelationKind::Ambiguous => Self::Ambiguous,
            DraftRelationKind::NotRequired => Self::NotRequired,
            DraftRelationKind::Unknown(s) => Self::Unknown(s),
        }
    }
}

/// User-selected optional/recommended dependency or explicitly chosen inferred
/// relationship. Contains ONLY structural identifiers and constraints — never
/// raw provider descriptions, evidence proofs, or match scores.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRelationshipChoice {
    pub origin: DraftRelationOrigin,
    pub target: DraftRelationTarget,
    pub kind: DraftRelationKind,
    pub context: DraftRelationContext,
    /// True when the user explicitly opted into an inferred (non-declared) link.
    #[serde(default)]
    pub inferred: bool,
}

impl DraftRelationshipChoice {
    pub fn to_resolver_choice(&self) -> Option<RelationshipChoice> {
        let game_versions = match &self.context.game_versions {
            None => None,
            Some(list) => {
                let mut out = Vec::with_capacity(list.len());
                for item in list {
                    let key = ExternalKey::try_from(item.clone()).ok()?;
                    out.push(GameVersion(key));
                }
                Some(out)
            }
        };
        Some(RelationshipChoice {
            origin: RelationOrigin {
                project: self.origin.project.clone(),
                artifact: self.origin.artifact.clone().map(Artifact::from),
            },
            target: RelationTarget {
                project: self.target.project.clone(),
                artifact: self.target.artifact.clone().map(Artifact::from),
                filename: self.target.filename.clone(),
                declared_mod_id: self.target.declared_mod_id.clone(),
            },
            kind: self.kind.clone().into(),
            context: RelationContext {
                game_versions,
                loaders: self.context.loaders.clone(),
                version_constraint: self.context.version_constraint.clone(),
                ..Default::default()
            },
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftPinDecision {
    pub target_key: String,
    pub mode: PinMode,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum DraftRemovalDecision {
    ByKey { key: String },
    ByFile { file: FileId },
}

impl From<DraftRemovalDecision> for RemovalRequest {
    fn from(value: DraftRemovalDecision) -> Self {
        match value {
            DraftRemovalDecision::ByKey { key } => RemovalRequest::ByKey(key),
            DraftRemovalDecision::ByFile { file } => RemovalRequest::ByFile(file),
        }
    }
}

/// Versioned JSON payload stored in `build_drafts.payload_json`.
/// Confirmations are intentionally excluded so stale confirmations can never be
/// restored as valid across restarts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DraftPayload {
    pub schema_version: u32,
    pub game_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub java_version: Option<String>,
    #[serde(default)]
    pub side: Option<DraftSide>,
    #[serde(default)]
    pub datapack_world: Option<String>,
    #[serde(default)]
    pub selections: Vec<DraftSelectionRecord>,
    #[serde(default)]
    pub policy: DraftPolicy,
    #[serde(default)]
    pub relationship_choices: Vec<DraftRelationshipChoice>,
    #[serde(default)]
    pub pins: Vec<DraftPinDecision>,
    #[serde(default)]
    pub removals: Vec<DraftRemovalDecision>,
}

/// Validated input for `save_build_draft`. Intentionally forbids confirmations,
/// provider metadata blobs, derived evidence, and secrets via `deny_unknown_fields`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveDraftInput {
    #[serde(default)]
    pub profile_id: Option<Uuid>,
    pub draft_revision: Uuid,
    pub game_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub java_version: Option<String>,
    #[serde(default)]
    pub side: Option<DraftSide>,
    #[serde(default)]
    pub datapack_world: Option<String>,
    #[serde(default)]
    pub selections: Vec<DraftSelectionRecord>,
    #[serde(default)]
    pub policy: DraftPolicy,
    #[serde(default)]
    pub relationship_choices: Vec<DraftRelationshipChoice>,
    #[serde(default)]
    pub pins: Vec<DraftPinDecision>,
    #[serde(default)]
    pub removals: Vec<DraftRemovalDecision>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PersistentDraft {
    pub schema_version: u32,
    pub profile_id: Option<ProfileId>,
    pub profile_revision: Option<Uuid>,
    pub draft_revision: Uuid,
    pub game_version: String,
    pub loader: Loader,
    pub loader_version: Option<String>,
    pub java_version: Option<String>,
    pub side: Option<DraftSide>,
    pub datapack_world: Option<String>,
    pub selections: Vec<DraftSelectionRecord>,
    pub policy: DraftPolicy,
    pub relationship_choices: Vec<DraftRelationshipChoice>,
    pub pins: Vec<DraftPinDecision>,
    pub removals: Vec<DraftRemovalDecision>,
    pub updated_at: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftCorruptionReason {
    InvalidJson,
    SchemaMismatch,
    InvalidField,
    ProfileMismatch,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LoadedDraft {
    pub draft: PersistentDraft,
    pub profile_revision_changed: bool,
    pub current_profile_revision: Option<Uuid>,
    /// Always `true`: loading a persisted draft requires plan recalculation
    /// against the current live profile state and never restores confirmations.
    pub recalculation_required: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DraftLoadOutcome {
    NotFound,
    Loaded(Box<LoadedDraft>),
    UnsupportedVersion { schema_version: u32 },
    Corrupted { reason: DraftCorruptionReason },
}

pub fn validate_save_draft_input(
    input: SaveDraftInput,
    command: &'static str,
) -> Result<(DraftScope, Uuid, DraftPayload), AppError> {
    let scope = DraftScope::from_optional_uuid(input.profile_id)?;
    let draft_revision = validate_v4_uuid(input.draft_revision, command)?;
    let payload = DraftPayload {
        schema_version: DRAFT_SCHEMA_VERSION,
        game_version: validate_game_version(&input.game_version, command)?,
        loader: input.loader,
        loader_version: input.loader_version,
        java_version: input.java_version,
        side: input.side,
        datapack_world: input.datapack_world,
        selections: input.selections,
        policy: input.policy,
        relationship_choices: input.relationship_choices,
        pins: input.pins,
        removals: input.removals,
    };
    if !validate_payload(&payload) {
        return Err(AppError::invalid_request(command));
    }
    Ok((scope, draft_revision, payload))
}

/// Strictly parses a persisted SQLite draft row, reporting unsupported future
/// schema versions and corrupted rows cleanly without deleting user data.
#[allow(clippy::too_many_arguments)]
pub fn parse_stored_draft(
    row_schema_version: i64,
    row_profile_id: Option<&str>,
    row_profile_revision: Option<&str>,
    row_draft_revision: &str,
    payload_json: &str,
    updated_at: String,
    expected_scope: DraftScope,
    current_profile_revision: Option<Uuid>,
) -> DraftLoadOutcome {
    let Ok(schema_version) = u32::try_from(row_schema_version) else {
        return DraftLoadOutcome::Corrupted {
            reason: DraftCorruptionReason::SchemaMismatch,
        };
    };
    if schema_version == 0 || schema_version > DRAFT_SCHEMA_VERSION {
        return DraftLoadOutcome::UnsupportedVersion { schema_version };
    }
    if payload_json.len() > MAX_DRAFT_PAYLOAD_BYTES {
        return DraftLoadOutcome::Corrupted {
            reason: DraftCorruptionReason::InvalidField,
        };
    }

    let raw_value: serde_json::Value = match serde_json::from_str(payload_json) {
        Ok(value) => value,
        Err(_) => {
            return DraftLoadOutcome::Corrupted {
                reason: DraftCorruptionReason::InvalidJson,
            };
        }
    };
    let Some(obj) = raw_value.as_object() else {
        return DraftLoadOutcome::Corrupted {
            reason: DraftCorruptionReason::SchemaMismatch,
        };
    };
    if let Some(payload_ver) = obj
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
    {
        let Ok(payload_ver_u32) = u32::try_from(payload_ver) else {
            return DraftLoadOutcome::Corrupted {
                reason: DraftCorruptionReason::SchemaMismatch,
            };
        };
        if payload_ver_u32 == 0 || payload_ver_u32 > DRAFT_SCHEMA_VERSION {
            return DraftLoadOutcome::UnsupportedVersion {
                schema_version: payload_ver_u32,
            };
        }
        if payload_ver_u32 != schema_version {
            return DraftLoadOutcome::Corrupted {
                reason: DraftCorruptionReason::SchemaMismatch,
            };
        }
    } else {
        return DraftLoadOutcome::Corrupted {
            reason: DraftCorruptionReason::SchemaMismatch,
        };
    }

    let parsed_profile_id = match row_profile_id {
        None => None,
        Some(raw) => match ProfileId::parse_str(raw) {
            Ok(id) => Some(id),
            Err(_) => {
                return DraftLoadOutcome::Corrupted {
                    reason: DraftCorruptionReason::ProfileMismatch,
                };
            }
        },
    };
    if parsed_profile_id != expected_scope.profile_id() {
        return DraftLoadOutcome::Corrupted {
            reason: DraftCorruptionReason::ProfileMismatch,
        };
    }

    let parsed_profile_revision = match row_profile_revision {
        None => None,
        Some(raw) => match Uuid::parse_str(raw) {
            Ok(u) if u.get_version() == Some(uuid::Version::Random) => Some(u),
            _ => {
                return DraftLoadOutcome::Corrupted {
                    reason: DraftCorruptionReason::InvalidField,
                };
            }
        },
    };
    let draft_revision = match Uuid::parse_str(row_draft_revision) {
        Ok(u) if u.get_version() == Some(uuid::Version::Random) => u,
        _ => {
            return DraftLoadOutcome::Corrupted {
                reason: DraftCorruptionReason::InvalidField,
            };
        }
    };

    let payload: DraftPayload = match serde_json::from_value(raw_value) {
        Ok(parsed) => parsed,
        Err(_) => {
            return DraftLoadOutcome::Corrupted {
                reason: DraftCorruptionReason::SchemaMismatch,
            };
        }
    };
    if !validate_payload(&payload) {
        return DraftLoadOutcome::Corrupted {
            reason: DraftCorruptionReason::InvalidField,
        };
    }

    let profile_revision_changed = match (
        parsed_profile_id,
        parsed_profile_revision,
        current_profile_revision,
    ) {
        (Some(_), Some(saved), Some(live)) => saved != live,
        (Some(_), None, Some(_)) => true,
        _ => false,
    };

    DraftLoadOutcome::Loaded(Box::new(LoadedDraft {
        draft: PersistentDraft {
            schema_version: payload.schema_version,
            profile_id: parsed_profile_id,
            profile_revision: parsed_profile_revision,
            draft_revision,
            game_version: payload.game_version,
            loader: payload.loader,
            loader_version: payload.loader_version,
            java_version: payload.java_version,
            side: payload.side,
            datapack_world: payload.datapack_world,
            selections: payload.selections,
            policy: payload.policy,
            relationship_choices: payload.relationship_choices,
            pins: payload.pins,
            removals: payload.removals,
            updated_at,
        },
        profile_revision_changed,
        current_profile_revision,
        recalculation_required: true,
    }))
}

fn validate_payload(payload: &DraftPayload) -> bool {
    if payload.schema_version != DRAFT_SCHEMA_VERSION {
        return false;
    }
    if validate_game_version(&payload.game_version, "draft").is_err()
        || !valid_loader(&payload.loader)
    {
        return false;
    }
    if let Some(ref v) = payload.loader_version
        && !safe_text(v, 1, MAX_SHORT_TEXT)
    {
        return false;
    }
    if let Some(ref v) = payload.java_version
        && !safe_text(v, 1, MAX_SHORT_TEXT)
    {
        return false;
    }
    if let Some(ref world) = payload.datapack_world
        && (!safe_text(world, 1, MAX_SHORT_TEXT)
            || !is_safe_path_component(world)
            || world.contains(".."))
    {
        return false;
    }
    if payload.selections.len() > MAX_DRAFT_SELECTIONS
        || payload.relationship_choices.len() > MAX_DRAFT_RELATIONSHIP_CHOICES
        || payload.pins.len() > MAX_DRAFT_PINS
        || payload.removals.len() > MAX_DRAFT_REMOVALS
    {
        return false;
    }

    for sel in &payload.selections {
        if !valid_source_id(&sel.project.0)
            || !valid_source_id(&sel.version.0)
            || sel.project.0.source() != sel.version.0.source()
        {
            return false;
        }
        if let Some(ref file) = sel.file
            && (file.version != sel.version || !valid_external_key(&file.external_file))
        {
            return false;
        }
        if let Some(ref kind) = sel.kind
            && !valid_content_kind(kind)
        {
            return false;
        }
    }

    if let Some(ref sources) = payload.policy.allowed_sources {
        if sources.len() > 3 {
            return false;
        }
        let unique: BTreeSet<Source> = sources.iter().copied().collect();
        if unique.len() != sources.len() {
            return false;
        }
    }

    for choice in &payload.relationship_choices {
        if !validate_relationship_choice(choice) {
            return false;
        }
    }

    let mut seen_pin_keys = BTreeSet::new();
    for pin in &payload.pins {
        if !safe_text(&pin.target_key, 1, MAX_KEY_TEXT)
            || !seen_pin_keys.insert(pin.target_key.as_str())
        {
            return false;
        }
    }

    for removal in &payload.removals {
        match removal {
            DraftRemovalDecision::ByKey { key } => {
                if !safe_text(key, 1, MAX_KEY_TEXT) {
                    return false;
                }
            }
            DraftRemovalDecision::ByFile { file } => {
                if !valid_source_id(&file.version.0) || !valid_external_key(&file.external_file) {
                    return false;
                }
            }
        }
    }

    true
}

fn validate_relationship_choice(choice: &DraftRelationshipChoice) -> bool {
    if !valid_source_id(&choice.origin.project.0) {
        return false;
    }
    if let Some(ref art) = choice.origin.artifact
        && !valid_artifact(art)
    {
        return false;
    }
    if let Some(ref proj) = choice.target.project
        && !valid_source_id(&proj.0)
    {
        return false;
    }
    if let Some(ref art) = choice.target.artifact
        && !valid_artifact(art)
    {
        return false;
    }
    if let Some(ref name) = choice.target.filename
        && !safe_text(name, 1, MAX_KEY_TEXT)
    {
        return false;
    }
    if let Some(ref mod_id) = choice.target.declared_mod_id
        && !safe_text(mod_id, 1, MAX_SHORT_TEXT)
    {
        return false;
    }
    if let Some(ref constraint) = choice.context.version_constraint
        && !safe_text(constraint, 1, MAX_CONSTRAINT_TEXT)
    {
        return false;
    }
    if let DraftRelationKind::Unknown(ref text) = choice.kind
        && !safe_text(text, 1, MAX_SHORT_TEXT)
    {
        return false;
    }
    if let Some(ref versions) = choice.context.game_versions {
        if versions.len() > 64 {
            return false;
        }
        for ver in versions {
            if !safe_text(ver, 1, 64) || ExternalKey::try_from(ver.clone()).is_err() {
                return false;
            }
        }
    }
    if let Some(ref loaders) = choice.context.loaders
        && (loaders.len() > 16 || loaders.iter().any(|l| !valid_loader(l)))
    {
        return false;
    }
    true
}

fn safe_text(value: &str, min: usize, max: usize) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && value.len() >= min
        && value.len() <= max
        && !value.chars().any(char::is_control)
}

fn valid_external_key(key: &ExternalKey) -> bool {
    let s = key.as_str();
    !s.is_empty() && s.len() <= MAX_KEY_TEXT && !s.chars().any(char::is_control)
}

fn valid_source_id(id: &SourceId) -> bool {
    match id {
        SourceId::Modrinth(k) | SourceId::Local(k) => valid_external_key(k),
        SourceId::Curseforge(_) => true,
    }
}

fn valid_artifact(artifact: &DraftArtifactRef) -> bool {
    match artifact {
        DraftArtifactRef::Version(v) => valid_source_id(&v.0),
        DraftArtifactRef::File(f) => {
            valid_source_id(&f.version.0) && valid_external_key(&f.external_file)
        }
    }
}

fn valid_loader(loader: &Loader) -> bool {
    match loader {
        Loader::Other(text) => safe_text(text, 1, 64),
        _ => true,
    }
}

fn valid_content_kind(kind: &ContentKind) -> bool {
    match kind {
        ContentKind::Other(text) => safe_text(text, 1, 64),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_confirmations_and_forbidden_provider_metadata_on_input() {
        let with_confirmations = json!({
            "draft_revision": Uuid::new_v4(),
            "game_version": "1.21.1",
            "loader": "fabric",
            "confirmations": [{"revision": Uuid::new_v4()}]
        });
        assert!(serde_json::from_value::<SaveDraftInput>(with_confirmations).is_err());

        let with_provider_meta = json!({
            "draft_revision": Uuid::new_v4(),
            "game_version": "1.21.1",
            "loader": "fabric",
            "selections": [{
                "project": {"source": "curseforge", "id": 123},
                "version": {"source": "curseforge", "id": 456},
                "source_metadata": {"description": "forbidden"}
            }]
        });
        assert!(serde_json::from_value::<SaveDraftInput>(with_provider_meta).is_err());
    }

    #[test]
    fn stored_draft_detects_unsupported_version_corruption_and_revision_change() {
        let profile_id = ProfileId::generate();
        let old_rev = Uuid::new_v4();
        let new_rev = Uuid::new_v4();
        let draft_rev = Uuid::new_v4();
        let payload = serde_json::to_string(&DraftPayload {
            schema_version: 1,
            game_version: "1.21.1".into(),
            loader: Loader::Fabric,
            loader_version: Some("0.16.4".into()),
            java_version: None,
            side: Some(DraftSide::Client),
            datapack_world: None,
            selections: vec![],
            policy: DraftPolicy::default(),
            relationship_choices: vec![],
            pins: vec![],
            removals: vec![],
        })
        .unwrap();

        let loaded = parse_stored_draft(
            1,
            Some(&profile_id.as_hyphenated()),
            Some(&old_rev.hyphenated().to_string()),
            &draft_rev.hyphenated().to_string(),
            &payload,
            "2026-12-10T10:00:00Z".into(),
            DraftScope::Profile(profile_id),
            Some(new_rev),
        );
        match loaded {
            DraftLoadOutcome::Loaded(item) => {
                assert!(item.profile_revision_changed);
                assert_eq!(item.current_profile_revision, Some(new_rev));
                assert!(item.recalculation_required);
            }
            other => panic!("expected Loaded, got {other:?}"),
        }

        // Unsupported version
        let future = parse_stored_draft(
            99,
            Some(&profile_id.as_hyphenated()),
            Some(&old_rev.hyphenated().to_string()),
            &draft_rev.hyphenated().to_string(),
            r#"{"schema_version":99,"future":true}"#,
            "2026-12-10T10:00:00Z".into(),
            DraftScope::Profile(profile_id),
            Some(new_rev),
        );
        assert_eq!(
            future,
            DraftLoadOutcome::UnsupportedVersion { schema_version: 99 }
        );

        // Corrupted JSON
        let corrupt = parse_stored_draft(
            1,
            Some(&profile_id.as_hyphenated()),
            Some(&old_rev.hyphenated().to_string()),
            &draft_rev.hyphenated().to_string(),
            r#"{"schema_version":1,"unknown_secret":"leak"}"#,
            "2026-12-10T10:00:00Z".into(),
            DraftScope::Profile(profile_id),
            Some(new_rev),
        );
        assert_eq!(
            corrupt,
            DraftLoadOutcome::Corrupted {
                reason: DraftCorruptionReason::SchemaMismatch
            }
        );
    }
}
