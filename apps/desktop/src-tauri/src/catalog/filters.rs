use modhub::providers::{
    Capabilities, CategoryFilter, CategoryId, ContentKind, Environment, ExternalKey, GameVersion,
    Loader, Operation, PageRequest, Pagination, ReleaseChannel, SearchRequest, Sort, Source,
    SourceError,
};
use serde::Deserialize;

use super::LIMIT;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CatalogSort {
    #[default]
    Relevance,
    Popularity,
    Downloads,
    RecentlyUpdated,
    Newest,
    Title,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Filters {
    kind: Option<ContentKind>,
    game_version: Option<GameVersion>,
    loader: Option<Loader>,
    categories: Option<CategoryFilter>,
    license: Option<ExternalKey>,
    environment: Option<Environment>,
    release_channel: Option<ReleaseChannel>,
    sort: CatalogSort,
}

impl Filters {
    pub(super) fn valid(&self) -> bool {
        let valid_key = |key: &ExternalKey| key.as_str().len() <= 128;
        self.game_version
            .as_ref()
            .is_none_or(|version| valid_key(&version.0))
            && self.license.as_ref().is_none_or(valid_key)
            && !matches!(self.loader, Some(Loader::Other(_)))
            && !matches!(self.kind, Some(ContentKind::Other(_)))
            && !matches!(self.release_channel, Some(ReleaseChannel::Other(_)))
            && self.categories.as_ref().is_none_or(|category| {
                let (CategoryFilter::All(ids) | CategoryFilter::Any(ids)) = category;
                !ids.is_empty()
                    && ids.len() <= 8
                    && ids.iter().enumerate().all(|(index, id)| {
                        use modhub::providers::SourceId;
                        !ids[..index].contains(id)
                            && match &id.0 {
                                SourceId::Modrinth(key) | SourceId::Local(key) => valid_key(key),
                                SourceId::Curseforge(_) => true,
                            }
                    })
            })
    }

    pub(super) fn has_constraints(&self) -> bool {
        self.kind.is_some()
            || self.game_version.is_some()
            || self.loader.is_some()
            || self.categories.is_some()
            || self.license.is_some()
            || self.environment.is_some()
            || self.release_channel.is_some()
    }

    pub(super) fn request(
        &self,
        source: Source,
        capabilities: &Capabilities,
        query: &str,
    ) -> Result<SearchRequest, SourceError> {
        let unsupported = || SourceError::Unsupported(Operation::Search);
        let categories = self
            .categories
            .as_ref()
            .map(|category| {
                let (CategoryFilter::All(ids) | CategoryFilter::Any(ids)) = category;
                let ids: Vec<CategoryId> = ids
                    .iter()
                    .filter(|id| id.0.source() == source)
                    .cloned()
                    .collect();
                if ids.is_empty() || (source == Source::Curseforge && ids.len() != 1) {
                    return Err(unsupported());
                }
                Ok(match category {
                    CategoryFilter::All(_) if source != Source::Curseforge => {
                        CategoryFilter::All(ids)
                    }
                    _ => CategoryFilter::Any(ids),
                })
            })
            .transpose()?;
        if self.loader.is_some()
            && ((source == Source::Curseforge && self.game_version.is_none())
                || self
                    .kind
                    .as_ref()
                    .is_some_and(|kind| !matches!(kind, ContentKind::Mod | ContentKind::Modpack)))
        {
            return Err(unsupported());
        }
        let sort = match self.sort {
            CatalogSort::Relevance => Sort::Relevance,
            CatalogSort::Title if capabilities.search_sorts.contains(&Sort::Title) => Sort::Title,
            CatalogSort::Title => Sort::Relevance,
            CatalogSort::Popularity => Sort::Popularity,
            CatalogSort::Downloads => Sort::Downloads,
            CatalogSort::RecentlyUpdated => Sort::RecentlyUpdated,
            CatalogSort::Newest => Sort::Newest,
        };
        let page = match capabilities.search_pagination {
            Pagination::Offset { max_limit, .. } => PageRequest::Offset {
                offset: 0,
                limit: LIMIT.min(max_limit),
            },
            Pagination::Cursor { max_limit } => PageRequest::Cursor {
                after: None,
                limit: LIMIT.min(max_limit),
            },
            Pagination::Unpaged => PageRequest::Unpaged,
        };
        let request = SearchRequest {
            query: (!query.is_empty()).then(|| query.into()),
            kind: self.kind.clone(),
            categories,
            game_version: self.game_version.clone(),
            loader: self.loader.clone(),
            license: self.license.clone(),
            environment: self.environment,
            release_channel: self.release_channel.clone(),
            sort,
            locale: None,
            page,
        };
        request.validate(source, capabilities)?;
        Ok(request)
    }

    pub(super) fn sort(&self) -> CatalogSort {
        self.sort
    }
}
