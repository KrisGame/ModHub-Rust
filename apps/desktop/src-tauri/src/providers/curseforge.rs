use std::{num::NonZeroU32, time::Duration};

use reqwest::{
    Url,
    header::{HeaderMap, HeaderValue},
};
use serde::de::DeserializeOwned;

use super::*;

mod dto;
pub(crate) use dto::site_url;

pub(super) use dto::ProjectFilePolicy;
#[cfg(test)]
mod tests;

const API: &str = "https://api.curseforge.com/v1";
const GAME: &str = "432";
pub const FINGERPRINT_ALGORITHM: &str = "curseforge_murmur2";
const SEARCH_WINDOW: u32 = 10_000;
const MAX_PAGE: NonZeroU32 = NonZeroU32::new(50).unwrap();
const PAGE: Pagination = Pagination::Offset {
    max_offset: None,
    max_limit: MAX_PAGE,
};

pub struct CurseForgeProvider {
    http: http::Transport,
    capabilities: Capabilities,
}

impl CurseForgeProvider {
    pub fn from_env() -> Result<Self, SourceError> {
        let key = std::env::var("CURSEFORGE_API_KEY").map_err(|error| match error {
            std::env::VarError::NotPresent => SourceError::Disabled,
            std::env::VarError::NotUnicode(_) => SourceError::Unauthorized,
        })?;
        Self::with_key(
            Url::parse(API).expect("constant CurseForge API URL"),
            Duration::from_secs(8),
            &key,
        )
    }

    pub(super) fn with_key(base: Url, timeout: Duration, key: &str) -> Result<Self, SourceError> {
        if key.is_empty() || key.bytes().all(|byte| byte.is_ascii_whitespace()) {
            return Err(SourceError::Disabled);
        }
        if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(SourceError::Unauthorized);
        }
        let mut secret = HeaderValue::from_str(key).map_err(|_| SourceError::Unauthorized)?;
        secret.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", secret);
        Ok(Self {
            http: http::Transport::with_headers(base, timeout, headers)?,
            capabilities: Capabilities {
                operations: vec![
                    Operation::Search,
                    Operation::Project,
                    Operation::Versions,
                    Operation::Files,
                    Operation::Categories,
                    Operation::Dependencies,
                    Operation::ResolveHash,
                    Operation::DownloadMetadata,
                ],
                content_kinds: vec![
                    ContentKind::Mod,
                    ContentKind::Modpack,
                    ContentKind::ResourcePack,
                    ContentKind::ShaderPack,
                    ContentKind::DataPack,
                    ContentKind::World,
                ],
                search_filters: vec![
                    Filter::ContentKind,
                    Filter::CategoryAny,
                    Filter::GameVersion,
                    Filter::Loader,
                    Filter::ReleaseChannel,
                ],
                search_sorts: vec![
                    Sort::Relevance,
                    Sort::Popularity,
                    Sort::Downloads,
                    Sort::RecentlyUpdated,
                    Sort::Newest,
                    Sort::Title,
                ],
                search_pagination: Pagination::Offset {
                    max_offset: Some(SEARCH_WINDOW - 1),
                    max_limit: MAX_PAGE,
                },
                version_pagination: PAGE,
                dependent_pagination: Pagination::Unpaged,
                distribution: Distribution::PerFile,
            },
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, String)],
        cancel: &CancellationToken,
    ) -> Result<T, SourceError> {
        let response: dto::Response<T> = self.http.get(path, query, cancel).await?;
        Ok(response.data)
    }

    async fn project_dto(
        &self,
        id: NonZeroU32,
        cancel: &CancellationToken,
    ) -> Result<dto::ProjectDto, SourceError> {
        let project: dto::ProjectDto = self.get(&["mods", &id.to_string()], &[], cancel).await?;
        if project.id != id || project.game_id.is_some_and(|game| game != 432) {
            return Err(SourceError::InvalidResponse);
        }
        Ok(project)
    }

    async fn category_dtos(
        &self,
        classes_only: bool,
        cancel: &CancellationToken,
    ) -> Result<Vec<dto::CategoryDto>, SourceError> {
        self.get(
            &["categories"],
            &[
                ("gameId", GAME.into()),
                ("classesOnly", classes_only.to_string()),
            ],
            cancel,
        )
        .await
    }

    async fn file_dto(
        &self,
        id: VersionId,
        cancel: &CancellationToken,
    ) -> Result<dto::FileDto, SourceError> {
        let id = numeric(&id.0)?;
        // The contract carries only the file ID. The official batch lookup
        // accepts it without requiring a project identifier.
        let response: dto::Response<Vec<dto::FileDto>> = self
            .http
            .post_lookup(
                &["mods", "files"],
                serde_json::json!({ "fileIds": [id] }).to_string(),
                cancel,
            )
            .await?;
        match response.data.len() {
            0 => Err(SourceError::NotFound),
            1 if response.data[0].id == id => Ok(response.data.into_iter().next().unwrap()),
            _ => Err(SourceError::InvalidResponse),
        }
    }

    pub async fn minecraft_versions(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<GameVersion>, SourceError> {
        let versions: Vec<dto::MinecraftVersionDto> =
            self.get(&["minecraft", "version"], &[], &cancel).await?;
        versions
            .into_iter()
            .map(|version| dto::key(version.version_string).map(GameVersion))
            .collect()
    }

    pub async fn minecraft_loaders(
        &self,
        version: Option<GameVersion>,
        cancel: CancellationToken,
    ) -> Result<Vec<MinecraftLoaderRelease>, SourceError> {
        let query: Vec<_> = version
            .map(|version| ("version", version.0.as_str().to_owned()))
            .into_iter()
            .collect();
        let loaders: Vec<dto::MinecraftLoaderDto> = self
            .get(&["minecraft", "modloader"], &query, &cancel)
            .await?;
        loaders
            .into_iter()
            .map(dto::MinecraftLoaderDto::normalize)
            .collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct MinecraftLoaderRelease {
    pub name: String,
    pub game_version: GameVersion,
    pub loader: Option<Loader>,
    pub latest: Option<bool>,
    pub recommended: Option<bool>,
}

fn numeric(id: &SourceId) -> Result<NonZeroU32, SourceError> {
    match id {
        SourceId::Curseforge(value) if value.get() <= i32::MAX as u32 => Ok(*value),
        _ => Err(SourceError::InvalidRequest),
    }
}

fn offset(
    page: PageRequest,
    pagination: Pagination,
    operation: Operation,
) -> Result<(u32, NonZeroU32), SourceError> {
    page.validate(pagination, operation)?;
    match page {
        PageRequest::Offset { offset, limit } if offset <= i32::MAX as u32 - limit.get() => {
            Ok((offset, limit))
        }
        _ => Err(SourceError::InvalidRequest),
    }
}

impl ContentProvider for CurseForgeProvider {
    fn project_description(
        &self,
        id: ProjectId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Option<String>> {
        Box::pin(async move {
            let id = numeric(&id.0)?.to_string();
            self.get(&["mods", &id, "description"], &[], &cancel).await
        })
    }

    fn file_changelog(
        &self,
        id: ProjectId,
        version: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Option<String>> {
        Box::pin(async move {
            let id = numeric(&id.0)?.to_string();
            let version = numeric(&version.0)?.to_string();
            self.get(&["mods", &id, "files", &version, "changelog"], &[], &cancel)
                .await
        })
    }

    fn source(&self) -> Source {
        Source::Curseforge
    }
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn search(
        &self,
        request: SearchRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async move {
            request.validate(self.source(), self.capabilities())?;
            if request.locale.is_some() {
                return Err(SourceError::Unsupported(Operation::Search));
            }
            let (index, size) = offset(
                request.page,
                self.capabilities.search_pagination,
                Operation::Search,
            )?;
            if index + size.get() > SEARCH_WINDOW {
                return Err(SourceError::InvalidRequest);
            }
            let mut query = vec![
                ("gameId", GAME.into()),
                ("index", index.to_string()),
                ("pageSize", size.to_string()),
            ];
            if let Some(text) = request.query {
                query.push(("searchFilter", text));
            }
            if let Some(loader) = &request.loader {
                if request.game_version.is_none() {
                    return Err(SourceError::InvalidRequest);
                }
                let id = match loader {
                    Loader::Forge => 1,
                    Loader::Fabric => 4,
                    Loader::Quilt => 5,
                    Loader::NeoForge => 6,
                    Loader::Other(_) => return Err(SourceError::Unsupported(Operation::Search)),
                };
                query.push(("modLoaderType", id.to_string()));
            }
            if let Some(version) = &request.game_version {
                query.push(("gameVersion", version.0.as_str().into()));
            }
            if let Some(CategoryFilter::Any(categories)) = request.categories {
                // The reference documents a list but does not guarantee its
                // Boolean semantics. Only advertise a verified single selection.
                if categories.len() != 1 {
                    return Err(SourceError::Unsupported(Operation::Search));
                }
                let id = numeric(&categories[0].0)?;
                query.push(("categoryId", id.to_string()));
            }
            let sort = match request.sort {
                Sort::Relevance => None,
                Sort::Popularity => Some("2"),
                Sort::Downloads => Some("6"),
                Sort::RecentlyUpdated => Some("3"),
                Sort::Newest => Some("11"),
                Sort::Title => Some("4"),
            };
            if let Some(sort) = sort {
                query.push(("sortField", sort.into()));
                query.push((
                    "sortOrder",
                    if request.sort == Sort::Title {
                        "asc"
                    } else {
                        "desc"
                    }
                    .into(),
                ));
            }
            let mut classes = if request.kind.is_some() {
                self.category_dtos(true, &cancel).await?
            } else {
                Vec::new()
            };
            if let Some(kind) = request.kind {
                let class = classes
                    .iter()
                    .find(|class| {
                        class.is_class == Some(true) && class.kind() == Some(kind.clone())
                    })
                    .ok_or(SourceError::Unsupported(Operation::Search))?;
                query.push(("classId", class.id.to_string()));
            }
            let page: dto::Paged<dto::ProjectDto> =
                self.http.get(&["mods", "search"], &query, &cancel).await?;
            if classes.is_empty() && page.data.iter().any(dto::ProjectDto::needs_class_lookup) {
                classes = self.category_dtos(true, &cancel).await?;
            }
            let mut page = page.normalize(index, size, SEARCH_WINDOW, |project| {
                project.normalize(&classes)
            })?;
            if let Some(channel) = request.release_channel {
                page.items.retain(|project| {
                    dto::matches_release(
                        project,
                        &channel,
                        request.game_version.as_ref(),
                        request.loader.as_ref(),
                    )
                });
                page.total = None;
            }
            Ok(page)
        })
    }

    fn project(&self, id: ProjectId, cancel: CancellationToken) -> ProviderFuture<'_, Project> {
        Box::pin(async move {
            let project = self.project_dto(numeric(&id.0)?, &cancel).await?;
            let classes = if project.needs_class_lookup() {
                self.category_dtos(true, &cancel).await?
            } else {
                Vec::new()
            };
            project.normalize(&classes)
        })
    }

    fn versions(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            let project = numeric(&id.0)?;
            let (index, size) = offset(page, PAGE, Operation::Versions)?;
            let query = [("index", index.to_string()), ("pageSize", size.to_string())];
            let page: dto::Paged<dto::FileDto> = self
                .http
                .get(&["mods", &project.to_string(), "files"], &query, &cancel)
                .await?;
            page.normalize(index, size, i32::MAX as u32, |file| {
                if file.mod_id != project {
                    return Err(SourceError::InvalidResponse);
                }
                file.version()
            })
        })
    }

    fn version_details<'a>(
        &'a self,
        id: VersionId,
        scope: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move {
            let file = self.file_dto(id, &cancel).await?;
            let project_id = file.mod_id;
            if let std::collections::btree_map::Entry::Vacant(entry) =
                scope.curseforge_policies.entry(project_id)
            {
                if let Some(remaining) = &mut scope.policy_budget {
                    if *remaining == 0 {
                        scope.policy_budget_exhausted = true;
                        return Err(SourceError::LocalLimitExceeded);
                    }
                    *remaining -= 1;
                }
                scope.policy_requests += 1;
                entry.insert(
                    self.project_dto(project_id, &cancel)
                        .await
                        .map(|project| project.file_policy()),
                );
            }
            let policy = scope.curseforge_policies[&project_id]
                .as_ref()
                .map_err(Clone::clone)?;
            file.details(policy)
        })
    }

    fn files(&self, id: VersionId, cancel: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move {
            let file = self.file_dto(id, &cancel).await?;
            let project = self.project_dto(file.mod_id, &cancel).await?;
            Ok(vec![file.normalize(&project)?])
        })
    }

    fn dependencies(
        &self,
        id: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        Box::pin(async move { self.file_dto(id, &cancel).await?.dependencies() })
    }

    fn categories(&self, cancel: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        Box::pin(async move {
            let categories = self.category_dtos(false, &cancel).await?;
            categories
                .iter()
                .map(|category| category.normalize(&categories))
                .collect()
        })
    }

    fn resolve_hash(
        &self,
        hash: FileHash,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move {
            if hash.algorithm != HashAlgorithm::Other(FINGERPRINT_ALGORITHM.to_owned()) {
                return Err(SourceError::Unsupported(Operation::ResolveHash));
            }
            let fingerprint: u32 = hash
                .digest
                .as_str()
                .parse()
                .map_err(|_| SourceError::InvalidRequest)?;
            let response: dto::Response<dto::FingerprintMatches> = self
                .http
                .post_lookup(
                    &["fingerprints", GAME],
                    serde_json::json!({"fingerprints": [fingerprint]}).to_string(),
                    &cancel,
                )
                .await?;
            let data = response.data;
            if data.exact_matches.len() > 4 || data.partial_matches.len() > 4 {
                return Err(SourceError::InvalidResponse);
            }
            let candidates = if data.exact_matches.is_empty() {
                data.partial_matches
            } else {
                if !data.exact_fingerprints.contains(&fingerprint)
                    || data
                        .exact_matches
                        .iter()
                        .any(|candidate| candidate.file.fingerprint() != Some(fingerprint))
                {
                    return Err(SourceError::InvalidResponse);
                }
                data.exact_matches
            };
            let mut files = Vec::new();
            for candidate in candidates {
                let id = candidate.file.mod_id;
                let project = self.project_dto(id, &cancel).await?;
                let mut file = candidate.file.normalize(&project)?;
                file.provenance
                    .source_metadata
                    .insert("project_id".into(), serde_json::json!(id));
                files.push(file);
            }
            Ok(files)
        })
    }

    fn dependents(
        &self,
        _: ProjectId,
        _: PageRequest,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Dependents)) })
    }

    fn download_metadata(&self, id: FileId, cancel: CancellationToken) -> ProviderFuture<'_, File> {
        Box::pin(async move {
            if id.external_file.as_str() != numeric(&id.version.0)?.to_string() {
                return Err(SourceError::InvalidRequest);
            }
            self.files(id.version, cancel)
                .await?
                .into_iter()
                .next()
                .ok_or(SourceError::NotFound)
        })
    }
}
