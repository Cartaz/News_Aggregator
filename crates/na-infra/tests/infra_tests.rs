//! Integration and backward-compatibility tests for `na-infra`:
//! - SettingsManager atomic writes, corruption fallback, unknown-key tolerance
//! - FeedManager two-speed persistence, 304 conditional cache, cached URL invalidation,
//!   48h pruning, epoch staleness rejection, concurrent refresh_all
//! - SiteIconService mask-icon preference, cache hits without network, `.miss` TTL
//! - Rotating log tail bounds & tray icon 64x64 ARGB32 badge rendering
//! - Backward compatibility on an isolated copy of real Python user data (when present)

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use na_core::error::FeedError;
use na_core::feed_link_extractor::icon_cache_key;
use na_core::models::FeedSource;
use na_infra::desktop::render_tray_icon_argb32;
use na_infra::diagnostics::read_log_tail;
use na_infra::feed_manager::{FeedEvent, FeedManager};
use na_infra::http::{BoxFuture, FeedRequest, HttpClient, HttpFetchResult};
use na_infra::paths::AppPaths;
use na_infra::settings_store::SettingsManager;
use na_infra::site_icon_service::SiteIconService;
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

type MockFeedHandler = Box<
    dyn Fn(
            &FeedRequest<'_>,
            CancellationToken,
        ) -> BoxFuture<'static, Result<HttpFetchResult, FeedError>>
        + Send
        + Sync,
>;

type MockResHandler = Box<dyn Fn(&str) -> Result<HttpFetchResult, FeedError> + Send + Sync>;

struct MockHttp {
    feed_calls: Mutex<Vec<(String, String, String)>>,
    feed_queue: Mutex<VecDeque<Result<HttpFetchResult, FeedError>>>,
    feed_handler: Option<MockFeedHandler>,
    res_calls: Mutex<Vec<String>>,
    res_handler: Option<MockResHandler>,
}

impl MockHttp {
    fn from_queue(results: Vec<Result<HttpFetchResult, FeedError>>) -> Arc<Self> {
        Arc::new(Self {
            feed_calls: Mutex::new(Vec::new()),
            feed_queue: Mutex::new(results.into()),
            feed_handler: None,
            res_calls: Mutex::new(Vec::new()),
            res_handler: None,
        })
    }

    fn with_feed_handler(handler: MockFeedHandler) -> Arc<Self> {
        Arc::new(Self {
            feed_calls: Mutex::new(Vec::new()),
            feed_queue: Mutex::new(VecDeque::new()),
            feed_handler: Some(handler),
            res_calls: Mutex::new(Vec::new()),
            res_handler: None,
        })
    }

    fn with_resource_handler(handler: MockResHandler) -> Arc<Self> {
        Arc::new(Self {
            feed_calls: Mutex::new(Vec::new()),
            feed_queue: Mutex::new(VecDeque::new()),
            feed_handler: None,
            res_calls: Mutex::new(Vec::new()),
            res_handler: Some(handler),
        })
    }

    fn feed_calls(&self) -> Vec<(String, String, String)> {
        self.feed_calls.lock().unwrap().clone()
    }

    fn res_calls(&self) -> Vec<String> {
        self.res_calls.lock().unwrap().clone()
    }
}

impl HttpClient for MockHttp {
    fn fetch_feed<'a>(
        &'a self,
        req: FeedRequest<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HttpFetchResult, FeedError>> {
        self.feed_calls.lock().unwrap().push((
            req.url.to_string(),
            req.etag.to_string(),
            req.last_modified.to_string(),
        ));
        if let Some(handler) = &self.feed_handler {
            return handler(&req, cancel);
        }
        let next = self
            .feed_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(FeedError::fetch(req.url, "no mock response", Some(404))));
        Box::pin(async move { next })
    }

    fn fetch_resource<'a>(
        &'a self,
        url: &'a str,
        _accept: &'a str,
        _timeout_secs: u64,
        _max_bytes: usize,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HttpFetchResult, FeedError>> {
        self.res_calls.lock().unwrap().push(url.to_string());
        let res = match &self.res_handler {
            Some(h) => h(url),
            None => Err(FeedError::fetch(url, "unexpected resource call", Some(404))),
        };
        Box::pin(async move { res })
    }
}

fn ok_http(
    content: Vec<u8>,
    url: &str,
    etag: &str,
    lm: &str,
) -> Result<HttpFetchResult, FeedError> {
    Ok(HttpFetchResult {
        content,
        etag: etag.to_string(),
        last_modified: lm.to_string(),
        not_modified: false,
        final_url: url.to_string(),
        content_type: "application/rss+xml".to_string(),
    })
}

fn rss_with_items(title: &str, items: &[(&str, &str, Timestamp)]) -> Vec<u8> {
    let mut body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel><title>{title}</title>"#
    );
    for (t, link, dt) in items {
        let rfc = dt
            .to_zoned(jiff::tz::TimeZone::UTC)
            .strftime("%a, %d %b %Y %H:%M:%S +0000")
            .to_string();
        body.push_str(&format!(
            "<item><title>{t}</title><link>{link}</link><pubDate>{rfc}</pubDate></item>"
        ));
    }
    body.push_str("</channel></rss>");
    body.into_bytes()
}

// ---------------------------------------------------------------------------
// 1. SettingsManager persistence & fault tolerance
// ---------------------------------------------------------------------------

#[test]
fn settings_manager_atomic_persistence_and_corruption_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(dir.path());
    let mgr = SettingsManager::new(paths.settings_file.clone());
    assert_eq!(mgr.snapshot().refresh_interval_minutes, 15);

    let updated = mgr
        .update_json(
            json!({"refresh_interval_minutes": 30, "show_unread_only": true})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    assert_eq!(updated.refresh_interval_minutes, 30);
    assert!(updated.show_unread_only);

    // Invalid change leaves canonical state untouched
    assert!(
        mgr.update_json(json!({"refresh_interval_minutes": -5}).as_object().unwrap())
            .is_err()
    );
    assert_eq!(mgr.snapshot().refresh_interval_minutes, 30);

    // Reload from disk
    let reloaded = SettingsManager::new(paths.settings_file.clone());
    assert_eq!(reloaded.snapshot().refresh_interval_minutes, 30);
    assert!(reloaded.snapshot().show_unread_only);

    // Corrupt UTF-8 does not crash startup
    fs::write(&paths.settings_file, [0xffu8, 0xfe]).unwrap();
    let recovered = SettingsManager::new(paths.settings_file.clone());
    assert_eq!(recovered.snapshot().window_width, 1280);
}

// ---------------------------------------------------------------------------
// 2. FeedManager conditional HTTP 304, auto-discovery, caching & 48h pruning
// ---------------------------------------------------------------------------

#[tokio::test]
async fn feed_manager_auto_discovery_304_and_two_speed_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(dir.path());
    let now = Timestamp::now();
    let recent = now - SignedDuration::from_hours(1);
    let old = now - SignedDuration::from_hours(60);

    let html = b"<!DOCTYPE html><html><head><link rel=\"alternate\" type=\"application/rss+xml\" href=\"/feed.xml\"></head></html>".to_vec();
    let rss = rss_with_items(
        "Discovered Feed",
        &[
            ("Recent", "https://example.com/recent", recent),
            ("Old", "https://example.com/old", old),
        ],
    );
    let not_mod = Ok(HttpFetchResult {
        content: Vec::new(),
        etag: "\"v1\"".to_string(),
        last_modified: "Fri, 21 Aug 2026 09:00:00 GMT".to_string(),
        not_modified: true,
        final_url: "https://example.com/feed.xml".to_string(),
        content_type: String::new(),
    });

    let mock = MockHttp::from_queue(vec![
        ok_http(html, "https://example.com", "", ""),
        ok_http(
            rss,
            "https://example.com/feed.xml",
            "\"v1\"",
            "Fri, 21 Aug 2026 09:00:00 GMT",
        ),
        not_mod,
    ]);

    let mgr = FeedManager::with_flush_delay(
        paths.feeds_file.clone(),
        mock.clone(),
        Duration::from_secs(60),
    );
    let mut rx = mgr.subscribe();

    // Transactional add writes immediately to disk
    let src = mgr.add("https://example.com", "").unwrap();
    assert!(paths.feeds_file.exists());
    assert!(!mgr.has_pending_changes());

    // First refresh discovers /feed.xml, prunes old (>48h), does NOT announce new items (first fetch)
    let added = mgr
        .refresh_at(&src.id(), CancellationToken::new(), now)
        .await
        .unwrap();
    assert_eq!(added, 1);
    assert!(mgr.has_pending_changes());
    let updated = mgr.get(&src.id()).unwrap();
    assert_eq!(updated.resolved_feed_url, "https://example.com/feed.xml");
    assert_eq!(updated.http_etag, "\"v1\"");
    assert_eq!(updated.items.len(), 1);
    assert_eq!(updated.items[0].title, "Recent");

    // Verify no NewItemsAvailable on first fetch
    let mut announced = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, FeedEvent::NewItemsAvailable { .. }) {
            announced = true;
        }
    }
    assert!(!announced, "first fetch must not fire NewItemsAvailable");

    // Mark read and flush
    mgr.mark_read(&src.id(), &updated.items[0].id).unwrap();
    mgr.flush().unwrap();
    assert!(!mgr.has_pending_changes());

    // Second refresh hits cached resolved URL with validators and receives 304 -> NOT dirty!
    let added2 = mgr
        .refresh_at(&src.id(), CancellationToken::new(), now)
        .await
        .unwrap();
    assert_eq!(added2, 0);
    assert!(
        !mgr.has_pending_changes(),
        "unchanged 304 must skip dirty flush"
    );
    assert!(mgr.get(&src.id()).unwrap().items[0].read);

    // Verify exact HTTP call sequence (cached URL + validators on second refresh)
    let calls = mock.feed_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].0, "https://example.com");
    assert_eq!(calls[1].0, "https://example.com/feed.xml");
    assert_eq!(calls[2].0, "https://example.com/feed.xml");
    assert_eq!(calls[2].1, "\"v1\"");
    assert_eq!(calls[2].2, "Fri, 21 Aug 2026 09:00:00 GMT");

    // Reload from disk preserves resolved URL, validators, and read state
    let reloaded = FeedManager::new(paths.feeds_file.clone(), mock);
    let r_src = reloaded.get(&src.id()).unwrap();
    assert_eq!(r_src.resolved_feed_url, "https://example.com/feed.xml");
    assert_eq!(r_src.http_etag, "\"v1\"");
    assert!(r_src.items[0].read);
}

#[tokio::test]
async fn feed_manager_stale_refresh_rejected_after_remove_and_readd() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(dir.path());
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let now = Timestamp::now();

    let s_clone = Arc::clone(&started);
    let r_clone = Arc::clone(&release);
    let rss = rss_with_items("Fetched", &[("Stale", "https://example.com/stale", now)]);
    let mock = MockHttp::with_feed_handler(Box::new(move |req, _cancel| {
        let s = Arc::clone(&s_clone);
        let r = Arc::clone(&r_clone);
        let body = rss.clone();
        let url = req.url.to_string();
        Box::pin(async move {
            s.notify_one();
            r.notified().await;
            ok_http(body, &url, "", "")
        })
    }));

    let mgr = FeedManager::new(paths.feeds_file.clone(), mock);
    let src = mgr.add("https://example.com/feed.xml", "Original").unwrap();

    let mgr_task = Arc::clone(&mgr);
    let sid = src.id();
    let handle =
        tokio::spawn(async move { mgr_task.refresh(&sid, CancellationToken::new()).await });

    started.notified().await;
    mgr.remove(&src.id()).unwrap();
    let replacement = mgr
        .add("https://example.com/feed.xml", "Replacement")
        .unwrap();
    assert_eq!(replacement.id(), src.id());

    release.notify_one();
    let res = handle.await.unwrap();
    assert!(matches!(res, Err(FeedError::Cancelled)));

    let current = mgr.get(&src.id()).unwrap();
    assert_eq!(current.title, "Replacement");
    assert!(current.items.is_empty());
}

#[tokio::test]
async fn feed_manager_refresh_all_pre_cancelled_does_zero_network() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(dir.path());
    let mock = MockHttp::from_queue(vec![]);
    let mgr = FeedManager::new(paths.feeds_file.clone(), mock.clone());
    for i in 0..3 {
        mgr.add(&format!("https://example.com/{i}.xml"), "")
            .unwrap();
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    let report = mgr.refresh_all(|_, _, _| {}, cancel).await;
    assert_eq!(report.success, 0);
    assert_eq!(report.failed, 0);
    assert_eq!(report.cancelled, 3);
    assert!(mock.feed_calls().is_empty());
}

// ---------------------------------------------------------------------------
// 3. SiteIconService discovery, caching, and `.miss` TTL
// ---------------------------------------------------------------------------

#[tokio::test]
async fn site_icon_service_prefers_mask_icon_and_caches_without_re_fetching() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("icons");
    let homepage = br#"<html><head>
        <link rel="icon" type="image/png" href="/favicon-32.png" sizes="32x32">
        <link rel="mask-icon" type="image/svg+xml" href="/brand.svg">
    </head></html>"#
        .to_vec();
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"M0 0h16v16z\"/></svg>".to_vec();

    let hp = homepage.clone();
    let sv = svg.clone();
    let mock = MockHttp::with_resource_handler(Box::new(move |url| {
        if url == "https://example.com/" {
            Ok(HttpFetchResult {
                content: hp.clone(),
                etag: String::new(),
                last_modified: String::new(),
                not_modified: false,
                final_url: url.to_string(),
                content_type: "text/html".to_string(),
            })
        } else if url == "https://example.com/brand.svg" {
            Ok(HttpFetchResult {
                content: sv.clone(),
                etag: String::new(),
                last_modified: String::new(),
                not_modified: false,
                final_url: url.to_string(),
                content_type: "image/svg+xml".to_string(),
            })
        } else {
            Err(FeedError::fetch(url, "unexpected", Some(404)))
        }
    }));

    let service = SiteIconService::new(cache_dir.clone(), mock.clone());
    let source = FeedSource::new("https://example.com/feed.xml", "Example");

    let resolved = service.resolve_for_source(&source).await.unwrap();
    assert_eq!(resolved.extension().and_then(|e| e.to_str()), Some("svg"));
    assert_eq!(fs::read(&resolved).unwrap(), svg);
    assert_eq!(
        mock.res_calls(),
        vec!["https://example.com/", "https://example.com/brand.svg"]
    );
    assert_eq!(service.cached_icon_for(&source), Some(resolved.clone()));

    // Second lookup must hit cache with zero additional HTTP calls
    let cached_again = service.resolve_for_source(&source).await.unwrap();
    assert_eq!(cached_again, resolved);
    assert_eq!(mock.res_calls().len(), 2);

    // Pre-existing cache key compat with Python naming (`<sha256[..24]>.png`)
    let other = FeedSource::new("https://other.example/rss.xml", "Other");
    let key = icon_cache_key("https://other.example");
    let pre = cache_dir.join(format!("{key}.png"));
    fs::write(&pre, b"\x89PNG\r\n\x1a\nfixture").unwrap();
    assert_eq!(service.cached_icon_for(&other), Some(pre));
}

#[tokio::test]
async fn site_icon_service_concurrent_same_origin_waiters_both_receive_icon() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("icons");
    let png = b"\x89PNG\r\n\x1a\nshared-icon-bytes".to_vec();
    let png_clone = png.clone();
    let mock = MockHttp::with_resource_handler(Box::new(move |url| {
        if url == "https://shared.example/" {
            Ok(HttpFetchResult {
                content: b"<html><head><link rel=\"icon\" href=\"/logo.png\"></head></html>"
                    .to_vec(),
                etag: String::new(),
                last_modified: String::new(),
                not_modified: false,
                final_url: url.to_string(),
                content_type: "text/html".to_string(),
            })
        } else if url == "https://shared.example/logo.png" {
            Ok(HttpFetchResult {
                content: png_clone.clone(),
                etag: String::new(),
                last_modified: String::new(),
                not_modified: false,
                final_url: url.to_string(),
                content_type: "image/png".to_string(),
            })
        } else {
            Err(FeedError::fetch(url, "unexpected", Some(404)))
        }
    }));

    let service = SiteIconService::new(cache_dir, mock.clone());
    let feed_a = FeedSource::new("https://shared.example/news.xml", "News");
    let feed_b = FeedSource::new("https://shared.example/reviews.xml", "Reviews");

    let (res_a, res_b) = tokio::join!(
        service.resolve_for_source(&feed_a),
        service.resolve_for_source(&feed_b),
    );
    assert!(res_a.is_some());
    assert_eq!(res_a, res_b);
    // Only one origin fetch occurred across both concurrent feeds
    assert_eq!(mock.res_calls().len(), 2);
}

#[tokio::test]
async fn site_icon_service_records_miss_marker_and_skips_repeat_fetches() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("icons");
    let mock = MockHttp::with_resource_handler(Box::new(|url| {
        Err(FeedError::fetch(url, "HTTP 404", Some(404)))
    }));

    let service = SiteIconService::new(cache_dir, mock.clone());
    let feed = FeedSource::new("https://no-icon.example/rss.xml", "No Icon");
    assert!(!service.is_recently_missed(&feed));

    assert!(service.resolve_for_source(&feed).await.is_none());
    assert!(service.is_recently_missed(&feed));
    let calls_after_first = mock.res_calls().len();
    assert!(calls_after_first > 0);

    // Subsequent resolution within TTL must do zero HTTP requests.
    assert!(service.resolve_for_source(&feed).await.is_none());
    assert_eq!(mock.res_calls().len(), calls_after_first);
}

// ---------------------------------------------------------------------------
// 4. Diagnostics log tail & tray icon 64x64 ARGB32 badge
// ---------------------------------------------------------------------------

#[test]
fn diagnostics_log_tail_and_tray_badge_rendering() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("app.log");
    let lines: String = (0..50).map(|i| format!("line {i}\n")).collect();
    fs::write(&log_file, lines).unwrap();

    let tail = read_log_tail(&log_file, 25);
    assert_eq!(tail.lines.len(), 25);
    assert_eq!(tail.lines.first().unwrap(), "line 25");
    assert_eq!(tail.lines.last().unwrap(), "line 49");

    // Clamped minimum 20
    let clamped = read_log_tail(&log_file, 5);
    assert_eq!(clamped.lines.len(), 20);

    // Tray icon rendering (0, 7, 150 -> 99+)
    let svg_bytes = include_bytes!("../../../assets/icons/news-aggregator.svg");
    let icon_0 = render_tray_icon_argb32(svg_bytes, 0);
    let icon_7 = render_tray_icon_argb32(svg_bytes, 7);
    let icon_150 = render_tray_icon_argb32(svg_bytes, 150);

    assert_eq!(icon_0.width, 64);
    assert_eq!(icon_0.height, 64);
    assert_eq!(icon_0.data.len(), 64 * 64 * 4);
    assert_ne!(icon_0.data, icon_7.data);
    assert_ne!(icon_7.data, icon_150.data);
    // Verify orange (#FF6600) pixels appear when unread > 0
    let has_orange = icon_7
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[0] > 180 && px[1] > 200 && px[2] > 70 && px[2] < 130 && px[3] < 40);
    assert!(has_orange, "tray badge should contain #FF6600 digits");
}

// ---------------------------------------------------------------------------
// 5. Real Python user data backward compatibility (isolated temp copy)
// ---------------------------------------------------------------------------

#[test]
fn backward_compatibility_on_isolated_copy_of_real_user_data() {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let Some(home) = home else {
        return;
    };
    let real_settings = home.join(".config/news-aggregator/settings.json");
    let real_feeds = home.join(".local/share/news-aggregator/feeds.json");
    let real_icons = home.join(".local/share/news-aggregator/site-icons");
    if !real_settings.exists() || !real_feeds.exists() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(tmp.path());
    paths.ensure_user_dirs().unwrap();
    fs::copy(&real_settings, &paths.settings_file).unwrap();
    fs::copy(&real_feeds, &paths.feeds_file).unwrap();
    if real_icons.is_dir() {
        for entry in fs::read_dir(&real_icons).unwrap().flatten() {
            let p = entry.path();
            if p.is_file() {
                let _ = fs::copy(&p, paths.site_icon_cache_dir.join(entry.file_name()));
            }
        }
    }

    // Load settings without resetting or losing values
    let settings_mgr = SettingsManager::new(paths.settings_file.clone());
    let loaded_settings = settings_mgr.snapshot();
    assert!(loaded_settings.validate().is_ok());

    // Load feeds without losing sources or items
    let mock = MockHttp::from_queue(vec![]);
    let feed_mgr = FeedManager::new(paths.feeds_file.clone(), mock.clone());
    let sources = feed_mgr.get_all();
    assert!(
        !sources.is_empty(),
        "expected non-empty real user feeds.json"
    );
    let total_items: usize = sources.iter().map(|s| s.items.len()).sum();
    assert!(total_items > 0, "expected real user items to load");

    // Verify site icons resolve from copied Python cache with zero network
    let icon_svc = SiteIconService::new(paths.site_icon_cache_dir.clone(), mock);
    let cached_count = sources
        .iter()
        .filter(|s| icon_svc.cached_icon_for(s).is_some())
        .count();
    assert!(
        cached_count > 0,
        "expected existing Python site-icons cache hits"
    );

    // Round-trip save & reload preserves every source and item count
    feed_mgr.save().unwrap();
    let reloaded = FeedManager::new(paths.feeds_file.clone(), MockHttp::from_queue(vec![]));
    let reloaded_sources = reloaded.get_all();
    assert_eq!(reloaded_sources.len(), sources.len());
    for (a, b) in sources.iter().zip(reloaded_sources.iter()) {
        assert_eq!(a.id(), b.id());
        assert_eq!(a.url, b.url);
        assert_eq!(a.title, b.title);
        assert_eq!(a.category, b.category);
        assert_eq!(a.resolved_feed_url, b.resolved_feed_url);
        assert_eq!(a.items.len(), b.items.len());
    }
}
