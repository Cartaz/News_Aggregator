//! Core domain models: `FeedItem` and `FeedSource`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use url::{ParseError, Url};

use crate::constants::FeedDefaults;
use crate::item_identity::{
    canonicalize_url, canonicalize_url_cow, fallback_identity_key, make_feed_id, make_item_id,
    strip_tracking_params,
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

enum ItemMatch {
    Duplicate,
    BrandNew,
    Existing(usize),
}

#[derive(Default)]
struct LinkSlot {
    old_count: usize,
    new_count: usize,
    last_old_idx: Option<usize>,
}

struct LazyFallbackIndex<'a> {
    by_link: HashMap<Cow<'a, str>, LinkSlot>,
    previous_by_fallback: HashMap<String, usize>,
    new_canonical_links: Vec<Cow<'a, str>>,
}

impl<'a> LazyFallbackIndex<'a> {
    fn build(old_items: &'a [FeedItem], new_items: &'a [FeedItem], feed_url: &str) -> Self {
        // Earlier releases stored relative links as they were.
        let mut parsed_base: Option<Option<Url>> = None;
        let old_key = |link: &'a str, parsed_base: &mut Option<Option<Url>>| -> Cow<'a, str> {
            if link.is_empty() {
                return Cow::Borrowed("");
            }
            if link.starts_with("http://") || link.starts_with("https://") {
                return canonicalize_url_cow(link);
            }
            let base = parsed_base.get_or_insert_with(|| Url::parse(feed_url).ok());
            if let Some(base) = base
                && Url::parse(link) == Err(ParseError::RelativeUrlWithoutBase)
                && let Ok(joined) = base.join(link)
            {
                return Cow::Owned(canonicalize_url(joined.as_str()));
            }
            canonicalize_url_cow(link)
        };

        let mut by_link: HashMap<Cow<'a, str>, LinkSlot> =
            HashMap::with_capacity(old_items.len() + new_items.len());
        let mut previous_by_fallback: HashMap<String, usize> = HashMap::new();

        for (idx, item) in old_items.iter().enumerate() {
            let canon = old_key(&item.link, &mut parsed_base);
            let is_empty = canon.is_empty();
            let slot = by_link.entry(canon).or_default();
            slot.old_count += 1;
            if !is_empty {
                slot.last_old_idx = Some(idx);
            } else if item.guid.is_empty() {
                previous_by_fallback
                    .insert(fallback_identity_key(&item.title, item.published), idx);
            }
        }

        let mut new_canonical_links = Vec::with_capacity(new_items.len());
        for item in new_items {
            let canon = canonicalize_url_cow(&item.link);
            by_link.entry(canon.clone()).or_default().new_count += 1;
            new_canonical_links.push(canon);
        }

        Self {
            by_link,
            previous_by_fallback,
            new_canonical_links,
        }
    }
}

#[inline]
fn eq_ignoring_whitespace(a: &str, b: &str) -> bool {
    a.chars()
        .filter(|c| !c.is_whitespace())
        .eq(b.chars().filter(|c| !c.is_whitespace()))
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
        let mut new_items: Vec<FeedItem> = new_items.into_iter().collect();

        // Fast path on initial fetch when no previous items exist.
        if self.items.is_empty() {
            let mut seen_ids: HashSet<String> = HashSet::with_capacity(new_items.len());
            let mut new_list: Vec<FeedItem> = Vec::with_capacity(new_items.len());
            for item in new_items {
                if seen_ids.insert(item.id.clone()) {
                    new_list.push(item);
                }
            }
            let brand_new = new_list.clone();
            self.items = new_list;
            self.last_updated = Some(now);
            self.last_error.clear();
            return brand_new;
        }

        let feed_url = if self.resolved_feed_url.is_empty() {
            self.url.as_str()
        } else {
            self.resolved_feed_url.as_str()
        };

        let mut has_duplicates = false;
        let matches: Vec<ItemMatch> = {
            let mut previous_by_id: HashMap<&str, usize> = HashMap::with_capacity(self.items.len());
            for (idx, item) in self.items.iter().enumerate() {
                previous_by_id.insert(item.id.as_str(), idx);
            }

            let mut previous_by_guid: Option<HashMap<&str, usize>> = None;
            let mut fallback: Option<LazyFallbackIndex<'_>> = None;
            let mut seen_ids: HashSet<&str> = HashSet::with_capacity(new_items.len());
            let mut resolutions = Vec::with_capacity(new_items.len());

            for (new_idx, item) in new_items.iter().enumerate() {
                if !seen_ids.insert(item.id.as_str()) {
                    has_duplicates = true;
                    resolutions.push(ItemMatch::Duplicate);
                    continue;
                }

                if let Some(&old_idx) = previous_by_id.get(item.id.as_str()) {
                    resolutions.push(ItemMatch::Existing(old_idx));
                    continue;
                }

                // Lazily build GUID lookup on first primary ID miss.
                if !item.guid.is_empty() {
                    let by_guid = previous_by_guid.get_or_insert_with(|| {
                        let mut map = HashMap::with_capacity(self.items.len());
                        for (idx, old) in self.items.iter().enumerate() {
                            if !old.guid.is_empty() {
                                map.insert(old.guid.as_str(), idx);
                            }
                        }
                        map
                    });
                    if let Some(&old_idx) = by_guid.get(item.guid.as_str()) {
                        resolutions.push(ItemMatch::Existing(old_idx));
                        continue;
                    }
                }

                // Lazily build canonical link / fallback maps only when an item misses ID & GUID.
                let fb = fallback.get_or_insert_with(|| {
                    LazyFallbackIndex::build(&self.items, &new_items, feed_url)
                });
                let canonical_link = &fb.new_canonical_links[new_idx];

                let matched = fb
                    .by_link
                    .get(canonical_link.as_ref())
                    .and_then(|slot| {
                        let old_idx = slot.last_old_idx?;
                        let old = &self.items[old_idx];
                        // Different GUIDs on a shared link (changelogs, status pages) are
                        // different articles. The same article gained, lost or changed its
                        // GUID only if nothing else tells the two apart.
                        // Earlier releases dropped fragments and spaced titles differently.
                        let matches_link = item.guid.is_empty()
                            || old.guid.is_empty()
                            || (slot.old_count == 1
                                && slot.new_count == 1
                                && (!old.link.contains('#') || old.link == item.link)
                                && eq_ignoring_whitespace(&old.title, &item.title));
                        matches_link.then_some(old_idx)
                    })
                    .or_else(|| {
                        if item.guid.is_empty() && canonical_link.is_empty() {
                            let key = fallback_identity_key(&item.title, item.published);
                            fb.previous_by_fallback.get(&key).copied()
                        } else {
                            None
                        }
                    });

                resolutions.push(match matched {
                    Some(old_idx) => ItemMatch::Existing(old_idx),
                    None => ItemMatch::BrandNew,
                });
            }

            resolutions
        };

        let mut brand_new: Vec<FeedItem> = Vec::new();
        if !has_duplicates {
            for (item, resolution) in new_items.iter_mut().zip(matches) {
                match resolution {
                    ItemMatch::Existing(old_idx) => {
                        let old_item = &self.items[old_idx];
                        item.read = old_item.read;
                        item.published = item.published.min(old_item.published);
                    }
                    ItemMatch::BrandNew => {
                        brand_new.push(item.clone());
                    }
                    ItemMatch::Duplicate => unreachable!(),
                }
            }
            self.items = new_items;
        } else {
            let mut new_list: Vec<FeedItem> = Vec::with_capacity(new_items.len());
            for (item, resolution) in new_items.into_iter().zip(matches) {
                match resolution {
                    ItemMatch::Duplicate => {}
                    ItemMatch::Existing(old_idx) => {
                        let old_item = &self.items[old_idx];
                        let mut updated = item;
                        updated.read = old_item.read;
                        updated.published = updated.published.min(old_item.published);
                        new_list.push(updated);
                    }
                    ItemMatch::BrandNew => {
                        brand_new.push(item.clone());
                        new_list.push(item);
                    }
                }
            }
            self.items = new_list;
        }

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
