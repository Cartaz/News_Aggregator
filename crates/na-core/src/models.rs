//! Core domain models: `FeedItem` and `FeedSource`.

use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use url::{ParseError, Url};

use crate::constants::FeedDefaults;
use crate::item_identity::{
    canonicalize_url, fallback_identity_key, make_feed_id, make_item_id, strip_tracking_params,
};

/// Single feed article with stable GUID/URL/fallback identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedItem {
    pub id: String,
    pub source_id: String,
    pub title: String,
    pub link: String,
    pub summary: String,
    pub published: Timestamp,
    pub author: String,
    pub read: bool,
    pub guid: String,
}

impl FeedItem {
    pub fn from_raw(
        source_id: impl Into<String>,
        title: impl Into<String>,
        link: &str,
        summary: impl Into<String>,
        published: Timestamp,
        author: impl Into<String>,
        guid: &str,
    ) -> Self {
        let source_id = source_id.into();
        let title = title.into();
        let id = make_item_id(&source_id, &title, link, published, guid);
        Self {
            id,
            source_id,
            title,
            link: strip_tracking_params(link),
            summary: summary.into(),
            published,
            author: author.into(),
            read: false,
            guid: guid.trim().to_string(),
        }
    }
}

/// Outcome of attempting to mark an existing item as read at a given timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkReadOutcome {
    /// The item was already marked read; no state changed.
    AlreadyRead,
    /// The item transitioned from unread to read within the 48-hour visibility window.
    MarkedVisibleUnread,
    /// The item transitioned from unread to read, but was already older than the 48-hour cutoff.
    MarkedExpired,
}

/// Lightweight metadata-only summary of a `FeedSource` (zero `FeedItem`s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedSourceSummary {
    pub id: String,
    pub url: String,
    pub resolved_feed_url: String,
    pub title: String,
    pub category: String,
    pub enabled: bool,
    pub last_updated: Option<Timestamp>,
    pub last_error: String,
    pub http_etag: String,
    pub http_last_modified: String,
    pub unread_count: usize,
    pub item_count: usize,
}

impl FeedSourceSummary {
    /// Display title shown in UI navigation and article rows (falls back to `url`).
    pub fn display_title(&self) -> &str {
        if self.title.is_empty() {
            &self.url
        } else {
            &self.title
        }
    }
}

/// Single-pass metadata snapshot of the whole feed catalog (zero `FeedItem` clones).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSummary {
    pub sources: Vec<FeedSourceSummary>,
    pub categories: Vec<String>,
    pub total_unread: usize,
}

/// Returns `true` when `items` is already ordered newest-first (`published` descending).
pub fn is_items_sorted_desc(items: &[FeedItem]) -> bool {
    items.windows(2).all(|w| w[0].published >= w[1].published)
}

/// User-configured RSS/Atom feed source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedSource {
    pub url: String,
    pub title: String,
    pub enabled: bool,
    pub last_updated: Option<Timestamp>,
    pub last_error: String,
    pub items: Vec<FeedItem>,
    pub category: String,
    pub resolved_feed_url: String,
    pub http_etag: String,
    pub http_last_modified: String,
}

impl FeedSource {
    pub fn new(url: impl Into<String>, title: impl Into<String>) -> Self {
        let url = url.into();
        let title_str = title.into();
        Self {
            title: title_str,
            url,
            enabled: true,
            last_updated: None,
            last_error: String::new(),
            items: Vec::new(),
            category: String::new(),
            resolved_feed_url: String::new(),
            http_etag: String::new(),
            http_last_modified: String::new(),
        }
    }

    pub fn id(&self) -> String {
        make_feed_id(&self.url)
    }

    /// Count unread items within the 48-hour visibility window relative to `now`.
    pub fn unread_count(&self, now: Timestamp) -> usize {
        let cutoff = age_cutoff(now);
        self.items
            .iter()
            .filter(|item| !item.read && item.published >= cutoff)
            .count()
    }

    /// Build a lightweight metadata-only summary of this source (zero `FeedItem` clones).
    pub fn summary(&self, now: Timestamp) -> FeedSourceSummary {
        FeedSourceSummary {
            id: self.id(),
            url: self.url.clone(),
            resolved_feed_url: self.resolved_feed_url.clone(),
            title: self.title.clone(),
            category: self.category.clone(),
            enabled: self.enabled,
            last_updated: self.last_updated,
            last_error: self.last_error.clone(),
            http_etag: self.http_etag.clone(),
            http_last_modified: self.http_last_modified.clone(),
            unread_count: self.unread_count(now),
            item_count: self.items.len(),
        }
    }

    /// Replace items while preserving read state, migrating legacy IDs, maintaining
    /// newest-first (`published` descending) ordering, and never letting undated
    /// articles jump forward in time (`min(new, old)`).
    pub fn replace_items<I>(&mut self, new_items: I, now: Timestamp) -> Vec<FeedItem>
    where
        I: IntoIterator<Item = FeedItem>,
    {
        self.replace_items_inner(new_items, now, true).1
    }

    /// Like [`replace_items`](Self::replace_items), but returns only the count of
    /// brand-new articles without cloning them into a separate `Vec`.
    pub fn replace_items_counting<I>(&mut self, new_items: I, now: Timestamp) -> usize
    where
        I: IntoIterator<Item = FeedItem>,
    {
        self.replace_items_inner(new_items, now, false).0
    }

    fn replace_items_inner<I>(
        &mut self,
        new_items: I,
        now: Timestamp,
        collect_brand_new: bool,
    ) -> (usize, Vec<FeedItem>)
    where
        I: IntoIterator<Item = FeedItem>,
    {
        let new_items: Vec<FeedItem> = new_items.into_iter().collect();
        let mut link_uses: HashMap<String, (usize, usize)> = HashMap::new();
        // Earlier releases stored relative links as they were.
        let feed_url = if self.resolved_feed_url.is_empty() {
            &self.url
        } else {
            &self.resolved_feed_url
        };
        let base = Url::parse(feed_url).ok();
        let absolute = |link: &str| match &base {
            Some(base) if Url::parse(link) == Err(ParseError::RelativeUrlWithoutBase) => base
                .join(link)
                .map_or_else(|_| link.to_string(), |url| url.to_string()),
            _ => link.to_string(),
        };
        let old_key = |item: &FeedItem| match item.link.as_str() {
            "" => String::new(),
            link => canonicalize_url(&absolute(link)),
        };
        for item in &self.items {
            link_uses.entry(old_key(item)).or_default().0 += 1;
        }
        for item in &new_items {
            link_uses.entry(canonicalize_url(&item.link)).or_default().1 += 1;
        }

        let mut previous_by_id: HashMap<&str, &FeedItem> = HashMap::new();
        let mut previous_by_guid: HashMap<&str, &FeedItem> = HashMap::new();
        let mut previous_by_link: HashMap<String, &FeedItem> = HashMap::new();
        let mut previous_by_fallback: HashMap<String, &FeedItem> = HashMap::new();

        for item in &self.items {
            previous_by_id.insert(item.id.as_str(), item);
            if !item.guid.is_empty() {
                previous_by_guid.insert(item.guid.as_str(), item);
            }
            let canon = old_key(item);
            if !canon.is_empty() {
                previous_by_link.insert(canon, item);
            } else if item.guid.is_empty() {
                previous_by_fallback
                    .insert(fallback_identity_key(&item.title, item.published), item);
            }
        }

        let mut new_list: Vec<FeedItem> = Vec::with_capacity(new_items.len());
        let mut brand_new: Vec<FeedItem> = Vec::new();
        let mut brand_new_count = 0usize;
        let mut seen_ids: HashSet<String> = HashSet::with_capacity(new_items.len());

        for item in new_items {
            if !seen_ids.insert(item.id.clone()) {
                continue;
            }

            let canonical_link = canonicalize_url(&item.link);
            let old = previous_by_id
                .get(item.id.as_str())
                .copied()
                .or_else(|| {
                    if !item.guid.is_empty() {
                        previous_by_guid.get(item.guid.as_str()).copied()
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    // Different GUIDs on a shared link (changelogs, status pages) are
                    // different articles. The same article gained, lost or changed its
                    // GUID only if nothing else tells the two apart.
                    // Earlier releases dropped fragments and spaced titles differently.
                    let unshared = link_uses.get(&canonical_link) == Some(&(1, 1));
                    let letters = |text: &str| text.split_whitespace().collect::<String>();
                    previous_by_link
                        .get(&canonical_link)
                        .copied()
                        .filter(|old| {
                            item.guid.is_empty()
                                || old.guid.is_empty()
                                || (unshared
                                    && (!old.link.contains('#') || old.link == item.link)
                                    && letters(&old.title) == letters(&item.title))
                        })
                })
                .or_else(|| {
                    if item.guid.is_empty() && canonical_link.is_empty() {
                        let key = fallback_identity_key(&item.title, item.published);
                        previous_by_fallback.get(&key).copied()
                    } else {
                        None
                    }
                });

            if let Some(old_item) = old {
                let mut updated = item;
                updated.read = old_item.read;
                updated.published = updated.published.min(old_item.published);
                new_list.push(updated);
            } else {
                brand_new_count += 1;
                if collect_brand_new {
                    brand_new.push(item.clone());
                }
                new_list.push(item);
            }
        }

        // Preserve newest-first invariant even when undated items clamp to an older timestamp.
        if !is_items_sorted_desc(&new_list) {
            new_list.sort_by_key(|item| std::cmp::Reverse(item.published));
        }

        self.items = new_list;
        self.last_updated = Some(now);
        self.last_error.clear();
        (brand_new_count, brand_new)
    }

    pub fn mark_read(&mut self, item_id: &str) -> bool {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
            item.read = true;
            true
        } else {
            false
        }
    }

    /// Mark `item_id` read and report whether it actually transitioned from unread to read
    /// inside or outside the 48-hour visibility window at `now`. Returns `None` if not found.
    pub fn mark_read_at(&mut self, item_id: &str, now: Timestamp) -> Option<MarkReadOutcome> {
        let item = self.items.iter_mut().find(|it| it.id == item_id)?;
        if item.read {
            return Some(MarkReadOutcome::AlreadyRead);
        }
        item.read = true;
        if item.published >= age_cutoff(now) {
            Some(MarkReadOutcome::MarkedVisibleUnread)
        } else {
            Some(MarkReadOutcome::MarkedExpired)
        }
    }
}

/// 48-hour visibility cutoff relative to `now`.
pub fn age_cutoff(now: Timestamp) -> Timestamp {
    now.checked_sub(SignedDuration::from_hours(FeedDefaults::MAX_ITEM_AGE_HOURS))
        .unwrap_or(Timestamp::MIN)
}
