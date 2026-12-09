use std::{collections::BTreeMap, num::NonZeroU32, sync::Arc};

use tokio::time::{Instant, timeout_at};

use super::{Limit, Problem, ResolveLimits, Stats};
use crate::providers::{
    ContentProvider, Continuation, File, FileId, PageRequest, Pagination, ProjectId, Source,
    SourceError, Version, VersionDetails, VersionId, VersionReadScope,
};
use tokio_util::sync::CancellationToken;

const PAGE_SIZE: NonZeroU32 = NonZeroU32::new(50).unwrap();
const MAX_VERSIONS_PER_PROJECT: usize = 2_048;
const MAX_VERSION_ENTRIES: usize = 32_768;
const MAX_FILES_PER_VERSION: usize = 128;
pub(super) const MAX_OBSERVATIONS_PER_NODE: usize = 128;
const MAX_DETAIL_ENTRIES: usize = 32_768;
const MAX_PROVENANCE_TEXT_BYTES: usize = 2_048;

pub(super) struct Metadata<'a> {
    pub providers: &'a BTreeMap<Source, &'a dyn ContentProvider>,
    pub limits: ResolveLimits,
    pub deadline: Instant,
    pub cancel: CancellationToken,
    pub stats: Stats,
    versions: BTreeMap<ProjectId, Result<Arc<[Version]>, Problem>>,
    details: BTreeMap<VersionId, Result<Arc<VersionDetails>, Problem>>,
    version_entries: usize,
    scope: VersionReadScope,
    detail_entries: usize,
    retain_file_provenance: bool,
}

impl<'a> Metadata<'a> {
    pub fn new(
        providers: &'a BTreeMap<Source, &'a dyn ContentProvider>,
        limits: ResolveLimits,
        cancel: CancellationToken,
        retain_file_provenance: bool,
    ) -> Self {
        Self {
            providers,
            limits,
            deadline: Instant::now() + limits.time,
            cancel,
            stats: Stats::default(),
            versions: BTreeMap::new(),
            details: BTreeMap::new(),
            version_entries: 0,
            scope: VersionReadScope::default(),
            detail_entries: 0,
            retain_file_provenance,
        }
    }

    fn provider(&self, source: Source) -> Result<&'a dyn ContentProvider, Problem> {
        self.providers
            .get(&source)
            .copied()
            .ok_or(Problem::Provider(SourceError::Disabled))
    }

    fn begin_request(&mut self) -> Result<(), Problem> {
        if self.stats.requests == self.limits.requests {
            return Err(Problem::Limit(Limit::Requests));
        }
        if Instant::now() >= self.deadline {
            return Err(Problem::Limit(Limit::Time));
        }
        self.stats.requests += 1;
        Ok(())
    }

    pub async fn versions(&mut self, project: &ProjectId) -> Result<Arc<[Version]>, Problem> {
        if let Some(result) = self.versions.get(project) {
            return result.clone();
        }
        let result = self.read_versions(project).await;
        self.versions.insert(project.clone(), result.clone());
        result
    }

    async fn read_versions(&mut self, project: &ProjectId) -> Result<Arc<[Version]>, Problem> {
        let provider = self.provider(project.0.source())?;
        let mut page = match provider.capabilities().version_pagination {
            Pagination::Unpaged => PageRequest::Unpaged,
            Pagination::Offset { max_limit, .. } => PageRequest::Offset {
                offset: 0,
                limit: PAGE_SIZE.min(max_limit),
            },
            Pagination::Cursor { max_limit } => PageRequest::Cursor {
                after: None,
                limit: PAGE_SIZE.min(max_limit),
            },
        };
        let mut seen = Vec::new();
        let mut versions = BTreeMap::<VersionId, Version>::new();
        loop {
            if seen.contains(&page) {
                return Err(Problem::Provider(SourceError::InvalidResponse));
            }
            self.begin_request()?;
            self.stats.version_pages += 1;
            seen.push(page.clone());
            let response = timeout_at(
                self.deadline,
                provider.versions(project.clone(), page, self.cancel.child_token()),
            )
            .await
            .map_err(|_| Problem::Limit(Limit::Time))?
            .map_err(version_error)?;
            if versions.len() + response.items.len() > MAX_VERSIONS_PER_PROJECT
                || self.version_entries + response.items.len() > MAX_VERSION_ENTRIES
            {
                return Err(Problem::Limit(Limit::Payload));
            }
            for mut version in response.items {
                if version.project != *project || version.id.0.source() != project.0.source() {
                    return Err(Problem::AmbiguousIdentity);
                }
                // Provider timestamps and raw metadata do not participate in selection.
                version.provenance = Default::default();
                if let Some(previous) = versions.insert(version.id.clone(), version.clone())
                    && previous != version
                {
                    return Err(Problem::Provider(SourceError::InvalidResponse));
                }
            }
            match response.continuation {
                Continuation::Next { page: next } => page = next,
                Continuation::End => break,
                Continuation::Unknown | Continuation::LimitReached => {
                    return Err(Problem::IncompleteVersionList);
                }
            }
        }
        self.version_entries += versions.len();
        let mut versions: Vec<_> = versions.into_values().collect();
        versions.sort_by(|a, b| {
            b.published_at_unix_ms
                .cmp(&a.published_at_unix_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(versions.into())
    }

    pub async fn details(&mut self, version: &VersionId) -> Result<Arc<VersionDetails>, Problem> {
        if let Some(result) = self.details.get(version) {
            return result.clone();
        }
        let result = self.read_details(version).await;
        self.details.insert(version.clone(), result.clone());
        result
    }

    pub fn cached_version(&self, version: &VersionId) -> Option<&Version> {
        Some(&self.cached_details(version)?.version)
    }

    pub fn cached_file(&self, id: &FileId) -> Option<&File> {
        let files = &self.cached_details(&id.version)?.files;
        let position = files.binary_search_by(|file| file.id.cmp(id)).ok()?;
        files.get(position)
    }

    fn cached_details(&self, version: &VersionId) -> Option<&VersionDetails> {
        self.details.get(version)?.as_ref().ok().map(Arc::as_ref)
    }

    fn validate_details(
        &mut self,
        details: &mut VersionDetails,
        version: &VersionId,
    ) -> Result<(), Problem> {
        if details.version.id != *version
            || details.version.project.0.source() != version.0.source()
        {
            return Err(Problem::AmbiguousIdentity);
        }
        if details.files.len() > MAX_FILES_PER_VERSION
            || details.dependencies.len() > MAX_OBSERVATIONS_PER_NODE
            || self.detail_entries + details.files.len() + details.dependencies.len()
                > MAX_DETAIL_ENTRIES
        {
            return Err(Problem::Limit(Limit::Payload));
        }
        details.files.sort_by(|a, b| a.id.cmp(&b.id));
        if details.files.iter().any(|file| file.id.version != *version)
            || details
                .files
                .windows(2)
                .any(|pair| pair[0].id == pair[1].id)
        {
            return Err(Problem::Provider(SourceError::InvalidResponse));
        }
        self.detail_entries += details.files.len() + details.dependencies.len();
        details.version.provenance = Default::default();
        for file in &mut details.files {
            if self.retain_file_provenance {
                // Preserve normalized origin data without retaining arbitrary
                // provider metadata for every candidate in the operation.
                let origin = &mut file.provenance;
                let reason = origin
                    .source_metadata
                    .remove("download_reason")
                    .filter(|value| {
                        matches!(
                            value.as_str(),
                            Some(
                                "unavailable"
                                    | "distribution_restricted"
                                    | "unknown"
                                    | "untrusted_url"
                                    | "missing_url"
                            )
                        )
                    });
                origin.source_metadata.clear();
                if let Some(reason) = reason {
                    origin
                        .source_metadata
                        .insert("download_reason".into(), reason);
                }
                origin
                    .api_version
                    .take_if(|value| value.len() > MAX_PROVENANCE_TEXT_BYTES);
                origin
                    .official_url
                    .take_if(|value| value.len() > MAX_PROVENANCE_TEXT_BYTES);
            } else {
                file.provenance = Default::default();
            }
        }
        Ok(())
    }

    async fn read_details(&mut self, version: &VersionId) -> Result<Arc<VersionDetails>, Problem> {
        let provider = self.provider(version.0.source())?;
        self.begin_request()?;
        self.stats.version_details += 1;
        let previous = self.scope.policy_requests();
        self.scope
            .limit_policy_requests(self.limits.requests - self.stats.requests);
        let result = timeout_at(
            self.deadline,
            provider.version_details(version.clone(), &mut self.scope, self.cancel.child_token()),
        )
        .await;
        let policy_requests = self.scope.policy_requests() - previous;
        self.stats.policy_requests += policy_requests;
        self.stats.requests += policy_requests;
        if self.scope.policy_budget_exhausted() {
            return Err(Problem::Limit(Limit::Requests));
        }
        let mut details = result
            .map_err(|_| Problem::Limit(Limit::Time))?
            .map_err(version_error)?;
        self.validate_details(&mut details, version)?;
        Ok(Arc::new(details))
    }
}

fn version_error(error: SourceError) -> Problem {
    match error {
        SourceError::NotFound => Problem::MissingVersion,
        error => Problem::Provider(error),
    }
}
