//! RSS 2.0 / Atom 1.0 / RDF feed parser and pure-text HTML stripper.

use std::borrow::Cow;
use std::collections::HashSet;

use encoding_rs::Encoding;
use jiff::Timestamp;

use crate::constants::FeedDefaults;
use crate::error::FeedError;
use crate::feed_date::parse_feed_date;
use crate::models::FeedItem;

/// Inline elements that do not separate words (`<b>H</b>ello` -> `Hello`).
const INLINE_TAGS: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "cite", "code", "del", "em", "font", "i", "ins", "kbd",
    "label", "mark", "q", "s", "samp", "small", "span", "strong", "sub", "sup", "time", "tt", "u",
    "var", "wbr",
];

/// Strip tags, comments, declarations and `<script>`/`<style>` bodies, and decode
/// HTML entities into normalized plain text.
///
/// Runs in linear time: every scan that reaches the end of the input disables
/// itself, so malformed markup never triggers repeated rescans.
pub fn strip_html(html_text: &str) -> String {
    let bytes = html_text.as_bytes();
    let mut out = String::with_capacity(html_text.len().min(4096));
    let mut text_start = 0usize;
    let mut i = 0usize;
    let mut honor_quotes = true;
    let mut has_raw_close = [true; 2];

    while let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') {
        let start = i + rel;
        let end = match markup_end(bytes, start, honor_quotes) {
            MarkupEnd::At(end) => end,
            MarkupEnd::NotMarkup => {
                i = start + 1;
                continue;
            }
            MarkupEnd::Unterminated if honor_quotes => {
                // Unbalanced quotes swallowed the rest: retry ignoring them.
                honor_quotes = false;
                i = start;
                continue;
            }
            MarkupEnd::Unterminated => break,
        };

        out.push_str(&html_escape::decode_html_entities(
            &html_text[text_start..start],
        ));
        let name = tag_name(&html_text[start..end]);
        if !INLINE_TAGS.contains(&name.as_str()) {
            out.push(' ');
        }
        i = end;
        for (slot, raw_tag) in ["script", "style"].into_iter().enumerate() {
            if name == raw_tag && bytes[start + 1] != b'/' && has_raw_close[slot] {
                match find_close_tag(bytes, end, raw_tag.as_bytes()) {
                    Some(close) => i = close,
                    None => has_raw_close[slot] = false,
                }
            }
        }
        text_start = i;
    }

    out.push_str(&html_escape::decode_html_entities(&html_text[text_start..]));
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

enum MarkupEnd {
    At(usize),
    NotMarkup,
    Unterminated,
}

/// Find the byte index immediately after the `<...>` construct starting at `start`.
fn markup_end(bytes: &[u8], start: usize, honor_quotes: bool) -> MarkupEnd {
    let rest = &bytes[start..];
    for (open, close) in [(&b"<!--"[..], &b"-->"[..]), (b"<![CDATA[", b"]]>")] {
        if rest.starts_with(open) {
            let end = find_subslice(&rest[open.len()..], close)
                .map_or(bytes.len(), |pos| start + open.len() + pos + close.len());
            return MarkupEnd::At(end);
        }
    }

    // Tags, closing tags, declarations and PIs; anything else (`a < b`) is text.
    match rest.get(1) {
        Some(next) if next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?') => {}
        _ => return MarkupEnd::NotMarkup,
    }

    let mut quote: Option<u8> = None;
    let mut after_equals = false;
    for (offset, &b) in rest.iter().enumerate().skip(2) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'>' => return MarkupEnd::At(start + offset + 1),
            // Only a quote that opens an attribute value delimits it.
            None if honor_quotes && after_equals && matches!(b, b'"' | b'\'') => quote = Some(b),
            None if b.is_ascii_whitespace() => continue,
            None => {}
        }
        after_equals = b == b'=';
    }
    MarkupEnd::Unterminated
}

fn tag_name(markup: &str) -> String {
    markup[1..]
        .trim_start_matches('/')
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn find_close_tag(bytes: &[u8], from: usize, name: &[u8]) -> Option<usize> {
    bytes[from..]
        .windows(name.len() + 2)
        .position(|w| w.starts_with(b"</") && w[2..].eq_ignore_ascii_case(name))
        .map(|pos| from + pos)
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

    // A few broken bytes in real UTF-8 text must not turn the whole feed into mojibake.
    let lossy = String::from_utf8_lossy(content);
    let broken = lossy.matches(char::REPLACEMENT_CHARACTER).count();
    let valid = lossy.chars().filter(|c| !c.is_ascii()).count() - broken;
    if valid > broken {
        return Cow::Owned(lossy.into_owned().into_bytes());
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

/// Namespaces known to `feed-rs`, without scheme. Some publishers declare them
/// with `https://`, which makes `feed-rs` silently ignore every element.
const FEED_NAMESPACES: &[&str] = &[
    "www.w3.org/2005/Atom",
    "purl.org/rss/1.0/",
    "purl.org/dc/elements/1.1/",
    "search.yahoo.com/mrss/",
    "www.itunes.com/dtds/podcast-1.0.dtd",
];

/// Rewrite `https://` namespace declarations in the document head to the canonical `http://`.
fn normalize_namespaces(xml: Cow<'_, [u8]>) -> Cow<'_, [u8]> {
    const HEAD_LIMIT: usize = 8 * 1024;
    let split = xml.len().min(HEAD_LIMIT);
    let mut head: Vec<u8> = Vec::new();
    let mut copied = 0usize;
    let mut i = 0usize;
    while let Some(pos) = find_subslice(&xml[i..split], b"https://") {
        let at = i + pos;
        let after = &xml[at + b"https://".len()..];
        let in_attribute = at > 0 && matches!(xml[at - 1], b'"' | b'\'');
        if in_attribute
            && FEED_NAMESPACES
                .iter()
                .any(|ns| after.starts_with(ns.as_bytes()))
        {
            head.extend_from_slice(&xml[copied..at]);
            head.extend_from_slice(b"http://");
            copied = at + b"https://".len();
        }
        i = at + b"https://".len();
    }
    if copied == 0 {
        return xml;
    }
    head.extend_from_slice(&xml[copied..]);
    Cow::Owned(head)
}

/// True when the document contains an `<item>`/`<entry>` start tag, prefixed or
/// not, outside comments and CDATA sections.
fn contains_entries(xml: &[u8]) -> bool {
    let mut i = 0usize;
    while let Some(pos) = xml[i..].iter().position(|&b| b == b'<') {
        let start = i + pos;
        let rest = &xml[start..];
        let name_len = rest[1..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
            .count();
        let name = &rest[1..1 + name_len];
        let local = name.rsplit(|b| *b == b':').next().unwrap_or(name);
        let opens = rest
            .get(1 + name_len)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>');
        if opens && matches!(local, b"item" | b"entry") {
            return true;
        }
        i = start + 1;
        for (open, close) in [(&b"<!--"[..], &b"-->"[..]), (b"<![CDATA[", b"]]>")] {
            if rest.starts_with(open) {
                i = find_subslice(rest, close).map_or(xml.len(), |end| start + end);
            }
        }
    }
    false
}

/// Pick the article page among an entry's links (`rel` absent or `alternate` first),
/// falling back to a URL-shaped GUID.
fn article_link(links: &[feed_rs::model::Link], guid: &str, feed_url: &str) -> String {
    // A blank link resolves to the feed itself: it is not an article page.
    let links: Vec<_> = links
        .iter()
        .filter(|l| !matches!(l.href.trim(), href if href.is_empty() || href == feed_url))
        .collect();
    let rel_of = |link: &feed_rs::model::Link| {
        link.rel
            .as_deref()
            .unwrap_or("alternate")
            .to_ascii_lowercase()
    };
    let preferred = links.iter().find(|l| rel_of(l) == "alternate").or_else(|| {
        links.iter().find(|l| {
            !matches!(
                rel_of(l).as_str(),
                "self" | "edit" | "replies" | "enclosure" | "hub" | "next" | "previous"
            )
        })
    });
    match preferred.map(|l| l.href.trim()) {
        Some(href) => href.to_string(),
        None if guid.starts_with("http://") || guid.starts_with("https://") => guid.to_string(),
        None => String::new(),
    }
}

/// Readable author name. For RSS `<author>`, `feed-rs` stores the text in `email` and
/// sets `name` to the literal role, so the name must be recovered from `mail (Name)`.
fn author_name(person: &feed_rs::model::Person) -> String {
    let raw = match &person.email {
        Some(email) if person.name == "author" => match email.split_once('(') {
            Some((_, rest)) => rest.trim_end().trim_end_matches(')'),
            None => email.as_str(),
        },
        _ => person.name.as_str(),
    };
    strip_html(raw)
}

/// Parse RSS/Atom/RDF bytes into `(feed_title, deduplicated_items)`.
///
/// Preserves all critical invariants:
/// - Empty input -> `Err(FeedError::Parse)`
/// - Invalid non-feed input -> `Err(FeedError::Parse)`
/// - Valid RSS/Atom feed with 0 entries -> `Ok((title_or_url, vec![]))`
/// - Entries present but not understood -> `Err(FeedError::Parse)`, never a silent empty feed
/// - Relative links are resolved against `url` (the final URL after redirects)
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

    let normalized = normalize_namespaces(normalize_xml_encoding(content));
    let parser = feed_rs::parser::Builder::new()
        .base_uri(Some(url))
        .timestamp_parser(|text| {
            let ts = parse_feed_date(text)?;
            chrono::DateTime::from_timestamp(ts.as_second(), 0)
        })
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
        if contains_entries(&normalized) {
            return Err(FeedError::parse(
                url,
                "articoli presenti ma non riconosciuti (namespace o struttura non standard)",
            ));
        }
        return Ok((feed_title, Vec::new()));
    }

    // Same normalization `feed-rs` applies when it resolves an empty reference.
    let base = url::Url::parse(url).map_or_else(
        |_| url.to_string(),
        |mut base| {
            base.set_fragment(None);
            base.to_string()
        },
    );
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

        let guid = entry.id.trim().to_string();
        let link = article_link(&entry.links, &guid, &base);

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

        let author = entry.authors.first().map(author_name).unwrap_or_default();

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
