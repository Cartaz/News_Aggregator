//! Asynchronous background favicon discovery and disk cache (SHA-256[..24] keys,
//! raster formats only, 6h `.miss` TTL, max 2 concurrent workers).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use na_core::constants::FeedDefaults;
use na_core::feed_link_extractor::{
    extract_icon_links, icon_cache_key, icon_extension, origin_for_source,
};
use na_core::models::FeedSource;
use suite_platform::{atomic_write_bytes, ensure_dir_0700};
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use url::Url;

use crate::http::HttpClient;
use crate::icon_image::is_decodable;

const VALID_ICON_EXTS: &[&str] = &["png", "ico", "gif", "jpg"];

pub struct SiteIconService {
    cache_dir: PathBuf,
    http: Arc<dyn HttpClient>,
    timeout_secs: u64,
    semaphore: Arc<Semaphore>,
    cancel: CancellationToken,
    known_paths: Mutex<HashMap<String, Option<PathBuf>>>,
    in_flight: Mutex<HashMap<String, watch::Receiver<bool>>>,
}

impl SiteIconService {
    pub fn new(cache_dir: PathBuf, http: Arc<dyn HttpClient>) -> Arc<Self> {
        let _ = ensure_dir_0700(&cache_dir);
        Arc::new(Self {
            cache_dir,
            http,
            timeout_secs: 5,
            semaphore: Arc::new(Semaphore::new(2)),
            cancel: CancellationToken::new(),
            known_paths: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
        })
    }

    pub fn cached_icon_for_origin(&self, origin: &str) -> Option<PathBuf> {
        let key = icon_cache_key(origin);
        self.cached_path(&key)
    }

    pub fn cached_icon_for(&self, source: &FeedSource) -> Option<PathBuf> {
        let origin = origin_for_source(source)?;
        self.cached_icon_for_origin(&origin)
    }

    fn cached_path(&self, key: &str) -> Option<PathBuf> {
        if let Ok(guard) = self.known_paths.lock()
            && let Some(cached) = guard.get(key)
        {
            return cached.clone();
        }

        let mut found = None;
        if let Ok(entries) = fs::read_dir(&self.cache_dir) {
            let prefix = format!("{key}.");
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.starts_with(&prefix) || !path.is_file() {
                    continue;
                }
                if let Some(ext) = path.extension().and_then(|e| e.to_str())
                    && VALID_ICON_EXTS.contains(&ext)
                    // Earlier releases also stored files that are not images.
                    && fs::read(&path).is_ok_and(|bytes| is_decodable(&bytes))
                {
                    found = Some(path);
                    break;
                }
            }
        }

        if let Ok(mut guard) = self.known_paths.lock() {
            let entry = guard
                .entry(key.to_string())
                .or_insert_with(|| found.clone());
            return entry.clone().or(found);
        }
        found
    }

    fn miss_path(&self, key: &str) -> PathBuf {
        self.cache_dir.join(format!("{key}.miss"))
    }

    fn miss_is_fresh(&self, key: &str) -> bool {
        let Ok(meta) = fs::metadata(self.miss_path(key)) else {
            return false;
        };
        let Ok(modified) = meta.modified() else {
            return false;
        };
        SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age < Duration::from_secs(FeedDefaults::ICON_MISS_TTL_SECONDS))
    }

    pub fn is_recently_missed_origin(&self, origin: &str) -> bool {
        let key = icon_cache_key(origin);
        self.miss_is_fresh(&key)
    }

    pub fn is_recently_missed(&self, source: &FeedSource) -> bool {
        let Some(origin) = origin_for_source(source) else {
            return true;
        };
        self.is_recently_missed_origin(&origin)
    }

    /// Resolve and cache the favicon for `source` if not already cached or recently missed.
    /// Returns `Some(path)` on cache hit or successful download, `None` otherwise.
    pub async fn resolve_for_source(self: &Arc<Self>, source: &FeedSource) -> Option<PathBuf> {
        let origin = origin_for_source(source)?;
        self.resolve_for_origin(&origin).await
    }

    /// Resolve and cache the favicon for a pre-extracted `origin` (`scheme://host[:port]`)
    /// without needing to own or clone a full `FeedSource`.
    pub async fn resolve_for_origin(self: &Arc<Self>, origin: &str) -> Option<PathBuf> {
        if self.cancel.is_cancelled() {
            return None;
        }
        let key = icon_cache_key(origin);
        if let Some(existing) = self.cached_path(&key) {
            return Some(existing);
        }
        if self.miss_is_fresh(&key) {
            return None;
        }

        let (leader_tx, maybe_waiter) = {
            let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get(&key) {
                (None, Some(existing.clone()))
            } else {
                let (tx, rx) = watch::channel(false);
                guard.insert(key.clone(), rx);
                (Some(tx), None)
            }
        };

        if let Some(mut waiter) = maybe_waiter {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return None,
                _ = waiter.wait_for(|done| *done) => return self.cached_path(&key),
            }
        }

        let result = self.resolve_origin(&key, origin).await;

        {
            let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&key);
        }
        if let Some(tx) = leader_tx {
            let _ = tx.send(true);
        }

        result
    }

    async fn resolve_origin(&self, key: &str, origin: &str) -> Option<PathBuf> {
        let _permit = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return None,
            p = self.semaphore.acquire() => p.ok()?,
        };

        let mut candidates: Vec<String> = Vec::new();
        let homepage_url = format!("{origin}/");
        if let Ok(page) = self
            .http
            .fetch_resource(
                &homepage_url,
                "text/html,application/xhtml+xml;q=0.9,*/*;q=0.2",
                self.timeout_secs,
                FeedDefaults::HTML_DISCOVERY_LIMIT,
                self.cancel.clone(),
            )
            .await
        {
            let html = String::from_utf8_lossy(&page.content);
            let base = if page.final_url.is_empty() {
                homepage_url.as_str()
            } else {
                page.final_url.as_str()
            };
            candidates.extend(extract_icon_links(&html, base));
        }

        if self.cancel.is_cancelled() {
            return None;
        }
        candidates.push(format!("{origin}/favicon.ico"));

        let mut seen = HashSet::new();
        for candidate in candidates {
            if self.cancel.is_cancelled() {
                return None;
            }
            if !seen.insert(candidate.clone()) {
                continue;
            }
            let Ok(parsed) = Url::parse(&candidate) else {
                continue;
            };
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                continue;
            }
            let Ok(icon) = self
                .http
                .fetch_resource(
                    &candidate,
                    "image/png,image/x-icon,image/gif,image/jpeg;q=0.9,*/*;q=0.1",
                    self.timeout_secs,
                    FeedDefaults::ICON_MAX_BYTES,
                    self.cancel.clone(),
                )
                .await
            else {
                debug!("Favicon candidata non utilizzabile: {candidate}");
                continue;
            };

            let Some(ext) = icon_extension(&icon.content) else {
                continue;
            };
            // Cache only what the UI can show, so a bad icon cannot hide a good one.
            if !is_decodable(&icon.content) {
                debug!("Favicon non decodificabile: {candidate}");
                continue;
            }

            let target = self.cache_dir.join(format!("{key}.{ext}"));
            if atomic_write_bytes(&target, &icon.content, 0o644).is_ok() {
                let _ = fs::remove_file(self.miss_path(key));
                if let Ok(mut guard) = self.known_paths.lock() {
                    guard.insert(key.to_string(), Some(target.clone()));
                }
                return Some(target);
            }
        }

        if !self.cancel.is_cancelled() {
            let _ = fs::write(self.miss_path(key), b"");
        }
        None
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
    }
}
