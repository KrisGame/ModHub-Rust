use std::{future::Future, num::NonZeroU32, pin::Pin, time::Duration};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, ErrorCode};

pub mod curseforge;
mod http;
mod http_cache;
#[cfg(test)]
mod http_fixture;
pub mod local;
mod model;
pub mod modrinth;
pub use http::retry_after as parse_retry_after;
pub use model::*;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Search,
    Project,
    Versions,
    Files,
    Dependencies,
    Categories,
    ResolveHash,
    Dependents,
    DownloadMetadata,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    ContentKind,
    CategoryAny,
    CategoryAll,
    GameVersion,
    Loader,
    License,
    Environment,
    ReleaseChannel,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Relevance,
    Popularity,
    Downloads,
    RecentlyUpdated,
    Newest,
    Title,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pagination {
    Offset {
        max_offset: Option<u32>,
        max_limit: NonZeroU32,
    },
    Cursor {
        max_limit: NonZeroU32,
    },
    Unpaged,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PageRequest {
    Offset {
        offset: u32,
        limit: NonZeroU32,
    },
    Cursor {
        after: Option<ExternalKey>,
        limit: NonZeroU32,
    },
    Unpaged,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: Option<u64>,
    pub continuation: Continuation,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Continuation {
    Next { page: PageRequest },
    End,
    Unknown,
    LimitReached,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Distribution {
    PerFile,
    ManualOnly,
    LocalOnly,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Capabilities {
    pub operations: Vec<Operation>,
    pub content_kinds: Vec<ContentKind>,
    pub search_filters: Vec<Filter>,
    pub search_sorts: Vec<Sort>,
    pub search_pagination: Pagination,
    pub version_pagination: Pagination,
    pub dependent_pagination: Pagination,
    pub distribution: Distribution,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", content = "ids", rename_all = "snake_case")]
pub enum CategoryFilter {
    Any(Vec<CategoryId>),
    All(Vec<CategoryId>),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SearchRequest {
    pub query: Option<String>,
    pub kind: Option<ContentKind>,
    pub categories: Option<CategoryFilter>,
    pub game_version: Option<GameVersion>,
    pub loader: Option<Loader>,
    #[serde(default)]
    pub license: Option<ExternalKey>,
    #[serde(default)]
    pub environment: Option<Environment>,
    #[serde(default)]
    pub release_channel: Option<ReleaseChannel>,
    pub sort: Sort,
    pub locale: Option<ExternalKey>,
    pub page: PageRequest,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Client,
    Server,
}

impl SearchRequest {
    pub fn validate(&self, source: Source, capabilities: &Capabilities) -> Result<(), SourceError> {
        let category_mode = match &self.categories {
            Some(CategoryFilter::Any(ids)) => Some((Filter::CategoryAny, ids)),
            Some(CategoryFilter::All(ids)) => Some((Filter::CategoryAll, ids)),
            None => None,
        };
        if let Some((_, ids)) = category_mode
            && (ids.is_empty() || ids.iter().any(|id| id.0.source() != source))
        {
            return Err(SourceError::InvalidRequest);
        }
        let filters = [
            self.kind.as_ref().map(|_| Filter::ContentKind),
            category_mode.map(|(mode, _)| mode),
            self.game_version.as_ref().map(|_| Filter::GameVersion),
            self.loader.as_ref().map(|_| Filter::Loader),
            self.license.as_ref().map(|_| Filter::License),
            self.environment.map(|_| Filter::Environment),
            self.release_channel
                .as_ref()
                .map(|_| Filter::ReleaseChannel),
        ];
        if !capabilities.operations.contains(&Operation::Search)
            || !capabilities.search_sorts.contains(&self.sort)
            || self
                .kind
                .as_ref()
                .is_some_and(|kind| !capabilities.content_kinds.contains(kind))
            || filters
                .into_iter()
                .flatten()
                .any(|filter| !capabilities.search_filters.contains(&filter))
        {
            return Err(SourceError::Unsupported(Operation::Search));
        }
        self.page
            .validate(capabilities.search_pagination, Operation::Search)
    }
}

impl PageRequest {
    pub fn validate(
        &self,
        pagination: Pagination,
        operation: Operation,
    ) -> Result<(), SourceError> {
        match (self, pagination) {
            (
                Self::Offset { offset, limit },
                Pagination::Offset {
                    max_offset,
                    max_limit,
                },
            ) => {
                if *limit > max_limit || max_offset.is_some_and(|max| *offset > max) {
                    return Err(SourceError::InvalidRequest);
                }
            }
            (Self::Cursor { limit, .. }, Pagination::Cursor { max_limit }) => {
                if *limit > max_limit {
                    return Err(SourceError::InvalidRequest);
                }
            }
            (Self::Unpaged, Pagination::Unpaged) => {}
            _ => return Err(SourceError::Unsupported(operation)),
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceError {
    InvalidRequest,
    Unsupported(Operation),
    Disabled,
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited { retry_after: Option<Duration> },
    Timeout,
    Unavailable,
    InvalidResponse,
    LocalReadFailed,
    UnsafeArchive,
    LocalLimitExceeded,
    Cancelled,
}

impl From<SourceError> for AppError {
    fn from(error: SourceError) -> Self {
        let code = match error {
            SourceError::InvalidRequest => ErrorCode::InvalidRequest,
            SourceError::Unsupported(_) => ErrorCode::ProviderUnsupported,
            SourceError::Disabled => ErrorCode::ProviderDisabled,
            SourceError::Unauthorized | SourceError::Forbidden => ErrorCode::ProviderAccessDenied,
            SourceError::NotFound => ErrorCode::ProviderNotFound,
            SourceError::RateLimited { .. } => ErrorCode::ProviderRateLimited,
            SourceError::Timeout | SourceError::Unavailable => ErrorCode::ProviderUnavailable,
            SourceError::InvalidResponse => ErrorCode::ProviderInvalidResponse,
            SourceError::LocalReadFailed => ErrorCode::LocalReadFailed,
            SourceError::UnsafeArchive => ErrorCode::UnsafeArchive,
            SourceError::LocalLimitExceeded => ErrorCode::LocalLimitExceeded,
            SourceError::Cancelled => ErrorCode::ProviderCancelled,
        };
        Self::new(code, "content_provider")
    }
}

pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, SourceError>> + Send + 'a>>;

/// Drop cancellation-safe work when the caller cancels. Side-effectful operations
/// must coordinate cleanup explicitly before returning.
pub async fn with_cancellation<T>(
    token: &CancellationToken,
    operation: impl Future<Output = Result<T, SourceError>>,
) -> Result<T, SourceError> {
    token
        .run_until_cancelled(operation)
        .await
        .unwrap_or(Err(SourceError::Cancelled))
}

/// Adapters validate source namespaces and declared capabilities before I/O.
/// Treat cancellation as a distinct result; do not return a partial success.
pub trait ContentProvider: Send + Sync {
    fn project_description(
        &self,
        _id: ProjectId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Option<String>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Project)) })
    }
    fn project_members(
        &self,
        _id: ProjectId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<ProjectMember>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Project)) })
    }
    fn file_changelog(
        &self,
        _id: ProjectId,
        _version: VersionId,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'_, Option<String>> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Files)) })
    }
    fn source(&self) -> Source;
    fn capabilities(&self) -> &Capabilities;
    fn search(
        &self,
        request: SearchRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>>;
    fn project(&self, id: ProjectId, cancel: CancellationToken) -> ProviderFuture<'_, Project>;
    fn versions(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>>;
    /// One source-scoped snapshot of a version and its contents.
    fn version_details<'a>(
        &'a self,
        _id: VersionId,
        _scope: &'a mut VersionReadScope,
        _cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        Box::pin(async { Err(SourceError::Unsupported(Operation::Versions)) })
    }

    fn files(&self, id: VersionId, cancel: CancellationToken) -> ProviderFuture<'_, Vec<File>>;
    fn dependencies(
        &self,
        id: VersionId,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>>;
    fn categories(&self, cancel: CancellationToken) -> ProviderFuture<'_, Vec<Category>>;
    fn resolve_hash(
        &self,
        hash: FileHash,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Vec<File>>;
    fn dependents(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>>;
    fn download_metadata(&self, id: FileId, cancel: CancellationToken) -> ProviderFuture<'_, File>;
}

/// Temporary access policy reads shared by version snapshots in one operation.
#[derive(Default)]
pub struct VersionReadScope {
    curseforge_policies:
        std::collections::BTreeMap<NonZeroU32, Result<curseforge::ProjectFilePolicy, SourceError>>,
    policy_requests: usize,
    policy_budget: Option<usize>,
    policy_budget_exhausted: bool,
}

impl VersionReadScope {
    pub(crate) fn limit_policy_requests(&mut self, remaining: usize) {
        self.policy_budget = Some(remaining);
        self.policy_budget_exhausted = false;
    }

    pub(crate) fn policy_budget_exhausted(&self) -> bool {
        self.policy_budget_exhausted
    }

    pub fn policy_requests(&self) -> usize {
        self.policy_requests
    }
}

pub struct VersionDetails {
    pub version: Version,
    pub files: Vec<File>,
    pub dependencies: Vec<Dependency>,
}

#[derive(Deserialize, serde::Serialize)]
pub struct ProjectMember {
    pub name: String,
    pub role: Option<String>,
    pub url: Option<String>,
}

#[cfg(test)]
mod tests;
