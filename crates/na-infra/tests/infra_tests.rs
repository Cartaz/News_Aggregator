//! Integration and backward-compatibility tests for `na-infra`:
//! - SettingsManager atomic writes, corruption fallback, unknown-key tolerance
//! - FeedManager two-speed persistence, 304 conditional cache, cached URL invalidation,
//!   48h pruning, epoch staleness rejection, concurrent refresh_all
//! - SiteIconService raster-only candidates, cache hits without network, `.miss` TTL
//! - Rotating log tail bounds & tray icon 64x64 ARGB32 badge rendering
//! - Compatibility with user data written by earlier releases (anonymous fixture)
//! - Single instance

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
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
use na_infra::single_instance::{self, InstanceClaim};
use na_infra::site_icon_service::SiteIconService;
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
        .update(|s| {
            s.refresh_interval_minutes = 30;
            s.show_unread_only = true;
        })
        .unwrap();
    assert_eq!(updated.refresh_interval_minutes, 30);
    assert!(updated.show_unread_only);

    // Invalid change leaves canonical state untouched
    assert!(mgr.update(|s| s.refresh_interval_minutes = -5).is_err());
    assert_eq!(mgr.snapshot().refresh_interval_minutes, 30);

    // Reload from disk
    let reloaded = SettingsManager::new(paths.settings_file.clone());
    assert_eq!(reloaded.snapshot().refresh_interval_minutes, 30);
    assert!(reloaded.snapshot().show_unread_only);

    // Corrupt UTF-8 does not crash startup
    fs::write(&paths.settings_file, [0xffu8, 0xfe]).unwrap();
    let recovered = SettingsManager::new(paths.settings_file.clone());
    assert_eq!(recovered.snapshot().window_width, 1280);

    // …and the damaged file survives the next save
    recovered.update(|s| s.window_width = 1300).unwrap();
    let backups = corrupt_copies(&paths.config_dir);
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::read(&backups[0]).unwrap(), [0xffu8, 0xfe]);
}

fn corrupt_copies(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().contains(".corrupt-"))
        .collect()
}

// ---------------------------------------------------------------------------
// 1b. Damaged feeds.json, deferred persistence and single instance
// ---------------------------------------------------------------------------

#[test]
fn damaged_feeds_file_is_copied_before_being_overwritten() {
    let damaged: [&[u8]; 4] = [
        b"{\"sources\": [{\"url\": \"https://a.example",
        b"\xff\xfe",
        b"[]",
        br#"{"sources": [{"url": "https://a.example", "title": 3}, {"url": "https://b.example"}]}"#,
    ];
    for content in damaged {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.json");
        fs::write(&path, content).unwrap();

        let mgr = FeedManager::new(path.clone(), MockHttp::from_queue(vec![]));
        assert!(mgr.load_problem().is_some());
        mgr.add("https://new.example/feed.xml", "").unwrap();
        // Restarting on a file that is now valid must not create further copies.
        let again = FeedManager::new(path.clone(), MockHttp::from_queue(vec![]));
        assert!(again.load_problem().is_none());

        let backups = corrupt_copies(dir.path());
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), content);
    }
}

#[test]
fn unreadable_feeds_file_is_never_overwritten() {
    // A directory in place of the file fails to read for every user, root included.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.json");
    fs::create_dir(&path).unwrap();
    let mgr = FeedManager::new(path.clone(), MockHttp::from_queue(vec![]));
    assert!(mgr.load_problem().is_some());
    assert!(mgr.add("https://new.example/feed.xml", "").is_err());
    assert!(path.is_dir());
}

#[tokio::test]
async fn read_state_is_saved_after_the_delay_and_on_close() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.json");
    fs::copy(fixture("feeds.json"), &path).unwrap();
    let unread = |path: &Path| {
        FeedManager::new(path.to_path_buf(), MockHttp::from_queue(vec![]))
            .get_all()
            .iter()
            .flat_map(|source| source.items.clone())
            .filter(|item| !item.read)
            .count()
    };
    assert_eq!(unread(&path), 1);

    let open =
        |delay| FeedManager::with_flush_delay(path.clone(), MockHttp::from_queue(vec![]), delay);
    let mgr = open(Duration::from_millis(20));
    let source = mgr.get_all().remove(0);
    mgr.mark_read(&source.id(), &source.items[1].id).unwrap();
    assert!(mgr.has_pending_changes());
    assert_eq!(unread(&path), 1);
    for _ in 0..100 {
        if !mgr.has_pending_changes() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(unread(&path), 0);

    fs::copy(fixture("feeds.json"), &path).unwrap();
    let mgr = open(Duration::from_secs(3600));
    mgr.mark_read(&source.id(), &source.items[1].id).unwrap();
    mgr.close();
    assert_eq!(unread(&path), 0);
}

#[tokio::test]
async fn paused_feeds_are_skipped_by_refresh_all_and_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.json");
    let http = MockHttp::from_queue(vec![]);
    let mgr = FeedManager::new(path.clone(), http.clone());
    let source = mgr.add("https://a.example/feed.xml", "A").unwrap();
    mgr.update_feed(&source.id(), "A", "", false).unwrap();

    let report = mgr
        .refresh_all(|_, _, _| {}, CancellationToken::new())
        .await;
    assert_eq!((report.success, report.failed), (0, 0));
    assert!(http.feed_calls().is_empty());
    let reloaded = FeedManager::new(path, MockHttp::from_queue(vec![]));
    assert!(!reloaded.get(&source.id()).unwrap().enabled);
}

#[tokio::test]
async fn second_instance_is_rejected_and_can_ask_for_the_window() {
    let dir = tempfile::tempdir().unwrap();
    // A crashed instance leaves its socket behind.
    drop(std::os::unix::net::UnixDatagram::bind(dir.path().join("instance.sock")).unwrap());

    let InstanceClaim::Primary(mut guard) = single_instance::claim(dir.path()) else {
        panic!("first instance must own the directory");
    };
    assert!(matches!(
        single_instance::claim(dir.path()),
        InstanceClaim::AlreadyRunning
    ));

    let socket = tokio::net::UnixDatagram::from_std(guard.take_socket().unwrap()).unwrap();
    single_instance::request_show(dir.path()).unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        single_instance::next_show_request(&socket),
    )
    .await
    .expect("show request must arrive")
    .unwrap();

    drop(guard);
    // Without a lock the application still starts.
    assert!(matches!(
        single_instance::claim(&dir.path().join("missing")),
        InstanceClaim::Primary(_)
    ));
    assert!(matches!(
        single_instance::claim(dir.path()),
        InstanceClaim::Primary(_)
    ));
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
async fn second_choice_feed_is_used_only_while_the_main_one_is_broken() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.json");
    let now = Timestamp::now();
    let main_works = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let second_is_feed = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let works = Arc::clone(&main_works);
    let second_works = Arc::clone(&second_is_feed);
    let mock = MockHttp::with_feed_handler(Box::new(move |req, _| {
        let page = b"<!DOCTYPE html><html><head>\
            <link rel=\"alternate\" type=\"application/rss+xml\" href=\"/main\">\
            <link rel=\"alternate\" type=\"application/rss+xml\" href=\"/second\"></head></html>";
        let feed = |title| rss_with_items(title, &[("a", "https://e.example/a", now)]);
        let url = req.url.to_string();
        let result = match url.as_str() {
            "https://e.example" => ok_http(page.to_vec(), &url, "", ""),
            "https://e.example/main" if works.load(std::sync::atomic::Ordering::Relaxed) => {
                ok_http(feed("Main"), &url, "\"m\"", "")
            }
            "https://e.example/second" if second_works.load(std::sync::atomic::Ordering::Relaxed) => {
                ok_http(feed("Second"), &url, "\"s\"", "")
            }
            "https://e.example/second" => {
                ok_http(b"<!DOCTYPE html><link rel=\"alternate\" type=\"application/rss+xml\" href=\"/comments\">".to_vec(), &url, "", "")
            }
            "https://e.example/comments" => ok_http(feed("Comments"), &url, "", ""),
            _ => Err(FeedError::fetch(url, "HTTP 500", Some(500))),
        };
        Box::pin(async move { result })
    }));
    let mgr = FeedManager::new(path.clone(), mock.clone());
    let id = mgr.add("https://e.example", "E").unwrap().id();
    let refresh = |minutes: i64| {
        mgr.refresh_at(
            &id,
            CancellationToken::new(),
            now + SignedDuration::from_mins(minutes),
        )
    };

    refresh(0).await.unwrap();
    assert_eq!(mock.feed_calls().len(), 3);
    // For an hour the second feed is asked directly, with its validators…
    refresh(1).await.unwrap();
    refresh(59).await.unwrap();
    let calls = mock.feed_calls();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[4].0, "https://e.example/second");
    assert_eq!(calls[4].1, "\"s\"");
    // …but it is never saved as the address of the feed.
    mgr.flush().unwrap();
    assert_eq!(mgr.get(&id).unwrap().resolved_feed_url, "");
    assert_eq!(mgr.get(&id).unwrap().http_etag, "");

    // A refresh asked for this feed alone does not wait.
    mgr.retry_main_feed(&id);
    refresh(59).await.unwrap();
    assert_eq!(mock.feed_calls().len(), 8);

    // A broken second feed sends us back to the main one at once, and its own
    // links are never followed.
    main_works.store(true, std::sync::atomic::Ordering::Relaxed);
    second_is_feed.store(false, std::sync::atomic::Ordering::Relaxed);
    refresh(59).await.unwrap();
    let source = mgr.get(&id).unwrap();
    assert_eq!(source.resolved_feed_url, "https://e.example/main");
    assert_eq!(source.http_etag, "\"m\"");
}

#[tokio::test]
async fn unreachable_second_choice_feed_does_not_hide_the_main_one() {
    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::now();
    // 0: only the second feed works; 1: it answers 429; 2: only the main one works.
    let phase = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let current = Arc::clone(&phase);
    let mock = MockHttp::with_feed_handler(Box::new(move |req, _| {
        let url = req.url.to_string();
        let phase = current.load(std::sync::atomic::Ordering::Relaxed);
        let feed = || rss_with_items("F", &[("a", "https://e.example/a", now)]);
        let result = match url.as_str() {
            "https://e.example" => ok_http(
                b"<!DOCTYPE html><html><head>\
                <link rel=\"alternate\" type=\"application/rss+xml\" href=\"/main\">\
                <link rel=\"alternate\" type=\"application/rss+xml\" href=\"https://o.example/x\">\
                </head></html>"
                    .to_vec(),
                &url,
                "",
                "",
            ),
            "https://e.example/main" if phase == 2 => ok_http(feed(), &url, "", ""),
            "https://o.example/x" if phase == 0 => ok_http(feed(), &url, "", ""),
            "https://o.example/x" if phase == 1 => {
                Err(FeedError::fetch(url, "HTTP 429", Some(429)))
            }
            "https://o.example/x" => Err(FeedError::fetch(url, "host irraggiungibile", None)),
            _ => Err(FeedError::fetch(url, "HTTP 500", Some(500))),
        };
        Box::pin(async move { result })
    }));
    let mgr = FeedManager::new(dir.path().join("feeds.json"), mock.clone());
    let id = mgr.add("https://e.example", "E").unwrap().id();
    mgr.refresh_at(&id, CancellationToken::new(), now)
        .await
        .unwrap();
    assert_eq!(mgr.get(&id).unwrap().resolved_feed_url, "");

    // A rate limit gets no further request, and the next refresh starts over.
    let calls = mock.feed_calls().len();
    phase.store(1, std::sync::atomic::Ordering::Relaxed);
    let token = CancellationToken::new;
    assert!(mgr.refresh_at(&id, token(), now).await.is_err());
    assert_eq!(mock.feed_calls().len(), calls + 1);
    phase.store(0, std::sync::atomic::Ordering::Relaxed);
    mgr.refresh_at(&id, token(), now).await.unwrap();
    assert_eq!(mock.feed_calls().len(), calls + 4);

    phase.store(2, std::sync::atomic::Ordering::Relaxed);
    let later = now + SignedDuration::from_mins(5);
    mgr.refresh_at(&id, CancellationToken::new(), later)
        .await
        .unwrap();
    assert_eq!(
        mgr.get(&id).unwrap().resolved_feed_url,
        "https://e.example/main"
    );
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

#[tokio::test]
async fn refresh_all_enforces_per_host_concurrency_cap_without_starving_other_hosts() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(dir.path());
    let now = Timestamp::now();
    let rss = rss_with_items("Feed", &[("Item", "https://example.com/1", now)]);

    let slow_in_flight = Arc::new(AtomicUsize::new(0));
    let slow_peak = Arc::new(AtomicUsize::new(0));
    let global_in_flight = Arc::new(AtomicUsize::new(0));
    let global_peak = Arc::new(AtomicUsize::new(0));

    let s_cur = Arc::clone(&slow_in_flight);
    let s_peak = Arc::clone(&slow_peak);
    let g_cur = Arc::clone(&global_in_flight);
    let g_peak = Arc::clone(&global_peak);

    let mock = MockHttp::with_feed_handler(Box::new(move |req, _cancel| {
        let url = req.url.to_string();
        let body = rss.clone();
        let sc = Arc::clone(&s_cur);
        let sp = Arc::clone(&s_peak);
        let gc = Arc::clone(&g_cur);
        let gp = Arc::clone(&g_peak);
        Box::pin(async move {
            let g = gc.fetch_add(1, Ordering::SeqCst) + 1;
            gp.fetch_max(g, Ordering::SeqCst);
            let is_slow = url.contains("slow.example");
            if is_slow {
                let s = sc.fetch_add(1, Ordering::SeqCst) + 1;
                sp.fetch_max(s, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                sc.fetch_sub(1, Ordering::SeqCst);
            } else {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            gc.fetch_sub(1, Ordering::SeqCst);
            ok_http(body, &url, "", "")
        })
    }));

    let mgr = FeedManager::new(paths.feeds_file.clone(), mock);
    // Put 12 same-host feeds FIRST to prove they do not occupy global slots while waiting.
    for i in 0..12 {
        mgr.add(&format!("https://slow.example/{i}.xml"), "")
            .unwrap();
    }
    for i in 0..12 {
        mgr.add(&format!("https://fast-{i}.example/feed.xml"), "")
            .unwrap();
    }

    let report = mgr
        .refresh_all(|_, _, _| {}, CancellationToken::new())
        .await;
    assert_eq!(report.success, 24);
    assert_eq!(report.failed, 0);
    assert_eq!(
        slow_peak.load(Ordering::SeqCst),
        na_core::constants::FeedDefaults::MAX_CONCURRENT_PER_HOST,
        "single host concurrency must stay capped at MAX_CONCURRENT_PER_HOST"
    );
    assert!(
        global_peak.load(Ordering::SeqCst)
            > na_core::constants::FeedDefaults::MAX_CONCURRENT_PER_HOST,
        "distinct hosts must proceed concurrently without being starved by a single-host burst"
    );
}

#[tokio::test]
async fn refresh_all_blackholed_feeds_do_not_starve_healthy_hosts() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(dir.path());
    let now = Timestamp::now();
    let rss = rss_with_items("Healthy", &[("Item", "https://example.com/1", now)]);

    let mock = MockHttp::with_feed_handler(Box::new(move |req, cancel| {
        let url = req.url.to_string();
        let body = rss.clone();
        Box::pin(async move {
            if url.contains("blackhole-") {
                cancel.cancelled().await;
                return Err(FeedError::Cancelled);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            ok_http(body, &url, "", "")
        })
    }));

    let mgr = FeedManager::new(paths.feeds_file.clone(), mock);
    for i in 0..8 {
        mgr.add(&format!("https://blackhole-{i}.example/feed.xml"), "")
            .unwrap();
    }
    for i in 0..16 {
        mgr.add(&format!("https://healthy-{i}.example/feed.xml"), "")
            .unwrap();
    }

    let mut rx = mgr.subscribe();
    let cancel = CancellationToken::new();
    let mgr_task = Arc::clone(&mgr);
    let cancel_task = cancel.clone();
    let handle = tokio::spawn(async move { mgr_task.refresh_all(|_, _, _| {}, cancel_task).await });

    // All 16 healthy feeds must complete while all 8 blackholed feeds are still stuck.
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut completed_healthy = 0usize;
        while let Ok(ev) = rx.recv().await {
            if matches!(ev, FeedEvent::FeedRefreshCompleted { .. }) {
                completed_healthy += 1;
                if completed_healthy == 16 {
                    break;
                }
            }
        }
        assert_eq!(completed_healthy, 16);
    })
    .await
    .expect("healthy hosts must finish without waiting for blackholed hosts");

    cancel.cancel();
    let report = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("cancelling blackholed feeds must return promptly")
        .unwrap();
    assert_eq!(report.success, 16);
    assert_eq!(report.cancelled, 8);
    assert_eq!(report.failed, 0);
}

// ---------------------------------------------------------------------------
// 3. SiteIconService discovery, caching, and `.miss` TTL
// ---------------------------------------------------------------------------

#[tokio::test]
async fn site_icon_service_skips_svg_and_unshowable_icons_and_caches() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("icons");
    let homepage = br#"<html><head>
        <link rel="icon" type="image/png" href="/huge.png" sizes="64x64">
        <link rel="icon" type="image/png" href="/favicon-32.png" sizes="32x32">
        <link rel="mask-icon" type="image/svg+xml" href="/brand.svg">
    </head></html>"#
        .to_vec();
    let png = fs::read(fixture("icon.png")).unwrap();
    // Same file, but its header declares 20000x20000 pixels.
    let mut huge = png.clone();
    huge[16..24].copy_from_slice(&[0, 0, 0x4E, 0x20, 0, 0, 0x4E, 0x20]);

    let hp = homepage.clone();
    let good = png.clone();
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
        } else if url == "https://example.com/huge.png"
            || url == "https://example.com/favicon-32.png"
        {
            Ok(HttpFetchResult {
                content: if url.ends_with("huge.png") {
                    huge.clone()
                } else {
                    good.clone()
                },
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

    let service = SiteIconService::new(cache_dir.clone(), mock.clone());
    let source = FeedSource::new("https://example.com/feed.xml", "Example");

    let resolved = service.resolve_for_source(&source).await.unwrap();
    assert_eq!(resolved.extension().and_then(|e| e.to_str()), Some("png"));
    assert_eq!(fs::read(&resolved).unwrap(), png);
    assert_eq!(
        mock.res_calls(),
        vec![
            "https://example.com/",
            "https://example.com/huge.png",
            "https://example.com/favicon-32.png"
        ]
    );
    assert_eq!(service.cached_icon_for(&source), Some(resolved.clone()));

    // Second lookup must hit cache with zero additional HTTP calls
    let cached_again = service.resolve_for_source(&source).await.unwrap();
    assert_eq!(cached_again, resolved);
    assert_eq!(mock.res_calls().len(), 3);

    // Icons cached by earlier releases (`<sha256[..24]>.png`) are still found
    let other = FeedSource::new("https://other.example/rss.xml", "Other");
    let key = icon_cache_key("https://other.example");
    let pre = cache_dir.join(format!("{key}.png"));
    fs::write(&pre, fs::read(fixture("icon.png")).unwrap()).unwrap();
    assert_eq!(service.cached_icon_for(&other), Some(pre));

    // …but not the HTML pages they sometimes saved as icons
    let broken = FeedSource::new("https://broken.example/rss.xml", "Broken");
    let key = icon_cache_key("https://broken.example");
    fs::write(cache_dir.join(format!("{key}.ico")), "<html></html>").unwrap();
    assert_eq!(service.cached_icon_for(&broken), None);
}

#[tokio::test]
async fn site_icon_service_concurrent_same_origin_waiters_both_receive_icon() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("icons");
    let png = fs::read(fixture("icon.png")).unwrap();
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
// 5. Compatibility with user data written by earlier releases
// ---------------------------------------------------------------------------

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn data_from_earlier_releases_loads_and_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::in_root(tmp.path());
    paths.ensure_user_dirs().unwrap();
    fs::copy(fixture("settings.json"), &paths.settings_file).unwrap();
    fs::copy(fixture("feeds.json"), &paths.feeds_file).unwrap();

    let settings = SettingsManager::new(paths.settings_file.clone()).snapshot();
    assert_eq!(settings.refresh_interval_minutes, 30);
    assert_eq!(settings.max_items_per_feed, 80);
    assert_eq!(settings.window_width, 1600);
    assert!(!settings.close_to_tray);

    let mgr = FeedManager::new(paths.feeds_file.clone(), MockHttp::from_queue(vec![]));
    assert_eq!(mgr.load_problem(), None);
    let sources = mgr.get_all();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].category, "Tech");
    assert_eq!(sources[0].http_etag, "\"abc\"");
    assert_eq!(sources[0].items.len(), 2);
    assert!(sources[0].items[0].read);
    assert_eq!(sources[0].items[0].source_id, sources[0].id());
    assert_eq!(
        sources[0].items[1].published,
        "2026-11-28T21:00:00Z".parse::<Timestamp>().unwrap()
    );
    assert!(!sources[1].enabled);

    // Saving (here: renaming a feed) and reloading preserves everything else.
    mgr.update_feed(&sources[1].id(), "Nuovo nome", "", false)
        .unwrap();
    let reloaded = FeedManager::new(paths.feeds_file.clone(), MockHttp::from_queue(vec![]));
    assert_eq!(reloaded.get_all()[0], sources[0]);
    assert_eq!(reloaded.get_all()[1].title, "Nuovo nome");
    assert!(corrupt_copies(&paths.data_dir).is_empty());
    assert!(corrupt_copies(&paths.config_dir).is_empty());
}
