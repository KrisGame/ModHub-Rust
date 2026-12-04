use super::*;
use crate::providers::http_fixture::{reply, server};
use reqwest::header::{self, HeaderValue};
use serde_json::{Value, json};

const PATH: &[&str] = &["project", "Example1"];
const CACHED: &str = "Cache-Control: public, max-age=60\r\n";

fn run(test: impl Future<Output = ()>) {
    tauri::async_runtime::block_on(test);
}

async fn get(transport: &Transport) -> Result<Value, SourceError> {
    transport.get(PATH, &[], &CancellationToken::new()).await
}

#[test]
fn cache_hit_expiry_and_both_validators_use_304() {
    run(async {
        let (base, traffic) = server(
            vec![
                reply(
                    200,
                    "Cache-Control: max-age=60\r\nETag: \"fixture\"\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n",
                    "42",
                ),
                reply(304, CACHED, ""),
            ],
            "v2",
        );
        let transport = Transport::new(base, Duration::from_secs(2)).unwrap();
        assert_eq!(get(&transport).await.unwrap(), json!(42));
        assert_eq!(get(&transport).await.unwrap(), json!(42));
        assert_eq!(traffic.lock().unwrap().len(), 1);
        transport.cache.lock().await.time_shift = Duration::from_secs(61);
        assert_eq!(get(&transport).await.unwrap(), json!(42));
        assert_eq!(get(&transport).await.unwrap(), json!(42));
        let traffic = traffic.lock().unwrap();
        assert_eq!(traffic.len(), 2);
        assert!(traffic[1].contains("if-none-match: \"fixture\""));
        assert!(traffic[1].contains("if-modified-since: Wed, 21 Oct 2015 07:28:00 GMT"));
    });
}

#[test]
fn no_store_private_cookie_and_vary_bypass_reuse() {
    run(async {
        for headers in [
            "Cache-Control: max-age=60, no-store\r\n",
            "Cache-Control: max-age=60\r\nCache-Control: private\r\n",
            "Cache-Control: max-age=60\r\nSet-Cookie: fixture=secret\r\n",
            "Cache-Control: max-age=60\r\nVary: Authorization\r\n",
        ] {
            let (base, traffic) = server(
                vec![reply(200, headers, "1"), reply(200, headers, "2")],
                "v2",
            );
            let transport = Transport::new(base, Duration::from_secs(2)).unwrap();
            assert_eq!(get(&transport).await.unwrap(), json!(1));
            assert_eq!(get(&transport).await.unwrap(), json!(2));
            assert_eq!(traffic.lock().unwrap().len(), 2);
        }
    });
}

#[test]
fn provider_auth_context_and_query_are_isolated() {
    run(async {
        let (base, traffic) = server(
            vec![
                reply(200, CACHED, "1"),
                reply(200, CACHED, "2"),
                reply(200, CACHED, "3"),
                reply(200, CACHED, "4"),
            ],
            "v2",
        );
        let public = Transport::new(base.clone(), Duration::from_secs(2)).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-api-key",
            HeaderValue::from_static("fixture-sensitive-value"),
        );
        let disabled = Transport::with_headers(base, Duration::from_secs(2), headers).unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(get(&public).await.unwrap(), json!(1));
        let second: Value = public
            .get(PATH, &[("locale", "ru".into())], &cancel)
            .await
            .unwrap();
        assert_eq!(second, json!(2));
        assert_eq!(get(&public).await.unwrap(), json!(1));
        assert_eq!(get(&disabled).await.unwrap(), json!(3));
        assert_eq!(get(&disabled).await.unwrap(), json!(4));
        assert_eq!(traffic.lock().unwrap().len(), 4);
    });
}

#[test]
fn concurrent_misses_share_cache_and_cancel_releases_slot() {
    run(async {
        let mut stalled = reply(200, CACHED, "1");
        stalled.3 = Duration::from_millis(100);
        let (base, traffic) = server(vec![stalled, reply(200, CACHED, "2")], "v2");
        let transport = std::sync::Arc::new(Transport::new(base, Duration::from_secs(2)).unwrap());
        let cancel = CancellationToken::new();
        let leader = transport.clone();
        let token = cancel.clone();
        let first = tokio::spawn(async move { leader.get::<Value>(PATH, &[], &token).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while traffic.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        let follower = transport.clone();
        let follower = tokio::spawn(async move { get(&follower).await });
        cancel.cancel();
        assert_eq!(first.await.unwrap().unwrap_err(), SourceError::Cancelled);
        assert_eq!(get(&transport).await.unwrap(), json!(2));
        assert_eq!(follower.await.unwrap().unwrap(), json!(2));
        assert_eq!(traffic.lock().unwrap().len(), 2);
    });
}

#[test]
fn connection_loss_produces_a_typed_error_without_results() {
    run(async {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let base = Url::parse(&format!("http://{addr}/v2")).unwrap();
        let transport = Transport::new(base, Duration::from_secs(2)).unwrap();
        let error = get(&transport).await.unwrap_err();
        assert!(matches!(
            error,
            SourceError::Unavailable | SourceError::Timeout
        ));
        let public = serde_json::to_value(crate::error::AppError::from(error)).unwrap();
        assert_eq!(public["code"], "PROVIDER_UNAVAILABLE");
        assert_eq!(public["retryable"], true);
    });
}

#[test]
fn corrupt_and_expired_entries_never_mask_network_failure() {
    run(async {
        let (base, traffic) = server(
            vec![
                reply(
                    200,
                    "Cache-Control: max-age=1\r\nETag: \"fixture\"\r\n",
                    "42",
                ),
                reply(503, "", ""),
                reply(503, "", ""),
                reply(503, "", ""),
            ],
            "v2",
        );
        let transport = Transport::new(base.clone(), Duration::from_secs(2)).unwrap();
        let mut url = base;
        url.path_segments_mut().unwrap().extend(PATH);
        let (key, ceiling) = transport.policy.key(&url, PATH, true).unwrap();
        {
            let mut cache = transport.cache.lock().await;
            let now = cache.now();
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("max-age=60"),
            );
            cache.put(
                key,
                Entry::store(b"{".to_vec(), headers, ceiling, now, now).unwrap(),
            );
        }
        assert_eq!(get(&transport).await.unwrap(), json!(42));
        transport.cache.lock().await.time_shift = Duration::from_secs(2);
        assert_eq!(get(&transport).await.unwrap_err(), SourceError::Unavailable);
        let traffic = traffic.lock().unwrap();
        assert!((2..=4).contains(&traffic.len()));
        assert!(!traffic[0].contains("if-none-match"));
        assert!(
            traffic[1..]
                .iter()
                .all(|request| request.contains("if-none-match"))
        );
    });
}

#[test]
fn entry_ceiling_and_retention_are_enforced() {
    run(async {
        let base = Url::parse("https://example.invalid/v2").unwrap();
        let policy = CachePolicy::ModrinthPublic;
        let now = Instant::now();
        let mut cache = Cache::default();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("max-age=60"),
        );
        let key = |n: u32| {
            let mut url = base.clone();
            url.query_pairs_mut().append_pair("n", &n.to_string());
            policy.key(&url, PATH, true).unwrap().0
        };
        for n in 0..65 {
            cache.put(
                key(n),
                Entry::store(vec![0], headers.clone(), Duration::from_secs(10), now, now).unwrap(),
            );
        }
        assert!(cache.get(key(0), now).is_none());
        assert!(cache.get(key(64), now).unwrap().is_fresh(now));
        assert!(
            cache
                .get(key(64), now + Duration::from_secs(1801))
                .is_none()
        );
        cache.put(
            key(100),
            Entry::store(
                vec![0; MAX_BYTES + 1],
                headers,
                Duration::from_secs(10),
                now,
                now,
            )
            .unwrap(),
        );
        assert!(cache.get(key(100), now).is_none());
    });
}
