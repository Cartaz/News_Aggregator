//! Real HTTP client against a local server: redirects, candidates, error causes,
//! size limits and the `curl` fallback.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use na_core::error::FeedError;
use na_infra::feed_fetcher::{FeedFetchResult, fetch_and_parse_resolved};
use na_infra::feed_manager::FeedManager;
use na_infra::http::{FeedRequest, HttpClient, ReqwestHttpClient};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const FEED: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Locale</title>
<item><title>Uno</title><link>articolo</link><guid isPermaLink="false">1</guid></item>
</channel></rss>"#;

fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
}

/// Serve every request with `handler(path, all headers)` until the test ends.
fn serve(handler: impl Fn(&str, &str) -> String + Send + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            while reader.read_line(&mut head).is_ok_and(|n| n > 2) {}
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            let _ = reader
                .into_inner()
                .write_all(handler(&path, &head).as_bytes());
        }
    });
    addr
}

async fn fetch(url: &str) -> Result<FeedFetchResult, FeedError> {
    let client = ReqwestHttpClient::new().unwrap();
    fetch_and_parse_resolved(
        &client,
        url,
        "src",
        Some(10),
        "",
        "",
        CancellationToken::new(),
        Timestamp::now(),
    )
    .await
}

#[tokio::test]
async fn relative_links_follow_the_redirected_address() {
    let addr = serve(|path, _| match path {
        "/feed.xml" => response("302 Found", "Location: /nuovo/feed.xml\r\n", ""),
        "/nuovo/feed.xml" => response("200 OK", "", FEED),
        _ => response("404 Not Found", "", ""),
    });
    let result = fetch(&format!("http://{addr}/feed.xml")).await.unwrap();
    assert_eq!(
        result.items[0].link,
        format!("http://{addr}/nuovo/articolo")
    );
}

#[tokio::test]
async fn discovery_resolves_links_against_the_redirected_page() {
    let addr = serve(|path, _| match path {
        "/" => response("302 Found", "Location: /blog/\r\n", ""),
        "/blog/" => response(
            "200 OK",
            "Content-Type: text/html\r\n",
            r#"<html><head><link rel="alternate" type="application/rss+xml" href="rss"></head></html>"#,
        ),
        "/blog/rss" => response("200 OK", "", FEED),
        _ => response("404 Not Found", "", ""),
    });
    let result = fetch(&format!("http://{addr}/")).await.unwrap();
    assert_eq!(result.resolved_url, format!("http://{addr}/blog/rss"));
}

#[tokio::test]
async fn a_broken_candidate_does_not_stop_discovery() {
    let addr = serve(|path, _| match path {
        "/" => response(
            "200 OK",
            "Content-Type: text/html\r\n",
            r#"<html><head>
            <link rel="alternate" type="application/rss+xml" href="/rotto">
            <link rel="alternate" type="application/atom+xml" href="/buono">
            </head></html>"#,
        ),
        "/buono" => response("200 OK", "", FEED),
        _ => response("500 Internal Server Error", "", ""),
    });
    let result = fetch(&format!("http://{addr}/")).await.unwrap();
    assert_eq!(result.title, "Locale");
    // The broken candidate came first and may recover: the other is not definitive.
    assert_eq!(result.resolved_url, format!("http://{addr}/buono"));
    assert!(result.provisional);
}

#[tokio::test]
async fn temporarily_broken_candidates_report_their_own_error() {
    let addr = serve(|path, _| match path {
        "/" => response(
            "200 OK",
            "Content-Type: text/html\r\n",
            r#"<html><head><link rel="alternate" type="application/rss+xml" href="/rotto"></head></html>"#,
        ),
        "/rotto" => response("500 Internal Server Error", "", ""),
        _ => response("404 Not Found", "", ""),
    });
    let err = fetch(&format!("http://{addr}/")).await.unwrap_err();
    assert_eq!(err.status_code(), Some(500));
}

#[tokio::test]
async fn untitled_redirected_feeds_keep_the_requested_name() {
    let addr = serve(|path, _| match path {
        "/feed.xml" => response("302 Found", "Location: /x.xml?token=abc\r\n", ""),
        _ => response("200 OK", "", &FEED.replace("<title>Locale</title>", "")),
    });
    let url = format!("http://{addr}/feed.xml");
    assert_eq!(fetch(&url).await.unwrap().title, url);
}

#[tokio::test]
async fn blocked_requests_are_retried_with_curl_and_keep_the_final_address() {
    // Only the primary client sends this header, so curl is recognizable.
    let addr = serve(|path, head| {
        let primary = head
            .to_ascii_lowercase()
            .contains("upgrade-insecure-requests");
        match path {
            "/feed.xml" if primary => response("403 Forbidden", "", "bloccato"),
            "/feed.xml" => response("302 Found", "Location: /altrove/feed.xml\r\n", ""),
            "/altrove/feed.xml" => response("200 OK", "ETag: \"c\"\r\n", FEED),
            _ => response("404 Not Found", "", ""),
        }
    });
    let result = fetch(&format!("http://{addr}/feed.xml")).await.unwrap();
    assert_eq!(result.etag, "\"c\"");
    assert_eq!(
        result.items[0].link,
        format!("http://{addr}/altrove/articolo")
    );
}

#[tokio::test]
async fn a_refused_connection_is_named_in_the_error() {
    // Bind and release a port so that nothing listens on it.
    let addr = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let err = fetch(&format!("http://{addr}/feed.xml"))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("refused"), "{err}");
}

#[tokio::test]
async fn oversized_responses_are_rejected() {
    let addr = serve(|_, _| response("200 OK", "", FEED));
    let client = ReqwestHttpClient::new().unwrap();
    let url = format!("http://{addr}/feed.xml");
    let err = client
        .fetch_feed(
            FeedRequest {
                url: &url,
                timeout_secs: 10,
                etag: "",
                last_modified: "",
                max_bytes: 16,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, FeedError::TooLarge { max_bytes: 16, .. }));
}

#[tokio::test]
async fn cancelling_aborts_a_hanging_request() {
    let addr = serve(|_, _| {
        std::thread::sleep(Duration::from_secs(5));
        String::new()
    });
    let cancel = CancellationToken::new();
    let client = ReqwestHttpClient::new().unwrap();
    let url = format!("http://{addr}/feed.xml");
    let request = fetch_and_parse_resolved(
        &client,
        &url,
        "src",
        Some(10),
        "",
        "",
        cancel.clone(),
        Timestamp::now(),
    );
    let stop = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(request, stop)
    })
    .await
    .expect("cancellation must not wait for the server");
    assert!(matches!(result, Err(FeedError::Cancelled)));
}

/// Async local HTTP server handling concurrent requests on separate tokio tasks.
async fn serve_async<F, Fut>(handler: F) -> SocketAddr
where
    F: Fn(String, String) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = String> + Send + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 1024];
                loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 32 * 1024 {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let reply = h(path, head).await;
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn parallel_discovery_preserves_priority_order_and_cancels_slower_candidates() {
    let feed_zero = FEED.replace("<title>Locale</title>", "<title>Zero</title>");
    let feed_one = FEED.replace("<title>Locale</title>", "<title>One</title>");
    let addr = serve_async(move |path, _| {
        let f0 = feed_zero.clone();
        let f1 = feed_one.clone();
        async move {
            match path.as_str() {
                "/" => response(
                    "200 OK",
                    "Content-Type: text/html\r\n",
                    r#"<html><head>
                    <link rel="alternate" type="application/rss+xml" href="/c0">
                    <link rel="alternate" type="application/rss+xml" href="/c1">
                    <link rel="alternate" type="application/rss+xml" href="/c2">
                    <link rel="alternate" type="application/rss+xml" href="/c3">
                    </head></html>"#,
                ),
                // Candidate #0 is slower than #1, yet #0 must still win deterministically.
                "/c0" => {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    response("200 OK", "", &f0)
                }
                "/c1" => response("200 OK", "", &f1),
                // Hanging lower-priority candidate must be cancelled as soon as #0 wins.
                "/c2" => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    response("200 OK", "", &f1)
                }
                _ => response("404 Not Found", "", ""),
            }
        }
    })
    .await;

    let started = Instant::now();
    let result = fetch(&format!("http://{addr}/")).await.unwrap();
    assert_eq!(result.title, "Zero");
    assert_eq!(result.resolved_url, format!("http://{addr}/c0"));
    assert!(!result.provisional);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "hanging lower-priority candidate should be cancelled immediately"
    );
}

#[tokio::test]
async fn waf_403_root_with_etag_does_not_trigger_discovery_or_validator_retry_storm() {
    let total_reqs = Arc::new(AtomicUsize::new(0));
    let curl_reqs = Arc::new(AtomicUsize::new(0));
    let t_clone = Arc::clone(&total_reqs);
    let c_clone = Arc::clone(&curl_reqs);

    let addr = serve_async(move |_path, head| {
        let t = Arc::clone(&t_clone);
        let c = Arc::clone(&c_clone);
        async move {
            t.fetch_add(1, Ordering::SeqCst);
            if !head
                .to_ascii_lowercase()
                .contains("upgrade-insecure-requests")
            {
                c.fetch_add(1, Ordering::SeqCst);
            }
            response("403 Forbidden", "", "blocked")
        }
    })
    .await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.json");
    let url = format!("http://{addr}/");
    std::fs::write(
        &path,
        format!(
            "{{\"sources\":[{{\"url\":\"{url}\",\"title\":\"Blocked\",\"enabled\":true,\"http_etag\":\"\\\"stale\\\"\",\"items\":[]}}]}}"
        ),
    )
    .unwrap();

    let http = Arc::new(ReqwestHttpClient::new().unwrap());
    let mgr = FeedManager::new(path, http);
    let sid = mgr.get_all()[0].id();

    let err = mgr
        .refresh(&sid, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.status_code(), Some(403));
    assert_eq!(
        total_reqs.load(Ordering::SeqCst),
        2,
        "403 root with ETag must fire only primary + single curl fallback, not a 32x storm"
    );
    assert_eq!(
        curl_reqs.load(Ordering::SeqCst),
        1,
        "403 root with ETag must spawn curl at most once"
    );
}

#[tokio::test]
async fn discovery_suppresses_redundant_curl_spawns_on_503_candidates_and_finds_valid_feed() {
    let curl_reqs = Arc::new(AtomicUsize::new(0));
    let c_clone = Arc::clone(&curl_reqs);

    let addr = serve_async(move |path, head| {
        let c = Arc::clone(&c_clone);
        async move {
            if !head
                .to_ascii_lowercase()
                .contains("upgrade-insecure-requests")
            {
                c.fetch_add(1, Ordering::SeqCst);
            }
            match path.as_str() {
                "/" => response(
                    "200 OK",
                    "Content-Type: text/html\r\n",
                    r#"<html><head>
                    <link rel="alternate" type="application/rss+xml" href="/c1">
                    <link rel="alternate" type="application/rss+xml" href="/c2">
                    <link rel="alternate" type="application/rss+xml" href="/c3">
                    <link rel="alternate" type="application/rss+xml" href="/c4">
                    <link rel="alternate" type="application/rss+xml" href="/c5">
                    </head></html>"#,
                ),
                "/c5" => response("200 OK", "", FEED),
                _ => response("503 Service Unavailable", "", "busy"),
            }
        }
    })
    .await;

    let result = fetch(&format!("http://{addr}/")).await.unwrap();
    assert_eq!(result.resolved_url, format!("http://{addr}/c5"));
    assert!(result.provisional);
    assert_eq!(
        curl_reqs.load(Ordering::SeqCst),
        1,
        "sibling 503 candidates on the same host must not spawn redundant curl processes"
    );
}

#[tokio::test]
async fn conditional_412_retries_single_url_without_validators() {
    let total_reqs = Arc::new(AtomicUsize::new(0));
    let t_clone = Arc::clone(&total_reqs);

    let addr = serve_async(move |_path, head| {
        let t = Arc::clone(&t_clone);
        async move {
            t.fetch_add(1, Ordering::SeqCst);
            if head.to_ascii_lowercase().contains("if-none-match:") {
                response("412 Precondition Failed", "", "")
            } else {
                response("200 OK", "ETag: \"v2\"\r\n", FEED)
            }
        }
    })
    .await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.json");
    let url = format!("http://{addr}/feed.xml");
    std::fs::write(
        &path,
        format!(
            "{{\"sources\":[{{\"url\":\"{url}\",\"title\":\"Feed\",\"enabled\":true,\"http_etag\":\"\\\"v1\\\"\",\"items\":[]}}]}}"
        ),
    )
    .unwrap();

    let http = Arc::new(ReqwestHttpClient::new().unwrap());
    let mgr = FeedManager::new(path, http);
    let sid = mgr.get_all()[0].id();

    let added = mgr.refresh(&sid, CancellationToken::new()).await.unwrap();
    assert_eq!(added, 1);
    assert_eq!(total_reqs.load(Ordering::SeqCst), 2);
    assert_eq!(mgr.get(&sid).unwrap().http_etag, "\"v2\"");
}
