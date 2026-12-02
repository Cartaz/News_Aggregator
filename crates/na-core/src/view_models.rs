//! Pure UI view models, filtering, URL validation, relative time formatting,
//! and deliberate `mark_read_on_select` semantics.

use jiff::Timestamp;
use url::Url;

use crate::constants::UIConstraints;
use crate::models::FeedItem;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeKind {
    All,
    Category,
    Feed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRowData {
    pub kind: ScopeKind,
    pub identifier: String,
    pub title: String,
    pub unread_count: usize,
    pub selected: bool,
    pub status: String,
    pub error: String,
    pub first_feed: bool,
    pub icon_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleRowData {
    pub item: FeedItem,
    pub source_title: String,
}

/// Filter articles by case-insensitive search query and `unread_only` flag.
pub fn filter_articles(
    all_rows: &[ArticleRowData],
    search_query: &str,
    unread_only: bool,
) -> Vec<ArticleRowData> {
    let query = search_query.trim().to_lowercase();
    if query.is_empty() && !unread_only {
        return all_rows.to_vec();
    }
    all_rows
        .iter()
        .filter(|row| {
            (!unread_only || !row.item.read)
                && (query.is_empty()
                    || row.item.title.to_lowercase().contains(&query)
                    || row.source_title.to_lowercase().contains(&query)
                    || row.item.summary.to_lowercase().contains(&query)
                    || row.item.author.to_lowercase().contains(&query))
        })
        .cloned()
        .collect()
}

/// Format relative age in Italian (`adesso`, `N min`, `N h`, `N g`).
pub fn format_relative_time(published: Timestamp, now: Timestamp) -> String {
    let seconds = now.duration_since(published).as_secs().max(0);
    if seconds < 60 {
        return "adesso".to_string();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes} min");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours} h");
    }
    let days = hours / 24;
    format!("{days} g")
}

/// Validate and normalize a user-entered feed URL (defaults scheme to `https://`).
pub fn normalize_user_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Inserisci un URL".to_string());
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed =
        Url::parse(&with_scheme).map_err(|_| "Inserisci un URL HTTP o HTTPS valido".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Inserisci un URL HTTP o HTTPS valido".to_string());
    }
    Ok(with_scheme)
}

/// Validate an external article link before handing it to the system browser.
pub fn validate_external_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| "Link non valido".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Link non valido".to_string());
    }
    Ok(parsed.to_string())
}

/// Compute which (if any) previous article should be auto-marked read when the
/// user deliberately selects `next_article`.
///
/// Enforces Invariant #3:
/// - The newly selected article stays unread while open.
/// - Only the previously selected unread article is returned when switching to
///   a different article and `mark_read_on_select == true`.
/// - Selecting the same article again returns `None`.
pub fn previous_article_to_mark_read<'a>(
    previous: Option<&'a FeedItem>,
    next_article_id: &str,
    mark_read_on_select: bool,
) -> Option<(&'a str, &'a str)> {
    if !mark_read_on_select {
        return None;
    }
    let prev = previous?;
    if prev.id == next_article_id || prev.read {
        return None;
    }
    Some((prev.source_id.as_str(), prev.id.as_str()))
}

/// Responsive viewport text scale.
pub fn viewport_text_scale(window_width: f32) -> f32 {
    (1.0 + (window_width - 1280.0) / 4000.0).clamp(0.94, UIConstraints::MAX_VIEWPORT_TEXT_SCALE)
}
