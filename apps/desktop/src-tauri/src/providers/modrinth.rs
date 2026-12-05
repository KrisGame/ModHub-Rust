use std::{num::NonZeroU32, time::Duration};

use reqwest::Url;

use super::*;

mod dto;

#[cfg(test)]
mod tests;

const API: &str = "https://api.modrinth.com/v2";
const PAGE_LIMIT: NonZeroU32 = NonZeroU32::new(100).unwrap();
const ID_LENGTH: usize = 8;

pub struct ModrinthProvider {
    http: http::Transport,
    capabilities: Capabilities,
}

impl ModrinthProvider {
    pub fn new() -> Result<Self, SourceError> {
        Self::with_base(
            Url::parse(API).expect("constant Modrinth API URL"),
            Duration::from_secs(8),
        )
    }

    pub(super) fn with_base(base: Url, timeout: Duration) -> Result<Self, SourceError> {
        Ok(Self {
            http: http::Transport::new(base, timeout)?,
            capabilities: Capabilities {
                operations: vec![
                    Operation::Search,
                    Operation::Project,
                    Operation::Versions,
                    Operation::Files,
                    Operation::Dependencies,
                    Operation::Categories,
                    Operation::ResolveHash,
                    Operation::DownloadMetadata,
                ],
                content_kinds: vec![
                    ContentKind::Mod,
                    ContentKind::Modpack,
                    ContentKind::ResourcePack,
                    ContentKind::ShaderPack,
                    ContentKind::DataPack,
                ],
                search_filters: vec![
                    Filter::ContentKind,
                    Filter::CategoryAny,
                    Filter::CategoryAll,
                    Filter::GameVersion,
                    Filter::Loader,
                    Filter::License,
                    Filter::Environment,
                ],
                search_sorts: vec![
                    Sort::Relevance,
                    Sort::Popularity,
                    Sort::Downloads,
                    Sort::RecentlyUpdated,
                    Sort::Newest,
                ],
                search_pagination: Pagination::Offset {
                    max_offset: None,
                    max_limit: PAGE_LIMIT,
                },
                version_pagination: Pagination::Unpaged,
                dependent_pagination: Pagination::Unpaged,
                distribution: Distribution::PerFile,
            },
        })
    }

    async fn version(
        &self,
        id: &VersionId,
        cancel: &CancellationToken,
    ) -> Result<dto::VersionDto, SourceError> {
        let key = api_id(&id.0)?;
        let response: dto::VersionDto = self.http.get(&["version", key], &[], cancel).await?;
        if response.id != key {
            return Err(SourceError::InvalidResponse);
        }
        Ok(response)
    }
}

fn is_api_id(value: &str) -> bool {
    value.len() == ID_LENGTH && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn api_id(id: &SourceId) -> Result<&str, SourceError> {
    match id {
        SourceId::Modrinth(key) if is_api_id(key.as_str()) => Ok(key.as_str()),
        _ => Err(SourceError::InvalidRequest),
    }
}

fn facet(field: &str, value: &str) -> Result<String, SourceError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._+-".contains(&b))
    {
        return Err(SourceError::InvalidRequest);
    }
    Ok(format!("{field}:{value}"))
}

fn facets(request: &SearchRequest) -> Result<String, SourceError> {
    let mut groups = Vec::new();
    if let Some(kind) = &request.kind {
        groups.push(vec![facet("all_project_types", dto::kind_name(kind))?]);
    }
    if let Some(version) = &request.game_version {
        groups.push(vec![facet("versions", version.0.as_str())?]);
    }
    if let Some(loader) = &request.loader {
        groups.push(vec![facet("categories", dto::loader_name(loader))?]);
    }
    if let Some(license) = &request.license {
        groups.push(vec![facet("license", license.as_str())?]);
    }
    if let Some(environment) = request.environment {
        let side_only = match environment {
            Environment::Client => [
                "client_only",
                "client_only_server_optional",
                "singleplayer_only",
            ],
            Environment::Server => [
                "server_only",
                "server_only_client_optional",
                "dedicated_server_only",
            ],
        };
        groups.push(
            side_only
                .into_iter()
                .chain([
                    "client_and_server",
                    "client_or_server",
                    "client_or_server_prefers_both",
                ])
                .map(|value| format!("environment:{value}"))
                .collect(),
        );
    }
    if let Some(categories) = &request.categories {
        let (any, ids) = match categories {
            CategoryFilter::Any(ids) => (true, ids),
            CategoryFilter::All(ids) => (false, ids),
        };
        let values = ids
            .iter()
            .map(|id| match &id.0 {
                SourceId::Modrinth(key) => facet("categories", key.as_str()),
                _ => Err(SourceError::InvalidRequest),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if any {
            groups.push(values);
        } else {
            groups.extend(values.into_iter().map(|value| vec![value]));
        }
    }
    serde_json::to_string(&groups).map_err(|_| SourceError::InvalidRequest)
}

#[derive(serde::Deserialize)]
struct TeamMember {
    user: TeamUser,
    role: Option<String>,
}

#[derive(serde::Deserialize)]
struct TeamUser {
    username: String,
}

impl ContentProvider for ModrinthProvider {
    fn file_changelog(
        &self,
        id: ProjectId,
        version: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Option<String>> {
        Box::pin(async move {
            let version = self.version(&version, &cancel).await?;
            version.changelog(api_id(&id.0)?)
        })
    }

    fn project_members(
        &self,
        id: ProjectId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<ProjectMember>> {
        Box::pin(async move {
            let id = api_id(&id.0)?;
            let members: Vec<TeamMember> = self
                .http
                .get(&["project", id, "members"], &[], &cancel)
                .await?;
            Ok(members
                .into_iter()
                .map(|member| ProjectMember {
                    name: member.user.username,
                    role: member.role,
                    url: None,
                })
                .collect())
        })
    }

    fn source(&self) -> Source {
        Source::Modrinth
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
            let PageRequest::Offset { offset, limit } = request.page else {
                return Err(SourceError::Unsupported(Operation::Search));
            };
            let index = match request.sort {
                Sort::Relevance => "relevance",
                Sort::Popularity => "follows",
                Sort::Downloads => "downloads",
                Sort::RecentlyUpdated => "updated",
                Sort::Newest => "newest",
                Sort::Title => return Err(SourceError::Unsupported(Operation::Search)),
            };
            let mut query = vec![
                ("offset", offset.to_string()),
                ("limit", limit.to_string()),
                ("index", index.into()),
                ("facets", facets(&request)?),
            ];
            if let Some(query_text) = request.query {
                query.push(("query", query_text));
            }
            let response: dto::SearchDto = self.http.get(&["search"], &query, &cancel).await?;
            response.page(offset, limit)
        })
    }

    fn project(&self, id: ProjectId, cancel: CancellationToken) -> ProviderFuture<'_, Project> {
        Box::pin(async move {
            let key = api_id(&id.0)?;
            let dto: dto::ProjectDto = self.http.get(&["project", key], &[], &cancel).await?;
            let project = dto.normalize()?;
            if project.id != id {
                return Err(SourceError::InvalidResponse);
            }
            Ok(project)
        })
    }

    fn versions(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            page.validate(self.capabilities.version_pagination, Operation::Versions)?;
            let dtos: Vec<dto::VersionDto> = self
                .http
                .get(&["project", api_id(&id.0)?, "version"], &[], &cancel)
                .await?;
            let items = dtos
                .into_iter()
                .map(|dto| {
                    let version = dto.normalize()?;
                    if version.project != id {
                        return Err(SourceError::InvalidResponse);
                    }
                    Ok(version)
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Page {
                total: Some(items.len() as u64),
                items,
                continuation: Continuation::End,
            })
        })
    }

    fn version_details<'a>(
        &'a self,
        id: VersionId,
        _scope: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async move { self.version(&id, &cancel).await?.details() })
    }

    fn files(&self, id: VersionId, cancel: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move { self.version(&id, &cancel).await?.files() })
    }

    fn dependencies(
        &self,
        id: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        Box::pin(async move { self.version(&id, &cancel).await?.dependencies() })
    }

    fn categories(&self, cancel: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        Box::pin(async move {
            let dtos: Vec<dto::CategoryDto> =
                self.http.get(&["tag", "category"], &[], &cancel).await?;
            dtos.into_iter().map(dto::CategoryDto::normalize).collect()
        })
    }

    fn resolve_hash(
        &self,
        hash: FileHash,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>> {
        Box::pin(async move {
            let (algorithm, digits) = match hash.algorithm {
                HashAlgorithm::Sha1 => ("sha1", 40),
                HashAlgorithm::Sha512 => ("sha512", 128),
                _ => return Err(SourceError::Unsupported(Operation::ResolveHash)),
            };
            let digest = hash.digest.as_str();
            if digest.len() != digits || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(SourceError::InvalidRequest);
            }
            let digest = digest.to_ascii_lowercase();
            let response: dto::VersionDto = self
                .http
                .get(
                    &["version_file", &digest],
                    &[("algorithm", algorithm.into())],
                    &cancel,
                )
                .await?;
            let files: Vec<_> = response
                .files()?
                .into_iter()
                .filter(|file| {
                    file.hashes.as_ref().is_some_and(|hashes| {
                        hashes.iter().any(|candidate| {
                            candidate.algorithm == hash.algorithm
                                && candidate.digest.as_str().eq_ignore_ascii_case(&digest)
                        })
                    })
                })
                .collect();
            if files.is_empty() {
                return Err(SourceError::InvalidResponse);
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
            self.files(id.version.clone(), cancel)
                .await?
                .into_iter()
                .find(|file| file.id == id)
                .ok_or(SourceError::NotFound)
        })
    }
}
