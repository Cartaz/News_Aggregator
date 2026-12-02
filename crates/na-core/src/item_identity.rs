//! Deterministic source/article identity and URL canonicalization.
//!
//! IDs are persisted in `feeds.json`: changing any rule here makes known articles look new.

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

fn sha1_hex(input: &str) -> String {
    let digest = Sha1::digest(input.as_bytes());
    let mut hex = String::with_capacity(40);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Deterministic 12-char lowercase hex SHA-1 source ID (`sha1(url)[..12]`).
pub fn make_feed_id(url: &str) -> String {
    sha1_hex(url)[..12].to_string()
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

    let kept: Vec<&str> = query.split('&').filter(|pair| !is_tracked(pair)).collect();
    let mut out = base.to_string();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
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
    let value = raw_url.trim();
    if value.is_empty() {
        return String::new();
    }

    // Split scheme: must follow RFC 3986 scheme syntax before "://"
    let Some((raw_scheme, rest_after_scheme)) = value.split_once("://") else {
        return value.to_string();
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
        return value.to_string();
    }

    // Strip the fragment first: '#' takes precedence over '?'
    let without_fragment = match rest_after_scheme.split_once('#') {
        Some((before, _)) => before,
        None => rest_after_scheme,
    };

    // Split authority from path/query
    let auth_end = without_fragment
        .find(['/', '?'])
        .unwrap_or(without_fragment.len());
    let netloc_raw = &without_fragment[..auth_end];
    let path_and_query = &without_fragment[auth_end..];

    if netloc_raw.is_empty() {
        return value.to_string();
    }

    let (path, raw_query) = match path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path_and_query, None),
    };

    let scheme = raw_scheme.to_ascii_lowercase();

    let (userinfo, hostport) = match netloc_raw.rsplit_once('@') {
        Some((ui, hp)) => (Some(ui), hp),
        None => (None, netloc_raw),
    };

    let (hostname, port_opt) = match parse_hostport(hostport) {
        Some(hp) => hp,
        None => return value.to_string(),
    };

    if hostname.is_empty() {
        return value.to_string();
    }

    let port = match port_opt {
        Some(80) if scheme == "http" => None,
        Some(443) if scheme == "https" => None,
        other => other,
    };

    let mut netloc = String::new();
    if let Some(ui) = userinfo {
        // Only keep userinfo if the username is non-empty
        let (user, pass) = match ui.split_once(':') {
            Some((u, p)) => (u, Some(p)),
            None => (ui, None),
        };
        if !user.is_empty() {
            netloc.push_str(user);
            if let Some(p) = pass
                && !p.is_empty()
            {
                netloc.push(':');
                netloc.push_str(p);
            }
            netloc.push('@');
        }
    }
    netloc.push_str(&hostname);
    if let Some(p) = port {
        use std::fmt::Write as _;
        let _ = write!(&mut netloc, ":{p}");
    }

    let encoded_query = match raw_query {
        Some(q) if !q.is_empty() => filter_and_encode_query(q),
        _ => String::new(),
    };

    let mut out = String::with_capacity(
        scheme.len() + 3 + netloc.len() + path.len() + encoded_query.len() + 1,
    );
    out.push_str(&scheme);
    out.push_str("://");
    out.push_str(&netloc);
    out.push_str(path);
    if !encoded_query.is_empty() {
        out.push('?');
        out.push_str(&encoded_query);
    }
    out
}

fn parse_hostport(hostport: &str) -> Option<(String, Option<u16>)> {
    if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        let host = hostport[1..close].to_ascii_lowercase();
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
                Some((host.to_ascii_lowercase(), None))
            } else {
                let port = port_str.parse::<u16>().ok()?;
                Some((host.to_ascii_lowercase(), Some(port)))
            }
        }
        None => Some((hostport.to_ascii_lowercase(), None)),
    }
}

fn filter_and_encode_query(raw_query: &str) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in url::form_urlencoded::parse(raw_query.as_bytes()) {
        if !is_tracking_key(&k) {
            ser.append_pair(&k, &v);
        }
    }
    ser.finish()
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
    let clean_guid = guid.trim();
    let canonical_link = canonicalize_url(link);
    let identity = if !clean_guid.is_empty() {
        format!("guid:{source_id}:{clean_guid}")
    } else if !canonical_link.is_empty() {
        format!("url:{source_id}:{canonical_link}")
    } else {
        format!(
            "fallback:{source_id}:{}",
            fallback_identity_key(title, published)
        )
    };
    sha1_hex(&identity)[..16].to_string()
}
