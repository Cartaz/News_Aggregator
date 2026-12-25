//! Regression and edge-case tests for the optimized `na-core` CPU pipeline:
//! HTML discovery/icon extraction, bounded HTML stripping, zero-alloc date
//! parsing, deterministic item identity, and lazy `replace_items` matching.

use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use na_core::constants::FeedDefaults;
use na_core::feed_date::parse_feed_date;
use na_core::feed_link_extractor::{extract_feed_links, extract_icon_links};
use na_core::feed_parser::{parse_feed_bytes, strip_html, strip_html_truncated, truncate};
use na_core::item_identity::{canonicalize_url, make_feed_id, make_item_id, strip_tracking_params};
use na_core::models::{FeedItem, FeedSource};
use sha1::{Digest, Sha1};

fn ts(iso: &str) -> Timestamp {
    iso.parse::<Timestamp>().expect("valid timestamp")
}

// ---------------------------------------------------------------------------
// 1. feed_link_extractor: </head> cutoff, raw-text skipping, size cap, fallback
// ---------------------------------------------------------------------------

#[test]
fn icon_extraction_stops_at_head_end_and_skips_scripts_styles_comments() {
    let html = r#"
    <!DOCTYPE html>
    <html>
    <head>
      <!-- <link rel="icon" href="/commented.png"> </head> -->
      <style>
        /* </head> <link rel="icon" href="/in-style.png"> */
        body { color: #000; }
      </style>
      <script type="text/javascript">
        var fakeClose = "</head>";
        var fakeLink = '<link rel="icon" sizes="512x512" href="/in-script.png">';
      </script>
      <link rel="shortcut icon" href="/small.ico?v=1&amp;k=2" sizes="16x16">
      <LINK REL="ICON" TYPE="image/png" SIZES="64X64" HREF="/good.png" href="/ignored-dup.png">
      <link rel="apple-touch-icon" sizes="180x180" href="/apple.png">
      <link rel="icon" href="/vector.SVG?cache=1">
      <link rel="icon" type="IMAGE/SVG+XML" href="/vector-no-ext">
    </HEAD>
    <body>
      <link rel="icon" sizes="512x512" href="/after-head-must-be-ignored.png">
    </body>
    </html>
    "#;

    let icons = extract_icon_links(html, "https://example.com/news/");
    assert_eq!(
        icons,
        vec![
            "https://example.com/good.png",
            "https://example.com/small.ico?v=1&k=2",
            "https://example.com/apple.png",
        ]
    );
}

#[test]
fn icon_extraction_caps_input_safely_on_multibyte_utf8_boundary() {
    // Build > 512 KiB of multi-byte UTF-8 ('é' = 2 bytes) before a trailing icon
    let mut html = String::with_capacity(FeedDefaults::HTML_DISCOVERY_LIMIT + 1024);
    html.push_str("<html><head><link rel=\"icon\" href=\"/early.png\">");
    // Place an odd-byte offset so 2-byte UTF-8 chars straddle HTML_DISCOVERY_LIMIT
    html.push('x');
    while html.len() < FeedDefaults::HTML_DISCOVERY_LIMIT + 128 {
        html.push_str("caffè ");
    }
    html.push_str("<link rel=\"icon\" sizes=\"512x512\" href=\"/past-cap.png\"></head></html>");

    let icons = extract_icon_links(&html, "https://example.com/");
    assert_eq!(icons, vec!["https://example.com/early.png"]);
}

#[test]
fn feed_link_extraction_stops_at_head_on_valid_links_and_falls_back_when_head_invalid() {
    // Case A: valid <link rel="alternate"> in <head> stops before <body>
    let with_head = format!(
        "<html><head>\
         <script>var x = '</head><link rel=\"alternate\" type=\"application/rss+xml\" href=\"/fake.xml\">';</script>\
         <!-- <link rel=\"alternate\" type=\"application/rss+xml\" href=\"/comment.xml\"> -->\
         <link rel=\"alternate\" type=\"application/rss+xml\" href=\"/rss.xml?a=1&amp;b=2\">\
         </head><body>{}<link rel=\"alternate\" type=\"application/rss+xml\" href=\"/body.xml\"></body></html>",
        "<div>padding</div>".repeat(4000)
    );
    assert_eq!(
        extract_feed_links(with_head.as_bytes(), "https://example.com/"),
        vec!["https://example.com/rss.xml?a=1&b=2"]
    );

    // Case B: <head> only has disallowed scheme -> must fall back to <body> <a> tags
    let bad_head_fallback = br#"<html><head>
        <link rel="alternate" type="application/rss+xml" href="file:///etc/passwd">
        <link rel="alternate" type="application/rss+xml" href="javascript:alert(1)">
    </head><body>
        <a href="https://external.example/rss.xml">ext</a>
        <a href="/comments/feed/">comments</a>
        <a href="/blog/rss.xml?x=1&amp;y=2">main</a>
        <a href="https://www.example.com/blog/rss.xml?x=1&amp;y=2">dup</a>
        <a href="https://example.com/alt/feed.xml">apex-same-site</a>
        <a href="/atom.xml">atom</a>
    </body></html>"#;
    assert_eq!(
        extract_feed_links(bad_head_fallback, "https://www.example.com/"),
        vec![
            "https://www.example.com/blog/rss.xml?x=1&y=2",
            "https://example.com/alt/feed.xml",
            "https://www.example.com/atom.xml",
        ]
    );

    // Case C: invalid UTF-8 bytes in body do not panic
    let mut raw = b"<html><head><link rel=\"alternate\" type=\"application/atom+xml\" href=\"/ok.atom\"></head><body>".to_vec();
    raw.extend_from_slice(&[0xff, 0xfe, 0x80, 0x81]);
    raw.extend_from_slice(b"</body></html>");
    assert_eq!(
        extract_feed_links(&raw, "https://example.com/"),
        vec!["https://example.com/ok.atom"]
    );
}

#[test]
fn feed_link_extraction_handles_unclosed_raw_tags_and_large_anchor_fallback() {
    // Unclosed <script> should not trigger quadratic rescans or hide later valid <link>
    let unclosed = format!(
        "<html><head>{}<link rel=\"alternate\" type=\"application/rss+xml\" href=\"/ok.xml\"></head></html>",
        "<script>".repeat(500)
    );
    assert_eq!(
        extract_feed_links(unclosed.as_bytes(), "https://example.com/"),
        vec!["https://example.com/ok.xml"]
    );

    // 3000 <a> feed links deduplicate in insertion order and cap cleanly at 5
    let mut page = String::from("<html><head></head><body>");
    for i in 0..3000 {
        page.push_str(&format!(
            "<a class=\"x\" href=\"/sec-{}/feed.xml\">RSS {i}</a>",
            i % 100
        ));
    }
    page.push_str("</body></html>");
    let links = extract_feed_links(page.as_bytes(), "https://example.com/");
    assert_eq!(
        links,
        (0..FeedDefaults::MAX_FEED_CANDIDATES)
            .map(|i| format!("https://example.com/sec-{i}/feed.xml"))
            .collect::<Vec<_>>()
    );
}

// ---------------------------------------------------------------------------
// 2. feed_parser: strip_html_truncated exact equivalence & UTF-8 boundaries
// ---------------------------------------------------------------------------

#[test]
fn strip_html_truncated_matches_strip_html_then_truncate_on_all_boundaries() {
    let cases = [
        "",
        "   ",
        "<p>ciao</p>",
        "<b>H</b>ello world",
        "<p>hel</p><p>lo</p>",
        "<p>hell</p><p>o</p>",
        "<p>hel</p><p>l</p>",
        "<p>hel</p><p>l</p><p>x</p>",
        "<p><b>hel</b> <i>l</i>x</p>",
        "caffè&nbsp;&egrave; buonissimo &amp; caldo",
        "<div>🚀🔥✨🎉🌟💫</div><p>日本語テスト文字列</p>",
        "<style>.a{color:red}</style><script>alert('x')</script><p>Testo &ldquo;vero&rdquo;</p>",
        "<a title=\"a > b\">uno</a><br>due <a title=it's>tre</a> <!-- c -->x<![CDATA[y]]>z",
        "<a title=\"aperto>x</a> fine a < b && c > d testo <a",
        "a   \t\n\u{00A0}  b   c   d",
    ];

    for html in cases {
        let full = strip_html(html);
        for max_len in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 15, 25, 100, 800] {
            let expected = truncate(&full, max_len);
            let actual = strip_html_truncated(html, max_len);
            assert_eq!(
                actual, expected,
                "mismatch for html={html:?}, max_len={max_len}"
            );
        }
    }
}

#[test]
fn strip_html_truncated_handles_huge_entity_text_spanning_chunk_boundaries() {
    // > 4 KiB single text span with '&amp;' placed right across the 1024-byte chunk boundary
    let mut text = "a".repeat(1022);
    text.push_str("&amp;è🚀");
    text.push_str(&"b ".repeat(2000));

    let full = strip_html(&text);
    for max_len in [800, 1022, 1023, 1024, 1025, 1026, 1030] {
        assert_eq!(
            strip_html_truncated(&text, max_len),
            truncate(&full, max_len),
            "max_len={max_len}"
        );
    }
}

#[test]
fn strip_html_truncated_is_linear_on_malformed_markup() {
    for fragment in ["<a", "<a \"", "<a '\"", "<script>", "<style", "<!--", "</"] {
        let html = fragment.repeat(400 * 1024 / fragment.len());
        let start = Instant::now();
        let res = strip_html_truncated(&html, FeedDefaults::MAX_SUMMARY_LENGTH);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{fragment}: {:?}",
            start.elapsed()
        );
        assert!(res.chars().count() <= FeedDefaults::MAX_SUMMARY_LENGTH);
    }
}

#[test]
fn parse_feed_bytes_heavy_html_summary_matches_exact_truncation() {
    let mut body = String::new();
    for i in 0..200 {
        body.push_str(&format!(
            "<p>Paragrafo #{i} con caffè &amp; <b>grassetto</b> 🚀 e testo lungo.</p><script>x()</script>"
        ));
    }
    let expected_summary = truncate(&strip_html(&body), FeedDefaults::MAX_SUMMARY_LENGTH);
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <rss version=\"2.0\"><channel><title>Heavy</title>\
         <item><title>Art</title><link>https://example.com/1</link>\
         <guid>g1</guid><pubDate>Mon, 30 Nov 2026 10:00:00 +0100</pubDate>\
         <description><![CDATA[{body}]]></description></item></channel></rss>"
    );
    let (_, items) = parse_feed_bytes(
        xml.as_bytes(),
        "s1",
        "https://example.com/feed.xml",
        ts("2026-12-01T00:00:00Z"),
    )
    .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].summary, expected_summary);
    assert!(items[0].summary.chars().count() <= FeedDefaults::MAX_SUMMARY_LENGTH);
    assert!(items[0].summary.ends_with('\u{2026}'));
}

// ---------------------------------------------------------------------------
// 3. feed_date: fast-path ISO/RFC2822 and lenient edge cases
// ---------------------------------------------------------------------------

#[test]
fn parse_feed_date_covers_iso_rfc2822_and_non_standard_variants() {
    let cases = [
        ("Mon, 30 Nov 2026 10:00:00 +0100", "2026-11-30T09:00:00Z"),
        ("Mon, 5 Jan 2026 09:05:00 -0530", "2026-01-05T14:35:00Z"),
        ("5 Jan 99 09:05:00 GMT", "1999-01-05T09:05:00Z"),
        ("5 Jan 26 09:05 JST", "2026-01-05T00:05:00Z"),
        ("2026-11-30T10:00:00Z", "2026-11-30T10:00:00Z"),
        ("2026-11-30t10:00:00z", "2026-11-30T10:00:00Z"),
        ("2026-11-30T10:00:00.5Z", "2026-11-30T10:00:00.5Z"),
        ("2026-11-30T10:00:00,250+01:00", "2026-11-30T09:00:00.25Z"),
        (
            "2026-11-30T10:00:00.123456789Z",
            "2026-11-30T10:00:00.123456789Z",
        ),
        ("2026-11-30T10:00Z", "2026-11-30T10:00:00Z"),
        ("2026-11-30 10:00:00 +0100", "2026-11-30T09:00:00Z"),
        ("2026-11-30 10:00:00 CET", "2026-11-30T09:00:00Z"),
        ("2026-11-30 10:00:00 +0800 CST", "2026-11-30T02:00:00Z"),
        ("2026-11-30", "2026-11-30T00:00:00Z"),
        ("2026-11-30T24:00:00Z", "2026-11-30T00:00:00Z"),
        ("2026-11-30T10:00:60Z", "2026-11-30T10:00:59Z"),
        ("Mon, 30 Nov 2026 10:00:00 PM", "2026-11-30T22:00:00Z"),
        ("Mon, 30 Nov 2026 17:00:00 PM", "2026-11-30T17:00:00Z"),
        (
            "Mon, 30 Nov 2026 10:00:00 UNKNOWNTZ",
            "2026-11-30T10:00:00Z",
        ),
        ("Mar, 24 Nov 2026 10:00:00 +0100", "2026-11-24T09:00:00Z"),
        ("15 agosto 2026", "2026-08-15T00:00:00Z"),
    ];
    for (raw, expected) in cases {
        assert_eq!(parse_feed_date(raw), Some(ts(expected)), "{raw}");
    }

    for invalid in [
        "",
        "   ",
        "2026-13-01",
        "2026-02-30",
        "2026-11-30T99:00:00Z",
    ] {
        assert_eq!(parse_feed_date(invalid), None, "{invalid}");
    }
}

// ---------------------------------------------------------------------------
// 4. item_identity: golden SHA-1 IDs & canonicalize_url borrowed/owned parity
// ---------------------------------------------------------------------------

#[test]
fn golden_ids_for_guid_url_and_fallback_and_canonical_url_edge_cases() {
    let sha1_16 = |s: &str| {
        let d = Sha1::digest(s.as_bytes());
        d[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let now = ts("2026-11-26T14:56:00Z");
    let src = make_feed_id("https://example.com/feed.xml");
    assert_eq!(src, &sha1_16("https://example.com/feed.xml")[..12]);

    // GUID path ignores malformed/changing URL and trims whitespace
    let id_guid = make_item_id(&src, "Title", "://bad-url", now, "  urn:post:42  ");
    assert_eq!(id_guid, sha1_16(&format!("guid:{src}:urn:post:42")));

    // URL path canonicalizes before hashing
    let id_url = make_item_id(
        &src,
        "Title",
        "HTTPS://Example.COM:443/p?id=1&utm_source=rss#top",
        now,
        "   ",
    );
    assert_eq!(
        id_url,
        sha1_16(&format!("url:{src}:https://example.com/p?id=1"))
    );

    // Fallback path when both GUID and link are empty
    let id_fb = make_item_id(&src, "  Hello   WORLD  ", "   ", now, "");
    assert_eq!(
        id_fb,
        sha1_16(&format!(
            "fallback:{src}:hello world|2026-11-26T14:56:00+00:00"
        ))
    );

    // canonicalize_url borrowed vs owned edge cases
    assert_eq!(
        canonicalize_url("https://example.com/path?a=1&b=2"),
        "https://example.com/path?a=1&b=2"
    );
    assert_eq!(
        canonicalize_url("https://example.com/path?"),
        "https://example.com/path"
    );
    assert_eq!(
        canonicalize_url("https://example.com/path?p"),
        "https://example.com/path?p="
    );
    assert_eq!(
        canonicalize_url("https://example.com/path?a=1&&b=2&"),
        "https://example.com/path?a=1&b=2"
    );
    assert_eq!(
        canonicalize_url("https://example.com/path?utm_source=rss&fbclid=abc"),
        "https://example.com/path"
    );
    assert_eq!(canonicalize_url("http://[::1]:80/a#frag"), "http://::1/a");
    assert_eq!(
        canonicalize_url("https://user:pass@Example.COM:8443/a"),
        "https://user:pass@example.com:8443/a"
    );
    assert_eq!(
        canonicalize_url("https://:pass@example.com/a"),
        "https://example.com/a"
    );
    assert_eq!(
        strip_tracking_params("https://ex.com/a?utm_source=x&id=1&utm_term=y#h"),
        "https://ex.com/a?id=1#h"
    );
}

// ---------------------------------------------------------------------------
// 5. models: replace_items lazy GUID / link / fallback & duplicate paths
// ---------------------------------------------------------------------------

#[test]
fn replace_items_lazy_paths_preserve_read_state_and_deduplicate() {
    let now = ts("2026-12-01T12:00:00Z");
    let earlier = now - SignedDuration::from_hours(3);

    // 1) Initial empty source deduplicates incoming items
    let mut source = FeedSource::new("https://example.com/feed.xml", "Example");
    let a = FeedItem::from_raw(
        "s",
        "Alpha",
        "https://example.com/a",
        "",
        earlier,
        "",
        "g-a",
    );
    let b = FeedItem::from_raw("s", "Beta", "", "", earlier, "", "");
    let brand_new = source.replace_items([a.clone(), a.clone(), b.clone()], now);
    assert_eq!(brand_new.len(), 2);
    assert_eq!(source.items.len(), 2);
    assert!(source.mark_read(&a.id));
    assert!(source.mark_read(&b.id));

    // 2) Lazy GUID match when stored item has a different (legacy) ID
    source.items[0].id = "legacy-id-000000".to_string();
    let a_newer = FeedItem::from_raw(
        "s",
        "Alpha edited",
        "https://example.com/a-moved",
        "",
        now,
        "",
        "g-a",
    );
    // 3) Fallback match (empty link & empty GUID, different title spacing/case)
    let b_variant = FeedItem {
        id: "different-id-for-fallback".to_string(),
        source_id: "s".to_string(),
        title: "  beta  ".to_string(),
        link: String::new(),
        summary: String::new(),
        published: earlier,
        author: String::new(),
        read: false,
        guid: String::new(),
    };
    let c = FeedItem::from_raw("s", "Gamma", "https://example.com/c", "", now, "", "g-c");

    let new_batch = source.replace_items(
        [a_newer.clone(), a_newer.clone(), b_variant, c.clone()],
        now,
    );
    assert_eq!(new_batch, vec![c]);
    assert_eq!(source.items.len(), 3);
    // Alpha matched by lazy GUID -> stayed read and kept earlier timestamp
    assert!(source.items[0].read);
    assert_eq!(source.items[0].published, earlier);
    assert_eq!(source.items[0].link, "https://example.com/a-moved");
    // Beta matched by lazy fallback_identity_key -> stayed read
    assert!(source.items[1].read);
    // Gamma is brand new -> unread
    assert!(!source.items[2].read);
}
