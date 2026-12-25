//! Central feed catalog, two-speed persistence, bounded concurrent refresh,
//! source epoch staleness protection, and domain events.

use std::cmp::Ordering;
use std::collections::{BTreeSet, BinaryHeap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use na_core::constants::FeedDefaults;
use na_core::error::FeedError;
use na_core::feed_serializer::{deserialize_catalog_str, serialize_catalog};
use na_core::models::{
    CatalogSummary, FeedItem, FeedSource, FeedSourceSummary, MarkReadOutcome, age_cutoff,
    is_items_sorted_desc,
};
use suite_platform::atomic_write_text;
use tokio::sync::{Semaphore, broadcast};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::feed_fetcher::{FeedFetchResult, fetch_and_parse_resolved, fetch_feed_only};
use crate::http::{FeedRequest, HttpClient};
use crate::paths::back_up_damaged_file;

#[derive(Debug, Clone)]
pub enum FeedEvent {
    FeedRefreshStarted {
        source_id: String,
        url: String,
    },
    FeedRefreshCompleted {
        source_id: String,
        url: String,
        title: String,
        new_count: usize,
        total_count: usize,
        not_modified: bool,
    },
    FeedRefreshFailed {
        source_id: String,
        error: String,
    },
    FeedRefreshCancelled {
        source_id: String,
        url: String,
    },
    NewItemsAvailable {
        source_id: String,
        source_title: String,
        count: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshAllReport {
    pub success: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub errors: Vec<String>,
}

/// How long a provisional feed is used before looking for the main one again.
const PROVISIONAL_FEED_LIFETIME: SignedDuration = SignedDuration::from_hours(1);

/// Second-choice feed used while the main one is temporarily broken. Kept in
/// memory only, so it never replaces the main feed for good.
#[derive(Clone)]
struct ProvisionalFeed {
    url: String,
    etag: String,
    last_modified: String,
    retry_at: Timestamp,
}

/// Metadata-only fetch state for refreshing a source without cloning its `items`.
#[derive(Clone)]
struct SourceFetchTarget {
    id: String,
    url: String,
    resolved_feed_url: String,
    http_etag: String,
    http_last_modified: String,
}

/// Lightweight commit summary returned from under the catalog lock (no `FeedItem` clones).
struct CommitSummary {
    url: String,
    title: String,
    total_count: usize,
    new_count: usize,
    first_fetch: bool,
}

/// Max-heap cursor for deterministic k-way top-K merge (`published DESC`, then
/// catalog feed order `feed_idx ASC`, then intra-feed order `pos ASC`).
#[derive(Copy, Clone, Eq, PartialEq)]
struct TopKCursor {
    published: Timestamp,
    feed_idx: usize,
    pos: usize,
}

impl Ord for TopKCursor {
    fn cmp(&self, other: &Self) -> Ordering {
        self.published
            .cmp(&other.published)
            .then_with(|| other.feed_idx.cmp(&self.feed_idx))
            .then_with(|| other.pos.cmp(&self.pos))
    }
}

impl PartialOrd for TopKCursor {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct CatalogState {
    /// Insertion order of `sources`.
    order: Vec<String>,
    sources: HashMap<String, FeedSource>,
    /// Optional descending-by-`published` index map ONLY for legacy feeds loaded from
    /// disk whose `items` were not already sorted newest-first. Preserves exact on-disk
    /// order for `get_all()` while guaranteeing O(K log F) top-K merges and cutoff pruning.
    unsorted_indices: HashMap<String, Vec<usize>>,
    source_epochs: HashMap<String, u64>,
    provisional_feeds: HashMap<String, ProvisionalFeed>,
    next_source_epoch: u64,
    max_items_per_feed: usize,
    dirty_generation: u64,
    persisted_generation: u64,
    batch_depth: usize,
    closed: bool,
    flush_scheduled: bool,
}

impl CatalogState {
    fn new() -> Self {
        Self {
            order: Vec::new(),
            sources: HashMap::new(),
            unsorted_indices: HashMap::new(),
            source_epochs: HashMap::new(),
            provisional_feeds: HashMap::new(),
            next_source_epoch: 0,
            max_items_per_feed: FeedDefaults::MAX_ITEMS_PER_FEED,
            dirty_generation: 0,
            persisted_generation: 0,
            batch_depth: 0,
            closed: false,
            flush_scheduled: false,
        }
    }

    fn allocate_epoch(&mut self) -> u64 {
        self.next_source_epoch += 1;
        self.next_source_epoch
    }

    fn is_current(&self, source_id: &str, epoch: u64) -> bool {
        self.sources.contains_key(source_id)
            && self.source_epochs.get(source_id).copied() == Some(epoch)
    }

    fn ordered_snapshot(&self) -> Vec<FeedSource> {
        self.order
            .iter()
            .filter_map(|id| self.sources.get(id).cloned())
            .collect()
    }

    fn unread_count_for(&self, id: &str, src: &FeedSource, cutoff: Timestamp) -> usize {
        if let Some(indices) = self.unsorted_indices.get(id) {
            let mut count = 0usize;
            for &idx in indices {
                let item = &src.items[idx];
                if item.published < cutoff {
                    break;
                }
                if !item.read {
                    count += 1;
                }
            }
            count
        } else {
            let mut count = 0usize;
            for item in &src.items {
                if item.published < cutoff {
                    break;
                }
                if !item.read {
                    count += 1;
                }
            }
            count
        }
    }

    fn summary_for(&self, id: &str, src: &FeedSource, cutoff: Timestamp) -> FeedSourceSummary {
        FeedSourceSummary {
            id: id.to_string(),
            url: src.url.clone(),
            resolved_feed_url: src.resolved_feed_url.clone(),
            title: src.title.clone(),
            category: src.category.clone(),
            enabled: src.enabled,
            last_updated: src.last_updated,
            last_error: src.last_error.clone(),
            http_etag: src.http_etag.clone(),
            http_last_modified: src.http_last_modified.clone(),
            unread_count: self.unread_count_for(id, src, cutoff),
            item_count: src.items.len(),
        }
    }

    fn collect_top_k(
        &self,
        category_filter: Option<&str>,
        limit: usize,
        cutoff: Timestamp,
    ) -> Vec<FeedItem> {
        if limit == 0 {
            return Vec::new();
        }

        // Gather references to matching feeds in deterministic catalog order (`self.order`).
        let mut feeds: Vec<(&[FeedItem], Option<&[usize]>)> = Vec::new();
        let mut total_items = 0usize;
        for id in &self.order {
            let Some(src) = self.sources.get(id) else {
                continue;
            };
            if let Some(cat) = category_filter
                && src.category != cat
            {
                continue;
            }
            if src.items.is_empty() {
                continue;
            }
            let order = self.unsorted_indices.get(id).map(Vec::as_slice);
            let first = match order {
                Some(indices) => &src.items[indices[0]],
                None => &src.items[0],
            };
            // Since the feed view is sorted descending, if its newest item is already
            // older than `cutoff`, the entire feed has zero visible items.
            if first.published < cutoff {
                continue;
            }
            total_items = total_items.saturating_add(src.items.len());
            feeds.push((src.items.as_slice(), order));
        }

        if feeds.is_empty() {
            return Vec::new();
        }

        // Single matching feed fast-path: zero heap allocation.
        if feeds.len() == 1 {
            let (items, order) = feeds[0];
            return Self::take_feed_top_k(items, order, limit, cutoff);
        }

        let mut initial = Vec::with_capacity(feeds.len());
        for (feed_idx, &(items, order)) in feeds.iter().enumerate() {
            let first = match order {
                Some(indices) => &items[indices[0]],
                None => &items[0],
            };
            initial.push(TopKCursor {
                published: first.published,
                feed_idx,
                pos: 0,
            });
        }
        let mut heap = BinaryHeap::from(initial);

        let mut out = Vec::with_capacity(limit.min(total_items));
        while let Some(top) = heap.pop() {
            let (items, order) = feeds[top.feed_idx];
            let item = match order {
                Some(indices) => &items[indices[top.pos]],
                None => &items[top.pos],
            };
            out.push(item.clone());
            if out.len() >= limit {
                break;
            }
            let next_pos = top.pos + 1;
            let len = order.map_or(items.len(), <[usize]>::len);
            if next_pos < len {
                let next_item = match order {
                    Some(indices) => &items[indices[next_pos]],
                    None => &items[next_pos],
                };
                if next_item.published >= cutoff {
                    heap.push(TopKCursor {
                        published: next_item.published,
                        feed_idx: top.feed_idx,
                        pos: next_pos,
                    });
                }
            }
        }
        out
    }

    fn take_feed_top_k(
        items: &[FeedItem],
        order: Option<&[usize]>,
        limit: usize,
        cutoff: Timestamp,
    ) -> Vec<FeedItem> {
        if limit == 0 || items.is_empty() {
            return Vec::new();
        }
        match order {
            Some(indices) => indices
                .iter()
                .map(|&idx| &items[idx])
                .take_while(|it| it.published >= cutoff)
                .take(limit)
                .cloned()
                .collect(),
            None => items
                .iter()
                .take_while(|it| it.published >= cutoff)
                .take(limit)
                .cloned()
                .collect(),
        }
    }
}

pub struct FeedManager {
    path: PathBuf,
    http: Arc<dyn HttpClient>,
    state: Mutex<CatalogState>,
    write_lock: Mutex<()>,
    flush_delay: Duration,
    flush_cancel: CancellationToken,
    events: broadcast::Sender<FeedEvent>,
    /// Set when the file on disk could not be read or copied: never overwrite it.
    read_only: bool,
    load_problem: Option<String>,
}

impl FeedManager {
    pub fn new(path: PathBuf, http: Arc<dyn HttpClient>) -> Arc<Self> {
        Self::with_flush_delay(path, http, Duration::from_secs(2))
    }

    pub fn with_flush_delay(
        path: PathBuf,
        http: Arc<dyn HttpClient>,
        flush_delay: Duration,
    ) -> Arc<Self> {
        // Capacity 2048 accommodates 500+ feed refresh bursts without lagging/dropping events.
        let (events, _) = broadcast::channel(2048);
        let mut mgr = Self {
            path,
            http,
            state: Mutex::new(CatalogState::new()),
            write_lock: Mutex::new(()),
            flush_delay,
            flush_cancel: CancellationToken::new(),
            events,
            read_only: false,
            load_problem: None,
        };
        mgr.load_problem = mgr.load();
        Arc::new(mgr)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<FeedEvent> {
        self.events.subscribe()
    }

    fn emit(&self, event: FeedEvent) {
        let _ = self.events.send(event);
    }

    /// Announce that a refresh was abandoned and return the matching error.
    fn refresh_cancelled(&self, source_id: &str, url: &str) -> FeedError {
        self.emit(FeedEvent::FeedRefreshCancelled {
            source_id: source_id.to_string(),
            url: url.to_string(),
        });
        FeedError::Cancelled
    }

    pub fn set_max_items_per_feed(&self, limit: usize) -> Result<(), FeedError> {
        if !(1..=FeedDefaults::MAX_SUPPORTED_ITEMS_PER_FEED).contains(&limit) {
            return Err(FeedError::Generic(
                "Limite articoli per feed non valido".to_string(),
            ));
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.max_items_per_feed = limit;
        Ok(())
    }

    pub fn has_pending_changes(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.dirty_generation != st.persisted_generation
    }

    /// Load the catalog; a damaged file is copied aside before it can be overwritten.
    /// Returns the problem to report to the user, if any.
    fn load(&mut self) -> Option<String> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                info!(
                    "File feed non trovato, raccolta vuota: {}",
                    self.path.display()
                );
                return None;
            }
            Err(err) => {
                warn!("File feed non leggibile: {err}");
                self.read_only = true;
                return Some(format!(
                    "{} non è leggibile ({err}): le modifiche non verranno salvate.",
                    self.path.display()
                ));
            }
        };
        let (sources, warnings) = match std::str::from_utf8(&bytes) {
            Ok(text) => deserialize_catalog_str(text),
            Err(err) => (Vec::new(), vec![format!("File feed non UTF-8: {err}")]),
        };
        for w in &warnings {
            warn!("{w}");
        }
        let problem = (!warnings.is_empty()).then(|| match back_up_damaged_file(&self.path) {
            Ok(backup) => {
                warn!("Copia del file feed conservata in {}", backup.display());
                format!(
                    "Copia: {}",
                    backup.file_name().unwrap_or_default().to_string_lossy()
                )
            }
            Err(err) => {
                error!("Copia del file feed danneggiato non riuscita: {err}");
                self.read_only = true;
                "File feed danneggiato e copia non riuscita: le modifiche non verranno salvate."
                    .to_string()
            }
        });

        let st = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        for src in sources {
            let id = src.id();
            if !st.sources.contains_key(&id) {
                st.order.push(id.clone());
            }
            let epoch = st.allocate_epoch();
            if !is_items_sorted_desc(&src.items) {
                let mut indices: Vec<usize> = (0..src.items.len()).collect();
                indices.sort_by_key(|&i| std::cmp::Reverse(src.items[i].published));
                st.unsorted_indices.insert(id.clone(), indices);
            } else {
                st.unsorted_indices.remove(&id);
            }
            st.sources.insert(id.clone(), src);
            st.source_epochs.insert(id, epoch);
        }
        problem
    }

    /// Problem found while loading the catalog, to be shown once to the user.
    pub fn load_problem(&self) -> Option<&str> {
        self.load_problem.as_deref()
    }

    fn persist_catalog(&self, catalog: &[FeedSource]) -> Result<(), FeedError> {
        if self.read_only {
            return Err(FeedError::Generic(
                "Il file dei feed non è leggibile e non viene sovrascritto".to_string(),
            ));
        }
        let json = serialize_catalog(catalog.iter())
            .map_err(|e| FeedError::Generic(format!("Impossibile serializzare i feed: {e}")))?;
        atomic_write_text(&self.path, &json)
            .map_err(|e| FeedError::Generic(format!("Impossibile salvare i feed: {e}")))
    }

    /// Write any pending in-memory changes atomically to disk.
    pub fn flush(&self) -> Result<(), FeedError> {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (generation, catalog) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.dirty_generation == st.persisted_generation {
                return Ok(());
            }
            (st.dirty_generation, st.ordered_snapshot())
        };
        self.persist_catalog(&catalog)?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.persisted_generation = st.persisted_generation.max(generation);
        Ok(())
    }

    fn schedule_flush(self: &Arc<Self>) {
        let should_spawn = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed
                || st.batch_depth > 0
                || st.flush_scheduled
                || st.dirty_generation == st.persisted_generation
            {
                false
            } else {
                st.flush_scheduled = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        let mgr = Arc::clone(self);
        let delay = self.flush_delay;
        let cancel = self.flush_cancel.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {},
                    _ = tokio::time::sleep(delay) => {
                        {
                            let mut st = mgr.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.flush_scheduled = false;
                        }
                        if let Err(err) = mgr.flush() {
                            error!("Salvataggio differito dei feed non riuscito: {err}");
                        }
                    }
                }
            });
        } else {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.flush_scheduled = false;
        }
    }

    /// Stop deferred timers and flush all pending changes synchronously.
    pub fn close(&self) {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            st.flush_scheduled = false;
        }
        self.flush_cancel.cancel();
        if let Err(err) = self.flush() {
            error!("Salvataggio finale dei feed non riuscito: {err}");
        }
    }

    /// Transactional add: persists atomically before committing in memory.
    pub fn add(&self, url: &str, title: &str) -> Result<FeedSource, FeedError> {
        let normalized = url.trim();
        if normalized.is_empty() {
            return Err(FeedError::Generic("URL vuoto non valido".to_string()));
        }

        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (generation, mut candidate, source) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.sources.values().any(|s| s.url == normalized) {
                return Err(FeedError::Duplicate(normalized.to_string()));
            }
            let title_str = if title.is_empty() { normalized } else { title };
            let source = FeedSource::new(normalized, title_str);
            let mut cat = st.ordered_snapshot();
            cat.push(source.clone());
            (st.dirty_generation, cat, source)
        };

        self.persist_catalog(&candidate)?;
        let source_id = source.id();
        candidate.clear();

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.persisted_generation = st.persisted_generation.max(generation);
            let epoch = st.allocate_epoch();
            st.order.push(source_id.clone());
            st.unsorted_indices.remove(&source_id);
            st.sources.insert(source_id.clone(), source.clone());
            st.source_epochs.insert(source_id.clone(), epoch);
        }

        info!("Feed aggiunto: {normalized}");
        Ok(source)
    }

    /// Transactional remove: persists atomically before removing from memory.
    pub fn remove(&self, source_id: &str) -> Result<(), FeedError> {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (generation, candidate, removed_url) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let removed = st
                .sources
                .get(source_id)
                .ok_or_else(|| FeedError::NotFound(source_id.to_string()))?;
            let cat: Vec<FeedSource> = st
                .order
                .iter()
                .filter(|id| id.as_str() != source_id)
                .filter_map(|id| st.sources.get(id).cloned())
                .collect();
            (st.dirty_generation, cat, removed.url.clone())
        };

        self.persist_catalog(&candidate)?;

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.persisted_generation = st.persisted_generation.max(generation);
            st.sources.remove(source_id);
            st.unsorted_indices.remove(source_id);
            st.provisional_feeds.remove(source_id);
            st.source_epochs.remove(source_id);
            st.order.retain(|id| id != source_id);
        }

        info!("Feed rimosso: {removed_url}");
        Ok(())
    }

    /// Transactional metadata update: persists before committing.
    pub fn update_feed(
        &self,
        source_id: &str,
        title: &str,
        category: &str,
        enabled: bool,
    ) -> Result<FeedSource, FeedError> {
        let cleaned_title = title.trim();
        let cleaned_category = category.trim();
        if cleaned_title.is_empty() {
            return Err(FeedError::Generic(
                "Il nuovo titolo non può essere vuoto".to_string(),
            ));
        }

        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (generation, mut candidate) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.sources.contains_key(source_id) {
                return Err(FeedError::NotFound(source_id.to_string()));
            }
            (st.dirty_generation, st.ordered_snapshot())
        };

        for src in &mut candidate {
            if src.id() == source_id {
                src.title = cleaned_title.to_string();
                src.category = cleaned_category.to_string();
                src.enabled = enabled;
            }
        }
        self.persist_catalog(&candidate)?;

        let snapshot = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.persisted_generation = st.persisted_generation.max(generation);
            // Re-read current source so concurrent refresh items are preserved!
            let current = st
                .sources
                .get_mut(source_id)
                .ok_or_else(|| FeedError::NotFound(source_id.to_string()))?;
            current.title = cleaned_title.to_string();
            current.category = cleaned_category.to_string();
            current.enabled = enabled;
            current.clone()
        };

        Ok(snapshot)
    }

    /// Mark an article as read in memory and schedule a debounced flush.
    pub fn mark_read(self: &Arc<Self>, source_id: &str, item_id: &str) -> Result<(), FeedError> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let source = st
                .sources
                .get_mut(source_id)
                .ok_or_else(|| FeedError::NotFound(source_id.to_string()))?;
            if !source.mark_read(item_id) {
                return Err(FeedError::Generic(format!(
                    "Articolo non trovato: {item_id}"
                )));
            }
            st.dirty_generation += 1;
        }
        self.schedule_flush();
        Ok(())
    }

    /// Mark an article as read if it was still unread, scheduling a debounced flush only
    /// on an actual transition, and report whether it fell inside the 48h visibility window.
    pub fn mark_read_if_unread(
        self: &Arc<Self>,
        source_id: &str,
        item_id: &str,
        now: Timestamp,
    ) -> Result<MarkReadOutcome, FeedError> {
        let outcome = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let source = st
                .sources
                .get_mut(source_id)
                .ok_or_else(|| FeedError::NotFound(source_id.to_string()))?;
            let outcome = source
                .mark_read_at(item_id, now)
                .ok_or_else(|| FeedError::Generic(format!("Articolo non trovato: {item_id}")))?;
            if outcome != MarkReadOutcome::AlreadyRead {
                st.dirty_generation += 1;
            }
            outcome
        };
        if outcome != MarkReadOutcome::AlreadyRead {
            self.schedule_flush();
        }
        Ok(outcome)
    }

    pub fn get(&self, source_id: &str) -> Result<FeedSource, FeedError> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.sources
            .get(source_id)
            .cloned()
            .ok_or_else(|| FeedError::NotFound(source_id.to_string()))
    }

    pub fn get_all(&self) -> Vec<FeedSource> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ordered_snapshot()
    }

    /// Single-lock metadata snapshot of every source, sorted unique categories, and total
    /// unread count with zero `FeedItem` clones.
    pub fn get_source_summaries(&self, now: Timestamp) -> CatalogSummary {
        let cutoff = age_cutoff(now);
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut sources = Vec::with_capacity(st.order.len());
        let mut cat_set: BTreeSet<&str> = BTreeSet::new();
        let mut total_unread = 0usize;
        for id in &st.order {
            let Some(src) = st.sources.get(id) else {
                continue;
            };
            let summary = st.summary_for(id, src, cutoff);
            total_unread += summary.unread_count;
            if !src.category.is_empty() {
                cat_set.insert(src.category.as_str());
            }
            sources.push(summary);
        }
        let categories = cat_set.into_iter().map(str::to_string).collect();
        CatalogSummary {
            sources,
            categories,
            total_unread,
        }
    }

    /// Lightweight metadata summary for a single source (zero `FeedItem` clones).
    pub fn get_source_summary(
        &self,
        source_id: &str,
        now: Timestamp,
    ) -> Result<FeedSourceSummary, FeedError> {
        let cutoff = age_cutoff(now);
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let src = st
            .sources
            .get(source_id)
            .ok_or_else(|| FeedError::NotFound(source_id.to_string()))?;
        Ok(st.summary_for(source_id, src, cutoff))
    }

    /// Count enabled sources without cloning any source or item.
    pub fn enabled_source_count(&self) -> usize {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.sources.values().filter(|s| s.enabled).count()
    }

    pub fn get_categories(&self) -> Vec<String> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let set: BTreeSet<String> = st
            .sources
            .values()
            .filter(|s| !s.category.is_empty())
            .map(|s| s.category.clone())
            .collect();
        set.into_iter().collect()
    }

    pub fn total_unread_count(&self, now: Timestamp) -> usize {
        let cutoff = age_cutoff(now);
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.sources
            .iter()
            .map(|(id, src)| st.unread_count_for(id, src, cutoff))
            .sum()
    }

    pub fn get_items_for_feed(
        &self,
        source_id: &str,
        limit: usize,
        now: Timestamp,
    ) -> Result<Vec<FeedItem>, FeedError> {
        let cutoff = age_cutoff(now);
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let src = st
            .sources
            .get(source_id)
            .ok_or_else(|| FeedError::NotFound(source_id.to_string()))?;
        let order = st.unsorted_indices.get(source_id).map(Vec::as_slice);
        Ok(CatalogState::take_feed_top_k(
            &src.items, order, limit, cutoff,
        ))
    }

    pub fn get_items_by_category(
        &self,
        category: &str,
        limit: usize,
        now: Timestamp,
    ) -> Vec<FeedItem> {
        let cutoff = age_cutoff(now);
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.collect_top_k(Some(category), limit, cutoff)
    }

    pub fn get_all_items(&self, limit: usize, now: Timestamp) -> Vec<FeedItem> {
        let cutoff = age_cutoff(now);
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.collect_top_k(None, limit, cutoff)
    }

    async fn fetch_effective_url(
        &self,
        target: &mut SourceFetchTarget,
        url: &str,
        cancel: &CancellationToken,
        now: Timestamp,
    ) -> Result<FeedFetchResult, FeedError> {
        match fetch_and_parse_resolved(
            self.http.as_ref(),
            url,
            &target.id,
            None,
            &target.http_etag,
            &target.http_last_modified,
            cancel.clone(),
            now,
        )
        .await
        {
            Ok(res) => Ok(res),
            Err(FeedError::Cancelled) => Err(FeedError::Cancelled),
            Err(err) => {
                if (target.http_etag.is_empty() && target.http_last_modified.is_empty())
                    || err.is_transient()
                {
                    return Err(err);
                }
                info!("Richiesta condizionale fallita per {url}; riprovo senza validator");
                target.http_etag.clear();
                target.http_last_modified.clear();
                if cancel.is_cancelled() {
                    return Err(FeedError::Cancelled);
                }
                fetch_and_parse_resolved(
                    self.http.as_ref(),
                    url,
                    &target.id,
                    None,
                    "",
                    "",
                    cancel.clone(),
                    now,
                )
                .await
            }
        }
    }

    /// Fetch a source. The second value is set when the result comes from a
    /// provisional feed: the time to look for the main one again.
    async fn fetch_source(
        &self,
        target: &mut SourceFetchTarget,
        provisional: Option<&ProvisionalFeed>,
        cancel: &CancellationToken,
        now: Timestamp,
    ) -> Result<(FeedFetchResult, Option<Timestamp>), FeedError> {
        if let Some(feed) = provisional {
            debug!("Uso feed provvisorio per {}: {}", target.url, feed.url);
            let request = FeedRequest {
                url: &feed.url,
                timeout_secs: FeedDefaults::REQUEST_TIMEOUT_SECONDS,
                etag: &feed.etag,
                last_modified: &feed.last_modified,
                max_bytes: FeedDefaults::MAX_FEED_BYTES,
            };
            match fetch_feed_only(self.http.as_ref(), request, &target.id, cancel.clone(), now)
                .await
            {
                Ok(res) => return Ok((res, Some(feed.retry_at))),
                Err(FeedError::Cancelled) => return Err(FeedError::Cancelled),
                // Do not add requests to a host that asks to slow down.
                Err(err) if err.status_code() == Some(429) => return Err(err),
                Err(err) => info!(
                    "Feed provvisorio non più valido per {} ({err}); rifaccio discovery",
                    target.url
                ),
            }
        }
        let result = self.fetch_main_source(target, cancel, now).await?;
        let retry_at = result.provisional.then(|| now + PROVISIONAL_FEED_LIFETIME);
        Ok((result, retry_at))
    }

    async fn fetch_main_source(
        &self,
        target: &mut SourceFetchTarget,
        cancel: &CancellationToken,
        now: Timestamp,
    ) -> Result<FeedFetchResult, FeedError> {
        let cached_url = target.resolved_feed_url.trim().to_string();
        if !cached_url.is_empty() {
            debug!("Uso feed cached per {}: {cached_url}", target.url);
            match self
                .fetch_effective_url(target, &cached_url, cancel, now)
                .await
            {
                Ok(res) => return Ok(res),
                Err(FeedError::Cancelled) => return Err(FeedError::Cancelled),
                Err(err) => {
                    if !err.invalidates_cached_url() {
                        return Err(err);
                    }
                    info!(
                        "Feed cached non più valido per {} ({err}); rifaccio discovery",
                        target.url
                    );
                    target.resolved_feed_url.clear();
                    target.http_etag.clear();
                    target.http_last_modified.clear();
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(FeedError::Cancelled);
        }
        let original_url = target.url.clone();
        self.fetch_effective_url(target, &original_url, cancel, now)
            .await
    }

    /// Update cached feed URL & HTTP validators in place, returning `true` if any value changed.
    fn store_fetch_metadata(
        source: &mut FeedSource,
        result: &FeedFetchResult,
        provisional: bool,
    ) -> bool {
        if provisional {
            let changed = !source.resolved_feed_url.is_empty()
                || !source.http_etag.is_empty()
                || !source.http_last_modified.is_empty();
            source.resolved_feed_url.clear();
            source.http_etag.clear();
            source.http_last_modified.clear();
            return changed;
        }
        let next_resolved = if !result.resolved_url.is_empty() && result.resolved_url != source.url
        {
            result.resolved_url.as_str()
        } else {
            ""
        };
        let mut changed = false;
        if source.resolved_feed_url != next_resolved {
            source.resolved_feed_url.clear();
            source.resolved_feed_url.push_str(next_resolved);
            changed = true;
        }
        if source.http_etag != result.etag {
            source.http_etag.clear();
            source.http_etag.push_str(&result.etag);
            changed = true;
        }
        if source.http_last_modified != result.last_modified {
            source.http_last_modified.clear();
            source.http_last_modified.push_str(&result.last_modified);
            changed = true;
        }
        changed
    }

    /// Look for the main feed at the next refresh, without waiting for the
    /// provisional one to expire.
    pub fn retry_main_feed(&self, source_id: &str) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.provisional_feeds.remove(source_id);
    }

    /// Refresh a single feed source asynchronously with cancellation & epoch guards.
    pub async fn refresh(
        self: &Arc<Self>,
        source_id: &str,
        cancel: CancellationToken,
    ) -> Result<usize, FeedError> {
        self.refresh_at(source_id, cancel, Timestamp::now()).await
    }

    pub async fn refresh_at(
        self: &Arc<Self>,
        source_id: &str,
        cancel: CancellationToken,
        now: Timestamp,
    ) -> Result<usize, FeedError> {
        if cancel.is_cancelled() {
            return Err(FeedError::Cancelled);
        }
        let (mut target, epoch, in_use) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let src = st
                .sources
                .get(source_id)
                .ok_or_else(|| FeedError::NotFound(source_id.to_string()))?;
            let target = SourceFetchTarget {
                id: source_id.to_string(),
                url: src.url.clone(),
                resolved_feed_url: src.resolved_feed_url.clone(),
                http_etag: src.http_etag.clone(),
                http_last_modified: src.http_last_modified.clone(),
            };
            let ep = st.source_epochs.get(source_id).copied().unwrap_or(0);
            let in_use = st
                .provisional_feeds
                .get(source_id)
                // The upper bound covers a clock set back in the meantime.
                .filter(|feed| {
                    now < feed.retry_at && feed.retry_at <= now + PROVISIONAL_FEED_LIFETIME
                })
                .cloned();
            (target, ep, in_use)
        };

        self.emit(FeedEvent::FeedRefreshStarted {
            source_id: source_id.to_string(),
            url: target.url.clone(),
        });

        let fetched = self
            .fetch_source(&mut target, in_use.as_ref(), &cancel, now)
            .await;
        let (mut result, retry_at) = match fetched {
            Ok(fetched) => fetched,
            Err(FeedError::Cancelled) => {
                return Err(self.refresh_cancelled(source_id, &target.url));
            }
            Err(err) => {
                let stale = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.is_current(source_id, epoch) {
                        // Only a network failure says nothing about this feed.
                        if !err.stops_discovery() || err.status_code().is_some() {
                            st.provisional_feeds.remove(source_id);
                        }
                        if let Some(current) = st.sources.get_mut(source_id) {
                            // `last_error` stays in memory only (does NOT mark dirty).
                            current.last_error = err.to_string();
                        }
                        false
                    } else {
                        true
                    }
                };
                if stale {
                    return Err(self.refresh_cancelled(source_id, &target.url));
                }
                self.emit(FeedEvent::FeedRefreshFailed {
                    source_id: source_id.to_string(),
                    error: err.to_string(),
                });
                error!("Refresh fallito per {}: {err}", target.url);
                return Err(err);
            }
        };

        if cancel.is_cancelled() {
            return Err(self.refresh_cancelled(source_id, &target.url));
        }

        let visible_items = if result.not_modified {
            None
        } else {
            let cutoff = age_cutoff(now);
            let limit = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.max_items_per_feed
            };
            let mut filtered: Vec<FeedItem> = std::mem::take(&mut result.items)
                .into_iter()
                .filter(|it| it.published >= cutoff)
                .collect();
            filtered.sort_by_key(|a| std::cmp::Reverse(a.published));
            filtered.truncate(limit);
            Some(filtered)
        };

        let provisional = retry_at.map(|retry_at| ProvisionalFeed {
            url: result.resolved_url.clone(),
            etag: result.etag.clone(),
            last_modified: result.last_modified.clone(),
            retry_at,
        });

        let commit = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.is_current(source_id, epoch) {
                None
            } else if let Some(current) = st.sources.get_mut(source_id) {
                let first_fetch = current.last_updated.is_none();
                let (new_count, changed) = if result.not_modified {
                    let meta_changed =
                        Self::store_fetch_metadata(current, &result, provisional.is_some());
                    current.last_updated = Some(now);
                    current.last_error.clear();
                    (0, meta_changed)
                } else {
                    if current.title.is_empty() || current.title == current.url {
                        current.title = result.title.clone();
                    }
                    Self::store_fetch_metadata(current, &result, provisional.is_some());
                    let count =
                        current.replace_items_counting(visible_items.unwrap_or_default(), now);
                    (count, true)
                };
                let summary = CommitSummary {
                    url: current.url.clone(),
                    title: current.title.clone(),
                    total_count: current.items.len(),
                    new_count,
                    first_fetch,
                };
                if !result.not_modified {
                    // `replace_items_counting` guarantees descending `published` order.
                    st.unsorted_indices.remove(source_id);
                }
                match provisional {
                    Some(feed) => {
                        st.provisional_feeds.insert(source_id.to_string(), feed);
                    }
                    None => {
                        st.provisional_feeds.remove(source_id);
                    }
                }
                if changed {
                    st.dirty_generation += 1;
                }
                Some(summary)
            } else {
                None
            }
        };

        let Some(summary) = commit else {
            return Err(self.refresh_cancelled(source_id, &target.url));
        };

        self.schedule_flush();

        let new_count = summary.new_count;
        self.emit(FeedEvent::FeedRefreshCompleted {
            source_id: source_id.to_string(),
            url: summary.url.clone(),
            title: summary.title.clone(),
            new_count,
            total_count: summary.total_count,
            not_modified: result.not_modified,
        });

        if new_count > 0 && !summary.first_fetch {
            self.emit(FeedEvent::NewItemsAvailable {
                source_id: source_id.to_string(),
                source_title: if summary.title.is_empty() {
                    summary.url.clone()
                } else {
                    summary.title.clone()
                },
                count: new_count,
            });
        }

        if result.not_modified {
            info!("Feed {} non modificato (HTTP 304)", summary.url);
            Ok(0)
        } else {
            info!(
                "Feed {} aggiornato: {} nuovi articoli",
                summary.url, new_count
            );
            Ok(new_count)
        }
    }

    /// Refresh all enabled sources concurrently (bounded to `REFRESH_MAX_WORKERS = 4`),
    /// suppressing per-feed debounced writes and performing one single flush at the end.
    pub async fn refresh_all<F>(
        self: &Arc<Self>,
        mut progress_cb: F,
        cancel: CancellationToken,
    ) -> RefreshAllReport
    where
        F: FnMut(&str, usize, usize),
    {
        let targets: Vec<(String, String)> = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.order
                .iter()
                .filter_map(|id| {
                    let s = st.sources.get(id)?;
                    s.enabled.then(|| (id.clone(), s.url.clone()))
                })
                .collect()
        };
        let total = targets.len();
        if total == 0 {
            return RefreshAllReport {
                success: 0,
                failed: 0,
                cancelled: 0,
                errors: Vec::new(),
            };
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.batch_depth += 1;
        }

        let sem = Arc::new(Semaphore::new(FeedDefaults::REFRESH_MAX_WORKERS.min(total)));
        let mut join_set = JoinSet::new();

        for (sid, url) in targets {
            let mgr = Arc::clone(self);
            let permit_sem = Arc::clone(&sem);
            let token = cancel.clone();
            join_set.spawn(async move {
                if token.is_cancelled() {
                    return (sid, url, Err(FeedError::Cancelled));
                }
                let Ok(_permit) = permit_sem.acquire_owned().await else {
                    return (sid, url, Err(FeedError::Cancelled));
                };
                let res = mgr.refresh(&sid, token).await;
                (sid, url, res)
            });
        }

        let mut success = 0usize;
        let mut cancelled = 0usize;
        let mut errors = Vec::new();
        let mut completed = 0usize;

        while let Some(joined) = join_set.join_next().await {
            completed += 1;
            match joined {
                Ok((sid, url, res)) => {
                    match res {
                        Ok(_) => success += 1,
                        Err(FeedError::Cancelled) => cancelled += 1,
                        Err(err) => errors.push(format!("{url}: {err}")),
                    }
                    progress_cb(&sid, completed, total);
                }
                Err(join_err) => {
                    errors.push(format!("Task refresh fallito: {join_err}"));
                    progress_cb("", completed, total);
                }
            }
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.batch_depth = st.batch_depth.saturating_sub(1);
        }
        if let Err(err) = self.flush() {
            error!("Salvataggio dei feed dopo l'aggiornamento non riuscito: {err}");
        }

        RefreshAllReport {
            success,
            failed: errors.len(),
            cancelled,
            errors,
        }
    }
}
