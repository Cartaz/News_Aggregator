//! Feed URL auto-discovery rules, XML/HTML/Cloudflare sniffing, and site overrides.

use encoding_rs::Encoding;
use url::Url;

const STANDARD_ROOT_PATHS: &[&str] = &[
    "/rss.xml",
    "/feed/",
    "/feed.xml",
    "/feeds.xml",
    "/rss",
    "/atom.xml",
    "/index.xml",
];

const BLOOMBERG_CANDIDATES: &[&str] = &[
    "https://feeds.bloomberg.com/news.rss",
    "https://feeds.bloomberg.com/markets/news.rss",
    "https://feeds.bloomberg.com/technology/news.rss",
    "https://feeds.bloomberg.com/politics/news.rss",
    "https://feeds.bloomberg.com/economics/news.rss",
    "https://feeds.bloomberg.com/business/news.rss",
];

const ECONOMIST_CANDIDATES: &[&str] = &[
    "https://www.economist.com/leaders/rss.xml",
    "https://www.economist.com/briefing/rss.xml",
    "https://www.economist.com/the-world-this-week/rss.xml",
    "https://www.economist.com/finance-and-economics/rss.xml",
    "https://www.economist.com/business/rss.xml",
    "https://www.economist.com/science-and-technology/rss.xml",
    "https://www.economist.com/the-economist-explains/rss.xml",
];

/// Return ordered fallback feed candidates for one HTTP(S) URL.
///
/// Conventional root paths come first (only for root URLs); site-specific
/// overrides for Bloomberg and The Economist follow afterwards.
pub fn candidate_feed_urls(base_url: &str) -> Vec<String> {
    let Ok(parsed) = Url::parse(base_url) else {
        return Vec::new();
    };
    let Some(host) = parsed.host_str() else {
        return Vec::new();
    };
    let scheme = parsed.scheme();
    if scheme.is_empty() {
        return Vec::new();
    }

    let netloc = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };

    let mut candidates = Vec::new();
    if parsed.path().is_empty() || parsed.path() == "/" {
        let base = format!("{scheme}://{netloc}");
        for path in STANDARD_ROOT_PATHS {
            candidates.push(format!("{base}{path}"));
        }
    }

    let netloc_lower = netloc.to_ascii_lowercase();
    let site_overrides: &[&str] = match netloc_lower.as_str() {
        "www.bloomberg.com" => BLOOMBERG_CANDIDATES,
        "www.economist.com" => ECONOMIST_CANDIDATES,
        _ => &[],
    };
    candidates.extend(site_overrides.iter().map(|s| (*s).to_string()));
    candidates
}

pub fn looks_like_xml(content: &[u8]) -> bool {
    if content.is_empty() {
        return false;
    }
    // Decode UTF-16 and strip any BOM so the markers below can match.
    let slice = &content[..content.len().min(1000)];
    let decoded = match Encoding::for_bom(slice) {
        Some((encoding, bom_len)) => encoding.decode(&slice[bom_len..]).0,
        None => String::from_utf8_lossy(slice),
    };
    let head = decoded.trim_start().as_bytes();
    if head.starts_with(b"<?xml") {
        return true;
    }
    head.windows(4).any(|w| w == b"<rss")
        || head.windows(5).any(|w| w == b"<feed")
        || head.windows(8).any(|w| w == b"<rdf:RDF")
}

pub fn looks_like_html(content: &[u8]) -> bool {
    if content.is_empty() {
        return false;
    }
    let slice = &content[..content.len().min(500)];
    let start = slice
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(slice.len());
    let head: Vec<u8> = slice[start..]
        .iter()
        .map(|b| b.to_ascii_lowercase())
        .collect();
    head.starts_with(b"<!doctype html") || head.starts_with(b"<html")
}

pub fn is_feed_url(url: &str) -> bool {
    let path = Url::parse(url)
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_default();
    [".xml", ".rss", ".atom", "/feed", "/rss", "/feed/"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

pub fn looks_like_cloudflare_challenge(content: &[u8]) -> bool {
    // An article or feed titled "Just a moment" is not a challenge page.
    if content.is_empty() || looks_like_xml(content) {
        return false;
    }
    let head: Vec<u8> = content[..content.len().min(2048)]
        .iter()
        .map(|b| b.to_ascii_lowercase())
        .collect();
    head.windows(13).any(|w| w == b"just a moment")
        || head.windows(23).any(|w| w == b"cf-browser-verification")
}
