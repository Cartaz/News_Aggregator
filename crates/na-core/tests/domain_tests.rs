//! Domain tests: identity, parsing, discovery, settings, serialization and view models.

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use na_core::constants::FeedDefaults;
use na_core::feed_discovery::{
    candidate_feed_urls, is_feed_url, looks_like_cloudflare_challenge, looks_like_html,
    looks_like_xml,
};
use na_core::feed_link_extractor::{
    extract_feed_links, extract_icon_links, icon_cache_key, icon_extension, origin_for_source,
};
use na_core::feed_parser::{parse_feed_bytes, strip_html, truncate};
use na_core::feed_serializer::{
    deserialize_catalog_reader, deserialize_catalog_str, deserialize_catalog_value,
    deserialize_source, parse_iso_datetime, serialize_catalog, serialize_catalog_to_writer,
    serialize_source,
};
use na_core::item_identity::{canonicalize_url, format_utc_iso, make_feed_id, make_item_id};
use na_core::models::{FeedItem, FeedSource};
use na_core::refresh_state::{RefreshScope, RefreshState};
use na_core::settings::Settings;
use na_core::view_models::{
    ArticleRowData, filter_articles, format_relative_time, normalize_user_url,
    previous_article_to_mark_read, validate_external_url, viewport_text_scale,
};

fn ts(iso: &str) -> Timestamp {
    iso.parse::<Timestamp>().expect("valid timestamp")
}

fn sample_rss_bytes(now: Timestamp) -> Vec<u8> {
    let d1 = now - SignedDuration::from_hours(2);
    let d2 = now - SignedDuration::from_hours(1);
    let rfc1 = d1
        .to_zoned(jiff::tz::TimeZone::UTC)
        .strftime("%a, %d %b %Y %H:%M:%S +0000")
        .to_string();
    let rfc2 = d2
        .to_zoned(jiff::tz::TimeZone::UTC)
        .strftime("%a, %d %b %Y %H:%M:%S +0000")
        .to_string();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>Feed di Prova</title>
    <link>https://example.com</link>
    <description>Feed di test</description>
    <item>
      <title>Primo articolo</title>
      <link>https://example.com/1</link>
      <description>&lt;p&gt;Testo con &lt;b&gt;HTML&lt;/b&gt; da pulire.&lt;/p&gt;</description>
      <pubDate>{rfc1}</pubDate>
      <author>Autore 1</author>
    </item>
    <item>
      <title>Secondo articolo</title>
      <link>https://example.com/2</link>
      <description>Testo semplice senza HTML.</description>
      <pubDate>{rfc2}</pubDate>
    </item>
  </channel>
</rss>"#
    )
    .into_bytes()
}

// ---------------------------------------------------------------------------
// 1. Item identity & golden SHA-1 ids
// ---------------------------------------------------------------------------

#[test]
fn golden_item_ids_match_byte_for_byte() {
    // Ids already stored by earlier releases must not change.
    let source_id = make_feed_id("https://guru3d.com");
    assert_eq!(source_id, "09905e73c5f0");

    let item_id = make_item_id(
        &source_id,
        "Kioxia GP2 targets 18 million IOPS for GPU-accessible flash",
        "https://www.guru3d.com/story/kioxia-gp2-targets-18-million-iops-for-gpuaccessible-flash/",
        ts("2026-11-26T14:56:00Z"),
        "https://www.guru3d.com/story/kioxia-gp2-targets-18-million-iops-for-gpuaccessible-flash/",
    );
    assert_eq!(item_id, "c9849fb9fbd55fcf");
}

#[test]
fn guid_has_priority_over_changed_link() {
    let now = ts("2026-08-21T10:00:00Z");
    let first = FeedItem::from_raw(
        "source-1",
        "Article",
        "https://example.com/old",
        "",
        now,
        "",
        "post-42",
    );
    let second = FeedItem::from_raw(
        "source-1",
        "Article",
        "https://example.com/new",
        "",
        now,
        "",
        "post-42",
    );
    assert_eq!(first.id, second.id);
    assert_eq!(first.guid, "post-42");
}

#[test]
fn tracking_parameters_do_not_change_identity() {
    let now = ts("2026-08-21T10:00:00Z");
    let tracked = FeedItem::from_raw(
        "source-1",
        "Article",
        "https://Example.com/story?id=9&utm_source=rss&utm_campaign=test#top",
        "",
        now,
        "",
        "",
    );
    let clean = FeedItem::from_raw(
        "source-1",
        "Article",
        "https://example.com/story?id=9",
        "",
        now,
        "",
        "",
    );
    assert_eq!(tracked.id, clean.id);
    // The stored link only loses the tracking parameters.
    assert_eq!(tracked.link, "https://Example.com/story?id=9#top");
}

#[test]
fn canonicalize_url_preserves_order_and_omits_synthetic_slash() {
    assert_eq!(
        canonicalize_url("HTTPS://Example.COM:443/a?b=2&utm_medium=rss&a=1#fragment"),
        "https://example.com/a?b=2&a=1"
    );
    assert_eq!(
        canonicalize_url("https://Example.COM"),
        "https://example.com"
    );
    assert_eq!(
        canonicalize_url("http://Example.COM:80/path?fbclid=1&gclid=2&keep=ok"),
        "http://example.com/path?keep=ok"
    );
    assert_eq!(canonicalize_url("not-a-url"), "not-a-url");
    assert_eq!(canonicalize_url("   "), "");
}

#[test]
fn fallback_identity_works_without_link_or_guid() {
    let now = ts("2026-08-21T10:00:00Z");
    let first = FeedItem::from_raw("source-1", "Same title", "", "", now, "", "");
    let second = FeedItem::from_raw("source-1", "  same   TITLE  ", "", "", now, "", "");
    assert_eq!(first.id, second.id);
    assert_eq!(first.link, "");
}

#[test]
fn legacy_link_id_migrates_without_becoming_new() {
    let now = ts("2026-08-21T10:00:00Z");
    let old_link = "https://example.com/story?utm_source=rss&id=7";
    let digest = Sha1::digest(old_link.as_bytes());
    let legacy_id: String = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()[..16]
        .to_string();

    let old = FeedItem {
        id: legacy_id,
        source_id: "source-1".to_string(),
        title: "Article".to_string(),
        link: old_link.to_string(),
        summary: "old".to_string(),
        published: now,
        author: String::new(),
        read: true,
        guid: String::new(),
    };
    let mut source = FeedSource::new("https://example.com/feed.xml", "Example");
    source.items.push(old);

    let new = FeedItem::from_raw(
        "source-1",
        "Article",
        "https://example.com/story?id=7",
        "",
        now + SignedDuration::from_mins(10),
        "",
        "guid-7",
    );

    let brand_new = source.replace_items([new.clone()], now);
    assert!(brand_new.is_empty());
    assert_eq!(source.items.len(), 1);
    assert_eq!(source.items[0].id, new.id);
    assert_eq!(source.items[0].guid, "guid-7");
    assert!(source.items[0].read);
    // Undated/newer published must never move forward in time (min(new, old))
    assert_eq!(source.items[0].published, now);
}

#[test]
fn same_guid_with_changed_link_preserves_read_state() {
    let now = ts("2026-08-21T10:00:00Z");
    let mut source = FeedSource::new("https://example.com/feed.xml", "Example");
    let first = FeedItem::from_raw(
        "source-1",
        "Article",
        "https://example.com/a",
        "",
        now,
        "",
        "stable-guid",
    );
    let second = FeedItem::from_raw(
        "source-1",
        "Article",
        "https://example.com/b",
        "",
        now,
        "",
        "stable-guid",
    );

    assert_eq!(
        source.replace_items([first.clone()], now),
        vec![first.clone()]
    );
    assert!(source.mark_read(&first.id));
    assert!(source.replace_items([second], now).is_empty());
    assert!(source.items[0].read);
    assert_eq!(source.items[0].link, "https://example.com/b");
}

#[test]
fn unread_badge_excludes_expired_articles_over_48h() {
    let now = ts("2026-08-21T10:00:00Z");
    let mut source = FeedSource::new("https://example.com", "Example");
    source.items.push(FeedItem::from_raw(
        source.id(),
        "Old",
        "https://example.com/old",
        "",
        now - SignedDuration::from_hours(72),
        "",
        "",
    ));
    source.items.push(FeedItem::from_raw(
        source.id(),
        "Borderline",
        "https://example.com/recent",
        "",
        now - SignedDuration::from_hours(47),
        "",
        "",
    ));
    assert_eq!(source.unread_count(now), 1);
}

// ---------------------------------------------------------------------------
// 2. HTML stripper, truncate, and feed parser
// ---------------------------------------------------------------------------

#[test]
fn strip_html_and_truncate() {
    assert_eq!(strip_html("<p>ciao</p>"), "ciao");
    assert_eq!(strip_html("<b>bold</b>"), "bold");
    assert_eq!(strip_html("<p>Testo &amp; altro</p>"), "Testo & altro");
    assert_eq!(strip_html(""), "");
    assert_eq!(strip_html("<div><p>uno</p><p>due</p></div>"), "uno due");

    assert_eq!(truncate("ciao", 10), "ciao");
    let truncated = truncate("abcdefghijklmnopqrstuvwxyz", 10);
    assert_eq!(truncated.chars().count(), 10);
    assert!(truncated.ends_with('\u{2026}'));
}

#[test]
fn parse_valid_rss_without_guid_uses_url_identity() {
    let now = ts("2026-08-21T10:00:00Z");
    let rss = sample_rss_bytes(now);
    let (title, items) = parse_feed_bytes(&rss, "src1", "https://x", now).unwrap();
    assert_eq!(title, "Feed di Prova");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].title, "Primo articolo");
    assert_eq!(items[0].link, "https://example.com/1");
    assert_eq!(items[0].guid, "");
    assert_eq!(
        items[0].id,
        make_item_id(
            "src1",
            "Primo articolo",
            "https://example.com/1",
            items[0].published,
            ""
        )
    );
    assert!(items[0].summary.contains("HTML"));
    assert!(!items[0].summary.contains('<'));
    assert_eq!(items[0].source_id, "src1");
    assert_ne!(items[0].id, items[1].id);
}

#[test]
fn parse_empty_and_invalid_xml_fail() {
    let now = ts("2026-08-21T10:00:00Z");
    assert!(parse_feed_bytes(b"", "src1", "https://x", now).is_err());
    assert!(parse_feed_bytes(b"not xml at all", "src1", "https://x", now).is_err());
}

#[test]
fn valid_empty_rss_and_atom_feeds_succeed() {
    let now = ts("2026-09-29T00:00:00Z");
    let rss = b"<rss version=\"2.0\"><channel><title>Empty</title><link>https://example.com</link><description>Empty</description></channel></rss>";
    let atom = b"<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>Empty</title><id>urn:empty</id><updated>2026-09-29T00:00:00Z</updated></feed>";

    assert_eq!(
        parse_feed_bytes(rss, "source", "https://example.com/feed.xml", now).unwrap(),
        ("Empty".to_string(), vec![])
    );
    assert_eq!(
        parse_feed_bytes(atom, "source", "https://example.com/feed.xml", now).unwrap(),
        ("Empty".to_string(), vec![])
    );
}

#[test]
fn parser_deduplicates_guid_accepts_linkless_and_supplies_more_than_50() {
    let now = ts("2026-08-21T10:00:00Z");

    let dup_xml = br#"<?xml version='1.0'?>
<rss version='2.0'><channel><title>Example</title>
<item><title>One</title><link>https://example.com/one</link><guid>same</guid>
<pubDate>Fri, 21 Aug 2026 10:00:00 +0000</pubDate></item>
<item><title>Duplicate</title><link>https://example.com/two</link><guid>same</guid>
<pubDate>Fri, 21 Aug 2026 10:01:00 +0000</pubDate></item>
</channel></rss>"#;
    let (_, items) =
        parse_feed_bytes(dup_xml, "source-1", "https://example.com/feed.xml", now).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].guid, "same");

    let linkless = br#"<?xml version='1.0'?>
<rss version='2.0'><channel><title>Example</title>
<item><title>One</title><guid isPermaLink='false'>opaque-1</guid>
<pubDate>Fri, 21 Aug 2026 10:00:00 +0000</pubDate></item>
</channel></rss>"#;
    let (_, items) =
        parse_feed_bytes(linkless, "source-1", "https://example.com/feed.xml", now).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].guid, "opaque-1");
    assert_eq!(items[0].link, "");

    let many_items: String = (0..70)
        .map(|i| format!("<item><title>{i}</title><guid>urn:item:{i}</guid></item>"))
        .collect();
    let many_xml =
        format!("<rss version=\"2.0\"><channel><title>Many</title>{many_items}</channel></rss>");
    let (_, parsed) = parse_feed_bytes(
        many_xml.as_bytes(),
        "source",
        "https://example.com/feed.xml",
        now,
    )
    .unwrap();
    assert_eq!(parsed.len(), 70);

    // Entries with no link, no guid, and no date are skipped -> error if none remain
    let unstable = br#"<rss version="2.0"><channel><title>Unstable</title><item><title>No identity</title></item></channel></rss>"#;
    assert!(parse_feed_bytes(unstable, "s", "https://example.com/f", now).is_err());
}

#[test]
fn parser_handles_windows_1252_non_utf8_feed() {
    let now = ts("2026-08-21T10:00:00Z");
    let mut xml =
        b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><rss version=\"2.0\"><channel><title>Caff"
            .to_vec();
    xml.push(0xe8); // è in ISO-8859-1 / Windows-1252
    xml.extend_from_slice(
        b"</title><item><title>Novit\xe0</title><link>https://example.com/1</link></item></channel></rss>",
    );
    let (title, items) = parse_feed_bytes(&xml, "s1", "https://example.com/rss", now).unwrap();
    assert_eq!(title, "Caffè");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Novità");

    // Regression: multi-byte UTF-8 straddling byte index 256 after Windows-1252 decode
    let mut padded =
        b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><rss version=\"2.0\"><channel><title>"
            .to_vec();
    padded.extend(std::iter::repeat_n(0xe8u8, 220));
    padded.extend_from_slice(
        b"</title><item><title>Ok</title><link>https://example.com/2</link></item></channel></rss>",
    );
    let (title2, items2) = parse_feed_bytes(&padded, "s1", "https://example.com/rss", now).unwrap();
    assert_eq!(title2.chars().count(), 220);
    assert_eq!(items2.len(), 1);

    // Regression: empty <summary> falls back to <content> in Atom
    let atom = br#"<feed xmlns="http://www.w3.org/2005/Atom">
      <title>Atom</title><id>urn:a</id><updated>2026-08-21T10:00:00Z</updated>
      <entry>
        <title>Body Fallback</title><id>urn:e1</id>
        <link href="https://example.com/e1"/>
        <updated>2026-08-21T10:00:00Z</updated>
        <summary></summary>
        <content type="html">&lt;p&gt;Contenuto reale&lt;/p&gt;</content>
      </entry>
    </feed>"#;
    let (_, atom_items) = parse_feed_bytes(atom, "s1", "https://example.com/atom", now).unwrap();
    assert_eq!(atom_items[0].summary, "Contenuto reale");
}

// ---------------------------------------------------------------------------
// 3. Discovery, HTML link extraction, and icon sniffing
// ---------------------------------------------------------------------------

#[test]
fn discovery_and_sniffing() {
    let html_rel = br#"<!DOCTYPE html><html><head>
        <link rel="alternate" type="application/rss+xml" href="/feed.xml" title="RSS Feed"/>
    </head><body></body></html>"#;
    let html_abs = br#"<!DOCTYPE html><html><head>
        <link rel="alternate" type="application/atom+xml" href="https://feeds.feedburner.com/ExampleSite"/>
    </head></html>"#;
    let rss =
        b"<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>T</title></channel></rss>";

    assert!(looks_like_xml(rss));
    assert!(!looks_like_xml(html_rel));
    assert!(looks_like_html(html_rel));
    assert_eq!(
        extract_feed_links(html_rel, "https://example.com/"),
        vec!["https://example.com/feed.xml"]
    );
    assert_eq!(
        extract_feed_links(html_abs, "https://example.com/"),
        vec!["https://feeds.feedburner.com/ExampleSite"]
    );
    assert!(extract_feed_links(b"", "https://example.com/").is_empty());

    assert!(is_feed_url("https://example.com/rss.xml"));
    assert!(is_feed_url("https://example.com/feed"));
    assert!(is_feed_url("https://example.com/feed/"));
    assert!(is_feed_url("https://example.com/atom.xml"));
    assert!(!is_feed_url("https://example.com/"));
    assert!(!is_feed_url("https://example.com/news/article-1"));

    let paths = candidate_feed_urls("https://www.bloomberg.com/");
    let idx_rss = paths
        .iter()
        .position(|p| p == "https://www.bloomberg.com/rss.xml")
        .unwrap();
    let idx_override = paths
        .iter()
        .position(|p| p == "https://feeds.bloomberg.com/news.rss")
        .unwrap();
    assert!(idx_rss < idx_override);

    assert!(
        candidate_feed_urls("https://www.bloomberg.com/europe")
            .contains(&"https://feeds.bloomberg.com/news.rss".to_string())
    );
    assert!(
        candidate_feed_urls("https://www.economist.com/")
            .contains(&"https://www.economist.com/the-economist-explains/rss.xml".to_string())
    );
    assert!(
        candidate_feed_urls("https://www.tomshardware.com/")
            .contains(&"https://www.tomshardware.com/feeds.xml".to_string())
    );
    assert!(candidate_feed_urls("https://example.com/news/").is_empty());

    // Bounded same-site anchor fallback (excludes comments & external & non-http)
    let mut anchors = String::new();
    for i in 0..60 {
        anchors.push_str(&format!("<a href=\"/feed-{i}\">x</a>"));
    }
    let html = format!(
        "<html><body><a href=\"https://other.example/feed\">x</a>\
         <a href=\"/comments/feed/\">c</a><a href=\"javascript:feed()\">j</a>{anchors}</body></html>"
    );
    assert_eq!(
        extract_feed_links(html.as_bytes(), "https://www.example.com/"),
        (0..5)
            .map(|i| format!("https://www.example.com/feed-{i}"))
            .collect::<Vec<_>>()
    );

    // Drop file:// schemes in declared links
    let bad_scheme = br#"<html><head>
        <link rel="alternate" type="application/rss+xml" href="file:///etc/passwd">
        <link rel="alternate" type="application/rss+xml" href="https://feeds.example.net/x">
    </head></html>"#;
    assert_eq!(
        extract_feed_links(bad_scheme, "https://example.com/"),
        vec!["https://feeds.example.net/x"]
    );

    // Cloudflare challenge detection
    assert!(looks_like_cloudflare_challenge(
        b"<!DOCTYPE html><html><head><title>Just a moment...</title></head></html>"
    ));
    assert!(!looks_like_cloudflare_challenge(rss));
    assert!(!looks_like_cloudflare_challenge(b""));
}

#[test]
fn favicon_discovery_key_and_sniffing() {
    let html = r#"
        <html><head>
          <link rel="icon" type="image/png" href="/favicon-32.png" sizes="32x32">
          <link rel="mask-icon" type="image/svg+xml" href="/brand.svg">
        </head></html>
    "#;
    let links = extract_icon_links(html, "https://example.com/");
    assert_eq!(links, vec!["https://example.com/favicon-32.png"]);

    let source = FeedSource::new("https://example.com/feed.xml", "Example");
    let origin = origin_for_source(&source).unwrap();
    assert_eq!(origin, "https://example.com");
    assert_eq!(icon_cache_key(&origin).len(), 24);
    assert_eq!(
        icon_cache_key("HTTPS://EXAMPLE.COM"),
        icon_cache_key(&origin)
    );

    assert_eq!(icon_extension(b"\x89PNG\r\n\x1a\nxxxx"), Some("png"));
    assert_eq!(icon_extension(b"\x00\x00\x01\x00abcd"), Some("ico"));
    assert_eq!(icon_extension(b"RIFF1234WEBP"), None);
    assert_eq!(
        icon_extension(b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
        None
    );
    assert_eq!(icon_extension(b"<!DOCTYPE html><html>"), None);
}

// ---------------------------------------------------------------------------
// 4. Settings strict validation & legacy keys tolerance
// ---------------------------------------------------------------------------

#[test]
fn settings_validation_and_obsolete_keys() {
    let raw = json!({
        "refresh_interval_minutes": 30,
        "show_unread_only": true,
        "font_family": "Inter",
        "removed_legacy_option": "old-value"
    });
    let (settings, unknown) = Settings::from_raw_json(&raw).unwrap();
    assert_eq!(settings.refresh_interval_minutes, 30);
    assert!(settings.show_unread_only);
    assert_eq!(unknown, vec!["font_family", "removed_legacy_option"]);

    // Non-object rejected
    assert!(Settings::from_raw_json(&json!([])).is_err());

    // Strict type checks
    let invalid_cases: Vec<Value> = vec![
        json!({"notify_new_items": "false"}),
        json!({"window_width": "1280"}),
        json!({"window_height": -1}),
        json!({"source_split_width": null}),
        json!({"refresh_interval_minutes": true}),
        json!({"font_scale_factor": "1.0"}),
        json!({"close_to_tray": []}),
        json!({"max_items_per_feed": 3.5}),
        json!({"refresh_interval_minutes": -1}),
        json!({"max_items_per_feed": 0}),
        json!({"font_scale_factor": 5.0}),
        json!({"window_width": 9999999999999i64}),
        json!({"refresh_interval_minutes": 9999999999999i64}),
    ];
    for case in invalid_cases {
        assert!(
            Settings::from_raw_json(&case).is_err(),
            "expected error for {case}"
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Serializer backward compatibility & fault tolerance
// ---------------------------------------------------------------------------

#[test]
fn serializer_tolerates_bad_items_naive_dates_and_missing_guid() {
    let naive_iso = "2026-09-29T10:15:30";
    let parsed = parse_iso_datetime(naive_iso).unwrap();
    assert_eq!(parsed, ts("2026-09-29T10:15:30Z"));

    let json_text = json!({
        "sources": [
            null,
            {"url": 123},
            {
                "url": "https://example.com/feed.xml",
                "items": [
                    null,
                    {"published": []},
                    {
                        "id": "legacy",
                        "source_id": "old",
                        "title": "Good",
                        "published": naive_iso,
                        "read": true
                    }
                ]
            }
        ]
    })
    .to_string();

    let (sources, warnings) = deserialize_catalog_str(&json_text);
    assert_eq!(sources.len(), 1);
    assert!(!warnings.is_empty());
    let src = &sources[0];
    assert_eq!(src.items.len(), 1);
    assert_eq!(src.items[0].source_id, src.id());
    assert!(src.items[0].read);
    assert_eq!(src.items[0].guid, "");

    // Round-trip serialization
    let encoded = serialize_catalog(&sources).unwrap();
    let (reloaded, _) = deserialize_catalog_str(&encoded);
    assert_eq!(reloaded, sources);

    // Missing resolved_feed_url / etag / last_modified stay compatible
    let (minimal, _) = deserialize_source(&json!({
        "url": "https://example.com",
        "title": "Example",
        "items": []
    }))
    .unwrap();
    assert_eq!(minimal.resolved_feed_url, "");
    assert_eq!(minimal.http_etag, "");
    assert_eq!(minimal.http_last_modified, "");

    let val = serialize_source(&minimal);
    assert_eq!(val["url"], "https://example.com");
}

#[test]
fn streaming_serializer_and_reader_round_trip_and_chunk_boundaries() {
    struct OneByteInterruptedReader<'a> {
        bytes: &'a [u8],
        pos: usize,
        toggle_eintr: bool,
    }

    impl std::io::Read for OneByteInterruptedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.bytes.len() {
                return Ok(0);
            }
            self.toggle_eintr = !self.toggle_eintr;
            if self.toggle_eintr {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "simulated EINTR",
                ));
            }
            buf[0] = self.bytes[self.pos];
            self.pos += 1;
            Ok(1)
        }
    }

    let mut s1 = FeedSource::new(
        "https://example.com/feed.xml",
        "Feed \"Quoted\" \\ {braces}",
    );
    s1.category = "Tech & \"Science\"".to_string();
    s1.last_updated = Some(ts("2026-11-28T22:57:05.837902Z"));
    s1.last_error = "line1\nline2\\end".to_string();
    s1.resolved_feed_url = "https://example.com/atom.xml".to_string();
    s1.http_etag = "\"abc-123\"".to_string();
    s1.http_last_modified = "Sat, 28 Nov 2026 22:00:00 GMT".to_string();
    let sid1 = s1.id();
    let mut item1 = FeedItem::from_raw(
        &sid1,
        "Titolo con \"virgolette\", \\backslash\\, [quadre] e {graffe} — caffè",
        "https://example.com/art/1",
        "Sommario con \n a capo e \t tab e \"}\" finto",
        ts("2024-02-29T23:59:59.000001Z"),
        "Redazione",
        "urn:item:1",
    );
    item1.read = true;
    let item2 = FeedItem::from_raw(
        &sid1,
        "Unix epoch & pre-1970 check",
        "https://example.com/art/2",
        "",
        ts("1970-01-01T00:00:00Z"),
        "",
        "",
    );
    let item3 = FeedItem::from_raw(
        &sid1,
        "Pre-1970 fallback",
        "https://example.com/art/3",
        "",
        ts("1969-12-31T23:59:59Z"),
        "",
        "urn:item:3",
    );
    s1.items = vec![item1, item2, item3];

    let mut s2 = FeedSource::new("https://paused.example/rss", "Paused");
    s2.enabled = false;
    s2.last_updated = None;

    let catalog = vec![s1, s2];

    let mut streamed_bytes = Vec::new();
    serialize_catalog_to_writer(&catalog, &mut streamed_bytes).unwrap();
    let streamed_str = String::from_utf8(streamed_bytes.clone()).unwrap();
    let direct_str = serialize_catalog(&catalog).unwrap();
    assert_eq!(streamed_str, direct_str);

    // Timestamps serialized by stack formatter match `format_utc_iso` byte-for-byte.
    let parsed_val: Value = serde_json::from_str(&streamed_str).unwrap();
    assert_eq!(
        parsed_val["sources"][0]["last_updated"].as_str().unwrap(),
        format_utc_iso(catalog[0].last_updated.unwrap())
    );
    for (idx, item) in catalog[0].items.iter().enumerate() {
        assert_eq!(
            parsed_val["sources"][0]["items"][idx]["published"]
                .as_str()
                .unwrap(),
            format_utc_iso(item.published)
        );
    }

    // Round-trip through reader (normal + 1-byte/EINTR chunked), str, and Value.
    let (from_reader, w1) = deserialize_catalog_reader(streamed_bytes.as_slice()).unwrap();
    let (from_1byte, w2) = deserialize_catalog_reader(OneByteInterruptedReader {
        bytes: &streamed_bytes,
        pos: 0,
        toggle_eintr: false,
    })
    .unwrap();
    let (from_str, w3) = deserialize_catalog_str(&streamed_str);
    let (from_val, w4) = deserialize_catalog_value(&parsed_val);

    assert!(w1.is_empty() && w2.is_empty() && w3.is_empty() && w4.is_empty());
    assert_eq!(from_reader, catalog);
    assert_eq!(from_1byte, catalog);
    assert_eq!(from_str, catalog);
    assert_eq!(from_val, catalog);
}

#[test]
fn streaming_deserializer_matches_dom_on_corruption_unknown_fields_and_key_order() {
    let cases = [
        // Non-object root, missing sources, non-list sources
        r#"[]"#.to_string(),
        r#"[1, {"a": [2, 3]}]"#.to_string(),
        r#"null"#.to_string(),
        r#"{}"#.to_string(),
        r#"{"extra": {"sources": [1, 2]}, "sources": {"not": "list"}}"#.to_string(),
        // Unknown root/source/item fields, `items` appearing BEFORE `url`, mixed corrupt entries
        json!({
            "schema_version": 99,
            "nested_meta": {"sources": [{"url": "fake"}], "brace": "}"},
            "sources": [
                null,
                123,
                [],
                {"url": "   "},
                {"url": 42, "items": [{"id": "x"}]},
                {"url": "https://bad-enabled.example", "enabled": "yes"},
                {
                    "items": [
                        null,
                        42,
                        [],
                        {"id": "", "title": "Empty id", "published": "2026-09-29T10:00:00Z"},
                        {"id": 123, "title": "Non-string id", "published": "2026-09-29T10:00:00Z"},
                        {"id": "bad-read", "title": "Bad read", "published": "2026-09-29T10:00:00Z", "read": "true"},
                        {"id": "bad-date", "title": "Bad date", "published": "not-a-date"},
                        {"id": "no-title", "published": "2026-09-29T10:00:00Z"},
                        {
                            "id": "good-1",
                            "source_id": "stale-source-id",
                            "title": "Good item before url",
                            "published": "2026-09-29T10:15:30",
                            "unknown_item_field": [1, {"k": "v"}]
                        }
                    ],
                    "last_updated": "not-a-date",
                    "url": "https://reordered.example/rss.xml",
                    "unknown_source_field": {"a": 1}
                },
                {
                    "url": "https://bad-items.example/rss.xml",
                    "last_updated": null,
                    "items": {"not": "an array"}
                }
            ],
            "trailing_meta": true
        })
        .to_string(),
    ];

    for raw in &cases {
        let val: Value = serde_json::from_str(raw).unwrap();
        let (s_reader, w_reader) = deserialize_catalog_reader(raw.as_bytes()).unwrap();
        let (s_str, w_str) = deserialize_catalog_str(raw);
        let (s_val, w_val) = deserialize_catalog_value(&val);

        assert_eq!(s_reader, s_str, "sources mismatch for {raw}");
        assert_eq!(s_reader, s_val, "value sources mismatch for {raw}");
        assert_eq!(w_reader, w_str, "warnings mismatch for {raw}");
        assert_eq!(w_reader, w_val, "value warnings mismatch for {raw}");
    }

    // Verify `items` before `url` fixed up `source_id` to `make_feed_id(url)`.
    let (sources, warnings) = deserialize_catalog_reader(cases.last().unwrap().as_bytes()).unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].url, "https://reordered.example/rss.xml");
    assert_eq!(sources[0].title, "https://reordered.example/rss.xml");
    assert_eq!(sources[0].last_updated, None);
    assert_eq!(sources[0].items.len(), 1);
    assert_eq!(sources[0].items[0].source_id, sources[0].id());
    assert_eq!(sources[0].items[0].guid, "");
    assert_eq!(sources[1].url, "https://bad-items.example/rss.xml");
    assert!(sources[1].items.is_empty());
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("Data aggiornamento non valida"))
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("Lista articoli non valida"))
    );
}

#[test]
fn streaming_reader_distinguishes_syntax_errors_from_io_errors() {
    let bad_inputs: [&[u8]; 8] = [
        b"",
        b"   ",
        b"\xff\xfe",
        b"{\"sources\":[{\"url\":\"https://a.ex",
        b"{\"sources\":[{\"url\":\"https://a.ex\"},]}",
        b"{\"sources\":[],}",
        b"{\"sources\":[]} trailing",
        b"{\"sources\":[tru]}",
    ];
    for input in bad_inputs {
        let err = deserialize_catalog_reader(input).unwrap_err();
        assert!(
            !err.is_io(),
            "syntax/EOF error must not be marked IO: {err}"
        );
    }

    struct FailingReader;
    impl std::io::Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated EACCES",
            ))
        }
    }
    let io_err = deserialize_catalog_reader(FailingReader).unwrap_err();
    assert!(io_err.is_io(), "underlying Read error must be marked IO");
}

#[test]
fn parse_iso_datetime_fast_path_and_fallbacks() {
    for (raw, expected) in [
        ("2026-11-28T20:00:00+00:00", "2026-11-28T20:00:00Z"),
        (
            "2026-11-28T22:57:05.837902+00:00",
            "2026-11-28T22:57:05.837902Z",
        ),
        ("2026-11-28T20:00:00Z", "2026-11-28T20:00:00Z"),
        ("2026-11-28t20:00:00z", "2026-11-28T20:00:00Z"),
        ("2026-11-28 20:00:00", "2026-11-28T20:00:00Z"),
        ("2026-11-28T22:00:00+02:00", "2026-11-28T20:00:00Z"),
        ("2026-11-28T14:30:00-05:30", "2026-11-28T20:00:00Z"),
        ("2024-02-29T23:59:59.5Z", "2024-02-29T23:59:59.5Z"),
        ("1970-01-01T00:00:00+00:00", "1970-01-01T00:00:00Z"),
        ("1969-12-31T23:59:59.500Z", "1969-12-31T23:59:59.5Z"),
        ("  2026-09-29T10:15:30  ", "2026-09-29T10:15:30Z"),
    ] {
        assert_eq!(parse_iso_datetime(raw).unwrap(), ts(expected), "{raw}");
    }

    for invalid in [
        "",
        "   ",
        "2026-02-29T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-01-01T24:00:00Z",
        "2026-01-01T00:60:00Z",
        "2026-01-01T00:00:00+26:00",
        "2026-01-01T00:00:00.Z",
        "not-a-date",
    ] {
        assert!(
            parse_iso_datetime(invalid).is_err(),
            "expected err for {invalid}"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Refresh state & UI view models (mark_read_on_select, filtering, URLs)
// ---------------------------------------------------------------------------

#[test]
fn refresh_state_transitions() {
    let mut st = RefreshState::default();
    st.begin(RefreshScope::All, 3, "");
    assert!(st.active);
    st.feed_started("a");
    st.feed_started("b");
    st.progress(1, Some(3));
    st.feed_finished("a");
    assert!(st.active_feed_ids.iter().eq(["b"]));
    assert_eq!(st.current, 1);
    st.finish();
    assert!(!st.active);
    assert_eq!(st.current, 3);
    assert!(st.active_feed_ids.is_empty());
}

#[test]
fn view_models_filtering_mark_read_and_url_validation() {
    let now = ts("2026-08-21T10:00:00Z");
    let unread = FeedItem::from_raw(
        "f1",
        "Kernel News",
        "https://example.com/kernel",
        "Linux 6.18",
        now - SignedDuration::from_mins(5),
        "Linus",
        "",
    );
    let mut read = FeedItem::from_raw(
        "f1",
        "Desktop News",
        "https://example.com/desktop",
        "KDE Plasma",
        now - SignedDuration::from_hours(3),
        "KDE",
        "",
    );
    read.read = true;

    let rows = vec![
        ArticleRowData {
            item: unread.clone(),
            source_title: "Example".to_string(),
        },
        ArticleRowData {
            item: read.clone(),
            source_title: "Example".to_string(),
        },
    ];

    assert_eq!(filter_articles(&rows, "kernel", false).len(), 1);
    assert_eq!(filter_articles(&rows, "", true).len(), 1);
    assert_eq!(
        format_relative_time(now - SignedDuration::from_secs(30), now),
        "adesso"
    );
    assert_eq!(
        format_relative_time(now - SignedDuration::from_mins(5), now),
        "5 min"
    );
    assert_eq!(
        format_relative_time(now - SignedDuration::from_hours(3), now),
        "3 h"
    );
    assert_eq!(
        format_relative_time(now - SignedDuration::from_hours(48), now),
        "2 g"
    );

    // mark_read_on_select Invariant #3
    assert_eq!(previous_article_to_mark_read(None, &unread.id, true), None);
    assert_eq!(
        previous_article_to_mark_read(Some(&unread), &unread.id, true),
        None
    );
    assert_eq!(
        previous_article_to_mark_read(Some(&unread), &read.id, true),
        Some(("f1", unread.id.as_str()))
    );
    assert_eq!(
        previous_article_to_mark_read(Some(&unread), &read.id, false),
        None
    );
    assert_eq!(
        previous_article_to_mark_read(Some(&read), &unread.id, true),
        None
    );

    assert_eq!(
        normalize_user_url("example.com/feed.xml").unwrap(),
        "https://example.com/feed.xml"
    );
    assert!(normalize_user_url("ftp://example.com/feed.xml").is_err());
    assert!(normalize_user_url("   ").is_err());
    assert!(validate_external_url("https://example.com/a").is_ok());
    assert!(validate_external_url("javascript:alert(1)").is_err());
    assert!(validate_external_url("file:///etc/passwd").is_err());

    assert!((viewport_text_scale(1280.0) - 1.0).abs() < 1e-6);
    assert!((viewport_text_scale(900.0) - 0.94).abs() < 1e-6);
    assert!((viewport_text_scale(2560.0) - 1.16).abs() < 1e-6);
    assert_eq!(FeedDefaults::MAX_ITEM_AGE_HOURS, 48);
}
