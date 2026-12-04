use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use modhub::{
    error::{AppError, ErrorCode},
    providers::{
        CategoryId, ContentKind, ContentProvider, Continuation, Page, PageRequest, Project,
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
mod relevance;
use filters::{CatalogSort, Filters};
use relevance::SearchText;

type Provider = Result<Arc<dyn ContentProvider>, SourceError>;
type Deliver = Box<dyn Fn(Update) -> bool + Send + Sync>;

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
struct Card {
    id: ProjectId,
    title: String,
    summary: Option<String>,
    author: Option<String>,
    kind: Option<ContentKind>,
    icon_url: Option<String>,
}

struct Work {
    query: Query,
    text: SearchText,
    cancel: CancellationToken,
    deliver: Deliver,
    pages: HashMap<Source, PageQueue>,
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
        if let Err(error) = result {
            let source = sources[&error.id()];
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
        if !self.cancel.is_cancelled()
            && !(self.deliver)(Update {
                request_id: self.query.request_id,
                source,
                page,
                outcome,
            })
        {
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
                let (projects, next, cursor) = collect_page(
                    page,
                    source,
                    (work.query.filters.sort(), &work.text),
                    &mut seen,
                    &cursors,
                    number,
                );
                *slot.expected.lock().unwrap() = cursor.as_ref().map(|_| number + 1);
                work.publish(source, number, Outcome::Ready { projects, next });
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
) -> (Vec<Card>, PageState, Option<PageRequest>) {
    let mut items: Vec<_> = page
        .items
        .into_iter()
        .take(LIMIT.get() as usize)
        .filter(|item| {
            item.id.0.source() == source && bounded_id(&item.id.0) && seen.insert(item.id.clone())
        })
        .collect();
    if matches!(sort, CatalogSort::Relevance) {
        text.rank(&mut items, source);
    } else {
        items.sort_by_cached_key(|project| sort_key(project, source, sort));
    }
    let cards = items.into_iter().map(card_from_project).collect();
    let (next, cursor) = match page.continuation {
        Continuation::Next { page } if number < MAX_PAGES && !cursors.contains(&page) => {
            (PageState::More, Some(page))
        }
        Continuation::Next { .. } | Continuation::LimitReached => (PageState::Limited, None),
        Continuation::End => (PageState::End, None),
        Continuation::Unknown => (PageState::Unknown, None),
    };
    (cards, next, cursor)
}

fn card_from_project(item: Project) -> Card {
    let fields = &item.provenance.source_metadata;
    let (author, icon, hosts): (_, _, &[_]) = match item.id.0.source() {
        Source::Modrinth => (
            fields.get("author").and_then(|value| value.as_str()),
            fields.get("icon_url").and_then(|value| value.as_str()),
            &["cdn.modrinth.com"],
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
            &["media.forgecdn.net", "mediafilez.forgecdn.net"],
        ),
        Source::Local => (None, None, &[]),
    };
    let icon_url = icon.filter(|raw| raw.len() <= 512).and_then(|raw| {
        let url = reqwest::Url::parse(raw).ok()?;
        (url.scheme() == "https"
            && url.host_str().is_some_and(|host| hosts.contains(&host))
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none())
        .then(|| url.into())
    });
    Card {
        id: item.id,
        title: item.title.chars().take(160).collect(),
        summary: item.summary.map(|text| text.chars().take(320).collect()),
        author: author.map(|name| name.trim().chars().take(80).collect()),
        kind: item.kinds.and_then(|kinds| {
            kinds
                .into_iter()
                .find(|kind| !matches!(kind, ContentKind::Other(_)))
        }),
        icon_url,
    }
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
