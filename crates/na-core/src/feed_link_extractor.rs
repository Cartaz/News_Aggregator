//! HTML feed link extraction, favicon link extraction, magic-byte sniffing,
//! and favicon cache key helpers.

use std::collections::HashSet;

use sha2::{Digest, Sha256};
use url::Url;

use crate::constants::FeedDefaults;
use crate::models::FeedSource;

pub const RSS_TYPES: &[&str] = &[
    "application/rss+xml",
    "application/atom+xml",
    "application/xml",
    "text/xml",
    "application/rss",
];

/// Extract declared RSS/Atom feed URLs from HTML (`<link rel="alternate">`)
/// with bounded same-site `<a>` fallback (excluding `"comment"`).
pub fn extract_feed_links(html: &[u8], base_url: &str) -> Vec<String> {
    if html.is_empty() {
        return Vec::new();
    }
    let bounded = &html[..html.len().min(FeedDefaults::HTML_DISCOVERY_LIMIT)];
    let page_text = String::from_utf8_lossy(bounded);

    let mut feed_links: Vec<String> = Vec::new();
    let mut seen_feeds: HashSet<String> = HashSet::new();
    let mut anchor_hrefs: Vec<String> = Vec::new();

    for (tag, attrs) in scan_html_start_tags(&page_text) {
        if tag == "link" {
            let rel = get_attr(&attrs, "rel").unwrap_or("").to_ascii_lowercase();
            let type_val = get_attr(&attrs, "type").unwrap_or("").to_ascii_lowercase();
            let href = get_attr(&attrs, "href").unwrap_or("");
            if rel == "alternate"
                && RSS_TYPES.contains(&type_val.as_str())
                && !href.is_empty()
                && seen_feeds.insert(href.to_string())
            {
                feed_links.push(href.to_string());
            }
        } else if tag == "a"
            && let Some(href) = get_attr(&attrs, "href")
            && !href.is_empty()
        {
            anchor_hrefs.push(href.to_string());
        }
    }

    let declared = absolute_http_urls(&feed_links, base_url);
    if !declared.is_empty() {
        return declared
            .into_iter()
            .take(FeedDefaults::MAX_FEED_CANDIDATES)
            .collect();
    }

    let site = site_host(base_url);
    let anchors: Vec<String> = anchor_hrefs
        .into_iter()
        .filter(|href| {
            let lower = href.to_ascii_lowercase();
            !lower.contains("comment")
                && (lower.contains("feed") || lower.contains("rss") || lower.contains("atom"))
        })
        .collect();

    absolute_http_urls(&anchors, base_url)
        .into_iter()
        .filter(|url| site_host(url) == site)
        .take(FeedDefaults::MAX_FEED_CANDIDATES)
        .collect()
}

/// Extract ranked favicon candidate URLs from homepage HTML (top 4, highest score first).
pub fn extract_icon_links(html: &str, base_url: &str) -> Vec<String> {
    let mut scored: Vec<(i32, String)> = Vec::new();

    for (tag, attrs) in scan_html_start_tags(html) {
        if tag != "link" {
            continue;
        }
        let rel = get_attr(&attrs, "rel").unwrap_or("");
        let rel_tokens: HashSet<String> = rel
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let is_icon = rel_tokens.contains("icon")
            || rel_tokens.contains("shortcut")
            || rel_tokens.contains("apple-touch-icon")
            || rel_tokens.contains("mask-icon");
        if !is_icon {
            continue;
        }
        let href = get_attr(&attrs, "href").unwrap_or("").trim();
        if href.is_empty() {
            continue;
        }
        let media_type = get_attr(&attrs, "type").unwrap_or("").to_ascii_lowercase();
        let href_path = href.split('?').next().unwrap_or("").to_ascii_lowercase();

        let mut score = 0i32;
        if rel_tokens.contains("mask-icon") {
            score += 120;
        }
        if media_type == "image/svg+xml" || href_path.ends_with(".svg") {
            score += 90;
        }
        if rel_tokens.contains("icon") {
            score += 50;
        }
        if rel_tokens.contains("apple-touch-icon") {
            score += 20;
        }
        score += largest_declared_size(get_attr(&attrs, "sizes").unwrap_or("")) / 16;
        scored.push((score, href.to_string()));
    }

    // Stable descending sort by score (matching Python `sorted(..., key=lambda e: e[0], reverse=True)`)
    scored.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let base = Url::parse(base_url).ok();
    scored
        .into_iter()
        .take(FeedDefaults::MAX_ICON_CANDIDATES)
        .filter_map(|(_, href)| match &base {
            Some(b) => b.join(&href).ok().map(|u| u.to_string()),
            None => Some(href),
        })
        .collect()
}

fn largest_declared_size(value: &str) -> i32 {
    let mut largest = 0i32;
    for token in value.to_ascii_lowercase().split_whitespace() {
        if let Some((left, right)) = token.split_once('x')
            && !left.is_empty()
            && !right.is_empty()
            && left.bytes().all(|b| b.is_ascii_digit())
            && right.bytes().all(|b| b.is_ascii_digit())
            && let (Ok(l), Ok(r)) = (left.parse::<i32>(), right.parse::<i32>())
        {
            largest = largest.max(l.min(r).min(512));
        }
    }
    largest
}

/// Return the trusted HTTP(S) origin (`scheme://netloc`) for a source.
pub fn origin_for_source(source: &FeedSource) -> Option<String> {
    for candidate in [&source.url, &source.resolved_feed_url] {
        if let Some(origin) = origin_from_url(candidate) {
            return Some(origin);
        }
    }
    None
}

/// Extract `scheme://host[:port]` (preserving default-free host:port as Python urlparse does).
pub fn origin_from_url(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    let origin = match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    };
    Some(origin)
}

/// Deterministic 24-char lowercase hex SHA-256 cache key for a site origin.
pub fn icon_cache_key(origin: &str) -> String {
    let digest = Sha256::digest(origin.to_lowercase().as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex[..24].to_string()
}

/// Sniff icon file extension from magic bytes, Content-Type, or URL path suffix.
pub fn icon_extension(data: &[u8], url: &str, content_type: &str) -> Option<&'static str> {
    let head = trim_ascii_start(&data[..data.len().min(1024)]);
    let kind = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if kind == "image/svg+xml"
        || head.starts_with(b"<svg")
        || (head.starts_with(b"<?xml") && head.windows(4).any(|w| w == b"<svg"))
    {
        return Some(".svg");
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(".png");
    }
    if data.starts_with(b"\x00\x00\x01\x00") {
        return Some(".ico");
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some(".gif");
    }
    if data.starts_with(b"\xff\xd8\xff") {
        return Some(".jpg");
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some(".webp");
    }

    let path = Url::parse(url)
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_else(|_| url.to_ascii_lowercase());
    for suffix in [".svg", ".png", ".ico", ".gif", ".jpg", ".jpeg", ".webp"] {
        if path.ends_with(suffix) {
            return Some(if suffix == ".jpeg" { ".jpg" } else { suffix });
        }
    }
    None
}

fn trim_ascii_start(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn absolute_http_urls(hrefs: &[String], base_url: &str) -> Vec<String> {
    let base = Url::parse(base_url).ok();
    let mut result = Vec::new();
    for href in hrefs {
        let trimmed = href.trim();
        let resolved = match &base {
            Some(b) => b.join(trimmed).ok(),
            None => Url::parse(trimmed).ok(),
        };
        if let Some(u) = resolved
            && matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
        {
            let s = u.to_string();
            if !result.contains(&s) {
                result.push(s);
            }
        }
    }
    result
}

fn site_host(url: &str) -> String {
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

fn get_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// Minimal, panic-free HTML start-tag scanner extracting `(lowercase_tag, attrs)`.
fn scan_html_start_tags(html: &str) -> Vec<(String, Vec<(String, String)>)> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tags = Vec::new();

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip comments
        if bytes[i..].starts_with(b"<!--") {
            if let Some(rel) = bytes[i + 4..].windows(3).position(|w| w == b"-->") {
                i = i + 4 + rel + 3;
            } else {
                break;
            }
            continue;
        }
        // Skip closing tags, declarations, processing instructions
        if i + 1 >= len || !bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            continue;
        }

        let name_start = i + 1;
        let mut j = name_start;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':')
        {
            j += 1;
        }
        let tag_name = html[name_start..j].to_ascii_lowercase();

        let mut attrs = Vec::new();
        while j < len {
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= len {
                break;
            }
            if bytes[j] == b'>' {
                j += 1;
                break;
            }
            if bytes[j] == b'/' {
                j += 1;
                continue;
            }

            let attr_start = j;
            while j < len
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'=' | b'>' | b'/')
            {
                j += 1;
            }
            if j == attr_start {
                j += 1;
                continue;
            }
            let attr_name = html[attr_start..j].to_ascii_lowercase();

            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let attr_val = if j < len && bytes[j] == b'=' {
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let q = bytes[j];
                    j += 1;
                    let val_start = j;
                    while j < len && bytes[j] != q {
                        j += 1;
                    }
                    let raw = &html[val_start..j];
                    if j < len {
                        j += 1;
                    }
                    html_escape::decode_html_entities(raw).into_owned()
                } else {
                    let val_start = j;
                    while j < len && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                        j += 1;
                    }
                    html_escape::decode_html_entities(&html[val_start..j]).into_owned()
                }
            } else {
                String::new()
            };

            attrs.push((attr_name, attr_val));
        }

        if tag_name == "link" || tag_name == "a" {
            tags.push((tag_name, attrs));
        }
        i = j;
    }

    tags
}
