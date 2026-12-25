//! JSON serialization/deserialization for `feeds.json`, compatible with files
//! written by every earlier release.
//!
//! Serialization writes typed borrowing wrappers directly to any `std::io::Write`
//! (stack-formatting UTC ISO-8601 timestamps without heap `String`s), and
//! deserialization streams directly into `FeedSource`/`FeedItem` via custom
//! `serde::de::Visitor`s without materializing a whole-file `serde_json::Value` DOM.

use std::fmt;
use std::io::{BufReader, Cursor, ErrorKind, Read, Write};

use jiff::Timestamp;
use jiff::civil::DateTime as CivilDateTime;
use jiff::tz::TimeZone;
use serde::de::{
    self, Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde::ser::{Serialize, SerializeSeq, SerializeStruct, Serializer};
use serde_json::Value;

use crate::item_identity::{format_utc_iso, make_feed_id};
use crate::models::{FeedItem, FeedSource};

/// 10000-01-01T00:00:00Z in Unix seconds (upper exclusive bound of 4-digit years).
const UNIX_SECS_YEAR_10000: i64 = 253_402_300_800;

/// Format `ts` as UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SS+00:00` or
/// `YYYY-MM-DDTHH:MM:SS.ffffff+00:00` when microseconds are non-zero) into a
/// caller-owned stack buffer, returning `None` for out-of-range timestamps so
/// callers can fall back to `format_utc_iso`.
fn format_utc_iso_stack(ts: Timestamp, buf: &mut [u8; 40]) -> Option<&str> {
    let secs = ts.as_second();
    let ns = ts.subsec_nanosecond();
    if !(0..UNIX_SECS_YEAR_10000).contains(&secs) || !(0..1_000_000_000).contains(&ns) {
        return None;
    }

    let days = secs / 86_400;
    let tod = (secs % 86_400) as u32;
    let hour = (tod / 3600) as u8;
    let minute = ((tod % 3600) / 60) as u8;
    let second = (tod % 60) as u8;

    // Howard Hinnant's civil_from_days algorithm (valid for days >= 0).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + i64::from(month <= 2)) as u32;

    write_4_digits(buf, 0, year);
    buf[4] = b'-';
    write_2_digits(buf, 5, month);
    buf[7] = b'-';
    write_2_digits(buf, 8, day);
    buf[10] = b'T';
    write_2_digits(buf, 11, hour);
    buf[13] = b':';
    write_2_digits(buf, 14, minute);
    buf[16] = b':';
    write_2_digits(buf, 17, second);

    let us = (ns as u32) / 1_000;
    let len = if us == 0 {
        buf[19..25].copy_from_slice(b"+00:00");
        25
    } else {
        buf[19] = b'.';
        write_6_digits(buf, 20, us);
        buf[26..32].copy_from_slice(b"+00:00");
        32
    };

    std::str::from_utf8(&buf[..len]).ok()
}

#[inline]
fn write_2_digits(buf: &mut [u8], pos: usize, val: u8) {
    buf[pos] = b'0' + (val / 10);
    buf[pos + 1] = b'0' + (val % 10);
}

#[inline]
fn write_4_digits(buf: &mut [u8], pos: usize, val: u32) {
    buf[pos] = b'0' + ((val / 1000) % 10) as u8;
    buf[pos + 1] = b'0' + ((val / 100) % 10) as u8;
    buf[pos + 2] = b'0' + ((val / 10) % 10) as u8;
    buf[pos + 3] = b'0' + (val % 10) as u8;
}

#[inline]
fn write_6_digits(buf: &mut [u8], pos: usize, val: u32) {
    buf[pos] = b'0' + ((val / 100_000) % 10) as u8;
    buf[pos + 1] = b'0' + ((val / 10_000) % 10) as u8;
    buf[pos + 2] = b'0' + ((val / 1_000) % 10) as u8;
    buf[pos + 3] = b'0' + ((val / 100) % 10) as u8;
    buf[pos + 4] = b'0' + ((val / 10) % 10) as u8;
    buf[pos + 5] = b'0' + (val % 10) as u8;
}

struct UtcIsoTimestamp(Timestamp);

impl Serialize for UtcIsoTimestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut buf = [0u8; 40];
        if let Some(s) = format_utc_iso_stack(self.0, &mut buf) {
            serializer.serialize_str(s)
        } else {
            let fallback = format_utc_iso(self.0);
            serializer.serialize_str(&fallback)
        }
    }
}

struct WireItem<'a>(&'a FeedItem);

impl Serialize for WireItem<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let item = self.0;
        let mut st = serializer.serialize_struct("FeedItem", 9)?;
        st.serialize_field("id", &item.id)?;
        st.serialize_field("source_id", &item.source_id)?;
        st.serialize_field("title", &item.title)?;
        st.serialize_field("link", &item.link)?;
        st.serialize_field("summary", &item.summary)?;
        st.serialize_field("published", &UtcIsoTimestamp(item.published))?;
        st.serialize_field("author", &item.author)?;
        st.serialize_field("guid", &item.guid)?;
        st.serialize_field("read", &item.read)?;
        st.end()
    }
}

struct WireItemsSlice<'a>(&'a [FeedItem]);

impl Serialize for WireItemsSlice<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for item in self.0 {
            seq.serialize_element(&WireItem(item))?;
        }
        seq.end()
    }
}

struct WireSource<'a>(&'a FeedSource);

impl Serialize for WireSource<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let source = self.0;
        let last_updated = source.last_updated.map(UtcIsoTimestamp);
        let mut st = serializer.serialize_struct("FeedSource", 10)?;
        st.serialize_field("url", &source.url)?;
        st.serialize_field("title", &source.title)?;
        st.serialize_field("enabled", &source.enabled)?;
        st.serialize_field("last_updated", &last_updated)?;
        st.serialize_field("last_error", &source.last_error)?;
        st.serialize_field("category", &source.category)?;
        st.serialize_field("resolved_feed_url", &source.resolved_feed_url)?;
        st.serialize_field("http_etag", &source.http_etag)?;
        st.serialize_field("http_last_modified", &source.http_last_modified)?;
        st.serialize_field("items", &WireItemsSlice(&source.items))?;
        st.end()
    }
}

struct WireSourcesSlice<'a>(&'a [FeedSource]);

impl Serialize for WireSourcesSlice<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for source in self.0 {
            seq.serialize_element(&WireSource(source))?;
        }
        seq.end()
    }
}

struct WireCatalogSlice<'a>(&'a [FeedSource]);

impl Serialize for WireCatalogSlice<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut st = serializer.serialize_struct("Catalog", 1)?;
        st.serialize_field("sources", &WireSourcesSlice(self.0))?;
        st.end()
    }
}

struct WireSourcesRefs<'a>(&'a [&'a FeedSource]);

impl Serialize for WireSourcesRefs<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for source in self.0 {
            seq.serialize_element(&WireSource(source))?;
        }
        seq.end()
    }
}

struct WireCatalogRefs<'a>(&'a [&'a FeedSource]);

impl Serialize for WireCatalogRefs<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut st = serializer.serialize_struct("Catalog", 1)?;
        st.serialize_field("sources", &WireSourcesRefs(self.0))?;
        st.end()
    }
}

fn estimate_catalog_json_bytes(sources: &[&FeedSource]) -> usize {
    let mut bytes = 16usize;
    for source in sources {
        bytes += 180
            + source.url.len()
            + source.title.len()
            + source.last_error.len()
            + source.category.len()
            + source.resolved_feed_url.len()
            + source.http_etag.len()
            + source.http_last_modified.len();
        for item in &source.items {
            bytes += 152
                + item.id.len()
                + item.source_id.len()
                + item.title.len()
                + item.link.len()
                + item.summary.len()
                + item.author.len()
                + item.guid.len();
        }
    }
    // Small headroom for JSON string escapes so the output Vec rarely reallocates.
    bytes + (bytes / 32)
}

/// Serialize one `FeedSource` to the exact JSON object format of `feeds.json`.
pub fn serialize_source(source: &FeedSource) -> Value {
    serde_json::to_value(WireSource(source)).expect("FeedSource serialization is infallible")
}

/// Stream a full catalog as compact JSON `{"sources":[...]}` directly into `writer`
/// with zero intermediate `serde_json::Value` DOM or whole-catalog `String` allocation.
pub fn serialize_catalog_to_writer<W: Write>(
    sources: &[FeedSource],
    writer: W,
) -> Result<(), serde_json::Error> {
    serde_json::to_writer(writer, &WireCatalogSlice(sources))
}

/// Serialize a full catalog into compact JSON `{"sources":[...]}`.
pub fn serialize_catalog<'a, I>(sources: I) -> Result<String, serde_json::Error>
where
    I: IntoIterator<Item = &'a FeedSource>,
{
    let refs: Vec<&FeedSource> = sources.into_iter().collect();
    let mut buf = Vec::with_capacity(estimate_catalog_json_bytes(&refs));
    serde_json::to_writer(&mut buf, &WireCatalogRefs(&refs))?;
    Ok(String::from_utf8(buf).expect("serde_json emits valid UTF-8"))
}

// ---------------------------------------------------------------------------
// Streaming Deserialization
// ---------------------------------------------------------------------------

enum FieldStr {
    Missing,
    Valid(String),
    Invalid,
}

enum FieldBool {
    Missing,
    Valid(bool),
    Invalid,
}

enum ParsedTimestamp {
    Missing,
    Valid(Timestamp),
    NotString,
    InvalidDate(String),
}

enum ParsedNullableTimestamp {
    MissingOrNull,
    Valid(Timestamp),
    Invalid,
}

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

struct ExpectString;

impl<'de> Visitor<'de> for ExpectString {
    type Value = Result<String, ()>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value (expecting string)")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Ok(v.to_owned()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(Ok(v))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(Err(()))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map)?;
        Ok(Err(()))
    }
}

impl<'de> DeserializeSeed<'de> for ExpectString {
    type Value = Result<String, ()>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

struct ExpectBool;

impl<'de> Visitor<'de> for ExpectBool {
    type Value = Result<bool, ()>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value (expecting boolean)")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Ok(v))
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err(()))
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(Err(()))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map)?;
        Ok(Err(()))
    }
}

impl<'de> DeserializeSeed<'de> for ExpectBool {
    type Value = Result<bool, ()>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

struct ExpectTimestamp;

impl<'de> Visitor<'de> for ExpectTimestamp {
    type Value = ParsedTimestamp;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value (expecting ISO-8601 string)")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(match parse_iso_datetime(v) {
            Ok(ts) => ParsedTimestamp::Valid(ts),
            Err(err) => ParsedTimestamp::InvalidDate(err),
        })
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(ParsedTimestamp::NotString)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(ParsedTimestamp::NotString)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(ParsedTimestamp::NotString)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(ParsedTimestamp::NotString)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedTimestamp::NotString)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedTimestamp::NotString)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(ParsedTimestamp::NotString)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map)?;
        Ok(ParsedTimestamp::NotString)
    }
}

impl<'de> DeserializeSeed<'de> for ExpectTimestamp {
    type Value = ParsedTimestamp;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

struct ExpectNullableTimestamp;

impl<'de> Visitor<'de> for ExpectNullableTimestamp {
    type Value = ParsedNullableTimestamp;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value (expecting null or ISO-8601 string)")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedNullableTimestamp::MissingOrNull)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedNullableTimestamp::MissingOrNull)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(match parse_iso_datetime(v) {
            Ok(ts) => ParsedNullableTimestamp::Valid(ts),
            Err(_) => ParsedNullableTimestamp::Invalid,
        })
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(ParsedNullableTimestamp::Invalid)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(ParsedNullableTimestamp::Invalid)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(ParsedNullableTimestamp::Invalid)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(ParsedNullableTimestamp::Invalid)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(ParsedNullableTimestamp::Invalid)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map)?;
        Ok(ParsedNullableTimestamp::Invalid)
    }
}

impl<'de> DeserializeSeed<'de> for ExpectNullableTimestamp {
    type Value = ParsedNullableTimestamp;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

enum ItemField {
    Id,
    Title,
    Link,
    Summary,
    Published,
    Author,
    Guid,
    Read,
    Ignore,
}

struct ItemFieldVisitor;

impl<'de> Visitor<'de> for ItemFieldVisitor {
    type Value = ItemField;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FeedItem field name")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(match v {
            "id" => ItemField::Id,
            "title" => ItemField::Title,
            "link" => ItemField::Link,
            "summary" => ItemField::Summary,
            "published" => ItemField::Published,
            "author" => ItemField::Author,
            "guid" => ItemField::Guid,
            "read" => ItemField::Read,
            _ => ItemField::Ignore,
        })
    }
}

impl<'de> Deserialize<'de> for ItemField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_identifier(ItemFieldVisitor)
    }
}

struct ItemSeed<'a> {
    source_id: &'a str,
}

impl<'de> Visitor<'de> for ItemSeed<'_> {
    type Value = Result<FeedItem, String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FeedItem object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut id = FieldStr::Missing;
        let mut title = FieldStr::Missing;
        let mut link = FieldStr::Missing;
        let mut summary = FieldStr::Missing;
        let mut author = FieldStr::Missing;
        let mut guid = FieldStr::Missing;
        let mut published = ParsedTimestamp::Missing;
        let mut read = FieldBool::Missing;

        while let Some(key) = map.next_key::<ItemField>()? {
            match key {
                ItemField::Id => {
                    id = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                ItemField::Title => {
                    title = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                ItemField::Link => {
                    link = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                ItemField::Summary => {
                    summary = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                ItemField::Author => {
                    author = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                ItemField::Guid => {
                    guid = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                ItemField::Published => {
                    published = map.next_value_seed(ExpectTimestamp)?;
                }
                ItemField::Read => {
                    read = match map.next_value_seed(ExpectBool)? {
                        Ok(b) => FieldBool::Valid(b),
                        Err(()) => FieldBool::Invalid,
                    };
                }
                ItemField::Ignore => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        for (name, field) in [
            ("id", &id),
            ("title", &title),
            ("link", &link),
            ("summary", &summary),
            ("author", &author),
            ("guid", &guid),
        ] {
            if matches!(field, FieldStr::Invalid) {
                return Ok(Err(format!("{name} articolo non stringa")));
            }
        }

        let id = match id {
            FieldStr::Valid(s) if !s.is_empty() => s,
            _ => return Ok(Err("Identità articolo vuota".to_string())),
        };

        let read = match read {
            FieldBool::Missing => false,
            FieldBool::Valid(b) => b,
            FieldBool::Invalid => return Ok(Err("read non booleano".to_string())),
        };

        let published = match published {
            ParsedTimestamp::Valid(ts) => ts,
            ParsedTimestamp::Missing | ParsedTimestamp::NotString => {
                return Ok(Err("published mancante o non stringa".to_string()));
            }
            ParsedTimestamp::InvalidDate(err) => return Ok(Err(err)),
        };

        let title = match title {
            FieldStr::Valid(t) => t,
            _ => return Ok(Err("title mancante".to_string())),
        };

        let unwrap_opt = |f: FieldStr| match f {
            FieldStr::Valid(s) => s,
            _ => String::new(),
        };

        Ok(Ok(FeedItem {
            id,
            source_id: self.source_id.to_owned(),
            title,
            link: unwrap_opt(link),
            summary: unwrap_opt(summary),
            published,
            author: unwrap_opt(author),
            guid: unwrap_opt(guid),
            read,
        }))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Err("Articolo non oggetto".to_string()))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Err("Articolo non oggetto".to_string()))
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Err("Articolo non oggetto".to_string()))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Err("Articolo non oggetto".to_string()))
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(Err("Articolo non oggetto".to_string()))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err("Articolo non oggetto".to_string()))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err("Articolo non oggetto".to_string()))
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(Err("Articolo non oggetto".to_string()))
    }
}

impl<'de> DeserializeSeed<'de> for ItemSeed<'_> {
    type Value = Result<FeedItem, String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

enum ParsedItems {
    Missing,
    Valid {
        items: Vec<FeedItem>,
        warnings: Vec<String>,
        needs_source_id_fixup: bool,
    },
    Invalid,
}

struct ItemsFieldSeed<'a> {
    source_id: &'a str,
    needs_fixup: bool,
}

impl<'de> Visitor<'de> for ItemsFieldSeed<'_> {
    type Value = ParsedItems;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("items array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        let mut warnings = Vec::new();
        while let Some(res) = seq.next_element_seed(ItemSeed {
            source_id: self.source_id,
        })? {
            match res {
                Ok(item) => items.push(item),
                Err(err) => {
                    warnings.push(format!("Articolo ignorato (dati non validi): {err}"));
                }
            }
        }
        Ok(ParsedItems::Valid {
            items,
            warnings,
            needs_source_id_fixup: self.needs_fixup,
        })
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(ParsedItems::Invalid)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(ParsedItems::Invalid)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(ParsedItems::Invalid)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(ParsedItems::Invalid)
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(ParsedItems::Invalid)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedItems::Invalid)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedItems::Invalid)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map)?;
        Ok(ParsedItems::Invalid)
    }
}

impl<'de> DeserializeSeed<'de> for ItemsFieldSeed<'_> {
    type Value = ParsedItems;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

enum SourceField {
    Url,
    Title,
    Enabled,
    LastUpdated,
    LastError,
    Category,
    ResolvedFeedUrl,
    HttpEtag,
    HttpLastModified,
    Items,
    Ignore,
}

struct SourceFieldVisitor;

impl<'de> Visitor<'de> for SourceFieldVisitor {
    type Value = SourceField;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FeedSource field name")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(match v {
            "url" => SourceField::Url,
            "title" => SourceField::Title,
            "enabled" => SourceField::Enabled,
            "last_updated" => SourceField::LastUpdated,
            "last_error" => SourceField::LastError,
            "category" => SourceField::Category,
            "resolved_feed_url" => SourceField::ResolvedFeedUrl,
            "http_etag" => SourceField::HttpEtag,
            "http_last_modified" => SourceField::HttpLastModified,
            "items" => SourceField::Items,
            _ => SourceField::Ignore,
        })
    }
}

impl<'de> Deserialize<'de> for SourceField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_identifier(SourceFieldVisitor)
    }
}

struct SourceSeed;

impl<'de> Visitor<'de> for SourceSeed {
    type Value = Result<(FeedSource, Vec<String>), String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FeedSource object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut url = FieldStr::Missing;
        let mut title = FieldStr::Missing;
        let mut enabled = FieldBool::Missing;
        let mut last_updated = ParsedNullableTimestamp::MissingOrNull;
        let mut last_error = FieldStr::Missing;
        let mut category = FieldStr::Missing;
        let mut resolved_feed_url = FieldStr::Missing;
        let mut http_etag = FieldStr::Missing;
        let mut http_last_modified = FieldStr::Missing;
        let mut parsed_items = ParsedItems::Missing;
        let mut cached_source_id: Option<String> = None;

        while let Some(key) = map.next_key::<SourceField>()? {
            match key {
                SourceField::Url => {
                    url = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                    cached_source_id = None;
                    if let ParsedItems::Valid {
                        needs_source_id_fixup,
                        ..
                    } = &mut parsed_items
                    {
                        *needs_source_id_fixup = true;
                    }
                }
                SourceField::Title => {
                    title = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                SourceField::Enabled => {
                    enabled = match map.next_value_seed(ExpectBool)? {
                        Ok(b) => FieldBool::Valid(b),
                        Err(()) => FieldBool::Invalid,
                    };
                }
                SourceField::LastUpdated => {
                    last_updated = map.next_value_seed(ExpectNullableTimestamp)?;
                }
                SourceField::LastError => {
                    last_error = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                SourceField::Category => {
                    category = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                SourceField::ResolvedFeedUrl => {
                    resolved_feed_url = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                SourceField::HttpEtag => {
                    http_etag = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                SourceField::HttpLastModified => {
                    http_last_modified = match map.next_value_seed(ExpectString)? {
                        Ok(s) => FieldStr::Valid(s),
                        Err(()) => FieldStr::Invalid,
                    };
                }
                SourceField::Items => {
                    let (sid, needs_fixup) = match &url {
                        FieldStr::Valid(u) if !u.trim().is_empty() => {
                            let id = cached_source_id.get_or_insert_with(|| make_feed_id(u));
                            (id.as_str(), false)
                        }
                        _ => ("", true),
                    };
                    parsed_items = map.next_value_seed(ItemsFieldSeed {
                        source_id: sid,
                        needs_fixup,
                    })?;
                }
                SourceField::Ignore => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        for (name, field) in [
            ("url", &url),
            ("title", &title),
            ("last_error", &last_error),
            ("category", &category),
            ("resolved_feed_url", &resolved_feed_url),
            ("http_etag", &http_etag),
            ("http_last_modified", &http_last_modified),
        ] {
            if matches!(field, FieldStr::Invalid) {
                return Ok(Err(format!("{name} non stringa")));
            }
        }

        let url = match url {
            FieldStr::Valid(u) if !u.trim().is_empty() => u,
            _ => return Ok(Err("URL sorgente vuoto".to_string())),
        };

        let enabled = match enabled {
            FieldBool::Missing => true,
            FieldBool::Valid(b) => b,
            FieldBool::Invalid => return Ok(Err("enabled non booleano".to_string())),
        };

        let title = match title {
            FieldStr::Valid(t) => t,
            _ => url.clone(),
        };

        let unwrap_opt = |f: FieldStr| match f {
            FieldStr::Valid(s) => s,
            _ => String::new(),
        };

        let mut warnings = Vec::new();
        let last_updated = match last_updated {
            ParsedNullableTimestamp::MissingOrNull => None,
            ParsedNullableTimestamp::Valid(ts) => Some(ts),
            ParsedNullableTimestamp::Invalid => {
                warnings.push(format!("Data aggiornamento non valida per {url}"));
                None
            }
        };

        let items = match parsed_items {
            ParsedItems::Missing => Vec::new(),
            ParsedItems::Valid {
                mut items,
                warnings: mut item_warnings,
                needs_source_id_fixup,
            } => {
                if needs_source_id_fixup && !items.is_empty() {
                    let sid = cached_source_id.unwrap_or_else(|| make_feed_id(&url));
                    for item in &mut items {
                        item.source_id = sid.clone();
                    }
                }
                warnings.append(&mut item_warnings);
                items
            }
            ParsedItems::Invalid => {
                warnings.push(format!("Lista articoli non valida per {url}"));
                Vec::new()
            }
        };

        let source = FeedSource {
            url,
            title,
            enabled,
            last_updated,
            last_error: unwrap_opt(last_error),
            items,
            category: unwrap_opt(category),
            resolved_feed_url: unwrap_opt(resolved_feed_url),
            http_etag: unwrap_opt(http_etag),
            http_last_modified: unwrap_opt(http_last_modified),
        };

        Ok(Ok((source, warnings)))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Err("Sorgente non oggetto".to_string()))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Err("Sorgente non oggetto".to_string()))
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Err("Sorgente non oggetto".to_string()))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Err("Sorgente non oggetto".to_string()))
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(Err("Sorgente non oggetto".to_string()))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err("Sorgente non oggetto".to_string()))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Err("Sorgente non oggetto".to_string()))
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(Err("Sorgente non oggetto".to_string()))
    }
}

impl<'de> DeserializeSeed<'de> for SourceSeed {
    type Value = Result<(FeedSource, Vec<String>), String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

enum ParsedSourcesList {
    Valid(Vec<FeedSource>, Vec<String>),
    NotList,
}

struct SourcesListSeed;

impl<'de> Visitor<'de> for SourcesListSeed {
    type Value = ParsedSourcesList;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("sources array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut sources = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        let mut warnings = Vec::new();
        while let Some(res) = seq.next_element_seed(SourceSeed)? {
            match res {
                Ok((source, mut item_warnings)) => {
                    warnings.append(&mut item_warnings);
                    sources.push(source);
                }
                Err(err) => warnings.push(format!("Feed ignorato (dati non validi): {err}")),
            }
        }
        Ok(ParsedSourcesList::Valid(sources, warnings))
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(ParsedSourcesList::NotList)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(ParsedSourcesList::NotList)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(ParsedSourcesList::NotList)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(ParsedSourcesList::NotList)
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(ParsedSourcesList::NotList)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedSourcesList::NotList)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ParsedSourcesList::NotList)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        drain_map(map)?;
        Ok(ParsedSourcesList::NotList)
    }
}

impl<'de> DeserializeSeed<'de> for SourcesListSeed {
    type Value = ParsedSourcesList;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

enum RootField {
    Sources,
    Ignore,
}

struct RootFieldVisitor;

impl<'de> Visitor<'de> for RootFieldVisitor {
    type Value = RootField;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("root catalog field")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(if v == "sources" {
            RootField::Sources
        } else {
            RootField::Ignore
        })
    }
}

impl<'de> Deserialize<'de> for RootField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_identifier(RootFieldVisitor)
    }
}

struct StreamedCatalog(Vec<FeedSource>, Vec<String>);

struct CatalogVisitor;

impl<'de> Visitor<'de> for CatalogVisitor {
    type Value = StreamedCatalog;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("catalog root JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut sources_field: Option<ParsedSourcesList> = None;
        while let Some(key) = map.next_key::<RootField>()? {
            match key {
                RootField::Sources => {
                    sources_field = Some(map.next_value_seed(SourcesListSeed)?);
                }
                RootField::Ignore => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(match sources_field {
            Some(ParsedSourcesList::Valid(sources, warnings)) => StreamedCatalog(sources, warnings),
            Some(ParsedSourcesList::NotList) => StreamedCatalog(
                Vec::new(),
                vec!["File feed con struttura non valida: sources non lista".to_string()],
            ),
            None => StreamedCatalog(
                Vec::new(),
                vec!["File feed con struttura non valida: sources mancante".to_string()],
            ),
        })
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        drain_seq(seq)?;
        Ok(StreamedCatalog(
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        ))
    }
}

impl<'de> Deserialize<'de> for StreamedCatalog {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(CatalogVisitor)
    }
}

/// 64 KiB read chunk size for streaming `feeds.json` without allocating a whole-file buffer.
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

struct ChunkedReader<R> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
}

impl<R: Read> ChunkedReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buf: vec![0u8; STREAM_CHUNK_BYTES],
            pos: 0,
            len: 0,
            eof: false,
        }
    }

    fn refill(&mut self) -> Result<bool, serde_json::Error> {
        if self.eof {
            return Ok(false);
        }
        loop {
            match self.reader.read(&mut self.buf) {
                Ok(0) => {
                    self.pos = 0;
                    self.len = 0;
                    self.eof = true;
                    return Ok(false);
                }
                Ok(n) => {
                    self.pos = 0;
                    self.len = n;
                    return Ok(true);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(serde_json::Error::io(err)),
            }
        }
    }

    #[inline]
    fn consume(&mut self) {
        self.pos += 1;
    }

    fn skip_ws(&mut self) -> Result<Option<u8>, serde_json::Error> {
        loop {
            while self.pos < self.len {
                let b = self.buf[self.pos];
                if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    return Ok(Some(b));
                }
                self.pos += 1;
            }
            if !self.refill()? {
                return Ok(None);
            }
        }
    }

    /// Copy one complete JSON value (object, array, string, or primitive token)
    /// into `out` using bulk slice copies across 64 KiB chunks.
    fn read_json_value_into(&mut self, out: &mut Vec<u8>) -> Result<(), serde_json::Error> {
        out.clear();
        let Some(first) = self.skip_ws()? else {
            return Err(de::Error::custom("EOF while parsing a value"));
        };
        match first {
            b'{' | b'[' => {
                let mut depth = 0usize;
                let mut in_string = false;
                let mut escaped = false;
                loop {
                    if self.pos >= self.len && !self.refill()? {
                        return Err(de::Error::custom("EOF while parsing an object or array"));
                    }
                    let start = self.pos;
                    let slice = &self.buf[start..self.len];
                    let mut i = 0usize;
                    while i < slice.len() {
                        if in_string {
                            if escaped {
                                escaped = false;
                                i += 1;
                                continue;
                            }
                            while i < slice.len() {
                                let b = slice[i];
                                if b == b'"' {
                                    in_string = false;
                                    i += 1;
                                    break;
                                }
                                if b == b'\\' {
                                    escaped = true;
                                    i += 1;
                                    break;
                                }
                                i += 1;
                            }
                            continue;
                        }
                        match slice[i] {
                            b'"' => in_string = true,
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => {
                                depth -= 1;
                                if depth == 0 {
                                    out.extend_from_slice(&slice[..=i]);
                                    self.pos = start + i + 1;
                                    return Ok(());
                                }
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    out.extend_from_slice(slice);
                    self.pos = self.len;
                }
            }
            b'"' => {
                out.push(b'"');
                self.pos += 1;
                let mut escaped = false;
                loop {
                    if self.pos >= self.len && !self.refill()? {
                        return Err(de::Error::custom("EOF while parsing a string"));
                    }
                    let start = self.pos;
                    let slice = &self.buf[start..self.len];
                    let mut i = 0usize;
                    while i < slice.len() {
                        if escaped {
                            escaped = false;
                            i += 1;
                            continue;
                        }
                        let b = slice[i];
                        if b == b'"' {
                            out.extend_from_slice(&slice[..=i]);
                            self.pos = start + i + 1;
                            return Ok(());
                        }
                        if b == b'\\' {
                            escaped = true;
                        }
                        i += 1;
                    }
                    out.extend_from_slice(slice);
                    self.pos = self.len;
                }
            }
            b',' | b']' | b'}' | b':' => Err(de::Error::custom("expected JSON value")),
            _ => loop {
                if self.pos >= self.len && !self.refill()? {
                    return Ok(());
                }
                let start = self.pos;
                let slice = &self.buf[start..self.len];
                let mut i = 0usize;
                while i < slice.len() {
                    if matches!(slice[i], b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n') {
                        out.extend_from_slice(&slice[..i]);
                        self.pos = start + i;
                        return Ok(());
                    }
                    i += 1;
                }
                out.extend_from_slice(slice);
                self.pos = self.len;
            },
        }
    }
}

fn deserialize_slice_with_seed<'de, S>(
    bytes: &'de [u8],
    seed: S,
) -> Result<S::Value, serde_json::Error>
where
    S: DeserializeSeed<'de>,
{
    if let Ok(text) = std::str::from_utf8(bytes) {
        let mut de = serde_json::Deserializer::from_str(text);
        let value = seed.deserialize(&mut de)?;
        de.end()?;
        Ok(value)
    } else {
        let mut de = serde_json::Deserializer::from_slice(bytes);
        let value = seed.deserialize(&mut de)?;
        de.end()?;
        Ok(value)
    }
}

fn validate_ignored_json(bytes: &[u8]) -> Result<(), serde_json::Error> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let mut de = serde_json::Deserializer::from_str(text);
        let _ = IgnoredAny::deserialize(&mut de)?;
        de.end()
    } else {
        let mut de = serde_json::Deserializer::from_slice(bytes);
        let _ = IgnoredAny::deserialize(&mut de)?;
        de.end()
    }
}

/// Stream-deserialize a full catalog from any `std::io::Read`, reading in 64 KiB
/// chunks and parsing each source directly via `serde_json`'s slice/str deserializer
/// (avoiding both whole-file buffering and `serde_json::IoRead`'s byte-by-byte overhead,
/// and never materializing a `serde_json::Value` DOM).
///
/// Returns `Err(serde_json::Error)` on underlying I/O errors (`err.is_io()`) or
/// unrecoverable JSON syntax/UTF-8/EOF errors.
pub fn deserialize_catalog_reader<R: Read>(
    reader: R,
) -> Result<(Vec<FeedSource>, Vec<String>), serde_json::Error> {
    let mut stream = ChunkedReader::new(reader);
    if stream.skip_ws()? != Some(b'{') {
        // Non-object roots (`[]`, `null`, primitives), empty files, or malformed
        // prefixes delegate to `serde_json::from_reader` for identical diagnostics.
        let prefix = stream.buf[stream.pos..stream.len].to_vec();
        let chained = Cursor::new(prefix).chain(stream.reader);
        let StreamedCatalog(sources, warnings) =
            serde_json::from_reader(BufReader::with_capacity(STREAM_CHUNK_BYTES, chained))?;
        return Ok((sources, warnings));
    }

    // Consume opening '{'.
    stream.consume();

    let mut sources_field: Option<ParsedSourcesList> = None;
    let mut key_buf: Vec<u8> = Vec::with_capacity(64);
    let mut elem_buf: Vec<u8> = Vec::new();

    match stream.skip_ws()? {
        Some(b'}') => {
            stream.consume();
        }
        Some(b'"') => loop {
            stream.read_json_value_into(&mut key_buf)?;
            let key: String = serde_json::from_slice(&key_buf)?;

            if stream.skip_ws()? != Some(b':') {
                return Err(de::Error::custom("expected `:` after object key"));
            }
            stream.consume();

            if key == "sources" {
                if stream.skip_ws()? == Some(b'[') {
                    stream.consume();
                    let mut sources = Vec::new();
                    let mut warnings = Vec::new();
                    match stream.skip_ws()? {
                        Some(b']') => {
                            stream.consume();
                        }
                        Some(_) => loop {
                            stream.read_json_value_into(&mut elem_buf)?;
                            match deserialize_slice_with_seed(&elem_buf, SourceSeed)? {
                                Ok((source, mut item_warnings)) => {
                                    warnings.append(&mut item_warnings);
                                    sources.push(source);
                                }
                                Err(err) => {
                                    warnings
                                        .push(format!("Feed ignorato (dati non validi): {err}"));
                                }
                            }
                            match stream.skip_ws()? {
                                Some(b',') => {
                                    stream.consume();
                                    if stream.skip_ws()? == Some(b']') {
                                        return Err(de::Error::custom("trailing comma in array"));
                                    }
                                }
                                Some(b']') => {
                                    stream.consume();
                                    break;
                                }
                                _ => {
                                    return Err(de::Error::custom(
                                        "expected `,` or `]` in sources array",
                                    ));
                                }
                            }
                        },
                        None => return Err(de::Error::custom("EOF while parsing sources array")),
                    }
                    sources_field = Some(ParsedSourcesList::Valid(sources, warnings));
                } else {
                    stream.read_json_value_into(&mut elem_buf)?;
                    validate_ignored_json(&elem_buf)?;
                    sources_field = Some(ParsedSourcesList::NotList);
                }
            } else {
                stream.read_json_value_into(&mut elem_buf)?;
                validate_ignored_json(&elem_buf)?;
            }

            match stream.skip_ws()? {
                Some(b',') => {
                    stream.consume();
                    if stream.skip_ws()? != Some(b'"') {
                        return Err(de::Error::custom("expected string key after `,`"));
                    }
                }
                Some(b'}') => {
                    stream.consume();
                    break;
                }
                _ => return Err(de::Error::custom("expected `,` or `}` in root object")),
            }
        },
        _ => {
            return Err(de::Error::custom(
                "expected string key or `}` in root object",
            ));
        }
    }

    if stream.skip_ws()?.is_some() {
        return Err(de::Error::custom("trailing characters after JSON root"));
    }

    Ok(match sources_field {
        Some(ParsedSourcesList::Valid(sources, warnings)) => (sources, warnings),
        Some(ParsedSourcesList::NotList) => (
            Vec::new(),
            vec!["File feed con struttura non valida: sources non lista".to_string()],
        ),
        None => (
            Vec::new(),
            vec!["File feed con struttura non valida: sources mancante".to_string()],
        ),
    })
}

/// Deserialize a full catalog from JSON text, skipping invalid individual sources
/// and items without discarding valid data. Returns `(sources, warnings)`.
pub fn deserialize_catalog_str(json_text: &str) -> (Vec<FeedSource>, Vec<String>) {
    match serde_json::from_str::<StreamedCatalog>(json_text) {
        Ok(StreamedCatalog(sources, warnings)) => (sources, warnings),
        Err(err) => (Vec::new(), vec![format!("JSON feed non valido: {err}")]),
    }
}

pub fn deserialize_catalog_value(raw: &Value) -> (Vec<FeedSource>, Vec<String>) {
    match StreamedCatalog::deserialize(raw) {
        Ok(StreamedCatalog(sources, warnings)) => (sources, warnings),
        Err(err) => (Vec::new(), vec![format!("JSON feed non valido: {err}")]),
    }
}

/// Deserialize one `FeedSource` from a JSON value.
/// Invalid items are skipped and reported in the returned warnings vector.
pub fn deserialize_source(data: &Value) -> Result<(FeedSource, Vec<String>), String> {
    SourceSeed
        .deserialize(data)
        .unwrap_or_else(|err| Err(err.to_string()))
}

// ---------------------------------------------------------------------------
// ISO-8601 Datetime Parsing (Fast Path + Jiff Fallback)
// ---------------------------------------------------------------------------

#[inline]
fn parse_2_digits(a: u8, b: u8) -> Option<u32> {
    let d0 = a.wrapping_sub(b'0');
    let d1 = b.wrapping_sub(b'0');
    if d0 <= 9 && d1 <= 9 {
        Some(u32::from(d0) * 10 + u32::from(d1))
    } else {
        None
    }
}

#[inline]
fn parse_4_digits(b: &[u8]) -> Option<u32> {
    let hi = parse_2_digits(b[0], b[1])?;
    let lo = parse_2_digits(b[2], b[3])?;
    Some(hi * 100 + lo)
}

#[inline]
fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

#[inline]
fn days_from_civil(year: u32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u32;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + i64::from(doe) - 719_468
}

/// Fast path for fixed-width ISO-8601 timestamps (`YYYY-MM-DDTHH:MM:SS[.f...][Z|±HH:MM]`)
/// in years >= 1970. Returns `None` on anything non-standard so the caller falls back to `jiff`.
fn parse_iso_datetime_fast(trimmed: &str) -> Option<Timestamp> {
    let b = trimmed.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }

    let year = parse_4_digits(&b[0..4])?;
    if year < 1970 {
        return None;
    }
    let month = parse_2_digits(b[5], b[6])?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let day = parse_2_digits(b[8], b[9])?;
    if day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let hour = parse_2_digits(b[11], b[12])?;
    let minute = parse_2_digits(b[14], b[15])?;
    let second = parse_2_digits(b[17], b[18])?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut pos = 19usize;
    let mut nanos = 0u32;
    if pos < b.len() && b[pos] == b'.' {
        pos += 1;
        let mut scale = 100_000_000u32;
        let mut digits = 0u8;
        while pos < b.len() && b[pos].is_ascii_digit() {
            if digits >= 9 {
                return None;
            }
            nanos += u32::from(b[pos] - b'0') * scale;
            scale /= 10;
            digits += 1;
            pos += 1;
        }
        if digits == 0 {
            return None;
        }
    }

    let offset_secs = match &b[pos..] {
        b"" | b"Z" | b"z" | b"+00:00" | b"-00:00" => 0i64,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let oh = parse_2_digits(*h1, *h2)?;
            let om = parse_2_digits(*m1, *m2)?;
            if oh > 23 || om > 59 {
                return None;
            }
            let mag = i64::from(oh) * 3600 + i64::from(om) * 60;
            if *sign == b'-' { -mag } else { mag }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let unix_secs =
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
            - offset_secs;
    if unix_secs < 0 {
        return None;
    }
    Timestamp::new(unix_secs, nanos as i32).ok()
}

/// Parse ISO-8601 datetime strings (with timezone offset, `Z`, or naive UTC).
pub fn parse_iso_datetime(value: &str) -> Result<Timestamp, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("data vuota".to_string());
    }
    if let Some(ts) = parse_iso_datetime_fast(trimmed) {
        return Ok(ts);
    }
    if let Ok(ts) = trimmed.parse::<Timestamp>() {
        return Ok(ts);
    }
    // Older catalogs may store naive ISO dates without offset: treat as UTC.
    if let Ok(civil) = trimmed.parse::<CivilDateTime>() {
        return civil
            .to_zoned(TimeZone::UTC)
            .map(|z| z.timestamp())
            .map_err(|e| e.to_string());
    }
    Err(format!("data ISO non valida: {value}"))
}
