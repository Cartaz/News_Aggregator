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
#[inline]
fn is_inline_tag(name: &[u8]) -> bool {
    match name.len() {
        1 => matches!(
            name[0].to_ascii_lowercase(),
            b'a' | b'b' | b'i' | b'q' | b's' | b'u'
        ),
        2 => name.eq_ignore_ascii_case(b"em") || name.eq_ignore_ascii_case(b"tt"),
        3 => {
            name.eq_ignore_ascii_case(b"bdi")
                || name.eq_ignore_ascii_case(b"bdo")
                || name.eq_ignore_ascii_case(b"del")
                || name.eq_ignore_ascii_case(b"ins")
                || name.eq_ignore_ascii_case(b"kbd")
                || name.eq_ignore_ascii_case(b"sub")
                || name.eq_ignore_ascii_case(b"sup")
                || name.eq_ignore_ascii_case(b"var")
                || name.eq_ignore_ascii_case(b"wbr")
        }
        4 => {
            name.eq_ignore_ascii_case(b"abbr")
                || name.eq_ignore_ascii_case(b"cite")
                || name.eq_ignore_ascii_case(b"code")
                || name.eq_ignore_ascii_case(b"font")
                || name.eq_ignore_ascii_case(b"mark")
                || name.eq_ignore_ascii_case(b"samp")
                || name.eq_ignore_ascii_case(b"span")
                || name.eq_ignore_ascii_case(b"time")
        }
        5 => name.eq_ignore_ascii_case(b"label") || name.eq_ignore_ascii_case(b"small"),
        6 => name.eq_ignore_ascii_case(b"strong"),
        _ => false,
    }
}

/// Strip tags, comments, declarations and `<script>`/`<style>` bodies, and decode
/// HTML entities into normalized plain text.
///
/// Runs in linear time: every scan that reaches the end of the input disables
/// itself, so malformed markup never triggers repeated rescans.
pub fn strip_html(html_text: &str) -> String {
    strip_html_core(html_text, None)
}

/// Single-pass bounded HTML stripper with exact `truncate(&strip_html(raw), max_length)`
/// semantics. Stops scanning as soon as `max_length` visible characters (+1 lookahead
/// for ellipsis decision) have been emitted.
pub fn strip_html_truncated(html_text: &str, max_length: usize) -> String {
    if max_length == 0 {
        return String::new();
    }
    strip_html_core(html_text, Some(max_length))
}

struct CollapsedWriter {
    out: String,
    char_count: usize,
    pending_space: bool,
    has_non_ws: bool,
    max_chars: Option<usize>,
}

impl CollapsedWriter {
    fn new(capacity: usize, max_chars: Option<usize>) -> Self {
        Self {
            out: String::with_capacity(capacity),
            char_count: 0,
            pending_space: false,
            has_non_ws: false,
            max_chars,
        }
    }

    #[inline]
    fn push_separator(&mut self) {
        if self.has_non_ws {
            self.pending_space = true;
        }
    }

    /// Append text with inline Unicode whitespace collapsing.
    /// Returns `true` if `max_chars` was exceeded and truncation finished.
    fn push_text(&mut self, s: &str) -> bool {
        if s.is_empty() {
            return false;
        }
        let bytes = s.as_bytes();
        let mut idx = 0usize;
        while idx < s.len() {
            let b = bytes[idx];
            if b < 0x80 {
                if b.is_ascii_whitespace() {
                    if self.has_non_ws {
                        self.pending_space = true;
                    }
                    idx += 1;
                    while idx < s.len() && bytes[idx].is_ascii_whitespace() {
                        idx += 1;
                    }
                    continue;
                }
            } else {
                let ch = s[idx..].chars().next().unwrap();
                if ch.is_whitespace() {
                    if self.has_non_ws {
                        self.pending_space = true;
                    }
                    idx += ch.len_utf8();
                    continue;
                }
            }

            let word_start = idx;
            if self.max_chars.is_none() {
                while idx < s.len() {
                    let b = bytes[idx];
                    if b < 0x80 {
                        if b.is_ascii_whitespace() {
                            break;
                        }
                        idx += 1;
                    } else {
                        let ch = s[idx..].chars().next().unwrap();
                        if ch.is_whitespace() {
                            break;
                        }
                        idx += ch.len_utf8();
                    }
                }
                if self.pending_space {
                    self.out.push(' ');
                    self.pending_space = false;
                }
                self.out.push_str(&s[word_start..idx]);
                self.has_non_ws = true;
                continue;
            }

            let mut word_chars = 0usize;
            while idx < s.len() {
                let b = bytes[idx];
                if b < 0x80 {
                    if b.is_ascii_whitespace() {
                        break;
                    }
                    idx += 1;
                    word_chars += 1;
                } else {
                    let ch = s[idx..].chars().next().unwrap();
                    if ch.is_whitespace() {
                        break;
                    }
                    idx += ch.len_utf8();
                    word_chars += 1;
                }
            }

            if self.push_word_bounded(&s[word_start..idx], word_chars) {
                return true;
            }
        }
        false
    }

    #[inline]
    fn push_word_bounded(&mut self, word: &str, word_chars: usize) -> bool {
        let limit = self.max_chars.expect("bounded mode");

        if self.pending_space {
            if self.char_count == limit {
                self.out.pop();
                while self.out.ends_with(' ') {
                    self.out.pop();
                }
                self.out.push('\u{2026}');
                return true;
            }
            self.out.push(' ');
            self.char_count += 1;
            self.pending_space = false;
        }

        let remaining = limit - self.char_count;
        if word_chars <= remaining {
            self.out.push_str(word);
            self.char_count += word_chars;
            self.has_non_ws = true;
            return false;
        }

        if remaining == 0 {
            self.out.pop();
        } else {
            let take = remaining - 1;
            if take > 0 {
                let byte_end = word
                    .char_indices()
                    .nth(take)
                    .map_or(word.len(), |(pos, _)| pos);
                self.out.push_str(&word[..byte_end]);
            }
        }
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        self.out.push('\u{2026}');
        true
    }
}

fn feed_decoded_text(writer: &mut CollapsedWriter, text: &str, decode_buf: &mut String) -> bool {
    if text.is_empty() {
        return false;
    }
    if writer.max_chars.is_none() || text.len() <= 2048 {
        return if text.as_bytes().contains(&b'&') {
            decode_buf.clear();
            html_escape::decode_html_entities_to_string(text, decode_buf);
            writer.push_text(decode_buf)
        } else {
            writer.push_text(text)
        };
    }

    // Bounded mode on a huge plain-text span: decode in small safe chunks so we
    // never allocate/decode megabytes just to emit `max_chars`.
    let mut pos = 0usize;
    while pos < text.len() {
        let mut end = (pos + 1024).min(text.len());
        while end < text.len() && !text.is_char_boundary(end) {
            end += 1;
        }
        if end < text.len() {
            let lookback = end.saturating_sub(40).max(pos);
            if let Some(amp_rel) = text.as_bytes()[lookback..end]
                .iter()
                .rposition(|&b| b == b'&')
            {
                let amp = lookback + amp_rel;
                if amp > pos && !text.as_bytes()[amp..end].contains(&b';') {
                    end = amp;
                }
            }
        }
        let chunk = &text[pos..end];
        let done = if chunk.as_bytes().contains(&b'&') {
            decode_buf.clear();
            html_escape::decode_html_entities_to_string(chunk, decode_buf);
            writer.push_text(decode_buf)
        } else {
            writer.push_text(chunk)
        };
        if done {
            return true;
        }
        pos = end;
    }
    false
}

fn strip_html_core(html_text: &str, max_chars: Option<usize>) -> String {
    let bytes = html_text.as_bytes();
    let cap = match max_chars {
        Some(limit) => html_text.len().min(limit.saturating_add(64)),
        None => html_text.len().min(4096),
    };
    let mut writer = CollapsedWriter::new(cap, max_chars);
    let mut decode_buf = String::new();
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

        if feed_decoded_text(&mut writer, &html_text[text_start..start], &mut decode_buf) {
            return writer.out;
        }

        let name = tag_name_bytes(&bytes[start..end]);
        if !is_inline_tag(name) {
            writer.push_separator();
        }
        i = end;
        if bytes[start + 1] != b'/' {
            if name.len() == 6 && name.eq_ignore_ascii_case(b"script") && has_raw_close[0] {
                match find_close_tag(bytes, end, b"script") {
                    Some(close) => i = close,
                    None => has_raw_close[0] = false,
                }
            } else if name.len() == 5 && name.eq_ignore_ascii_case(b"style") && has_raw_close[1] {
                match find_close_tag(bytes, end, b"style") {
                    Some(close) => i = close,
                    None => has_raw_close[1] = false,
                }
            }
        }
        text_start = i;
    }

    let _ = feed_decoded_text(&mut writer, &html_text[text_start..], &mut decode_buf);
    writer.out
}

enum MarkupEnd {
    At(usize),
    NotMarkup,
    Unterminated,
}

/// Find the byte index immediately after the `<...>` construct starting at `start`.
fn markup_end(bytes: &[u8], start: usize, honor_quotes: bool) -> MarkupEnd {
    let rest = &bytes[start..];
    if rest.starts_with(b"<!--") {
        let end = find_subslice(&rest[4..], b"-->").map_or(bytes.len(), |pos| start + 4 + pos + 3);
        return MarkupEnd::At(end);
    }
    if rest.starts_with(b"<![CDATA[") {
        let end = find_subslice(&rest[9..], b"]]>").map_or(bytes.len(), |pos| start + 9 + pos + 3);
        return MarkupEnd::At(end);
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

#[inline]
fn tag_name_bytes(markup: &[u8]) -> &[u8] {
    let mut pos = 1usize;
    while pos < markup.len() && markup[pos] == b'/' {
        pos += 1;
    }
    let start = pos;
    while pos < markup.len() && markup[pos].is_ascii_alphanumeric() {
        pos += 1;
    }
    &markup[start..pos]
}

fn find_close_tag(bytes: &[u8], mut from: usize, name: &[u8]) -> Option<usize> {
    let need = name.len() + 2;
    while from + need <= bytes.len() {
        let rel = bytes[from..bytes.len() - need + 1]
            .iter()
            .position(|&b| b == b'<')?;
        let pos = from + rel;
        if bytes[pos + 1] == b'/' && bytes[pos + 2..pos + need].eq_ignore_ascii_case(name) {
            return Some(pos);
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

/// Truncate text to at most `max_length` Unicode scalar values, appending `…` if truncated.
pub fn truncate(text: &str, max_length: usize) -> String {
    if max_length == 0 {
        return String::new();
    }
    let mut indices = text.char_indices();
    let Some((cut_byte, _)) = indices.nth(max_length - 1) else {
        return text.to_string();
    };
    if indices.next().is_none() {
        return text.to_string();
    }
    let trimmed = text[..cut_byte].trim_end();
    let mut out = String::with_capacity(trimmed.len() + '\u{2026}'.len_utf8());
    out.push_str(trimmed);
    out.push('\u{2026}');
    out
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
    let Some(eq_offset) = after_kw.find('=') else {
        return xml.to_string();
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

#[inline]
fn is_non_article_rel(rel: &str) -> bool {
    rel.eq_ignore_ascii_case("self")
        || rel.eq_ignore_ascii_case("edit")
        || rel.eq_ignore_ascii_case("replies")
        || rel.eq_ignore_ascii_case("enclosure")
        || rel.eq_ignore_ascii_case("hub")
        || rel.eq_ignore_ascii_case("next")
        || rel.eq_ignore_ascii_case("previous")
}

/// Pick the article page among an entry's links (`rel` absent or `alternate` first),
/// falling back to a URL-shaped GUID.
fn article_link(links: &[feed_rs::model::Link], guid: &str, feed_url: &str) -> String {
    // A blank link resolves to the feed itself: it is not an article page.
    let mut fallback: Option<&str> = None;
    for link in links {
        let href = link.href.trim();
        if href.is_empty() || href == feed_url {
            continue;
        }
        match link.rel.as_deref() {
            None => return href.to_string(),
            Some(rel) if rel.eq_ignore_ascii_case("alternate") => return href.to_string(),
            Some(rel) if fallback.is_none() && !is_non_article_rel(rel) => {
                fallback = Some(href);
            }
            _ => {}
        }
    }
    if let Some(href) = fallback {
        href.to_string()
    } else if guid.starts_with("http://") || guid.starts_with("https://") {
        guid.to_string()
    } else {
        String::new()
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
    let cap = parsed
        .entries
        .len()
        .min(FeedDefaults::MAX_SUPPORTED_ITEMS_PER_FEED);
    let mut items = Vec::with_capacity(cap);
    let mut seen_ids = HashSet::with_capacity(cap);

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

        let guid = entry.id.trim();
        let link = article_link(&entry.links, guid, &base);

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
        let summary = strip_html_truncated(raw_summary, FeedDefaults::MAX_SUMMARY_LENGTH);

        let author = entry.authors.first().map(author_name).unwrap_or_default();

        let item = FeedItem::from_raw(source_id, title, &link, summary, published, author, guid);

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
