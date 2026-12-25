//! HTML feed link extraction, favicon link extraction, magic-byte sniffing,
//! and favicon cache key helpers.

use std::borrow::Cow;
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
    let base = Url::parse(base_url).ok();
    let site = base
        .as_ref()
        .and_then(|u| u.host_str())
        .map(normalize_site_host)
        .unwrap_or_default();

    let mut declared: Vec<String> = Vec::new();
    let mut seen_declared: HashSet<String> = HashSet::new();
    let mut anchors: Vec<String> = Vec::new();
    let mut seen_anchors: HashSet<String> = HashSet::new();

    scan_html_bytes(bounded, true, |tag_kind, attrs| match tag_kind {
        ScannedTag::HeadEnd => {
            // Stop at </head> once valid <link rel="alternate"> feeds were found.
            if declared.is_empty() {
                ScanControl::Continue
            } else {
                ScanControl::Stop
            }
        }
        ScannedTag::Link => {
            let Some(rel_raw) = attrs.rel else {
                return ScanControl::Continue;
            };
            let rel = decode_attr_bytes(rel_raw);
            if !rel.eq_ignore_ascii_case("alternate") {
                return ScanControl::Continue;
            }
            let Some(type_raw) = attrs.media_type else {
                return ScanControl::Continue;
            };
            let type_val = decode_attr_bytes(type_raw);
            if !RSS_TYPES.iter().any(|t| type_val.eq_ignore_ascii_case(t)) {
                return ScanControl::Continue;
            }
            let Some(href_raw) = attrs.href else {
                return ScanControl::Continue;
            };
            let href = decode_attr_bytes(href_raw);
            if href.is_empty() {
                return ScanControl::Continue;
            }
            if let Some(url) = resolve_http_url(base.as_ref(), &href) {
                let s: String = url.into();
                if seen_declared.insert(s.clone()) {
                    declared.push(s);
                    if declared.len() >= FeedDefaults::MAX_FEED_CANDIDATES {
                        return ScanControl::Stop;
                    }
                    return ScanControl::DisableAnchors;
                }
            }
            ScanControl::Continue
        }
        ScannedTag::Anchor => {
            if !declared.is_empty() || anchors.len() >= FeedDefaults::MAX_FEED_CANDIDATES {
                return ScanControl::DisableAnchors;
            }
            let Some(href_raw) = attrs.href else {
                return ScanControl::Continue;
            };
            let href = decode_attr_bytes(href_raw);
            if href.is_empty()
                || contains_ascii_ci(&href, b"comment")
                || !(contains_ascii_ci(&href, b"feed")
                    || contains_ascii_ci(&href, b"rss")
                    || contains_ascii_ci(&href, b"atom"))
            {
                return ScanControl::Continue;
            }
            if let Some(url) = resolve_http_url(base.as_ref(), &href)
                && url.host_str().is_some_and(|h| site_host_eq(h, &site))
            {
                let s: String = url.into();
                if seen_anchors.insert(s.clone()) {
                    anchors.push(s);
                    if anchors.len() >= FeedDefaults::MAX_FEED_CANDIDATES {
                        return ScanControl::DisableAnchors;
                    }
                }
            }
            ScanControl::Continue
        }
    });

    if !declared.is_empty() {
        return declared;
    }
    anchors
}

/// Extract ranked favicon candidate URLs from homepage HTML (top 4, highest score first).
pub fn extract_icon_links(html: &str, base_url: &str) -> Vec<String> {
    if html.is_empty() {
        return Vec::new();
    }
    let bounded = cap_str_bytes(html, FeedDefaults::HTML_DISCOVERY_LIMIT);
    let mut scored: Vec<(i32, String)> = Vec::new();

    scan_html_bytes(
        bounded.as_bytes(),
        false,
        |tag_kind, attrs| match tag_kind {
            ScannedTag::HeadEnd => ScanControl::Stop,
            ScannedTag::Anchor => ScanControl::Continue,
            ScannedTag::Link => {
                let Some(rel_raw) = attrs.rel else {
                    return ScanControl::Continue;
                };
                let rel = decode_attr_bytes(rel_raw);
                let mut has_icon = false;
                let mut has_shortcut = false;
                let mut has_apple_touch = false;
                for token in rel.split_whitespace() {
                    if token.eq_ignore_ascii_case("icon") {
                        has_icon = true;
                    } else if token.eq_ignore_ascii_case("shortcut") {
                        has_shortcut = true;
                    } else if token.eq_ignore_ascii_case("apple-touch-icon") {
                        has_apple_touch = true;
                    }
                }
                // `mask-icon` is always SVG, which is never used.
                if !(has_icon || has_shortcut || has_apple_touch) {
                    return ScanControl::Continue;
                }

                let Some(href_raw) = attrs.href else {
                    return ScanControl::Continue;
                };
                let href_decoded = decode_attr_bytes(href_raw);
                let href = href_decoded.trim();
                if href.is_empty() {
                    return ScanControl::Continue;
                }

                if let Some(type_raw) = attrs.media_type {
                    let media_type = decode_attr_bytes(type_raw);
                    if media_type.eq_ignore_ascii_case("image/svg+xml") {
                        return ScanControl::Continue;
                    }
                }
                let href_path = href.split('?').next().unwrap_or("");
                if href_path.len() >= 4
                    && href_path.as_bytes()[href_path.len() - 4..].eq_ignore_ascii_case(b".svg")
                {
                    return ScanControl::Continue;
                }

                let mut score = 0i32;
                if has_icon {
                    score += 50;
                }
                if has_apple_touch {
                    score += 20;
                }
                if let Some(sizes_raw) = attrs.sizes {
                    let sizes = decode_attr_bytes(sizes_raw);
                    score += largest_declared_size(&sizes) / 16;
                }
                scored.push((score, href.to_string()));
                ScanControl::Continue
            }
        },
    );

    // Stable descending sort by score
    scored.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let base = Url::parse(base_url).ok();
    scored
        .into_iter()
        .take(FeedDefaults::MAX_ICON_CANDIDATES)
        .filter_map(|(_, href)| match &base {
            Some(b) => b.join(&href).ok().map(String::from),
            None => Some(href),
        })
        .collect()
}

fn cap_str_bytes(s: &str, limit: usize) -> &str {
    if s.len() <= limit {
        return s;
    }
    let mut end = limit;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn largest_declared_size(value: &str) -> i32 {
    let mut largest = 0i32;
    for token in value.split_whitespace() {
        if let Some((left, right)) = token.split_once(['x', 'X'])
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

/// Extract `scheme://host[:port]` (default ports omitted).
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
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = if origin.is_ascii() {
        let mut hasher = Sha256::new();
        let mut chunk = [0u8; 64];
        for slice in origin.as_bytes().chunks(64) {
            for (dst, &src) in chunk.iter_mut().zip(slice.iter()) {
                *dst = src.to_ascii_lowercase();
            }
            hasher.update(&chunk[..slice.len()]);
        }
        hasher.finalize()
    } else {
        Sha256::digest(origin.to_lowercase().as_bytes())
    };
    let mut buf = [0u8; 24];
    for (i, &b) in digest[..12].iter().enumerate() {
        buf[i * 2] = HEX[(b >> 4) as usize];
        buf[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    std::str::from_utf8(&buf).expect("ASCII hex").to_owned()
}

/// Detect a raster icon format from its magic bytes only.
///
/// Content-Type and URL suffix are not trusted (sites answer `/favicon.ico` with
/// HTML). SVG and WebP are rejected: a tiny untrusted file can crash the app or make
/// the decoder allocate gigabytes before any size limit applies.
pub fn icon_extension(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if data.starts_with(b"\x00\x00\x01\x00") {
        Some("ico")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("gif")
    } else if data.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else {
        None
    }
}

fn resolve_http_url(base: Option<&Url>, href: &str) -> Option<Url> {
    let trimmed = href.trim();
    let resolved = match base {
        Some(b) => b.join(trimmed).ok()?,
        None => Url::parse(trimmed).ok()?,
    };
    if matches!(resolved.scheme(), "http" | "https") && resolved.host_str().is_some() {
        Some(resolved)
    } else {
        None
    }
}

#[cfg(test)]
fn absolute_http_urls(hrefs: &[String], base_url: &str) -> Vec<String> {
    let base = Url::parse(base_url).ok();
    let mut seen: HashSet<String> = HashSet::with_capacity(hrefs.len());
    let mut result = Vec::with_capacity(hrefs.len());
    for href in hrefs {
        if let Some(u) = resolve_http_url(base.as_ref(), href) {
            let s: String = u.into();
            if seen.insert(s.clone()) {
                result.push(s);
            }
        }
    }
    result
}

fn normalize_site_host(host: &str) -> String {
    let lower = host.to_ascii_lowercase();
    lower.strip_prefix("www.").unwrap_or(&lower).to_string()
}

fn site_host_eq(host: &str, normalized_site: &str) -> bool {
    let stripped = if host.len() >= 4 && host.as_bytes()[..4].eq_ignore_ascii_case(b"www.") {
        &host[4..]
    } else {
        host
    };
    stripped.eq_ignore_ascii_case(normalized_site)
}

fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    let bytes = haystack.as_bytes();
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if bytes.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let limit = bytes.len() - n;
    let mut i = 0;
    while i <= limit {
        let b = bytes[i];
        if (b == first || b == first_upper)
            && bytes[i + 1..i + n].eq_ignore_ascii_case(&needle_lower[1..])
        {
            return true;
        }
        i += 1;
    }
    false
}

fn decode_attr_bytes(raw: &[u8]) -> Cow<'_, str> {
    match String::from_utf8_lossy(raw) {
        Cow::Borrowed(s) => {
            if s.as_bytes().contains(&b'&') {
                html_escape::decode_html_entities(s)
            } else {
                Cow::Borrowed(s)
            }
        }
        Cow::Owned(s) => {
            if s.as_bytes().contains(&b'&') {
                Cow::Owned(html_escape::decode_html_entities(&s).into_owned())
            } else {
                Cow::Owned(s)
            }
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum ScannedTag {
    HeadEnd,
    Link,
    Anchor,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum ScanControl {
    Continue,
    DisableAnchors,
    Stop,
}

#[derive(Default)]
struct KeptAttrs<'a> {
    rel: Option<&'a [u8]>,
    media_type: Option<&'a [u8]>,
    href: Option<&'a [u8]>,
    sizes: Option<&'a [u8]>,
}

/// Zero-allocation byte scanner over HTML markup.
///
/// Properly skips comments (`<!-- ... -->`), CDATA (`<![CDATA[ ... ]]>`), and
/// raw-text `<script>`/`<style>` bodies without allocating for non-matching
/// tags. Only extracts attributes for `<link>` (and `<a>` while `want_anchors`
/// is true), notifying the visitor on `</head>` as well.
fn scan_html_bytes<'a>(
    bytes: &'a [u8],
    mut want_anchors: bool,
    mut visit: impl FnMut(ScannedTag, KeptAttrs<'a>) -> ScanControl,
) {
    let len = bytes.len();
    let mut i = 0usize;
    let mut has_script_close = true;
    let mut has_style_close = true;

    while i < len {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        i += rel;

        if i + 1 >= len {
            break;
        }

        let next = bytes[i + 1];
        // Comments & CDATA
        if next == b'!' {
            if bytes[i..].starts_with(b"<!--") {
                if let Some(end) = find_subslice(&bytes[i + 4..], b"-->") {
                    i = i + 4 + end + 3;
                } else {
                    break;
                }
            } else if bytes[i..].starts_with(b"<![CDATA[") {
                if let Some(end) = find_subslice(&bytes[i + 9..], b"]]>") {
                    i = i + 9 + end + 3;
                } else {
                    break;
                }
            } else {
                i += 1;
            }
            continue;
        }

        // Closing tag: check specifically for </head>
        if next == b'/' {
            let name_start = i + 2;
            let mut j = name_start;
            while j < len
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':')
            {
                j += 1;
            }
            let close_name = &bytes[name_start..j];
            if close_name.eq_ignore_ascii_case(b"head") {
                match visit(ScannedTag::HeadEnd, KeptAttrs::default()) {
                    ScanControl::Stop => return,
                    ScanControl::DisableAnchors => want_anchors = false,
                    ScanControl::Continue => {}
                }
            }
            i = skip_to_gt(bytes, j);
            continue;
        }

        if !next.is_ascii_alphabetic() {
            i += 1;
            continue;
        }

        let name_start = i + 1;
        let mut j = name_start;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':')
        {
            j += 1;
        }
        let tag_name = &bytes[name_start..j];

        // Skip raw-text <script> / <style> bodies so fake tags or </head> in JS/CSS are ignored.
        if tag_name.len() == 6 && tag_name.eq_ignore_ascii_case(b"script") {
            let after_open = skip_tag_rest(bytes, j);
            if has_script_close {
                match find_raw_close_tag(bytes, after_open, b"script") {
                    Some(after_close) => i = after_close,
                    None => {
                        has_script_close = false;
                        i = after_open;
                    }
                }
            } else {
                i = after_open;
            }
            continue;
        }
        if tag_name.len() == 5 && tag_name.eq_ignore_ascii_case(b"style") {
            let after_open = skip_tag_rest(bytes, j);
            if has_style_close {
                match find_raw_close_tag(bytes, after_open, b"style") {
                    Some(after_close) => i = after_close,
                    None => {
                        has_style_close = false;
                        i = after_open;
                    }
                }
            } else {
                i = after_open;
            }
            continue;
        }

        let is_link = tag_name.len() == 4 && tag_name.eq_ignore_ascii_case(b"link");
        let is_anchor = !is_link
            && want_anchors
            && tag_name.len() == 1
            && (tag_name[0] == b'a' || tag_name[0] == b'A');

        if !is_link && !is_anchor {
            i = skip_tag_rest(bytes, j);
            continue;
        }

        let (attrs, next_i) = parse_wanted_attrs(bytes, j, is_link);
        i = next_i;
        let kind = if is_link {
            ScannedTag::Link
        } else {
            ScannedTag::Anchor
        };
        match visit(kind, attrs) {
            ScanControl::Stop => return,
            ScanControl::DisableAnchors => want_anchors = false,
            ScanControl::Continue => {}
        }
    }
}

fn parse_wanted_attrs<'a>(bytes: &'a [u8], mut j: usize, is_link: bool) -> (KeptAttrs<'a>, usize) {
    let len = bytes.len();
    let mut attrs = KeptAttrs::default();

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
        while j < len && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'=' | b'>' | b'/')
        {
            j += 1;
        }
        if j == attr_start {
            j += 1;
            continue;
        }
        let attr_name = &bytes[attr_start..j];

        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let val_slice: &'a [u8] = if j < len && bytes[j] == b'=' {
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
                let raw = &bytes[val_start..j];
                if j < len {
                    j += 1;
                }
                raw
            } else {
                let val_start = j;
                while j < len && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                    j += 1;
                }
                &bytes[val_start..j]
            }
        } else {
            b""
        };

        // Preserve first-occurrence-wins semantics matching `get_attr`.
        if is_link {
            match attr_name.len() {
                3 if attr_name.eq_ignore_ascii_case(b"rel") => {
                    attrs.rel.get_or_insert(val_slice);
                }
                4 if attr_name.eq_ignore_ascii_case(b"href") => {
                    attrs.href.get_or_insert(val_slice);
                }
                4 if attr_name.eq_ignore_ascii_case(b"type") => {
                    attrs.media_type.get_or_insert(val_slice);
                }
                5 if attr_name.eq_ignore_ascii_case(b"sizes") => {
                    attrs.sizes.get_or_insert(val_slice);
                }
                _ => {}
            }
        } else if attr_name.len() == 4 && attr_name.eq_ignore_ascii_case(b"href") {
            attrs.href.get_or_insert(val_slice);
        }
    }

    (attrs, j)
}

fn skip_tag_rest(bytes: &[u8], mut j: usize) -> usize {
    let len = bytes.len();
    let mut after_eq = false;
    while j < len {
        let b = bytes[j];
        match b {
            b'>' => return j + 1,
            b'"' | b'\'' if after_eq => {
                let q = b;
                j += 1;
                while j < len && bytes[j] != q {
                    j += 1;
                }
                if j < len {
                    j += 1;
                }
                after_eq = false;
            }
            b'=' => {
                after_eq = true;
                j += 1;
            }
            _ if b.is_ascii_whitespace() => {
                j += 1;
            }
            _ => {
                after_eq = false;
                j += 1;
            }
        }
    }
    len
}

fn skip_to_gt(bytes: &[u8], from: usize) -> usize {
    match bytes[from..].iter().position(|&b| b == b'>') {
        Some(rel) => from + rel + 1,
        None => bytes.len(),
    }
}

fn find_raw_close_tag(bytes: &[u8], mut from: usize, name: &[u8]) -> Option<usize> {
    let need = name.len() + 2;
    while from + need <= bytes.len() {
        let rel = bytes[from..bytes.len() - need + 1]
            .iter()
            .position(|&b| b == b'<')?;
        let pos = from + rel;
        if bytes[pos + 1] == b'/' && bytes[pos + 2..pos + need].eq_ignore_ascii_case(name) {
            let after_name = pos + need;
            if after_name == bytes.len()
                || bytes[after_name].is_ascii_whitespace()
                || matches!(bytes[after_name], b'>' | b'/')
            {
                return Some(skip_to_gt(bytes, after_name));
            }
        }
        from = pos + 1;
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if haystack.len() < n {
        return None;
    }
    let first = needle[0];
    let mut from = 0;
    let limit = haystack.len() - n;
    while from <= limit {
        let rel = haystack[from..=limit].iter().position(|&b| b == first)?;
        let pos = from + rel;
        if &haystack[pos..pos + n] == needle {
            return Some(pos);
        }
        from = pos + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_http_urls_preserves_order_and_deduplicates() {
        let input: Vec<String> = vec![
            "/b".into(),
            "/a".into(),
            "/b".into(),
            "https://example.com/a".into(),
            "javascript:void(0)".into(),
            "/c".into(),
        ];
        assert_eq!(
            absolute_http_urls(&input, "https://example.com/"),
            vec![
                "https://example.com/b",
                "https://example.com/a",
                "https://example.com/c",
            ]
        );
    }
}
