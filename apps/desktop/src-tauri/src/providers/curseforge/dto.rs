use std::collections::BTreeMap;

use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::*;

type Metadata = BTreeMap<String, Value>;

pub(super) fn matches_release(
    project: &Project,
    channel: &ReleaseChannel,
    version: Option<&GameVersion>,
    loader: Option<&Loader>,
) -> bool {
    let release = match channel {
        ReleaseChannel::Release => 1,
        ReleaseChannel::Beta => 2,
        ReleaseChannel::Alpha => 3,
        ReleaseChannel::Other(_) => return false,
    };
    let loader = match loader {
        None => None,
        Some(Loader::Forge) => Some(1),
        Some(Loader::Fabric) => Some(4),
        Some(Loader::Quilt) => Some(5),
        Some(Loader::NeoForge) => Some(6),
        Some(Loader::Other(_)) => return false,
    };
    ["latestFilesIndexes", "latestEarlyAccessFilesIndexes"]
        .into_iter()
        .filter_map(|field| project.provenance.source_metadata.get(field)?.as_array())
        .flatten()
        .any(|entry| {
            entry["releaseType"].as_u64() == Some(release)
                && version
                    .is_none_or(|version| entry["gameVersion"].as_str() == Some(version.0.as_str()))
                && loader.is_none_or(|loader| entry["modLoader"].as_u64() == Some(loader))
        })
}

#[derive(Deserialize)]
pub(super) struct Response<T> {
    pub(super) data: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FingerprintMatches {
    #[serde(default)]
    pub(super) exact_matches: Vec<FingerprintMatch>,
    #[serde(default)]
    pub(super) exact_fingerprints: Vec<u32>,
    #[serde(default)]
    pub(super) partial_matches: Vec<FingerprintMatch>,
}

#[derive(Deserialize)]
pub(super) struct FingerprintMatch {
    pub(super) file: FileDto,
}

#[derive(Deserialize)]
pub(super) struct Paged<T> {
    pub(super) data: Vec<T>,
    pagination: PaginationDto,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PaginationDto {
    index: u32,
    page_size: u32,
    result_count: u32,
    total_count: u64,
}

impl<T> Paged<T> {
    pub(super) fn normalize<U>(
        self,
        index: u32,
        limit: NonZeroU32,
        window: u32,
        convert: impl FnMut(T) -> Result<U, SourceError>,
    ) -> Result<Page<U>, SourceError> {
        let p = self.pagination;
        if p.index != index
            || p.page_size > limit.get()
            || p.result_count > p.page_size
            || p.result_count as usize != self.data.len()
        {
            return Err(SourceError::InvalidResponse);
        }
        let next = index + p.result_count;
        let continuation = if u64::from(next) >= p.total_count {
            Continuation::End
        } else if next >= window {
            Continuation::LimitReached
        } else if next == index {
            Continuation::Unknown
        } else {
            Continuation::Next {
                page: PageRequest::Offset {
                    offset: next,
                    limit: limit.min(NonZeroU32::new(window - next).unwrap()),
                },
            }
        };
        Ok(Page {
            items: self
                .data
                .into_iter()
                .map(convert)
                .collect::<Result<_, _>>()?,
            total: Some(p.total_count),
            continuation,
        })
    }
}

pub(super) fn key(value: String) -> Result<ExternalKey, SourceError> {
    value.try_into().map_err(|_| SourceError::InvalidResponse)
}

fn provenance(metadata: Metadata, official_url: Option<String>) -> Provenance {
    Provenance {
        api_version: Some("v1".into()),
        fetched_at_unix_ms: u64::try_from(
            OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000,
        )
        .ok(),
        official_url,
        source_metadata: metadata,
    }
}

fn select(mut metadata: Metadata, fields: &[&str]) -> Metadata {
    metadata.retain(|name, _| fields.contains(&name.as_str()));
    metadata
}

pub(crate) fn site_url(url: &str) -> Option<String> {
    allowed_url(
        url,
        &["www.curseforge.com", "curseforge.com"],
        "/minecraft/",
    )
}

fn allowed_url(raw: &str, hosts: &[&str], prefix: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some_and(|host| hosts.contains(&host))
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().starts_with(prefix))
    .then(|| url.into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CategoryDto {
    pub(super) id: NonZeroU32,
    pub(super) is_class: Option<bool>,
    name: String,
    slug: Option<String>,
    url: Option<String>,
    class_id: Option<NonZeroU32>,
    parent_category_id: Option<u32>,
    #[serde(flatten)]
    metadata: Metadata,
}

impl CategoryDto {
    pub(super) fn kind(&self) -> Option<ContentKind> {
        Some(match self.slug.as_deref()? {
            "mc-mods" | "mods" => ContentKind::Mod,
            "modpacks" => ContentKind::Modpack,
            "texture-packs" | "resource-packs" => ContentKind::ResourcePack,
            "shaders" => ContentKind::ShaderPack,
            "data-packs" => ContentKind::DataPack,
            "worlds" => ContentKind::World,
            _ => return None,
        })
    }

    pub(super) fn normalize(&self, classes: &[Self]) -> Result<Category, SourceError> {
        let mut metadata = select(
            self.metadata.clone(),
            &["gameId", "iconUrl", "dateModified", "displayIndex"],
        );
        metadata.insert("isClass".into(), serde_json::json!(self.is_class));
        metadata.insert("classId".into(), serde_json::json!(self.class_id));
        metadata.insert("slug".into(), serde_json::json!(self.slug));
        let kind = if self.is_class == Some(true) {
            self.kind()
        } else {
            class_kind(classes, self.class_id)
        };
        Ok(Category {
            id: CategoryId(SourceId::Curseforge(self.id)),
            name: self.name.clone(),
            kind,
            parent: self
                .parent_category_id
                .and_then(NonZeroU32::new)
                .filter(|id| *id != self.id)
                .map(|id| CategoryId(SourceId::Curseforge(id))),
            provenance: provenance(metadata, self.url.as_deref().and_then(site_url)),
        })
    }
}

fn class_kind(classes: &[CategoryDto], class_id: Option<NonZeroU32>) -> Option<ContentKind> {
    classes
        .iter()
        .find(|class| Some(class.id) == class_id && class.is_class == Some(true))
        .and_then(CategoryDto::kind)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProjectDto {
    pub(super) id: NonZeroU32,
    pub(super) game_id: Option<u32>,
    name: String,
    slug: Option<String>,
    summary: Option<String>,
    class_id: Option<NonZeroU32>,
    categories: Option<Vec<CategoryDto>>,
    links: Option<ProjectLinks>,
    is_available: Option<bool>,
    allow_mod_distribution: Option<bool>,
    #[serde(flatten)]
    metadata: Metadata,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectLinks {
    website_url: Option<String>,
    wiki_url: Option<String>,
    issues_url: Option<String>,
    source_url: Option<String>,
}

impl ProjectDto {
    pub(super) fn needs_class_lookup(&self) -> bool {
        self.class_id.is_some() && self.category_kind().is_none()
    }

    fn category_kind(&self) -> Option<ContentKind> {
        class_kind(
            self.categories.as_deref().unwrap_or_default(),
            self.class_id,
        )
    }

    pub(super) fn normalize(self, classes: &[CategoryDto]) -> Result<Project, SourceError> {
        if self.game_id.is_some_and(|id| id != 432) {
            return Err(SourceError::InvalidResponse);
        }
        let official_url = self.official_url();
        let kind = self
            .category_kind()
            .or_else(|| class_kind(classes, self.class_id));
        let mut metadata = select(
            self.metadata,
            &[
                "authors",
                "logo",
                "screenshots",
                "status",
                "primaryCategoryId",
                "downloadCount",
                "gamePopularityRank",
                "thumbsUpCount",
                "dateCreated",
                "dateModified",
                "dateReleased",
                "latestFilesIndexes",
                "latestEarlyAccessFilesIndexes",
            ],
        );
        if let Some(categories) = &self.categories {
            metadata.insert(
                "category_names".into(),
                serde_json::json!(
                    categories
                        .iter()
                        .map(|category| &category.name)
                        .collect::<Vec<_>>()
                ),
            );
        }
        for (name, value) in [
            ("gameId", serde_json::json!(self.game_id)),
            ("classId", serde_json::json!(self.class_id)),
            ("isAvailable", serde_json::json!(self.is_available)),
            (
                "allowModDistribution",
                serde_json::json!(self.allow_mod_distribution),
            ),
        ] {
            metadata.insert(name.into(), value);
        }
        if let Some(links) = self.links {
            for (name, value) in [
                ("wikiUrl", links.wiki_url),
                ("issuesUrl", links.issues_url),
                ("sourceUrl", links.source_url),
            ] {
                if let Some(url) = value.and_then(|raw| {
                    let url = Url::parse(&raw).ok()?;
                    (url.scheme() == "https"
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none())
                    .then(|| url.into())
                }) {
                    metadata.insert(name.into(), Value::String(url));
                }
            }
        }
        Ok(Project {
            id: ProjectId(SourceId::Curseforge(self.id)),
            title: self.name,
            slug: self.slug,
            summary: self.summary,
            kinds: kind.map(|kind| vec![kind]),
            categories: self.categories.map(|categories| {
                categories
                    .into_iter()
                    .map(|category| CategoryId(SourceId::Curseforge(category.id)))
                    .collect()
            }),
            game_versions: None,
            loaders: None,
            license: None,
            provenance: provenance(metadata, official_url),
        })
    }

    pub(super) fn file_policy(&self) -> ProjectFilePolicy {
        ProjectFilePolicy {
            id: self.id,
            official_url: self.official_url(),
            is_available: self.is_available,
            allow_mod_distribution: self.allow_mod_distribution,
        }
    }

    fn official_url(&self) -> Option<String> {
        self.links
            .as_ref()?
            .website_url
            .as_deref()
            .and_then(site_url)
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileDto {
    pub(super) id: NonZeroU32,
    pub(super) mod_id: NonZeroU32,
    file_name: String,
    display_name: Option<String>,
    game_id: Option<u32>,
    file_date: Option<String>,
    release_type: Option<u32>,
    file_length: Option<u64>,
    is_available: Option<bool>,
    hashes: Option<Vec<HashDto>>,
    download_url: Option<String>,
    game_versions: Option<Vec<String>>,
    sortable_game_versions: Option<Vec<SortableGameVersion>>,
    dependencies: Option<Vec<DependencyDto>>,
    #[serde(flatten)]
    metadata: Metadata,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SortableGameVersion {
    game_version: String,
    game_version_name: String,
}

#[derive(Clone, Deserialize)]
struct HashDto {
    value: String,
    algo: u32,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DependencyDto {
    mod_id: NonZeroU32,
    relation_type: u32,
}

pub(crate) struct ProjectFilePolicy {
    id: NonZeroU32,
    official_url: Option<String>,
    is_available: Option<bool>,
    allow_mod_distribution: Option<bool>,
}

impl FileDto {
    pub(super) fn fingerprint(&self) -> Option<u32> {
        self.metadata
            .get("fileFingerprint")?
            .as_u64()?
            .try_into()
            .ok()
    }

    fn validate(&self) -> Result<(), SourceError> {
        if self.game_id.is_some_and(|id| id != 432) {
            return Err(SourceError::InvalidResponse);
        }
        Ok(())
    }

    fn version_id(&self) -> VersionId {
        VersionId(SourceId::Curseforge(self.id))
    }

    pub(super) fn version(self) -> Result<Version, SourceError> {
        self.validate()?;
        let id = self.version_id();
        let mut metadata = select(
            self.metadata,
            &[
                "fileStatus",
                "downloadCount",
                "isServerPack",
                "serverPackFileId",
                "parentProjectFileId",
                "fileFingerprint",
                "modules",
                "exposeAsAlternative",
            ],
        );
        metadata.insert("gameVersions".into(), serde_json::json!(self.game_versions));
        metadata.insert("fileName".into(), self.file_name.into());
        metadata.insert("fileDate".into(), serde_json::json!(self.file_date));
        let mut game_versions = self
            .sortable_game_versions
            .as_ref()
            .map(|versions| {
                versions
                    .iter()
                    .filter(|version| {
                        version
                            .game_version
                            .bytes()
                            .next()
                            .is_some_and(|byte| byte.is_ascii_digit())
                            && version.game_version_name != "Forge"
                            && version.game_version_name != "Fabric"
                            && version.game_version_name != "Quilt"
                            && version.game_version_name != "NeoForge"
                    })
                    .map(|version| key(version.game_version.clone()).map(GameVersion))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        if let Some(values) = &mut game_versions {
            let mut seen = std::collections::HashSet::new();
            values.retain(|version| seen.insert(version.0.clone()));
        }
        let loaders = self
            .game_versions
            .map(|tags| {
                tags.iter()
                    .filter_map(|tag| match tag.as_str() {
                        "Forge" => Some(Loader::Forge),
                        "Fabric" => Some(Loader::Fabric),
                        "Quilt" => Some(Loader::Quilt),
                        "NeoForge" => Some(Loader::NeoForge),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|loaders| !loaders.is_empty());
        let published_at_unix_ms = self
            .file_date
            .as_deref()
            .and_then(|date| OffsetDateTime::parse(date, &Rfc3339).ok())
            .and_then(|date| u64::try_from(date.unix_timestamp_nanos() / 1_000_000).ok());
        Ok(Version {
            id,
            project: ProjectId(SourceId::Curseforge(self.mod_id)),
            name: self.display_name,
            version_number: None,
            game_versions,
            loaders,
            channel: self.release_type.map(|value| match value {
                1 => ReleaseChannel::Release,
                2 => ReleaseChannel::Beta,
                3 => ReleaseChannel::Alpha,
                _ => ReleaseChannel::Other(value.to_string()),
            }),
            published_at_unix_ms,
            provenance: provenance(metadata, None),
        })
    }

    pub(super) fn normalize(self, project: &ProjectDto) -> Result<File, SourceError> {
        self.normalize_with_policy(&project.file_policy())
    }

    fn normalize_with_policy(self, project: &ProjectFilePolicy) -> Result<File, SourceError> {
        self.validate()?;
        if self.mod_id != project.id {
            return Err(SourceError::InvalidResponse);
        }
        let official_url = project.official_url.clone();
        let mut metadata = select(
            self.metadata.clone(),
            &[
                "fileStatus",
                "isServerPack",
                "fileFingerprint",
                "modules",
                "downloadCount",
                "parentProjectFileId",
                "serverPackFileId",
            ],
        );
        let url = self.download_url.as_deref().and_then(|url| {
            allowed_url(
                url,
                &[
                    "edge.forgecdn.net",
                    "mediafilez.forgecdn.net",
                    "media.forgecdn.net",
                ],
                "/files/",
            )
        });
        let reason;
        let download = if self.is_available == Some(false) || project.is_available == Some(false) {
            reason = "unavailable";
            DownloadAccess::Blocked
        } else if project.allow_mod_distribution == Some(false) {
            reason = "distribution_restricted";
            official_url
                .clone()
                .map_or(DownloadAccess::Blocked, |official_url| {
                    DownloadAccess::Manual { official_url }
                })
        } else if self.is_available != Some(true) || project.allow_mod_distribution != Some(true) {
            reason = "unknown";
            official_url.clone().map_or_else(
                || {
                    if url.is_none() {
                        DownloadAccess::Blocked
                    } else {
                        DownloadAccess::Unknown
                    }
                },
                |official_url| DownloadAccess::Manual { official_url },
            )
        } else {
            reason = if url.is_some() {
                "available"
            } else if self.download_url.is_some() {
                "untrusted_url"
            } else {
                "missing_url"
            };
            url.map_or_else(
                || {
                    official_url
                        .clone()
                        .map_or(DownloadAccess::Blocked, |official_url| {
                            DownloadAccess::Manual { official_url }
                        })
                },
                |url| DownloadAccess::Direct { url },
            )
        };
        metadata.insert("download_reason".into(), reason.into());
        metadata.insert(
            "allowModDistribution".into(),
            serde_json::json!(project.allow_mod_distribution),
        );
        metadata.insert("isAvailable".into(), serde_json::json!(self.is_available));
        Ok(File {
            id: self.file_id()?,
            filename: self.file_name,
            size_bytes: self.file_length,
            primary: None,
            hashes: self
                .hashes
                .map(|hashes| {
                    hashes
                        .into_iter()
                        .map(|hash| {
                            Ok(FileHash {
                                algorithm: match hash.algo {
                                    1 => HashAlgorithm::Sha1,
                                    2 => HashAlgorithm::Md5,
                                    code => HashAlgorithm::Other(code.to_string()),
                                },
                                digest: key(hash.value)?,
                            })
                        })
                        .collect()
                })
                .transpose()?,
            download,
            provenance: provenance(metadata, official_url),
        })
    }

    pub(super) fn details(
        mut self,
        project: &ProjectFilePolicy,
    ) -> Result<VersionDetails, SourceError> {
        let dependencies = self.take_dependencies()?;
        Ok(VersionDetails {
            version: self.clone().version()?,
            files: vec![self.normalize_with_policy(project)?],
            dependencies,
        })
    }

    pub(super) fn dependencies(mut self) -> Result<Vec<Dependency>, SourceError> {
        self.take_dependencies()
    }

    fn take_dependencies(&mut self) -> Result<Vec<Dependency>, SourceError> {
        self.validate()?;
        let file = self.file_id()?;
        self.dependencies
            .take()
            .ok_or(SourceError::InvalidResponse)?
            .into_iter()
            .map(|dependency| {
                let kind = match dependency.relation_type {
                    1 => DependencyKind::Embedded,
                    2 => DependencyKind::Optional,
                    3 => DependencyKind::Required,
                    5 => DependencyKind::Incompatible,
                    other => DependencyKind::Other(other.to_string()),
                };
                Ok(Dependency {
                    origin: file.version.clone(),
                    origin_file: Some(file.clone()),
                    kind,
                    target_project: Some(ProjectId(SourceId::Curseforge(dependency.mod_id))),
                    target_version: None,
                    filename: None,
                    constraint: None,
                    provenance: provenance(
                        BTreeMap::from([("relationType".into(), dependency.relation_type.into())]),
                        None,
                    ),
                })
            })
            .collect()
    }

    fn file_id(&self) -> Result<FileId, SourceError> {
        Ok(FileId {
            version: self.version_id(),
            external_file: key(self.id.to_string())?,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MinecraftVersionDto {
    pub(super) version_string: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MinecraftLoaderDto {
    name: String,
    game_version: String,
    #[serde(rename = "type")]
    loader_type: Option<u32>,
    latest: Option<bool>,
    recommended: Option<bool>,
}

impl MinecraftLoaderDto {
    pub(super) fn normalize(self) -> Result<MinecraftLoaderRelease, SourceError> {
        Ok(MinecraftLoaderRelease {
            name: self.name,
            game_version: GameVersion(key(self.game_version)?),
            loader: self.loader_type.map(|code| match code {
                1 => Loader::Forge,
                4 => Loader::Fabric,
                5 => Loader::Quilt,
                6 => Loader::NeoForge,
                other => Loader::Other(other.to_string()),
            }),
            latest: self.latest,
            recommended: self.recommended,
        })
    }
}
