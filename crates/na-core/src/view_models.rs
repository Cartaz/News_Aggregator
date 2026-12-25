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

/// Populate `out` with indices of articles matching case-insensitive `search_query`
/// and `unread_only`, reusing `out`'s existing allocation.
///
/// Uses a zero-allocation ASCII-fast path with exact Unicode fallback (`U+0130`,
/// `U+212A`, and non-ASCII queries) so results match `str::to_lowercase().contains(...)`
/// identically for all Unicode inputs.
pub fn filter_article_indices_into(
    all_rows: &[ArticleRowData],
    search_query: &str,
    unread_only: bool,
    out: &mut Vec<usize>,
) {
    out.clear();
    let trimmed = search_query.trim();
    if trimmed.is_empty() {
        if !unread_only {
            out.extend(0..all_rows.len());
        } else {
            out.extend(
                all_rows
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, row)| (!row.item.read).then_some(idx)),
            );
        }
        return;
    }

    if trimmed.is_ascii() {
        let mut stack_buf = [0u8; 64];
        let mut heap_buf: Vec<u8> = Vec::new();
        let needle_bytes: &[u8] = if trimmed.len() <= stack_buf.len() {
            for (dst, &b) in stack_buf.iter_mut().zip(trimmed.as_bytes()) {
                *dst = b.to_ascii_lowercase();
            }
            &stack_buf[..trimmed.len()]
        } else {
            heap_buf.extend(trimmed.bytes().map(|b| b.to_ascii_lowercase()));
            &heap_buf
        };
        let needle_str = std::str::from_utf8(needle_bytes).expect("ASCII is valid UTF-8");
        filter_with_ascii_needle(all_rows, needle_bytes, needle_str, unread_only, out);
        return;
    }

    let query_lower = trimmed.to_lowercase();
    if query_lower.is_ascii() {
        filter_with_ascii_needle(
            all_rows,
            query_lower.as_bytes(),
            &query_lower,
            unread_only,
            out,
        );
        return;
    }

    // `query_lower` is guaranteed to contain at least one non-ASCII char, so any
    // all-ASCII field cannot match and is skipped without allocating or copying.
    let mut scratch = String::new();
    for (idx, row) in all_rows.iter().enumerate() {
        if unread_only && row.item.read {
            continue;
        }
        if contains_unicode_icase(&row.item.title, &query_lower, &mut scratch)
            || contains_unicode_icase(&row.source_title, &query_lower, &mut scratch)
            || contains_unicode_icase(&row.item.summary, &query_lower, &mut scratch)
            || contains_unicode_icase(&row.item.author, &query_lower, &mut scratch)
        {
            out.push(idx);
        }
    }
}

/// Return indices of articles matching case-insensitive `search_query` and `unread_only`.
pub fn filter_article_indices(
    all_rows: &[ArticleRowData],
    search_query: &str,
    unread_only: bool,
) -> Vec<usize> {
    let mut out = Vec::new();
    filter_article_indices_into(all_rows, search_query, unread_only, &mut out);
    out
}

/// Filter articles by case-insensitive search query and `unread_only` flag.
pub fn filter_articles(
    all_rows: &[ArticleRowData],
    search_query: &str,
    unread_only: bool,
) -> Vec<ArticleRowData> {
    filter_article_indices(all_rows, search_query, unread_only)
        .into_iter()
        .map(|idx| all_rows[idx].clone())
        .collect()
}

fn filter_with_ascii_needle(
    all_rows: &[ArticleRowData],
    needle_lower: &[u8],
    needle_str: &str,
    unread_only: bool,
    out: &mut Vec<usize>,
) {
    // Only U+0130 ('İ' -> "i\u{0307}") and U+212A ('K' -> "k") lowercase to ASCII.
    let may_fold_from_unicode = needle_lower.iter().any(|&b| b == b'i' || b == b'k');
    let mut scratch = String::new();
    for (idx, row) in all_rows.iter().enumerate() {
        if unread_only && row.item.read {
            continue;
        }
        if contains_ascii_icase_exact(
            &row.item.title,
            needle_lower,
            needle_str,
            may_fold_from_unicode,
            &mut scratch,
        ) || contains_ascii_icase_exact(
            &row.source_title,
            needle_lower,
            needle_str,
            may_fold_from_unicode,
            &mut scratch,
        ) || contains_ascii_icase_exact(
            &row.item.summary,
            needle_lower,
            needle_str,
            may_fold_from_unicode,
            &mut scratch,
        ) || contains_ascii_icase_exact(
            &row.item.author,
            needle_lower,
            needle_str,
            may_fold_from_unicode,
            &mut scratch,
        ) {
            out.push(idx);
        }
    }
}

#[inline]
fn contains_ascii_icase_exact(
    haystack: &str,
    needle_lower: &[u8],
    needle_str: &str,
    may_fold_from_unicode: bool,
    scratch: &mut String,
) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if n > h.len() {
        return false;
    }
    let first_lo = needle_lower[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let limit = h.len() - n;
    let mut i = 0usize;
    if first_lo == first_hi {
        while i <= limit {
            if h[i] == first_lo && h[i + 1..i + n].eq_ignore_ascii_case(&needle_lower[1..]) {
                return true;
            }
            i += 1;
        }
    } else {
        while i <= limit {
            let b = h[i];
            if (b == first_lo || b == first_hi)
                && h[i + 1..i + n].eq_ignore_ascii_case(&needle_lower[1..])
            {
                return true;
            }
            i += 1;
        }
    }
    if may_fold_from_unicode && has_unicode_to_ascii_lower(h) {
        return contains_unicode_icase_any(haystack, needle_str, scratch);
    }
    false
}

#[inline]
fn has_unicode_to_ascii_lower(bytes: &[u8]) -> bool {
    if bytes.is_ascii() {
        return false;
    }
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b == 0xC4 && i + 1 < len && bytes[i + 1] == 0xB0 {
            return true;
        }
        if b == 0xE2 && i + 2 < len && bytes[i + 1] == 0x84 && bytes[i + 2] == 0xAA {
            return true;
        }
        i += 1;
    }
    false
}

#[inline]
fn contains_unicode_icase(
    haystack: &str,
    needle_lower_non_ascii: &str,
    scratch: &mut String,
) -> bool {
    if haystack.is_ascii() {
        return false;
    }
    contains_unicode_icase_any(haystack, needle_lower_non_ascii, scratch)
}

fn contains_unicode_icase_any(haystack: &str, needle_lower: &str, scratch: &mut String) -> bool {
    scratch.clear();
    scratch.reserve(haystack.len());
    for ch in haystack.chars() {
        if ch.is_ascii() {
            scratch.push(ch.to_ascii_lowercase());
        } else {
            for lc in ch.to_lowercase() {
                scratch.push(lc);
            }
        }
    }
    scratch.contains(needle_lower)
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
