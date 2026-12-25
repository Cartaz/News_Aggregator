//! Deterministic source/article identity and URL canonicalization.
//!
//! IDs are persisted in `feeds.json`: changing any rule here makes known articles look new.

use std::borrow::Cow;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use sha1::{Digest, Sha1};

const TRACKING_KEYS: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "mc_cid",
    "mc_eid",
    "utm_campaign",
    "utm_content",
    "utm_id",
    "utm_medium",
    "utm_source",
    "utm_term",
];

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

#[inline]
fn hex_prefix<const N: usize>(digest: &[u8]) -> String {
    debug_assert!(N.is_multiple_of(2) && digest.len() >= N / 2);
    let mut buf = [0u8; N];
    for (i, &b) in digest[..N / 2].iter().enumerate() {
        buf[i * 2] = HEX_LOWER[(b >> 4) as usize];
        buf[i * 2 + 1] = HEX_LOWER[(b & 0x0f) as usize];
    }
    std::str::from_utf8(&buf).expect("ASCII hex").to_owned()
}

/// Deterministic 12-char lowercase hex SHA-1 source ID (`sha1(url)[..12]`).
pub fn make_feed_id(url: &str) -> String {
    let digest = Sha1::digest(url.as_bytes());
    hex_prefix::<12>(&digest)
}

fn is_tracking_key(key: &str) -> bool {
    TRACKING_KEYS
        .iter()
        .any(|known| key.eq_ignore_ascii_case(known))
}

/// Remove tracking parameters from a link meant to be opened, leaving every
/// other byte (encoding, fragment, parameter order) untouched.
pub fn strip_tracking_params(raw_url: &str) -> String {
    let value = raw_url.trim();
    let (without_fragment, fragment) = match value.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (value, None),
    };
    let Some((base, query)) = without_fragment.split_once('?') else {
        return value.to_string();
    };
    let is_tracked = |pair: &str| is_tracking_key(pair.split('=').next().unwrap_or(""));
    if !query.split('&').any(is_tracked) {
        return value.to_string();
    }

    let mut out = String::with_capacity(value.len());
    out.push_str(base);
    let mut first = true;
    for pair in query.split('&') {
        if !is_tracked(pair) {
            out.push(if first { '?' } else { '&' });
            first = false;
            out.push_str(pair);
        }
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// Normalize a URL into a stable identity key (not meant to be opened):
/// - Trims whitespace; returns `""` if empty.
/// - Requires scheme and non-empty netloc/hostname, else returns trimmed input unchanged.
/// - Lowercases scheme and hostname.
/// - Strips default port (`http:80`, `https:443`).
/// - Preserves userinfo, path verbatim (no synthetic trailing `/`), and non-tracking
///   query parameters in original order.
/// - Strips fragment and known tracking parameters.
pub fn canonicalize_url(raw_url: &str) -> String {
    canonicalize_url_cow(raw_url).into_owned()
}

#[inline]
fn is_form_url_safe(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_'))
}

#[inline]
fn query_already_canonical(q: &str) -> bool {
    if q.is_empty() {
        return false;
    }
    for pair in q.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            return false;
        };
        if !is_form_url_safe(k) || !is_form_url_safe(v) || is_tracking_key(k) {
            return false;
        }
    }
    true
}

/// Borrowing variant of `canonicalize_url` that avoids allocating when the URL is
/// already in canonical form (lowercase scheme/host, no fragment/userinfo/port,
/// and no query requiring rewriting or tracking-parameter stripping).
pub(crate) fn canonicalize_url_cow(raw_url: &str) -> Cow<'_, str> {
    let value = raw_url.trim();
    if value.is_empty() {
        return Cow::Borrowed("");
    }

    // Split scheme: must follow RFC 3986 scheme syntax before "://"
    let Some((raw_scheme, rest_after_scheme)) = value.split_once("://") else {
        return Cow::Borrowed(value);
    };
    if raw_scheme.is_empty()
        || !raw_scheme.bytes().enumerate().all(|(i, b)| {
            if i == 0 {
                b.is_ascii_alphabetic()
            } else {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
            }
        })
    {
        return Cow::Borrowed(value);
    }

    // Strip the fragment first: '#' takes precedence over '?'
    let (without_fragment, has_fragment) = match rest_after_scheme.split_once('#') {
        Some((before, _)) => (before, true),
        None => (rest_after_scheme, false),
    };

    // Split authority from path/query
    let auth_end = without_fragment
        .find(['/', '?'])
        .unwrap_or(without_fragment.len());
    let netloc_raw = &without_fragment[..auth_end];
    let path_and_query = &without_fragment[auth_end..];

    if netloc_raw.is_empty() {
        return Cow::Borrowed(value);
    }

    let (path, raw_query) = match path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path_and_query, None),
    };

    let (userinfo, hostport) = match netloc_raw.rsplit_once('@') {
        Some((ui, hp)) => (Some(ui), hp),
        None => (None, netloc_raw),
    };

    let Some((raw_hostname, port_opt)) = parse_hostport_borrowed(hostport) else {
        return Cow::Borrowed(value);
    };

    if raw_hostname.is_empty() {
        return Cow::Borrowed(value);
    }

    let port = match port_opt {
        Some(80) if raw_scheme.eq_ignore_ascii_case("http") => None,
        Some(443) if raw_scheme.eq_ignore_ascii_case("https") => None,
        other => other,
    };

    // Zero-alloc fast path when input is already canonical.
    let already_canonical = !has_fragment
        && userinfo.is_none()
        && !hostport.contains(':')
        && !hostport.starts_with('[')
        && !raw_scheme.bytes().any(|b| b.is_ascii_uppercase())
        && !raw_hostname.bytes().any(|b| b.is_ascii_uppercase())
        && match raw_query {
            None => true,
            Some(q) => query_already_canonical(q),
        };
    if already_canonical {
        return Cow::Borrowed(value);
    }

    let mut out = String::with_capacity(value.len());
    push_ascii_lowercase(&mut out, raw_scheme);
    out.push_str("://");

    if let Some(ui) = userinfo {
        // Only keep userinfo if the username is non-empty
        let (user, pass) = match ui.split_once(':') {
            Some((u, p)) => (u, Some(p)),
            None => (ui, None),
        };
        if !user.is_empty() {
            out.push_str(user);
            if let Some(p) = pass
                && !p.is_empty()
            {
                out.push(':');
                out.push_str(p);
            }
            out.push('@');
        }
    }

    push_ascii_lowercase(&mut out, raw_hostname);
    if let Some(p) = port {
        use std::fmt::Write as _;
        let _ = write!(&mut out, ":{p}");
    }
    out.push_str(path);

    if let Some(q) = raw_query
        && !q.is_empty()
    {
        let before_q = out.len();
        out.push('?');
        let start = out.len();
        let mut ser = url::form_urlencoded::Serializer::for_suffix(&mut out, start);
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            if !is_tracking_key(&k) {
                ser.append_pair(&k, &v);
            }
        }
        let _ = ser.finish();
        if out.len() == start {
            out.truncate(before_q);
        }
    }

    Cow::Owned(out)
}

#[inline]
fn push_ascii_lowercase(out: &mut String, s: &str) {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        out.push_str(s);
        return;
    }
    for ch in s.chars() {
        out.push(ch.to_ascii_lowercase());
    }
}

fn parse_hostport_borrowed(hostport: &str) -> Option<(&str, Option<u16>)> {
    if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        let host = &hostport[1..close];
        let rest = &hostport[close + 1..];
        let port = if rest.is_empty() {
            None
        } else {
            let port_str = rest.strip_prefix(':')?;
            if port_str.is_empty() {
                None
            } else {
                Some(port_str.parse::<u16>().ok()?)
            }
        };
        // Brackets are dropped: the result is an identity key, never an openable URL.
        return Some((host, port));
    }

    match hostport.rsplit_once(':') {
        Some((host, port_str)) => {
            if port_str.is_empty() {
                Some((host, None))
            } else {
                let port = port_str.parse::<u16>().ok()?;
                Some((host, Some(port)))
            }
        }
        None => Some((hostport, None)),
    }
}

/// Format a `Timestamp` in UTC with zero subseconds as `YYYY-MM-DDTHH:MM:SS+00:00`.
pub fn format_utc_iso_no_us(ts: Timestamp) -> String {
    let z = ts.to_zoned(TimeZone::UTC);
    z.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

/// Format a `Timestamp` in UTC as ISO-8601 (with `.ffffff` when subseconds are non-zero, omitted when zero).
pub fn format_utc_iso(ts: Timestamp) -> String {
    let z = ts.to_zoned(TimeZone::UTC);
    let us = ts.subsec_nanosecond().div_euclid(1_000);
    if us == 0 {
        z.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        format!("{}.{:06}+00:00", z.strftime("%Y-%m-%dT%H:%M:%S"), us)
    }
}

/// Readable/stable key used when neither GUID nor URL is available.
pub fn fallback_identity_key(title: &str, published: Timestamp) -> String {
    let normalized_title = title
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let timestamp = format_utc_iso_no_us(published);
    format!("{normalized_title}|{timestamp}")
}

/// Generate the 16-char lowercase hex SHA-1 item ID: GUID -> canonical URL -> fallback.
pub fn make_item_id(
    source_id: &str,
    title: &str,
    link: &str,
    published: Timestamp,
    guid: &str,
) -> String {
    let mut hasher = Sha1::new();
    let clean_guid = guid.trim();
    if !clean_guid.is_empty() {
        hasher.update(b"guid:");
        hasher.update(source_id.as_bytes());
        hasher.update(b":");
        hasher.update(clean_guid.as_bytes());
    } else {
        let canonical_link = canonicalize_url_cow(link);
        if !canonical_link.is_empty() {
            hasher.update(b"url:");
            hasher.update(source_id.as_bytes());
            hasher.update(b":");
            hasher.update(canonical_link.as_bytes());
        } else {
            hasher.update(b"fallback:");
            hasher.update(source_id.as_bytes());
            hasher.update(b":");
            let fallback = fallback_identity_key(title, published);
            hasher.update(fallback.as_bytes());
        }
    }
    let digest = hasher.finalize();
    hex_prefix::<16>(&digest)
}
