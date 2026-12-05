use std::{collections::BTreeMap, num::NonZeroU32};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Modrinth,
    Curseforge,
    Local,
}

/// Opaque identifier. Preserve case and reject empty, padded and control values.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String")]
pub struct ExternalKey(String);

impl TryFrom<String> for ExternalKey {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
            return Err("invalid external key");
        }
        Ok(Self(value))
    }
}

impl ExternalKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "source", content = "id", rename_all = "snake_case")]
pub enum SourceId {
    Modrinth(ExternalKey),
    Curseforge(NonZeroU32),
    Local(ExternalKey),
}

impl SourceId {
    pub fn source(&self) -> Source {
        match self {
            Self::Modrinth(_) => Source::Modrinth,
            Self::Curseforge(_) => Source::Curseforge,
            Self::Local(_) => Source::Local,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ProjectId(pub SourceId);

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct CategoryId(pub SourceId);

/// CurseForge uses its file ID as the version reference.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct VersionId(pub SourceId);

/// Inherit the source namespace from the version. Use the actual filename when
/// Modrinth supplies no file ID. This key is never a filesystem path.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct FileId {
    pub version: VersionId,
    pub external_file: ExternalKey,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentKind {
    Mod,
    ResourcePack,
    ShaderPack,
    DataPack,
    World,
    Modpack,
    Other(String),
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Loader {
    Fabric,
    Forge,
    NeoForge,
    Quilt,
    Other(String),
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct GameVersion(pub ExternalKey);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    Release,
    Beta,
    Alpha,
    Other(String),
}

/// Public source fields selected by the adapter. Keep raw source vocabulary and
/// IDs here when normalization loses detail. Exclude credentials and private URLs.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Provenance {
    pub api_version: Option<String>,
    pub fetched_at_unix_ms: Option<u64>,
    pub official_url: Option<String>,
    pub source_metadata: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Project {
    pub id: ProjectId,
    pub title: String,
    pub slug: Option<String>,
    pub summary: Option<String>,
    pub kinds: Option<Vec<ContentKind>>,
    pub categories: Option<Vec<CategoryId>>,
    pub game_versions: Option<Vec<GameVersion>>,
    pub loaders: Option<Vec<Loader>>,
    pub license: Option<String>,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Version {
    pub id: VersionId,
    pub project: ProjectId,
    pub name: Option<String>,
    pub version_number: Option<String>,
    pub game_versions: Option<Vec<GameVersion>>,
    pub loaders: Option<Vec<Loader>>,
    pub channel: Option<ReleaseChannel>,
    pub published_at_unix_ms: Option<u64>,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Category {
    pub id: CategoryId,
    pub name: String,
    pub kind: Option<ContentKind>,
    pub parent: Option<CategoryId>,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct FileHash {
    pub algorithm: HashAlgorithm,
    pub digest: ExternalKey,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HashAlgorithm {
    Sha1,
    Sha512,
    Md5,
    Other(String),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "policy", rename_all = "snake_case")]
pub enum DownloadAccess {
    Direct { url: String },
    Manual { official_url: String },
    Blocked,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct File {
    pub id: FileId,
    pub filename: String,
    pub size_bytes: Option<u64>,
    pub hashes: Option<Vec<FileHash>>,
    pub primary: Option<bool>,
    pub download: DownloadAccess,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyKind {
    Required,
    Optional,
    Incompatible,
    Embedded,
    Other(String),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Dependency {
    pub origin: VersionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_file: Option<FileId>,
    pub kind: DependencyKind,
    pub target_project: Option<ProjectId>,
    pub target_version: Option<VersionId>,
    pub filename: Option<String>,
    pub constraint: Option<String>,
    pub provenance: Provenance,
}
