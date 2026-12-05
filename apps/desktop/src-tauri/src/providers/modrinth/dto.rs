use std::collections::{BTreeMap, HashSet};

use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::*;

type Metadata = BTreeMap<String, Value>;

fn provenance(source_metadata: Metadata) -> Provenance {
    Provenance {
        api_version: Some("v2".into()),
        fetched_at_unix_ms: u64::try_from(
            OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000,
        )
        .ok(),
        official_url: None,
        source_metadata,
    }
}

fn key(value: String) -> Result<ExternalKey, SourceError> {
    value.try_into().map_err(|_| SourceError::InvalidResponse)
}

fn source_id(value: String) -> Result<SourceId, SourceError> {
    Ok(SourceId::Modrinth(key(value)?))
}

fn entity_id(value: String) -> Result<SourceId, SourceError> {
    if !is_api_id(&value) {
        return Err(SourceError::InvalidResponse);
    }
    source_id(value)
}

fn game_versions(values: Option<Vec<String>>) -> Result<Option<Vec<GameVersion>>, SourceError> {
    values
        .map(|versions| {
            versions
                .into_iter()
                .map(|version| key(version).map(GameVersion))
                .collect()
        })
        .transpose()
}

fn content_kind(value: String) -> ContentKind {
    match value.as_str() {
        "mod" => ContentKind::Mod,
        "modpack" => ContentKind::Modpack,
        "resourcepack" => ContentKind::ResourcePack,
        "shader" => ContentKind::ShaderPack,
        "datapack" => ContentKind::DataPack,
        other => ContentKind::Other(other.into()),
    }
}

pub(super) fn kind_name(kind: &ContentKind) -> &str {
    match kind {
        ContentKind::Mod => "mod",
        ContentKind::Modpack => "modpack",
        ContentKind::ResourcePack => "resourcepack",
        ContentKind::ShaderPack => "shader",
        ContentKind::DataPack => "datapack",
        ContentKind::World => "world",
        ContentKind::Other(value) => value,
    }
}

fn loader(value: String) -> Loader {
    match value.as_str() {
        "fabric" => Loader::Fabric,
        "forge" => Loader::Forge,
        "neoforge" => Loader::NeoForge,
        "quilt" => Loader::Quilt,
        _ => Loader::Other(value),
    }
}

pub(super) fn loader_name(loader: &Loader) -> &str {
    match loader {
        Loader::Fabric => "fabric",
        Loader::Forge => "forge",
        Loader::NeoForge => "neoforge",
        Loader::Quilt => "quilt",
        Loader::Other(value) => value,
    }
}

#[derive(Deserialize)]
pub(super) struct SearchDto {
    hits: Vec<SearchHit>,
    offset: u32,
    limit: NonZeroU32,
    total_hits: u64,
}

#[derive(Deserialize)]
struct SearchHit {
    project_id: String,
    versions: Option<Vec<String>>,
    #[serde(flatten)]
    project: ProjectFields,
}

impl SearchDto {
    pub(super) fn page(self, offset: u32, limit: NonZeroU32) -> Result<Page<Project>, SourceError> {
        if self.offset != offset
            || self.limit > limit
            || self.hits.len() > self.limit.get() as usize
        {
            return Err(SourceError::InvalidResponse);
        }
        let items = self
            .hits
            .into_iter()
            .map(|hit| hit.project.normalize(hit.project_id, hit.versions, None))
            .collect::<Result<Vec<_>, _>>()?;
        let next = u64::from(offset) + items.len() as u64;
        let continuation = if next >= self.total_hits {
            Continuation::End
        } else if items.is_empty() || next > u64::from(u32::MAX) {
            Continuation::LimitReached
        } else {
            Continuation::Next {
                page: PageRequest::Offset {
                    offset: next as u32,
                    limit,
                },
            }
        };
        Ok(Page {
            items,
            total: Some(self.total_hits),
            continuation,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct ProjectDto {
    id: String,
    game_versions: Option<Vec<String>>,
    loaders: Option<Vec<String>>,
    #[serde(flatten)]
    project: ProjectFields,
}

#[derive(Deserialize)]
struct ProjectFields {
    title: String,
    slug: Option<String>,
    description: Option<String>,
    project_type: Option<String>,
    all_project_types: Option<Vec<String>>,
    categories: Option<Vec<String>>,
    #[serde(flatten)]
    metadata: Metadata,
}

impl ProjectDto {
    pub(super) fn normalize(self) -> Result<Project, SourceError> {
        self.project
            .normalize(self.id, self.game_versions, self.loaders)
    }
}

impl ProjectFields {
    fn normalize(
        self,
        id: String,
        versions: Option<Vec<String>>,
        loaders: Option<Vec<String>>,
    ) -> Result<Project, SourceError> {
        let mut metadata = self.metadata;
        // Keep public fields only. Nested gallery/link data stays untrusted.
        metadata.retain(|name, _| {
            matches!(
                name.as_str(),
                "additional_categories"
                    | "display_categories"
                    | "author"
                    | "author_id"
                    | "team"
                    | "organization"
                    | "downloads"
                    | "follows"
                    | "status"
                    | "environment"
                    | "client_side"
                    | "server_side"
                    | "icon_url"
                    | "published"
                    | "updated"
                    | "date_created"
                    | "date_modified"
                    | "latest_version"
                    | "gallery"
                    | "body"
                    | "license"
                    | "versions"
                    | "disclosure_types"
                    | "issues_url"
                    | "source_url"
                    | "wiki_url"
                    | "discord_url"
            )
        });
        let license = metadata
            .get("license")
            .and_then(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("id").and_then(Value::as_str))
            })
            .map(str::to_owned);
        let mut categories = self.categories;
        if let Some(additional) = metadata
            .get("additional_categories")
            .and_then(Value::as_array)
        {
            let categories = categories.get_or_insert_with(Vec::new);
            for value in additional.iter().filter_map(Value::as_str) {
                if !categories.iter().any(|category| category == value) {
                    categories.push(value.into());
                }
            }
        }
        let kinds = self
            .all_project_types
            .or_else(|| self.project_type.clone().map(|value| vec![value]));
        if let Some(primary) = self.project_type {
            metadata.insert("project_type".into(), primary.into());
        }
        Ok(Project {
            id: ProjectId(entity_id(id)?),
            title: self.title,
            slug: self.slug,
            summary: self.description,
            kinds: kinds.map(|values| values.into_iter().map(content_kind).collect()),
            categories: categories
                .map(|values| {
                    values
                        .into_iter()
                        .map(|value| source_id(value).map(CategoryId))
                        .collect()
                })
                .transpose()?,
            game_versions: game_versions(versions)?,
            loaders: loaders.map(|values| values.into_iter().map(loader).collect()),
            license,
            provenance: provenance(metadata),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct VersionDto {
    pub(super) id: String,
    project_id: String,
    name: Option<String>,
    version_number: Option<String>,
    game_versions: Option<Vec<String>>,
    loaders: Option<Vec<String>>,
    version_type: Option<String>,
    date_published: Option<String>,
    files: Option<Vec<FileDto>>,
    dependencies: Option<Vec<DependencyDto>>,
    #[serde(flatten)]
    metadata: Metadata,
}

impl VersionDto {
    pub(super) fn changelog(&self, project: &str) -> Result<Option<String>, SourceError> {
        if self.project_id != project {
            return Err(SourceError::InvalidResponse);
        }
        Ok(self
            .metadata
            .get("changelog")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    pub(super) fn normalize(self) -> Result<Version, SourceError> {
        let mut metadata = self.metadata;
        metadata.retain(|name, _| {
            matches!(
                name.as_str(),
                "author_id"
                    | "changelog"
                    | "featured"
                    | "status"
                    | "requested_status"
                    | "environment"
                    | "downloads"
            )
        });
        let published_at_unix_ms = self
            .date_published
            .as_deref()
            .and_then(|raw| OffsetDateTime::parse(raw, &Rfc3339).ok())
            .and_then(|date| u64::try_from(date.unix_timestamp_nanos() / 1_000_000).ok());
        if let Some(raw) = self.date_published {
            metadata.insert("date_published".into(), raw.into());
        }
        Ok(Version {
            id: VersionId(entity_id(self.id)?),
            project: ProjectId(entity_id(self.project_id)?),
            name: self.name,
            version_number: self.version_number,
            game_versions: game_versions(self.game_versions)?,
            loaders: self
                .loaders
                .map(|values| values.into_iter().map(loader).collect()),
            channel: self.version_type.map(|value| match value.as_str() {
                "release" => ReleaseChannel::Release,
                "beta" => ReleaseChannel::Beta,
                "alpha" => ReleaseChannel::Alpha,
                _ => ReleaseChannel::Other(value),
            }),
            published_at_unix_ms,
            provenance: provenance(metadata),
        })
    }

    pub(super) fn details(mut self) -> Result<VersionDetails, SourceError> {
        let files = self.take_files()?;
        let dependencies = self.take_dependencies()?;
        Ok(VersionDetails {
            version: self.normalize()?,
            files,
            dependencies,
        })
    }

    pub(super) fn files(mut self) -> Result<Vec<File>, SourceError> {
        self.take_files()
    }

    fn take_files(&mut self) -> Result<Vec<File>, SourceError> {
        let version = VersionId(entity_id(self.id.clone())?);
        let project_id = entity_id(self.project_id.clone())?;
        let status = self.metadata.get("status").and_then(Value::as_str);
        let mut names = HashSet::new();
        self.files
            .take()
            .ok_or(SourceError::InvalidResponse)?
            .into_iter()
            .map(|dto| {
                let file = dto.normalize(version.clone(), status, &project_id)?;
                if !names.insert(file.id.clone()) {
                    return Err(SourceError::InvalidResponse);
                }
                Ok(file)
            })
            .collect()
    }

    pub(super) fn dependencies(mut self) -> Result<Vec<Dependency>, SourceError> {
        self.take_dependencies()
    }

    fn take_dependencies(&mut self) -> Result<Vec<Dependency>, SourceError> {
        let origin = VersionId(entity_id(self.id.clone())?);
        self.dependencies
            .take()
            .ok_or(SourceError::InvalidResponse)?
            .into_iter()
            .map(|dto| dto.normalize(origin.clone()))
            .collect()
    }
}

#[derive(Deserialize)]
struct FileDto {
    filename: String,
    size: Option<u64>,
    primary: Option<bool>,
    hashes: Option<BTreeMap<String, String>>,
    url: Option<String>,
    file_type: Option<String>,
}

impl FileDto {
    fn normalize(
        self,
        version: VersionId,
        status: Option<&str>,
        project: &SourceId,
    ) -> Result<File, SourceError> {
        let mut metadata = Metadata::new();
        metadata.insert("project_id".into(), api_id(project)?.into());
        if let Some(kind) = self.file_type {
            metadata.insert("file_type".into(), kind.into());
        }
        if let Some(status) = status {
            metadata.insert("version_status".into(), status.into());
        }
        let url = self
            .url
            .and_then(|value| Url::parse(&value).ok())
            .filter(|url| {
                url.scheme() == "https"
                    && url.host_str() == Some("cdn.modrinth.com")
                    && url.port().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            });
        let download = match (status, url) {
            (Some("draft" | "scheduled"), _) => DownloadAccess::Blocked,
            (None | Some("listed" | "unlisted" | "archived"), Some(url)) => {
                DownloadAccess::Direct { url: url.into() }
            }
            _ => DownloadAccess::Unknown,
        };
        Ok(File {
            id: FileId {
                version,
                external_file: key(self.filename.clone())?,
            },
            filename: self.filename,
            size_bytes: self.size,
            primary: self.primary,
            download,
            hashes: self
                .hashes
                .map(|values| {
                    values
                        .into_iter()
                        .map(|(algorithm, digest)| {
                            Ok(FileHash {
                                algorithm: match algorithm.as_str() {
                                    "sha1" => HashAlgorithm::Sha1,
                                    "sha512" => HashAlgorithm::Sha512,
                                    "md5" => HashAlgorithm::Md5,
                                    _ => HashAlgorithm::Other(algorithm),
                                },
                                digest: key(digest)?,
                            })
                        })
                        .collect()
                })
                .transpose()?,
            provenance: provenance(metadata),
        })
    }
}

#[derive(Deserialize)]
struct DependencyDto {
    project_id: Option<String>,
    version_id: Option<String>,
    file_name: Option<String>,
    dependency_type: String,
}

impl DependencyDto {
    fn normalize(self, origin: VersionId) -> Result<Dependency, SourceError> {
        Ok(Dependency {
            origin,
            origin_file: None,
            filename: self.file_name,
            target_project: self.project_id.map(entity_id).transpose()?.map(ProjectId),
            target_version: self.version_id.map(entity_id).transpose()?.map(VersionId),
            kind: match self.dependency_type.as_str() {
                "required" => DependencyKind::Required,
                "optional" => DependencyKind::Optional,
                "incompatible" => DependencyKind::Incompatible,
                "embedded" => DependencyKind::Embedded,
                _ => DependencyKind::Other(self.dependency_type),
            },
            constraint: None,
            provenance: provenance(Metadata::new()),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct CategoryDto {
    name: String,
    project_type: Option<String>,
    header: Option<String>,
    icon: Option<String>,
}

impl CategoryDto {
    pub(super) fn normalize(self) -> Result<Category, SourceError> {
        let mut metadata = Metadata::new();
        if let Some(header) = self.header {
            metadata.insert("header".into(), header.into());
        }
        if let Some(icon) = self.icon {
            metadata.insert("icon".into(), icon.into());
        }
        Ok(Category {
            id: CategoryId(source_id(self.name.clone())?),
            name: self.name,
            kind: self.project_type.map(content_kind),
            parent: None,
            provenance: provenance(metadata),
        })
    }
}
