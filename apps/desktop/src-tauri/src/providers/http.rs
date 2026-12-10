use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::{Client, StatusCode, Url, header::HeaderMap};
use serde::de::DeserializeOwned;
use tokio::{
    sync::{Mutex, Semaphore},
    time::Instant,
};

use super::http_cache::{Cache, CachePolicy, Entry};
use super::*;

#[cfg(test)]
mod tests;

const ATTEMPTS: u32 = 3;
const MAX_INLINE_WAIT: Duration = Duration::from_secs(2);
const MAX_BYTES: usize = 8 * 1024 * 1024;
const COOLDOWN: Duration = Duration::from_secs(15);
const DEFAULT_THROTTLE: Duration = Duration::from_secs(60);
const USER_AGENT: &str = concat!(
    "KrisGame/ModHub-Rust/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/KrisGame/ModHub-Rust)"
);

pub(super) struct Transport {
    base: Url,
    client: Client,
    state: Mutex<Limits>,
    request_slot: Semaphore,
    policy: CachePolicy,
    cache: Mutex<Cache>,
}

enum Response {
    Body(Vec<u8>, HeaderMap),
    NotModified(HeaderMap),
}

#[derive(Default)]
struct Limits {
    rate_until: Option<Instant>,
    unavailable_until: Option<Instant>,
    consecutive_failures: u8,
}

impl Transport {
    pub(super) fn new(base: Url, timeout: Duration) -> Result<Self, SourceError> {
        Self::build(base, timeout, HeaderMap::new(), CachePolicy::ModrinthPublic)
    }
    pub(super) fn with_headers(
        base: Url,
        timeout: Duration,
        headers: HeaderMap,
    ) -> Result<Self, SourceError> {
        Self::build(base, timeout, headers, CachePolicy::Disabled)
    }

    fn build(
        base: Url,
        timeout: Duration,
        headers: HeaderMap,
        policy: CachePolicy,
    ) -> Result<Self, SourceError> {
        let policy = policy.for_headers(&headers);
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(3)))
            .https_only(base.scheme() == "https")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy();
        // The socket fixture serves one scripted response per connection.
        #[cfg(test)]
        let client = if base.scheme() == "http" && base.host_str() == Some("127.0.0.1") {
            client.pool_max_idle_per_host(0)
        } else {
            client
        };
        let client = client.build().map_err(|_| SourceError::Unavailable)?;
        Ok(Self {
            base,
            client,
            state: Mutex::default(),
            request_slot: Semaphore::new(1),
            policy,
            cache: Mutex::default(),
        })
    }

    pub(super) async fn get<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, String)],
        cancel: &CancellationToken,
    ) -> Result<T, SourceError> {
        self.request(path, query, None, cancel).await
    }

    pub(super) async fn post_lookup<T: DeserializeOwned>(
        &self,
        path: &[&str],
        body: String,
        cancel: &CancellationToken,
    ) -> Result<T, SourceError> {
        self.request(path, &[], Some(&body), cancel).await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, String)],
        body: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<T, SourceError> {
        with_cancellation(cancel, async {
            let mut url = self.base.clone();
            url.path_segments_mut()
                .map_err(|_| SourceError::InvalidRequest)?
                .extend(path);
            if !query.is_empty() {
                url.query_pairs_mut()
                    .extend_pairs(query.iter().map(|(key, value)| (*key, value.as_str())));
            }
            let key = self.policy.key(&url, path, body.is_none());
            for attempt in 0..ATTEMPTS {
                let result = self.attempt(&url, body, key).await;
                let delay = match &result {
                    Err(SourceError::RateLimited {
                        retry_after: Some(delay),
                    }) => delay.saturating_add(Duration::from_millis(10)),
                    Err(SourceError::Timeout | SourceError::Unavailable) => {
                        let jitter = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .subsec_nanos()
                            % 100;
                        Duration::from_millis((150_u64 << attempt) + u64::from(jitter))
                    }
                    _ => return result,
                };
                if attempt + 1 == ATTEMPTS || delay > MAX_INLINE_WAIT {
                    return result;
                }
                tokio::time::sleep(delay).await;
            }
            unreachable!("at least one HTTP attempt")
        })
        .await
    }

    async fn attempt<T: DeserializeOwned>(
        &self,
        url: &Url,
        body: Option<&str>,
        key: Option<(super::http_cache::CacheKey, Duration)>,
    ) -> Result<T, SourceError> {
        // Serialize requests per adapter so the latest rate-limit header is
        // applied before the next request can consume quota.
        let _slot = self
            .request_slot
            .acquire()
            .await
            .map_err(|_| SourceError::Unavailable)?;
        let mut previous = None;
        if let Some((key, _)) = key {
            let mut cache = self.cache.lock().await;
            let now = cache.now();
            if let Some(entry) = cache.get(key, now) {
                match serde_json::from_slice::<T>(&entry.body) {
                    Ok(value) if entry.is_fresh(now) => {
                        tracing::debug!(provider = "modrinth", cache = "hit");
                        return Ok(value);
                    }
                    Ok(_) => previous = Some(entry),
                    Err(_) => {
                        cache.take(key, now);
                    }
                }
            }
            tracing::debug!(provider = "modrinth", cache = "miss");
        }
        {
            let mut state = self.state.lock().await;
            if let Some(delay) = remaining(state.rate_until) {
                return Err(SourceError::RateLimited {
                    retry_after: Some(delay),
                });
            }
            if remaining(state.unavailable_until).is_some() {
                return Err(SourceError::Unavailable);
            }
            if state.unavailable_until.take().is_some() {
                state.consecutive_failures = 0;
            }
        }
        let validators = previous.as_ref().map(Entry::validators).unwrap_or_default();
        let conditional = !validators.is_empty();
        let sent = self.cache.lock().await.now();
        let result = self.send(url, body, validators.clone()).await;
        let mut state = self.state.lock().await;
        match result {
            Err(SourceError::Timeout | SourceError::Unavailable) => {
                state.consecutive_failures += 1;
                if state.consecutive_failures >= 3 {
                    state.unavailable_until = Some(Instant::now() + COOLDOWN);
                }
            }
            _ => state.consecutive_failures = 0,
        }
        drop(state);
        if let Some((key, _)) = key
            && matches!(
                &result,
                Ok(_)
                    | Err(SourceError::NotFound
                        | SourceError::Forbidden
                        | SourceError::Unauthorized
                        | SourceError::Disabled
                        | SourceError::InvalidResponse)
            )
        {
            let mut cache = self.cache.lock().await;
            let now = cache.now();
            cache.take(key, now);
        }
        match result? {
            Response::Body(bytes, headers) => {
                let value =
                    serde_json::from_slice(&bytes).map_err(|_| SourceError::InvalidResponse)?;
                if let Some((key, ceiling)) = key {
                    let mut cache = self.cache.lock().await;
                    if let Some(entry) = Entry::store(bytes, headers, ceiling, sent, cache.now()) {
                        cache.put(key, entry);
                    }
                }
                Ok(value)
            }
            Response::NotModified(headers) if conditional => {
                if let (Some(expected), Some(actual)) = (
                    validators.get(reqwest::header::IF_NONE_MATCH),
                    headers.get(reqwest::header::ETAG),
                ) && weak_etag(expected) != weak_etag(actual)
                {
                    return Err(SourceError::InvalidResponse);
                }
                let (key, ceiling) = key.ok_or(SourceError::InvalidResponse)?;
                let entry = previous.ok_or(SourceError::InvalidResponse)?;
                let value = serde_json::from_slice(&entry.body)
                    .map_err(|_| SourceError::InvalidResponse)?;
                let mut cache = self.cache.lock().await;
                if let Some(entry) = entry.revalidate(&headers, ceiling, sent, cache.now()) {
                    cache.put(key, entry);
                }
                tracing::debug!(provider = "modrinth", cache = "revalidation");
                Ok(value)
            }
            Response::NotModified(_) => Err(SourceError::InvalidResponse),
        }
    }

    async fn send(
        &self,
        url: &Url,
        body: Option<&str>,
        validators: HeaderMap,
    ) -> Result<Response, SourceError> {
        let request = match body {
            Some(body) => self
                .client
                .post(url.clone())
                .header("content-type", "application/json")
                .body(body.to_owned()),
            None => self.client.get(url.clone()),
        };
        let mut response = request
            .header("accept", "application/json")
            .headers(validators)
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status();
        let headers = response.headers();
        let reset = seconds_header(headers, "x-ratelimit-reset");
        let rate_for = if status == StatusCode::TOO_MANY_REQUESTS
            || seconds_header(headers, "x-ratelimit-remaining") == Some(Duration::ZERO)
        {
            let delay = retry_after(headers)
                .into_iter()
                .chain(reset)
                .max()
                .unwrap_or(DEFAULT_THROTTLE);
            let delay = delay.max(Duration::from_millis(100));
            let now = Instant::now();
            self.state.lock().await.rate_until = now
                .checked_add(delay)
                .or_else(|| now.checked_add(Duration::from_secs(31_536_000)));
            Some(delay)
        } else {
            None
        };
        match status {
            StatusCode::OK => {}
            StatusCode::NOT_MODIFIED => return Ok(Response::NotModified(headers.clone())),
            StatusCode::BAD_REQUEST => return Err(SourceError::InvalidRequest),
            StatusCode::UNAUTHORIZED => return Err(SourceError::Unauthorized),
            StatusCode::FORBIDDEN => return Err(SourceError::Forbidden),
            StatusCode::NOT_FOUND => return Err(SourceError::NotFound),
            StatusCode::GONE => return Err(SourceError::Disabled),
            StatusCode::TOO_MANY_REQUESTS => {
                return Err(SourceError::RateLimited {
                    retry_after: rate_for,
                });
            }
            status if status.is_server_error() => return Err(SourceError::Unavailable),
            _ => return Err(SourceError::InvalidResponse),
        }
        let headers = headers.clone();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() > MAX_BYTES - bytes.len() {
                return Err(SourceError::InvalidResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Response::Body(bytes, headers))
    }
}

fn weak_etag(value: &reqwest::header::HeaderValue) -> &[u8] {
    let value = value.as_bytes();
    value.strip_prefix(b"W/").unwrap_or(value)
}

fn remaining(until: Option<Instant>) -> Option<Duration> {
    until
        .and_then(|until| until.checked_duration_since(Instant::now()))
        .filter(|delay| !delay.is_zero())
}

fn seconds_header(headers: &HeaderMap, name: &str) -> Option<Duration> {
    headers
        .get(name)?
        .to_str()
        .ok()?
        .parse()
        .ok()
        .map(Duration::from_secs)
}

pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    seconds_header(headers, "retry-after").or_else(|| {
        let raw = headers.get("retry-after")?.to_str().ok()?;
        let normalized = raw
            .strip_suffix(" GMT")
            .map(|date| format!("{date} +0000"))?;
        let date = time::OffsetDateTime::parse(
            &normalized,
            &time::format_description::well_known::Rfc2822,
        )
        .ok()?;
        let seconds = (date - time::OffsetDateTime::now_utc()).whole_seconds();
        Some(Duration::from_secs(
            seconds.max(0) as u64 + u64::from(seconds >= 0),
        ))
    })
}

fn transport_error(error: reqwest::Error) -> SourceError {
    if error.is_timeout() {
        SourceError::Timeout
    } else {
        SourceError::Unavailable
    }
}
