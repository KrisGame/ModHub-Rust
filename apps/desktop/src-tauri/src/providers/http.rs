use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::{Client, StatusCode, Url, header::HeaderMap};
use serde::de::DeserializeOwned;
use tokio::{
    sync::{Mutex, Semaphore},
    time::Instant,
};

use super::*;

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
}

#[derive(Default)]
struct Limits {
    rate_until: Option<Instant>,
    unavailable_until: Option<Instant>,
    consecutive_failures: u8,
}

impl Transport {
    pub(super) fn new(base: Url, timeout: Duration) -> Result<Self, SourceError> {
        Self::with_headers(base, timeout, HeaderMap::new())
    }
    pub(super) fn with_headers(
        base: Url,
        timeout: Duration,
        headers: HeaderMap,
    ) -> Result<Self, SourceError> {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(3)))
            .https_only(base.scheme() == "https")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .build()
            .map_err(|_| SourceError::Unavailable)?;
        Ok(Self {
            base,
            client,
            state: Mutex::default(),
            request_slot: Semaphore::new(1),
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
            for attempt in 0..ATTEMPTS {
                let result = self.attempt(&url, query, body).await;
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
        query: &[(&str, String)],
        body: Option<&str>,
    ) -> Result<T, SourceError> {
        // Serialize requests per adapter so the latest rate-limit header is
        // applied before the next request can consume quota.
        let _slot = self
            .request_slot
            .acquire()
            .await
            .map_err(|_| SourceError::Unavailable)?;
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
        let result = self.send(url, query, body).await;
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
        result
    }

    async fn send<T: DeserializeOwned>(
        &self,
        url: &Url,
        query: &[(&str, String)],
        body: Option<&str>,
    ) -> Result<T, SourceError> {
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
            .query(query)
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
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() > MAX_BYTES - bytes.len() {
                return Err(SourceError::InvalidResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| SourceError::InvalidResponse)
    }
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

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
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
