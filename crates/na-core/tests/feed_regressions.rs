//! Regressions found by the 2026-12-02 audit on real and malformed feeds.

use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use na_core::error::FeedError;
use na_core::feed_discovery::{looks_like_cloudflare_challenge, looks_like_xml};
use na_core::feed_parser::{parse_feed_bytes, strip_html};
use na_core::item_identity::strip_tracking_params;
use na_core::models::{FeedItem, FeedSource};

fn now() -> Timestamp {
    "2026-12-02T12:00:00Z".parse().unwrap()
}

fn parse(xml: &str) -> (String, Vec<FeedItem>) {
    parse_feed_bytes(xml.as_bytes(), "src", "https://ex.com/blog/feed.xml", now()).unwrap()
}

fn rss_item(body: &str) -> FeedItem {
    let xml = format!(
        "<rss version=\"2.0\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><channel>\
         <title>T</title><item><title>t</title>{body}</item></channel></rss>"
    );
    parse(&xml).1.remove(0)
}

fn atom_entry(links: &str) -> FeedItem {
    let xml = format!(
        "<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>T</title><entry><id>tag:1</id>\
         <title>t</title><updated>2026-12-01T00:00:00Z</updated>{links}</entry></feed>"
    );
    parse(&xml).1.remove(0)
}

/// Guru3D publishes `xmlns="https://www.w3.org/2005/Atom"`.
#[test]
fn https_namespaces_are_understood() {
    let (title, items) = parse(
        "<?xml version=\"1.0\"?><feed xmlns=\"https://www.w3.org/2005/Atom\"\n \
         xmlns:dc='https://purl.org/dc/elements/1.1/'><title>Guru</title>\
         <entry><title>A https://www.w3.org/2005/Atom</title><id>1</id>\
         <link rel=\"alternate\" href=\"https://g.com/1\"/><dc:creator>H</dc:creator>\
         <updated>2026-12-01T00:00:00Z</updated></entry></feed>",
    );
    assert_eq!(title, "Guru");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].link, "https://g.com/1");
    assert_eq!(items[0].title, "A https://www.w3.org/2005/Atom");
}

#[test]
fn unrecognized_entries_are_an_error_not_an_empty_feed() {
    let xml = "<feed xmlns=\"urn:unknown\"><title>T</title><entry><id>1</id></entry></feed>";
    let err = parse_feed_bytes(xml.as_bytes(), "s", "https://ex.com/f", now()).unwrap_err();
    assert!(matches!(err, FeedError::Parse { .. }));
}

#[test]
fn article_link_prefers_the_alternate_relation() {
    let blogger = atom_entry(
        "<link rel=\"replies\" href=\"https://b.com/comments\"/>\
         <link rel=\"edit\" href=\"https://b.com/edit\"/>\
         <link rel=\"self\" href=\"https://b.com/self\"/>\
         <link rel=\"alternate\" href=\"https://b.com/post\"/>",
    );
    assert_eq!(blogger.link, "https://b.com/post");
    let podcast = atom_entry(
        "<link rel=\"enclosure\" href=\"https://b.com/a.mp3\"/><link href=\"https://b.com/post\"/>",
    );
    assert_eq!(podcast.link, "https://b.com/post");
    let only_related = atom_entry("<link rel=\"via\" href=\"https://b.com/via\"/>");
    assert_eq!(only_related.link, "https://b.com/via");
    assert_eq!(
        atom_entry("<link rel=\"self\" href=\"https://b.com/self\"/>").link,
        ""
    );
}

#[test]
fn missing_and_relative_links_are_resolved() {
    assert_eq!(
        rss_item("<guid isPermaLink=\"true\">https://b.com/p1</guid>").link,
        "https://b.com/p1"
    );
    assert_eq!(
        rss_item("<guid>x</guid><link>/rel/1</link>").link,
        "https://ex.com/rel/1"
    );
    assert_eq!(
        atom_entry("<link href=\"p.html\"/>").link,
        "https://ex.com/blog/p.html"
    );
}

#[test]
fn rss_author_is_never_the_literal_role() {
    for (xml, expected) in [
        ("<author>a@b.it (Mario Rossi)</author>", "Mario Rossi"),
        ("<author>\nbtarunr\n</author>", "btarunr"),
        ("<author>a@b.it</author>", "a@b.it"),
        ("<dc:creator>Mario</dc:creator>", "Mario"),
    ] {
        let item = rss_item(&format!("<link>https://ex.com/1</link>{xml}"));
        assert_eq!(item.author, expected, "{xml}");
    }
}

#[test]
fn non_standard_dates_are_kept() {
    for date in ["Mon, 30 Nov 2026 10:00:00 CET", "2026-11-30 09:00:00"] {
        let item = rss_item(&format!(
            "<link>https://ex.com/1</link><pubDate>{date}</pubDate>"
        ));
        assert_eq!(item.published, "2026-11-30T09:00:00Z".parse().unwrap());
    }
}

#[test]
fn one_broken_byte_does_not_corrupt_the_whole_feed() {
    let mut xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><rss version=\"2.0\"><channel>\
         <title>Città</title><item><title>è perché X</title><link>https://r.com/1</link></item>\
         </channel></rss>"
        .as_bytes()
        .to_vec();
    let pos = xml.iter().position(|b| *b == b'X').unwrap();
    xml[pos] = 0xff;
    let (title, items) = parse_feed_bytes(&xml, "s", "https://r.com/f", now()).unwrap();
    assert_eq!(title, "Città");
    assert!(items[0].title.starts_with("è perché"));

    // Feeds mislabelled as UTF-8 but entirely Windows-1252 still decode correctly.
    let legacy = b"<rss version=\"2.0\"><channel><title>Citt\xe0</title></channel></rss>";
    let (title, _) = parse_feed_bytes(legacy, "s", "https://r.com/f", now()).unwrap();
    assert_eq!(title, "Città");
}

#[test]
fn utf16_and_bom_prefixed_feeds_are_recognized() {
    let xml = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><rss version=\"2.0\"><channel>\
               <title>T</title></channel></rss>";
    let mut utf16 = vec![0xff, 0xfe];
    utf16.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
    assert!(looks_like_xml(&utf16));
    assert_eq!(
        parse_feed_bytes(&utf16, "s", "https://r.com/f", now())
            .unwrap()
            .0,
        "T"
    );

    let bom = format!(
        "\u{feff}<?xml version=\"1.0\"?><!--{}--><rss/>",
        "x".repeat(2000)
    );
    assert!(looks_like_xml(bom.as_bytes()));
}

#[test]
fn feed_titled_like_a_challenge_is_not_a_challenge() {
    assert!(!looks_like_cloudflare_challenge(
        b"<?xml version=\"1.0\"?><rss><channel><title>Just a moment - Blog</title>"
    ));
}

#[test]
fn strip_html_handles_inline_tags_raw_text_and_stray_quotes() {
    for (html, expected) in [
        ("<style>.a{color:red}</style>Testo", "Testo"),
        ("<script>alert('x')</script>Testo", "Testo"),
        ("<SCRIPT src=x>a</SCRIPT>b", "b"),
        ("Usare <script> in HTML", "Usare in HTML"),
        ("<b>H</b>ello", "Hello"),
        ("uno<br>due</p><p>tre", "uno due tre"),
        ("<a title=it's>Titolo</a> resto", "Titolo resto"),
        ("<a title=\"a > b\">x</a>", "x"),
        ("<a title=\"aperto>x</a> fine", "x fine"),
        ("a < b && c > d", "a < b && c > d"),
        ("<!-- c -->x<![CDATA[y]]>z", "x z"),
        ("testo <a", "testo <a"),
        ("caffè&nbsp;&egrave; qui", "caffè è qui"),
    ] {
        assert_eq!(strip_html(html), expected, "{html}");
    }
}

#[test]
fn strip_html_is_linear_on_malformed_markup() {
    for fragment in ["<a", "<a \"", "<a '\"", "<script>", "<style", "<!--", "</"] {
        let html = fragment.repeat(400 * 1024 / fragment.len());
        let start = Instant::now();
        strip_html(&html);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{fragment}: {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn opened_links_only_lose_tracking_parameters() {
    for (raw, expected) in [
        ("https://x.com/#/art/1", "https://x.com/#/art/1"),
        ("https://x.com/?p", "https://x.com/?p"),
        (
            "https://x.com/a?x=%E0&y=a%20b",
            "https://x.com/a?x=%E0&y=a%20b",
        ),
        ("http://[::1]:8080/a", "http://[::1]:8080/a"),
        (
            "https://x.com/a?utm_source=r&id=1&FBCLID=2#t",
            "https://x.com/a?id=1#t",
        ),
        ("https://x.com/a?utm_source=r", "https://x.com/a"),
    ] {
        assert_eq!(strip_tracking_params(raw), expected);
        let item = FeedItem::from_raw("s", "t", raw, "", now(), "", "g");
        assert_eq!(item.link, expected);
    }
}

#[test]
fn new_guid_on_a_shared_link_is_a_new_unread_article() {
    let item = |guid: &str, version: &str, age: i64| {
        FeedItem::from_raw(
            "s",
            version,
            &format!("https://status.ex.com/changelog#{version}"),
            "",
            now() - SignedDuration::from_hours(age),
            "",
            guid,
        )
    };
    let mut source = FeedSource::new("https://f", "f");
    source.replace_items([item("1", "v1", 30)], now());
    let id = source.items[0].id.clone();
    source.mark_read(&id);

    let brand_new = source.replace_items([item("2", "v2", 1), item("1", "v1", 30)], now());
    assert_eq!(brand_new.len(), 1);
    assert!(!source.items[0].read);
    assert_eq!(
        source.items[0].published,
        now() - SignedDuration::from_hours(1)
    );
    assert!(source.items[1].read);
}

#[test]
fn changed_guid_on_an_unshared_link_keeps_the_read_state() {
    let item = |guid: &str| FeedItem::from_raw("s", "t", "https://ex.com/a", "", now(), "", guid);
    let mut source = FeedSource::new("https://f", "f");
    source.replace_items([item("http://ex.com/a")], now());
    let id = source.items[0].id.clone();
    source.mark_read(&id);
    let brand_new = source.replace_items([item("https://ex.com/a")], now());
    assert!(brand_new.is_empty());
    assert!(source.items[0].read);
}

#[test]
fn blank_links_do_not_point_to_the_feed() {
    let item = rss_item("<title>t</title><link>  </link><guid>https://a.b/c</guid>");
    assert_eq!(item.link, "https://a.b/c");
    assert_eq!(atom_entry(r#"<link href=""/>"#).link, "");
}

#[test]
fn a_new_entry_replacing_the_only_one_of_a_changelog_is_unread() {
    let item = |version: &str, day: i64| {
        FeedItem::from_raw(
            "s",
            version,
            &format!("https://ex.com/changelog#{version}"),
            "",
            now() - SignedDuration::from_hours(day * 24),
            "",
            version,
        )
    };
    let mut source = FeedSource::new("https://f", "f");
    source.replace_items([item("v1", 4)], now());
    let id = source.items[0].id.clone();
    source.mark_read(&id);
    assert_eq!(source.replace_items([item("v2", 0)], now()).len(), 1);
    assert!(!source.items[0].read);
}

#[test]
fn relative_links_stored_by_earlier_releases_keep_the_read_state() {
    let item = |link: &str| FeedItem::from_raw("s", "t", link, "", now(), "", "");
    let mut source = FeedSource::new("https://ex.com/feed.xml", "f");
    source.items = vec![item("/rel/1")];
    source.items[0].read = true;
    assert!(
        source
            .replace_items([item("https://ex.com/rel/1")], now())
            .is_empty()
    );
    assert!(source.items[0].read);
}

#[test]
fn commented_out_items_do_not_make_an_empty_feed_an_error() {
    let (_, items) = parse(
        "<rss version=\"2.0\"><channel><title>t</title><!-- <item> --><description>\
         <![CDATA[<item>]]></description></channel></rss>",
    );
    assert!(items.is_empty());
}

#[test]
fn guid_change_matches_links_and_titles_stored_by_earlier_releases() {
    let item = |title: &str, link: &str, guid: &str| {
        FeedItem::from_raw("s", title, link, "", now(), "", guid)
    };
    for stored in ["/a", "https://ex.com/a"] {
        let mut source = FeedSource::new("https://ex.com/feed.xml", "f");
        source.items = vec![item("H ello", stored, "g1")];
        source.items[0].read = true;
        let new = item("Hello", "https://ex.com/a#top", "g2");
        assert!(source.replace_items([new], now()).is_empty(), "{stored}");
        assert!(source.items[0].read);
    }
}

#[test]
fn prefixed_entries_in_an_unknown_namespace_are_an_error() {
    let xml = "<a:feed xmlns:a=\"http://purl.org/atom/ns#\"><a:title>t</a:title>\
               <a:entry><a:id>1</a:id></a:entry></a:feed>";
    assert!(parse_feed_bytes(xml.as_bytes(), "src", "https://ex.com/f", now()).is_err());
}
