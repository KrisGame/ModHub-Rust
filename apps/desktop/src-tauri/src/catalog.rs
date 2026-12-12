use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use modhub::{
    dependencies::{discovery::DiscoveryCatalog, evaluation::ReverseIndex},
    error::{AppError, ErrorCode},
    matching::catalog::{CatalogMatching, LIFETIME, Membership},
    providers::{
        CategoryId, ContentKind, ContentProvider, Continuation, Loader, Page, PageRequest, Project,
        ProjectId, Source, SourceError, SourceId, curseforge::CurseForgeProvider,
        local::LocalProvider, modrinth::ModrinthProvider, with_cancellation,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{Notify, Semaphore, mpsc},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const LIMIT: std::num::NonZeroU32 = std::num::NonZeroU32::new(12).unwrap();
const MAX_PAGES: u8 = 20;
const MAX_KEY_BYTES: usize = 128;

mod filters;
pub(crate) mod project_view;
mod relevance;
use filters::{CatalogSort, Filters};
use relevance::SearchText;

type Provider = Result<Arc<dyn ContentProvider>, SourceError>;
type Deliver = Box<dyn Fn(Event) -> bool + Send + Sync>;

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Event {
    Page(Update),
    Matching {
        request_id: Uuid,
        matches: Vec<Membership>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Query {
    pub request_id: Uuid,
    pub query: String,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub filters: Filters,
}

#[derive(Serialize)]
pub(crate) struct Update {
    request_id: Uuid,
    source: Source,
    page: u8,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Ready {
        projects: Vec<Card>,
        next: PageState,
        #[serde(skip_serializing_if = "Option::is_none")]
        matches: Option<Vec<Membership>>,
    },
    Unavailable,
    Error {
        error: AppError,
    },
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum PageState {
    More,
    End,
    Limited,
    Unknown,
}

#[derive(Serialize)]
pub(crate) struct Card {
    categories: Option<Vec<String>>,
    downloads: Option<u64>,
    id: ProjectId,
    title: String,
    summary: Option<String>,
    author: Option<String>,
    kind: Option<ContentKind>,
    icon_url: Option<String>,
    kinds: Vec<ContentKind>,
    game_versions: Vec<String>,
    loaders: Vec<Loader>,
}

struct Work {
    query: Query,
    text: SearchText,
    cancel: CancellationToken,
    deliver: Deliver,
    pages: HashMap<Source, PageQueue>,
    matching: Mutex<Option<Matching>>,
    relationships: Mutex<Option<RelationSearch>>,
    metadata_deadline: tokio::time::Instant,
}

#[derive(Default)]
struct RelationSearch {
    catalog: DiscoveryCatalog,
    reverse: ReverseIndex,
}

struct Matching {
    engine: CatalogMatching,
    published: Vec<Membership>,
}

struct PageQueue {
    send: mpsc::Sender<u8>,
    receive: Mutex<Option<mpsc::Receiver<u8>>>,
    expected: Mutex<Option<u8>>,
    current: Mutex<u8>,
}

impl PageQueue {
    fn new() -> Self {
        let (send, receive) = mpsc::channel(1);
        Self {
            send,
            receive: Mutex::new(Some(receive)),
            expected: Mutex::new(None),
            current: Mutex::new(1),
        }
    }
}

#[derive(Default)]
struct Queue {
    latest: Option<Arc<Work>>,
    pending: Option<Arc<Work>>,
    closed: bool,
}

#[derive(Default)]
struct Inbox {
    queue: Mutex<Queue>,
    wake: Notify,
}

pub(crate) struct Catalog {
    inbox: Arc<Inbox>,
    providers: [(Source, Provider); 3],
    categories_slot: Semaphore,
    project_views: project_view::ProjectViews,
    closed: CancellationToken,
    worker: tokio::sync::Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
}

impl Catalog {
    pub(crate) fn new(local: Option<LocalProvider>) -> Self {
        Self::with_providers([
            (
                Source::Modrinth,
                ModrinthProvider::new().map(|p| Arc::new(p) as _),
            ),
            (
                Source::Curseforge,
                CurseForgeProvider::from_env().map(|p| Arc::new(p) as _),
            ),
            (
                Source::Local,
                local.map(|p| Arc::new(p) as _).ok_or(SourceError::Disabled),
            ),
        ])
    }

    fn with_providers(providers: [(Source, Provider); 3]) -> Self {
        let inbox = Arc::new(Inbox::default());
        let worker = tauri::async_runtime::spawn(run(inbox.clone(), providers.clone()));
        Self {
            inbox,
            providers,
            categories_slot: Semaphore::new(1),
            project_views: project_view::ProjectViews::new(),
            closed: CancellationToken::new(),
            worker: tokio::sync::Mutex::new(Some(worker)),
        }
    }

    pub(crate) fn start(&self, query: Query, deliver: Deliver) -> Result<(), AppError> {
        let invalid = || AppError::invalid_request("start_catalog_search");
        if query.query.len() > 512
            || query
                .query
                .chars()
                .any(|ch| ch.is_control() && !ch.is_whitespace())
            || query.request_id.get_version() != Some(uuid::Version::Random)
            || query.sources.is_empty()
            || query.sources.len() > 3
            || query.sources.iter().collect::<HashSet<_>>().len() != query.sources.len()
            || !query.filters.valid()
        {
            return Err(invalid());
        }
        let text = SearchText::new(&query.query);
        if text.wire().len() > 512 || (text.wire().is_empty() && !query.filters.has_constraints()) {
            return Err(invalid());
        }
        let mut queue = self.inbox.queue.lock().unwrap();
        if queue.closed {
            return Err(AppError::new(
                ErrorCode::ProviderUnavailable,
                "start_catalog_search",
            ));
        }
        if queue
            .latest
            .as_ref()
            .is_some_and(|work| work.query.request_id == query.request_id)
        {
            return Err(invalid());
        }
        let work = Arc::new(Work {
            relationships: Mutex::new(Some(RelationSearch::default())),
            metadata_deadline: tokio::time::Instant::now() + LIFETIME,
            matching: Mutex::new(
                (query.sources.contains(&Source::Modrinth)
                    && query.sources.contains(&Source::Curseforge)
                    && self
                        .providers
                        .iter()
                        .all(|(source, provider)| *source == Source::Local || provider.is_ok()))
                .then(|| Matching {
                    engine: CatalogMatching::new(
                        u64::try_from(
                            time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000,
                        )
                        .unwrap_or_default(),
                    ),
                    published: Vec::new(),
                }),
            ),
            pages: query
                .sources
                .iter()
                .map(|source| (*source, PageQueue::new()))
                .collect(),
            query,
            text,
            cancel: CancellationToken::new(),
            deliver,
        });
        if let Some(previous) = queue.latest.replace(work.clone()) {
            previous.cancel.cancel();
        }
        queue.pending = Some(work);
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub(crate) fn next(&self, request_id: Uuid, source: Source, page: u8) -> bool {
        let queue = self.inbox.queue.lock().unwrap();
        let Some(work) = queue
            .latest
            .as_ref()
            .filter(|work| work.query.request_id == request_id)
        else {
            return false;
        };
        let Some(slot) = work.pages.get(&source) else {
            return false;
        };
        let mut expected = slot.expected.lock().unwrap();
        if *expected != Some(page) || slot.send.try_send(page).is_err() {
            return false;
        }
        *expected = None;
        true
    }

    pub(crate) async fn categories(&self, source: Source) -> Result<Vec<CategoryOption>, AppError> {
        let _slot = self
            .categories_slot
            .try_acquire()
            .map_err(|_| AppError::from(SourceError::Unavailable))?;
        let Some((_, provider)) = self.providers.iter().find(|(id, _)| *id == source) else {
            unreachable!()
        };
        let provider = provider
            .as_ref()
            .map_err(|error| AppError::from(error.clone()))?;
        let categories = with_cancellation(&self.closed, async {
            tokio::time::timeout(
                Duration::from_secs(30),
                provider.categories(self.closed.child_token()),
            )
            .await
            .map_err(|_| SourceError::Timeout)?
        })
        .await?;
        let mut seen = HashSet::new();
        Ok(categories
            .into_iter()
            .filter(|category| {
                category.id.0.source() == source
                    && bounded_id(&category.id.0)
                    && seen.insert(category.id.clone())
            })
            .take(1024)
            .map(|category| CategoryOption {
                id: category.id,
                name: category.name.chars().take(128).collect(),
            })
            .collect())
    }

    pub(crate) fn cancel(&self, request_id: Uuid) {
        let mut queue = self.inbox.queue.lock().unwrap();
        if queue
            .latest
            .as_ref()
            .is_some_and(|work| work.query.request_id == request_id)
        {
            if let Some(work) = queue.latest.take() {
                work.cancel.cancel();
            }
            queue.pending = None;
        }
    }

    pub(crate) fn preview_providers(&self) -> Vec<Arc<dyn ContentProvider>> {
        self.providers
            .iter()
            .filter_map(|(_, provider)| provider.as_ref().ok().cloned())
            .collect()
    }

    pub(crate) fn preview_memberships(&self) -> Vec<Membership> {
        let latest = {
            let queue = self.inbox.queue.lock().unwrap();
            queue.latest.clone()
        };
        let Some(work) = latest else {
            return Vec::new();
        };
        if work.cancel.is_cancelled() || tokio::time::Instant::now() >= work.metadata_deadline {
            return Vec::new();
        }
        let guard = work.matching.lock().unwrap();
        guard
            .as_ref()
            .map(|matching| matching.published.clone())
            .unwrap_or_default()
    }

    pub(crate) async fn shutdown(&self) {
        self.closed.cancel();
        self.categories_slot.close();
        {
            let mut queue = self.inbox.queue.lock().unwrap();
            queue.closed = true;
            if let Some(work) = queue.latest.take() {
                work.cancel.cancel();
            }
            queue.pending = None;
        }
        self.inbox.wake.notify_one();
        if let Some(worker) = self.worker.lock().await.take() {
            let _ = worker.await;
        }
    }
}

async fn run(inbox: Arc<Inbox>, providers: [(Source, Provider); 3]) {
    loop {
        let pending = {
            let mut queue = inbox.queue.lock().unwrap();
            if queue.closed {
                return;
            }
            queue.pending.take()
        };
        if let Some(work) = pending {
            search(work, &providers).await;
        } else {
            inbox.wake.notified().await;
        }
    }
}

#[derive(Serialize)]
pub(crate) struct CategoryOption {
    id: CategoryId,
    name: String,
}

async fn search(work: Arc<Work>, providers: &[(Source, Provider); 3]) {
    let mut tasks = JoinSet::new();
    let mut sources = HashMap::new();
    let expiry = work.clone();
    tasks.spawn(async move {
        tokio::time::sleep_until(expiry.metadata_deadline).await;
        expiry.expire_matching();
    });
    for (source, provider) in providers {
        if let Some(slot) = work.pages.get(source) {
            let receive = slot.receive.lock().unwrap().take().unwrap();
            let task = tasks.spawn(search_source(
                work.clone(),
                *source,
                provider.clone(),
                receive,
            ));
            sources.insert(task.id(), *source);
        }
    }
    while let Some(Some(result)) = work
        .cancel
        .run_until_cancelled(tasks.join_next_with_id())
        .await
    {
        if let Err(error) = result
            && let Some(&source) = sources.get(&error.id())
        {
            let page = *work.pages[&source].current.lock().unwrap();
            work.publish(
                source,
                page,
                Outcome::Error {
                    error: SourceError::Unavailable.into(),
                },
            );
        }
    }
    if work.cancel.is_cancelled() {
        tasks.shutdown().await;
    }
}

impl Work {
    fn publish(&self, source: Source, page: u8, outcome: Outcome) {
        self.deliver(Event::Page(Update {
            request_id: self.query.request_id,
            source,
            page,
            outcome,
        }));
    }

    fn ready(
        &self,
        source: Source,
        page: u8,
        projects: Vec<Card>,
        next: PageState,
        observed: &[Project],
    ) {
        // Keep matching changes ordered with the page that introduced the source IDs.
        let mut matching = self.matching.lock().unwrap();
        if self.cancel.is_cancelled() {
            return;
        }
        let fresh = tokio::time::Instant::now() < self.metadata_deadline;
        if fresh && let Some(relations) = self.relationships.lock().unwrap().as_mut() {
            for project in observed {
                relations.catalog.observe(project);
            }
        }
        let matches = if !fresh {
            matching
                .take()
                .filter(|state| !state.published.is_empty())
                .map(|_| Vec::new())
        } else {
            matching.as_mut().and_then(|state| {
                let current = state.engine.observe(observed);
                (state.published != current).then(|| {
                    state.published = current;
                    state.published.clone()
                })
            })
        };
        self.publish(
            source,
            page,
            Outcome::Ready {
                projects,
                next,
                matches,
            },
        );
    }

    fn expire_matching(&self) {
        let mut matching = self.matching.lock().unwrap();
        self.relationships.lock().unwrap().take();
        if matching
            .take()
            .is_some_and(|state| !state.published.is_empty())
        {
            self.deliver(Event::Matching {
                request_id: self.query.request_id,
                matches: Vec::new(),
            });
        }
    }

    fn deliver(&self, event: Event) {
        if !self.cancel.is_cancelled() && !(self.deliver)(event) {
            self.cancel.cancel();
        }
    }
}

async fn search_source(
    work: Arc<Work>,
    source: Source,
    provider: Provider,
    mut receive: mpsc::Receiver<u8>,
) {
    let cancel = work.cancel.child_token();
    let (provider, mut request) = match provider {
        Err(SourceError::Disabled) => return work.publish(source, 1, Outcome::Unavailable),
        Err(error) => {
            return work.publish(
                source,
                1,
                Outcome::Error {
                    error: error.into(),
                },
            );
        }
        Ok(provider) => {
            match work
                .query
                .filters
                .request(source, provider.capabilities(), work.text.wire())
            {
                Ok(request) => (provider, request),
                Err(error) => {
                    return work.publish(
                        source,
                        1,
                        Outcome::Error {
                            error: error.into(),
                        },
                    );
                }
            }
        }
    };
    let slot = &work.pages[&source];
    let mut seen = HashSet::new();
    let mut cursors = vec![request.page.clone()];
    let mut number = 1;
    loop {
        *slot.current.lock().unwrap() = number;
        let result = with_cancellation(&cancel, async {
            tokio::time::timeout(
                Duration::from_secs(30),
                provider.search(request.clone(), cancel.child_token()),
            )
            .await
            .map_err(|_| SourceError::Timeout)?
        })
        .await;
        if cancel.is_cancelled() {
            return;
        }
        match result {
            Ok(page) => {
                let (projects, observed, next, cursor) = collect_page(
                    page,
                    source,
                    (work.query.filters.sort(), &work.text),
                    &mut seen,
                    &cursors,
                    number,
                );
                *slot.expected.lock().unwrap() = cursor.as_ref().map(|_| number + 1);
                work.ready(source, number, projects, next, &observed);
                let Some(cursor) = cursor else {
                    return;
                };
                cursors.push(cursor.clone());
                request.page = cursor;
            }
            Err(error) => {
                *slot.expected.lock().unwrap() = Some(number);
                work.publish(
                    source,
                    number,
                    Outcome::Error {
                        error: error.into(),
                    },
                );
            }
        }
        let Some(Some(next)) = cancel.run_until_cancelled(receive.recv()).await else {
            return;
        };
        number = next;
    }
}

fn collect_page(
    page: Page<Project>,
    source: Source,
    (sort, text): (CatalogSort, &SearchText),
    seen: &mut HashSet<ProjectId>,
    cursors: &[PageRequest],
    number: u8,
) -> (Vec<Card>, Vec<Project>, PageState, Option<PageRequest>) {
    let mut in_page = HashSet::new();
    let mut conflicting = HashSet::new();
    let mut items: Vec<_> = page
        .items
        .into_iter()
        .take(LIMIT.get() as usize)
        .filter(|item| {
            if item.id.0.source() != source || !bounded_id(&item.id.0) {
                return false;
            }
            if in_page.insert(item.id.clone()) {
                return true;
            }
            conflicting.insert(item.id.clone());
            false
        })
        .collect();
    if matches!(sort, CatalogSort::Relevance) {
        text.rank(&mut items, source);
    } else {
        items.sort_by_cached_key(|project| sort_key(project, source, sort));
    }
    let cards = items
        .iter()
        .filter(|item| seen.insert(item.id.clone()))
        .map(card_from_project)
        .collect();
    for item in &mut items {
        if conflicting.contains(&item.id) {
            item.provenance.fetched_at_unix_ms = None;
        }
    }
    let (next, cursor) = match page.continuation {
        Continuation::Next { page } if number < MAX_PAGES && !cursors.contains(&page) => {
            (PageState::More, Some(page))
        }
        Continuation::Next { .. } | Continuation::LimitReached => (PageState::Limited, None),
        Continuation::End => (PageState::End, None),
        Continuation::Unknown => (PageState::Unknown, None),
    };
    (cards, items, next, cursor)
}

fn card_from_project(item: &Project) -> Card {
    let fields = &item.provenance.source_metadata;
    let (author, icon) = match item.id.0.source() {
        Source::Modrinth => (
            fields.get("author").and_then(|value| value.as_str()),
            fields.get("icon_url").and_then(|value| value.as_str()),
        ),
        Source::Curseforge => (
            fields
                .get("authors")
                .and_then(|value| value.as_array())
                .and_then(|authors| authors.first())
                .and_then(|author| author["name"].as_str()),
            fields
                .get("logo")
                .and_then(|value| value["thumbnailUrl"].as_str()),
        ),
        Source::Local => (None, None),
    };
    let icon_url = icon.and_then(|raw| catalog_image(raw, item.id.0.source()));
    let kinds: Vec<_> = item
        .kinds
        .iter()
        .flatten()
        .filter(|kind| !matches!(kind, ContentKind::Other(_)))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let (game_versions, loaders) = listing_facets(item);
    Card {
        categories: project_view::listing_categories(item),
        downloads: project_view::listing_downloads(item),
        id: item.id.clone(),
        title: item.title.chars().take(160).collect(),
        summary: item
            .summary
            .as_ref()
            .map(|text| text.chars().take(320).collect()),
        author: author.map(|name| name.trim().chars().take(80).collect()),
        kind: item
            .kinds
            .iter()
            .flatten()
            .find(|kind| !matches!(kind, ContentKind::Other(_)))
            .cloned(),
        kinds,
        game_versions,
        loaders,
        icon_url,
    }
}

fn catalog_image(raw: &str, source: Source) -> Option<String> {
    let hosts: &[_] = match source {
        Source::Modrinth => &["cdn.modrinth.com"],
        Source::Curseforge => &["media.forgecdn.net", "mediafilez.forgecdn.net"],
        Source::Local => return None,
    };
    if raw.len() > 512 {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some_and(|host| hosts.contains(&host))
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.into())
}

fn listing_facets(item: &Project) -> (Vec<String>, Vec<Loader>) {
    use std::collections::BTreeSet;
    let mut versions: BTreeSet<_> = item
        .game_versions
        .iter()
        .flatten()
        .map(|version| version.0.as_str())
        .collect();
    let mut loaders = Vec::new();
    let fields = &item.provenance.source_metadata;
    let file_indexes = ["latestFilesIndexes", "latestEarlyAccessFilesIndexes"]
        .into_iter()
        .filter_map(|field| fields.get(field)?.as_array())
        .flatten();
    for (loader, curseforge_id, name) in [
        (Loader::Fabric, 4, "fabric"),
        (Loader::Forge, 1, "forge"),
        (Loader::NeoForge, 6, "neoforge"),
        (Loader::Quilt, 5, "quilt"),
    ] {
        let found = match item.id.0.source() {
            Source::Modrinth => item.categories.iter().flatten().any(
                |category| matches!(&category.0, SourceId::Modrinth(key) if key.as_str() == name),
            ),
            Source::Curseforge => file_indexes
                .clone()
                .any(|entry| entry["modLoader"].as_u64() == Some(curseforge_id)),
            Source::Local => false,
        };
        if found || item.loaders.iter().flatten().any(|value| *value == loader) {
            loaders.push(loader);
        }
    }
    if item.id.0.source() == Source::Curseforge {
        versions.extend(file_indexes.filter_map(|entry| entry["gameVersion"].as_str()));
    }
    let versions = versions
        .into_iter()
        .filter(|version| {
            !version.is_empty() && version.len() <= 32 && !version.chars().any(char::is_control)
        })
        .take(256)
        .map(str::to_owned)
        .collect();
    (versions, loaders)
}

fn bounded_id(id: &SourceId) -> bool {
    match id {
        SourceId::Modrinth(key) | SourceId::Local(key) => key.as_str().len() <= MAX_KEY_BYTES,
        SourceId::Curseforge(_) => true,
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum TieId {
    Numeric(u32),
    Text(String),
}

fn sort_key(project: &Project, source: Source, sort: CatalogSort) -> (i128, Option<String>, TieId) {
    let fields = &project.provenance.source_metadata;
    let date = |key| {
        fields.get(key).and_then(|value| {
            time::OffsetDateTime::parse(
                value.as_str()?,
                &time::format_description::well_known::Rfc3339,
            )
            .ok()
            .map(|date| -date.unix_timestamp_nanos())
        })
    };
    let count = |key| {
        fields
            .get(key)
            .and_then(|value| value.as_u64())
            .map(i128::from)
    };
    let metric = match (source, sort) {
        (Source::Modrinth, CatalogSort::Popularity) => count("follows").map(|value| -value),
        (Source::Curseforge, CatalogSort::Popularity) => {
            count("gamePopularityRank").filter(|rank| *rank > 0)
        }
        (Source::Modrinth, CatalogSort::Downloads) => count("downloads").map(|value| -value),
        (Source::Curseforge, CatalogSort::Downloads) => count("downloadCount").map(|value| -value),
        (Source::Modrinth, CatalogSort::RecentlyUpdated) => date("date_modified"),
        (Source::Curseforge, CatalogSort::RecentlyUpdated) => date("dateModified"),
        (Source::Modrinth, CatalogSort::Newest) => date("date_created"),
        (Source::Curseforge, CatalogSort::Newest) => date("dateReleased"),
        _ => None,
    };
    let title = matches!(sort, CatalogSort::Title).then(|| project.title.to_lowercase());
    let id = match &project.id.0 {
        SourceId::Curseforge(id) => TieId::Numeric(id.get()),
        SourceId::Modrinth(key) | SourceId::Local(key) => TieId::Text(key.as_str().into()),
    };
    // Known metrics first. The original source order is preserved for relevance.
    (metric.unwrap_or(i128::MAX), title, id)
}
#[cfg(test)]
mod tests;
