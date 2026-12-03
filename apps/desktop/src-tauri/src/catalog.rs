use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use modhub::{
    error::{AppError, ErrorCode},
    providers::{
        ContentProvider, PageRequest, ProjectId, SearchRequest, Sort, Source, SourceError,
        curseforge::CurseForgeProvider, local::LocalProvider, modrinth::ModrinthProvider,
        with_cancellation,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{sync::Notify, task::JoinSet};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const LIMIT: std::num::NonZeroU32 = std::num::NonZeroU32::new(12).unwrap();

type Provider = Result<Arc<dyn ContentProvider>, SourceError>;
type Deliver = Box<dyn Fn(Update) -> bool + Send>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Query {
    pub request_id: Uuid,
    pub query: String,
    pub sources: Vec<Source>,
}

#[derive(Serialize)]
pub(crate) struct Update {
    request_id: Uuid,
    source: Source,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Ready { projects: Vec<Card> },
    Unavailable,
    Error { error: AppError },
}

#[derive(Serialize)]
struct Card {
    id: ProjectId,
    title: String,
    summary: Option<String>,
}

struct Work {
    query: Query,
    cancel: CancellationToken,
    deliver: Deliver,
}

#[derive(Default)]
struct Queue {
    latest: Option<(Uuid, CancellationToken)>,
    pending: Option<Work>,
    closed: bool,
}

#[derive(Default)]
struct Inbox {
    queue: Mutex<Queue>,
    wake: Notify,
}

pub(crate) struct Catalog {
    inbox: Arc<Inbox>,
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
        let worker = tauri::async_runtime::spawn(run(inbox.clone(), providers));
        Self {
            inbox,
            worker: tokio::sync::Mutex::new(Some(worker)),
        }
    }

    pub(crate) fn start(&self, mut query: Query, deliver: Deliver) -> Result<(), AppError> {
        let invalid = || AppError::invalid_request("start_catalog_search");
        if query.query.len() > 512
            || query.query.chars().any(char::is_control)
            || query.request_id.get_version() != Some(uuid::Version::Random)
            || query.sources.is_empty()
            || query.sources.len() > 3
            || query.sources.iter().collect::<HashSet<_>>().len() != query.sources.len()
        {
            return Err(invalid());
        }
        query.query = query.query.split_whitespace().collect::<Vec<_>>().join(" ");
        if query.query.is_empty() {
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
            .is_some_and(|(id, _)| *id == query.request_id)
        {
            return Err(invalid());
        }
        let cancel = CancellationToken::new();
        if let Some((_, previous)) = queue.latest.replace((query.request_id, cancel.clone())) {
            previous.cancel();
        }
        queue.pending = Some(Work {
            query,
            cancel,
            deliver,
        });
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub(crate) fn cancel(&self, request_id: Uuid) {
        let mut queue = self.inbox.queue.lock().unwrap();
        if queue
            .latest
            .as_ref()
            .is_some_and(|(id, _)| *id == request_id)
        {
            if let Some((_, token)) = queue.latest.take() {
                token.cancel();
            }
            queue.pending = None;
        }
    }

    pub(crate) async fn shutdown(&self) {
        {
            let mut queue = self.inbox.queue.lock().unwrap();
            queue.closed = true;
            if let Some((_, token)) = queue.latest.take() {
                token.cancel();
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

async fn search(work: Work, providers: &[(Source, Provider); 3]) {
    let mut tasks = JoinSet::new();
    let mut sources = HashMap::new();
    for (source, provider) in providers {
        if !work.query.sources.contains(source) {
            continue;
        }
        let source = *source;
        let provider = provider.clone();
        let query = work.query.query.clone();
        let cancel = work.cancel.child_token();
        let task = tasks.spawn(async move {
            match provider {
                Err(SourceError::Disabled) => Outcome::Unavailable,
                Err(error) => Outcome::Error {
                    error: error.into(),
                },
                Ok(provider) => {
                    let request = SearchRequest {
                        query: Some(query),
                        kind: None,
                        categories: None,
                        game_version: None,
                        loader: None,
                        sort: Sort::Relevance,
                        locale: None,
                        page: PageRequest::Offset {
                            offset: 0,
                            limit: LIMIT,
                        },
                    };
                    let operation = async {
                        tokio::time::timeout(
                            Duration::from_secs(30),
                            provider.search(request, cancel.child_token()),
                        )
                        .await
                        .map_err(|_| SourceError::Timeout)?
                    };
                    match with_cancellation(&cancel, operation).await {
                        Ok(page) => {
                            let mut seen = HashSet::new();
                            let projects = page
                                .items
                                .into_iter()
                                .filter(|item| {
                                    item.id.0.source() == source && seen.insert(item.id.clone())
                                })
                                .take(LIMIT.get() as usize)
                                .map(|item| Card {
                                    id: item.id,
                                    title: item.title.chars().take(160).collect(),
                                    summary: item
                                        .summary
                                        .map(|text| text.chars().take(320).collect()),
                                })
                                .collect();
                            Outcome::Ready { projects }
                        }
                        Err(error) => Outcome::Error {
                            error: error.into(),
                        },
                    }
                }
            }
        });
        sources.insert(task.id(), source);
    }
    while let Some(Some(result)) = work
        .cancel
        .run_until_cancelled(tasks.join_next_with_id())
        .await
    {
        let (id, outcome) = result.unwrap_or_else(|error| {
            (
                error.id(),
                Outcome::Error {
                    error: SourceError::Unavailable.into(),
                },
            )
        });
        if work.cancel.is_cancelled()
            || !(work.deliver)(Update {
                request_id: work.query.request_id,
                source: sources[&id],
                outcome,
            })
        {
            break;
        }
    }
    tasks.shutdown().await;
}

#[cfg(test)]
mod tests;
