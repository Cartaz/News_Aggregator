//! Real HTTP client against a local server: redirects, candidates, error causes,
//! size limits and the `curl` fallback.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use jiff::Timestamp;
use na_core::error::FeedError;
use na_infra::feed_fetcher::{FeedFetchResult, fetch_and_parse_resolved};
use na_infra::http::{FeedRequest, HttpClient, ReqwestHttpClient};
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
