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

    /// Replace items while preserving read state, migrating legacy IDs, and
    /// never letting undated articles jump forward in time (`min(new, old)`).
    pub fn replace_items<I>(&mut self, new_items: I, now: Timestamp) -> Vec<FeedItem>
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

        let mut new_list: Vec<FeedItem> = Vec::new();
        let mut brand_new: Vec<FeedItem> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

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
                brand_new.push(item.clone());
                new_list.push(item);
            }
        }

        self.items = new_list;
        self.last_updated = Some(now);
        self.last_error.clear();
        brand_new
    }

    pub fn mark_read(&mut self, item_id: &str) -> bool {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
            item.read = true;
            true
        } else {
            false
        }
    }
}

/// 48-hour visibility cutoff relative to `now`.
pub fn age_cutoff(now: Timestamp) -> Timestamp {
    now.checked_sub(SignedDuration::from_hours(FeedDefaults::MAX_ITEM_AGE_HOURS))
        .unwrap_or(Timestamp::MIN)
}
