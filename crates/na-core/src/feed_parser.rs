//! RSS 2.0 / Atom 1.0 / RDF feed parser and pure-text HTML stripper.

use std::borrow::Cow;
use std::collections::HashSet;

use encoding_rs::Encoding;
use jiff::Timestamp;

use crate::constants::FeedDefaults;
use crate::error::FeedError;
use crate::models::FeedItem;

/// Strip all HTML tags, comments, declarations, and decode HTML entities into
/// normalized plain text (matching Python `_HTMLStripper`).
pub fn strip_html(html_text: &str) -> String {
    if html_text.is_empty() {
        return String::new();
    }

    let bytes = html_text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut chunks: Vec<String> = Vec::new();
    let mut text_start = 0usize;

    while i < len {
        if bytes[i] == b'<' {
            // Check if this starts a tag, comment, declaration, or processing instruction
            if let Some(end) = find_markup_end(bytes, i) {
                if i > text_start {
                    let raw_seg = &html_text[text_start..i];
                    let decoded = html_escape::decode_html_entities(raw_seg);
                    chunks.push(decoded.into_owned());
                }
                i = end;
                text_start = i;
                continue;
            }
        }
        i += 1;
    }

    if text_start < len {
        let raw_seg = &html_text[text_start..len];
        let decoded = html_escape::decode_html_entities(raw_seg);
        chunks.push(decoded.into_owned());
    }

    let joined = chunks.join(" ");
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Find the byte index immediately after a `<...>` markup construct starting at `start`.
/// Returns `None` if `<` does not begin a valid tag/comment/declaration (e.g. `a < b`).
fn find_markup_end(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    if start + 1 >= len {
        return None;
    }
    let next = bytes[start + 1];

    // HTML comment: <!-- ... -->
    if bytes[start..].starts_with(b"<!--") {
        let search = &bytes[start + 4..];
        if let Some(pos) = find_subslice(search, b"-->") {
            return Some(start + 4 + pos + 3);
        }
        return Some(len);
    }

    // CDATA: <![CDATA[ ... ]]>
    if bytes[start..].starts_with(b"<![CDATA[") {
        let search = &bytes[start + 9..];
        if let Some(pos) = find_subslice(search, b"]]>") {
            return Some(start + 9 + pos + 3);
        }
        return Some(len);
    }

    // Tag, closing tag, declaration, or PI must start with ASCII alpha, '/', '!', or '?'
    if !(next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?')) {
        return None;
    }

    let mut i = start + 2;
    let mut quote: Option<u8> = None;
    while i < len {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(i + 1),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Truncate text to at most `max_length` Unicode scalar values, appending `…` if truncated.
pub fn truncate(text: &str, max_length: usize) -> String {
    if text.chars().count() <= max_length {
        return text.to_string();
    }
    if max_length == 0 {
        return String::new();
    }
    let prefix: String = text.chars().take(max_length - 1).collect();
    let trimmed = prefix.trim_end();
    format!("{trimmed}\u{2026}")
}

/// Decode potentially non-UTF-8 XML/feed bytes into UTF-8, normalizing any
/// declared `encoding="..."` attribute in the XML prolog so `feed-rs` parses cleanly.
fn normalize_xml_encoding(content: &[u8]) -> Cow<'_, [u8]> {
    // Check UTF-16/UTF-8 BOM first
    if let Some((enc, bom_len)) = Encoding::for_bom(content) {
        if enc == encoding_rs::UTF_8 {
            return Cow::Borrowed(&content[bom_len..]);
        }
        let (decoded, _, _) = enc.decode(&content[bom_len..]);
        return Cow::Owned(rewrite_xml_prolog_to_utf8(&decoded).into_bytes());
    }

    // Inspect XML declaration in the first 256 bytes for `encoding="..."`
    let head_len = content.len().min(256);
    let head_ascii = String::from_utf8_lossy(&content[..head_len]);
    if let Some(declared) = extract_xml_encoding(&head_ascii)
        && !declared.eq_ignore_ascii_case("utf-8")
        && !declared.eq_ignore_ascii_case("utf8")
        && let Some(enc) = Encoding::for_label(declared.as_bytes())
    {
        let (decoded, _, _) = enc.decode(content);
        return Cow::Owned(rewrite_xml_prolog_to_utf8(&decoded).into_bytes());
    }

    if std::str::from_utf8(content).is_ok() {
        return Cow::Borrowed(content);
    }

    // Fallback: decode invalid UTF-8 feeds as Windows-1252 (standard web superset of ISO-8859-1)
    let (decoded, _, _) = encoding_rs::WINDOWS_1252.decode(content);
    Cow::Owned(rewrite_xml_prolog_to_utf8(&decoded).into_bytes())
}

fn extract_xml_encoding(head: &str) -> Option<&str> {
    let prolog_start = head.find("<?xml")?;
    let prolog_end = head[prolog_start..].find("?>")?;
    let prolog = &head[prolog_start..prolog_start + prolog_end];
    let enc_idx = prolog.to_ascii_lowercase().find("encoding")?;
    let after = prolog[enc_idx + "encoding".len()..].trim_start();
    let after = after.strip_prefix('=')?.trim_start();
    let quote = after.bytes().next()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(quote as char)?;
    Some(&rest[..end])
}

fn rewrite_xml_prolog_to_utf8(xml: &str) -> String {
    let mut head_len = xml.len().min(256);
    while head_len > 0 && !xml.is_char_boundary(head_len) {
        head_len -= 1;
    }
    let head = &xml[..head_len];
    let Some(prolog_start) = head.find("<?xml") else {
        return xml.to_string();
    };
    let Some(rel_end) = head[prolog_start..].find("?>") else {
        return xml.to_string();
    };
    let prolog = &xml[prolog_start..prolog_start + rel_end];
    let Some(enc_idx) = prolog.to_ascii_lowercase().find("encoding") else {
        return xml.to_string();
    };
    let after_kw = &prolog[enc_idx + "encoding".len()..];
    let eq_offset = match after_kw.find('=') {
        Some(o) => o,
        None => return xml.to_string(),
    };
    let after_eq = &after_kw[eq_offset + 1..];
    let ws_len = after_eq.len() - after_eq.trim_start().len();
    let val_slice = &after_eq[ws_len..];
    let Some(quote) = val_slice
        .bytes()
        .next()
        .filter(|&b| b == b'"' || b == b'\'')
    else {
        return xml.to_string();
    };
    let Some(end_quote) = val_slice[1..].find(quote as char) else {
        return xml.to_string();
    };
    let val_start_abs = prolog_start + enc_idx + "encoding".len() + eq_offset + 1 + ws_len + 1;
    let val_end_abs = val_start_abs + end_quote;

    let mut out = String::with_capacity(xml.len() + 8);
    out.push_str(&xml[..val_start_abs]);
    out.push_str("UTF-8");
    out.push_str(&xml[val_end_abs..]);
    out
}

/// Parse RSS/Atom/RDF bytes into `(feed_title, deduplicated_items)`.
///
/// Preserves all critical invariants:
/// - Empty input -> `Err(FeedError::Parse)`
/// - Invalid non-feed input -> `Err(FeedError::Parse)`
/// - Valid RSS/Atom feed with 0 entries -> `Ok((title_or_url, vec![]))`
/// - Missing `<guid>`/`<id>` stays empty (never synthesized by `feed-rs`)
/// - Entries without link, guid, and stable date are skipped; if all entries
///   are skipped, returns `Err(FeedError::Parse)`
/// - Deduplicates by `item.id` and caps at `MAX_SUPPORTED_ITEMS_PER_FEED` (500)
pub fn parse_feed_bytes(
    content: &[u8],
    source_id: &str,
    url: &str,
    now: Timestamp,
) -> Result<(String, Vec<FeedItem>), FeedError> {
    if content.is_empty() {
        return Err(FeedError::parse(url, "contenuto vuoto"));
    }

    let normalized = normalize_xml_encoding(content);
    let parser = feed_rs::parser::Builder::new()
        .id_generator(Box::new(
            |_: &[feed_rs::model::Link], _: &Option<feed_rs::model::Text>, _: Option<&str>| {
                String::new()
            },
        ))
        .sanitize_content(false)
        .build();

    let parsed = parser
        .parse(normalized.as_ref())
        .map_err(|err| FeedError::parse(url, err.to_string()))?;

    let feed_title = parsed
        .title
        .as_ref()
        .map(|t| strip_html(&t.content))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| url.to_string());

    if parsed.entries.is_empty() {
        return Ok((feed_title, Vec::new()));
    }

    let mut items = Vec::new();
    let mut seen_ids = HashSet::new();

    for entry in parsed.entries {
        let title_raw = entry
            .title
            .as_ref()
            .map(|t| strip_html(&t.content))
            .unwrap_or_default();
        let title = if title_raw.is_empty() {
            "(senza titolo)".to_string()
        } else {
            title_raw
        };

        let link = entry
            .links
            .first()
            .map(|l| l.href.trim().to_string())
            .unwrap_or_default();

        let guid = entry.id.trim().to_string();

        let stable_dt = entry.published.or(entry.updated);
        if link.is_empty() && guid.is_empty() && stable_dt.is_none() {
            continue;
        }

        let published = stable_dt
            .and_then(|dt| Timestamp::new(dt.timestamp(), dt.timestamp_subsec_nanos() as i32).ok())
            .unwrap_or(now);

        let raw_summary = entry
            .summary
            .as_ref()
            .map(|s| s.content.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| entry.content.as_ref().and_then(|c| c.body.as_deref()))
            .unwrap_or("");
        let summary = truncate(&strip_html(raw_summary), FeedDefaults::MAX_SUMMARY_LENGTH);

        let author = entry
            .authors
            .first()
            .map(|a| strip_html(&a.name))
            .unwrap_or_default();

        let item = FeedItem::from_raw(source_id, title, &link, summary, published, author, &guid);

        if !seen_ids.insert(item.id.clone()) {
            continue;
        }
        items.push(item);
        if items.len() >= FeedDefaults::MAX_SUPPORTED_ITEMS_PER_FEED {
            break;
        }
    }

    if items.is_empty() {
        return Err(FeedError::parse(
            url,
            "feed senza articoli con identità stabile",
        ));
    }

    Ok((feed_title, items))
}
