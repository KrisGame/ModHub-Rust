use std::{collections::VecDeque, sync::Arc, time::Duration};

use reqwest::{
    Url,
    header::{self, HeaderMap, HeaderValue},
};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Copy)]
pub(super) enum CachePolicy {
    Disabled,
    ModrinthPublic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CacheKey([u8; 32]);

impl CachePolicy {
    pub(super) fn key(
        self,
        url: &Url,
        path: &[&str],
        is_get: bool,
    ) -> Option<(CacheKey, Duration)> {
        if !matches!(self, Self::ModrinthPublic) || !is_get {
            return None;
        }
        let seconds = match path {
            ["search"] => 60,
            ["project", _] => 300,
            ["project", _, "version"] | ["version", _] | ["version_file", _] => 120,
            ["tag", "category"] => 900,
            _ => return None,
        };
        let mut digest = Sha256::new();
        digest.update(b"modrinth:v2:anonymous:GET:application/json\0");
        digest.update(url.as_str().as_bytes());
        Some((
            CacheKey(digest.finalize().into()),
            Duration::from_secs(seconds),
        ))
    }

    pub(super) fn for_headers(self, headers: &HeaderMap) -> Self {
        if headers.is_empty() {
            self
        } else {
            Self::Disabled
        }
    }
}

#[derive(Default)]
pub(super) struct Cache {
    entries: VecDeque<(CacheKey, Entry)>,
    bytes: usize,
    #[cfg(test)]
    pub(super) time_shift: Duration,
}

#[derive(Clone)]
pub(super) struct Entry {
    pub(super) body: Arc<Vec<u8>>,
    headers: HeaderMap,
    fresh_until: Instant,
    retain_until: Instant,
}

impl Cache {
    pub(super) fn now(&self) -> Instant {
        let now = Instant::now();
        #[cfg(test)]
        return now + self.time_shift;
        #[cfg(not(test))]
        now
    }

    pub(super) fn take(&mut self, key: CacheKey, now: Instant) -> Option<Entry> {
        self.entries.retain(|(_, entry)| now < entry.retain_until);
        self.bytes = self.entries.iter().map(|(_, entry)| entry.body.len()).sum();
        let index = self
            .entries
            .iter()
            .position(|(candidate, _)| *candidate == key)?;
        let (_, entry) = self.entries.remove(index)?;
        self.bytes -= entry.body.len();
        Some(entry)
    }

    pub(super) fn put(&mut self, key: CacheKey, entry: Entry) {
        let size = entry.body.len();
        if size > MAX_BYTES {
            return;
        }
        while self.entries.len() >= MAX_ENTRIES || self.bytes + size > MAX_BYTES {
            if let Some((_, oldest)) = self.entries.pop_front() {
                self.bytes -= oldest.body.len();
            }
        }
        self.entries.push_back((key, entry));
        self.bytes += size;
    }

    pub(super) fn get(&mut self, key: CacheKey, now: Instant) -> Option<Entry> {
        let entry = self.take(key, now)?;
        self.put(key, entry.clone());
        Some(entry)
    }
}

impl Entry {
    pub(super) fn is_fresh(&self, now: Instant) -> bool {
        now < self.fresh_until
    }

    pub(super) fn validators(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = self.headers.get(header::ETAG) {
            headers.insert(header::IF_NONE_MATCH, value.clone());
        }
        if let Some(value) = self.headers.get(header::LAST_MODIFIED) {
            headers.insert(header::IF_MODIFIED_SINCE, value.clone());
        }
        headers
    }

    pub(super) fn store(
        body: Vec<u8>,
        headers: HeaderMap,
        ceiling: Duration,
        sent: Instant,
        now: Instant,
    ) -> Option<Self> {
        Self::update(
            Arc::new(body),
            HeaderMap::new(),
            &headers,
            ceiling,
            sent,
            now,
        )
    }

    pub(super) fn revalidate(
        self,
        incoming: &HeaderMap,
        ceiling: Duration,
        sent: Instant,
        now: Instant,
    ) -> Option<Self> {
        Self::update(self.body, self.headers, incoming, ceiling, sent, now)
    }

    fn update(
        body: Arc<Vec<u8>>,
        mut headers: HeaderMap,
        incoming: &HeaderMap,
        ceiling: Duration,
        sent: Instant,
        now: Instant,
    ) -> Option<Self> {
        if incoming.contains_key(header::SET_COOKIE) {
            return None;
        }
        for name in [
            header::CACHE_CONTROL,
            header::VARY,
            header::ETAG,
            header::LAST_MODIFIED,
        ] {
            let values = incoming.get_all(&name);
            if values.iter().next().is_some() {
                headers.remove(&name);
                for value in values {
                    if value.len() > 512 || headers.get_all(&name).iter().count() >= 4 {
                        return None;
                    }
                    headers.append(&name, value.clone());
                }
            }
        }
        if fields(&headers, header::VARY).any(|field| !field.eq_ignore_ascii_case("accept")) {
            return None;
        }
        if headers
            .get_all(header::CACHE_CONTROL)
            .iter()
            .any(|value| value.to_str().is_err())
        {
            return None;
        }
        let mut max_age = None;
        let mut revalidate = false;
        for directive in fields(&headers, header::CACHE_CONTROL) {
            let (name, value) = directive.split_once('=').unwrap_or((directive, ""));
            match name.trim().to_ascii_lowercase().as_str() {
                "private" | "no-store" => return None,
                "no-cache" => revalidate = true,
                "max-age" => {
                    if max_age.is_some() {
                        return None;
                    }
                    max_age = Some(value.trim().trim_matches('"').parse::<u64>().ok()?);
                }
                _ => {}
            }
        }
        let age_value = match incoming.get(header::AGE) {
            Some(value) => value.to_str().ok()?.parse().ok()?,
            None => 0,
        };
        let apparent_age = incoming
            .get(header::DATE)
            .and_then(http_date)
            .map_or(0, |date| {
                (time::OffsetDateTime::now_utc() - date)
                    .whole_seconds()
                    .max(0) as u64
            });
        let age = Duration::from_secs(age_value)
            .saturating_add(now.saturating_duration_since(sent))
            .max(Duration::from_secs(apparent_age));
        let freshness = if revalidate {
            Duration::ZERO
        } else {
            Duration::from_secs(max_age.unwrap_or(0))
                .min(ceiling)
                .saturating_sub(age)
        };
        retain_validators(&mut headers);
        if freshness.is_zero()
            && !headers.contains_key(header::ETAG)
            && !headers.contains_key(header::LAST_MODIFIED)
        {
            return None;
        }
        Some(Self {
            body,
            headers,
            fresh_until: now + freshness,
            retain_until: now + RETENTION,
        })
    }
}

fn fields(headers: &HeaderMap, name: header::HeaderName) -> impl Iterator<Item = &str> {
    headers
        .get_all(name)
        .into_iter()
        .flat_map(|value| value.to_str().unwrap_or("\0").split(','))
        .map(str::trim)
        .filter(|field| !field.is_empty())
}

fn http_date(value: &HeaderValue) -> Option<time::OffsetDateTime> {
    let raw = value.to_str().ok()?.strip_suffix(" GMT")?;
    time::OffsetDateTime::parse(
        &format!("{raw} +0000"),
        &time::format_description::well_known::Rfc2822,
    )
    .ok()
}

fn retain_validators(headers: &mut HeaderMap) {
    if !headers
        .get(header::LAST_MODIFIED)
        .is_some_and(|value| http_date(value).is_some())
    {
        headers.remove(header::LAST_MODIFIED);
    }
    if !headers
        .get(header::ETAG)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let value = value.strip_prefix("W/").unwrap_or(value);
            value.len() >= 2
                && value.starts_with('"')
                && value.ends_with('"')
                && !value[1..value.len() - 1].contains(['"', ','])
        })
    {
        headers.remove(header::ETAG);
    }
}
