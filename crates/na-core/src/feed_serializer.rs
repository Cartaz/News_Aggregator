//! JSON serialization/deserialization for `feeds.json`, compatible with files
//! written by every earlier release.

use jiff::Timestamp;
use jiff::civil::DateTime as CivilDateTime;
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::item_identity::format_utc_iso;
use crate::models::{FeedItem, FeedSource};

/// Serialize one `FeedSource` to the exact JSON object format of `feeds.json`.
pub fn serialize_source(source: &FeedSource) -> Value {
    let items: Vec<Value> = source.items.iter().map(serialize_item).collect();
    json!({
        "url": source.url,
        "title": source.title,
        "enabled": source.enabled,
        "last_updated": source.last_updated.map(format_utc_iso),
        "last_error": source.last_error,
        "category": source.category,
        "resolved_feed_url": source.resolved_feed_url,
        "http_etag": source.http_etag,
        "http_last_modified": source.http_last_modified,
        "items": items,
    })
}

fn serialize_item(item: &FeedItem) -> Value {
    json!({
        "id": item.id,
        "source_id": item.source_id,
        "title": item.title,
        "link": item.link,
        "summary": item.summary,
        "published": format_utc_iso(item.published),
        "author": item.author,
        "guid": item.guid,
        "read": item.read,
    })
}

/// Serialize a full catalog into compact JSON `{"sources":[...]}`.
pub fn serialize_catalog<'a, I>(sources: I) -> Result<String, serde_json::Error>
where
    I: IntoIterator<Item = &'a FeedSource>,
{
    let list: Vec<Value> = sources.into_iter().map(serialize_source).collect();
    serde_json::to_string(&json!({ "sources": list }))
}

/// Deserialize a full catalog from JSON text, skipping invalid individual sources
/// and items without discarding valid data. Returns `(sources, warnings)`.
pub fn deserialize_catalog_str(json_text: &str) -> (Vec<FeedSource>, Vec<String>) {
    let raw: Value = match serde_json::from_str(json_text) {
        Ok(v) => v,
        Err(err) => return (Vec::new(), vec![format!("JSON feed non valido: {err}")]),
    };
    deserialize_catalog_value(&raw)
}

pub fn deserialize_catalog_value(raw: &Value) -> (Vec<FeedSource>, Vec<String>) {
    let Some(obj) = raw.as_object() else {
        return (
            Vec::new(),
            vec!["File feed con struttura non valida: root non oggetto".to_string()],
        );
    };
    let Some(raw_sources) = obj.get("sources") else {
        return (
            Vec::new(),
            vec!["File feed con struttura non valida: sources mancante".to_string()],
        );
    };
    let Some(list) = raw_sources.as_array() else {
        return (
            Vec::new(),
            vec!["File feed con struttura non valida: sources non lista".to_string()],
        );
    };

    let mut sources = Vec::new();
    let mut warnings = Vec::new();
    for src_val in list {
        match deserialize_source(src_val) {
            Ok((source, mut item_warnings)) => {
                warnings.append(&mut item_warnings);
                sources.push(source);
            }
            Err(err) => warnings.push(format!("Feed ignorato (dati non validi): {err}")),
        }
    }
    (sources, warnings)
}

/// Deserialize one `FeedSource` from a JSON value.
/// Invalid items are skipped and reported in the returned warnings vector.
pub fn deserialize_source(data: &Value) -> Result<(FeedSource, Vec<String>), String> {
    let map = data
        .as_object()
        .ok_or_else(|| "Sorgente non oggetto".to_string())?;

    for name in [
        "url",
        "title",
        "last_error",
        "category",
        "resolved_feed_url",
        "http_etag",
        "http_last_modified",
    ] {
        if let Some(v) = map.get(name)
            && !v.is_string()
        {
            return Err(format!("{name} non stringa"));
        }
    }

    let url = map
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if url.trim().is_empty() {
        return Err("URL sorgente vuoto".to_string());
    }

    let enabled = match map.get("enabled") {
        None => true,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| "enabled non booleano".to_string())?,
    };

    let title = map
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&url)
        .to_string();

    let mut source = FeedSource {
        url,
        title,
        enabled,
        last_updated: None,
        last_error: get_opt_str(map, "last_error"),
        items: Vec::new(),
        category: get_opt_str(map, "category"),
        resolved_feed_url: get_opt_str(map, "resolved_feed_url"),
        http_etag: get_opt_str(map, "http_etag"),
        http_last_modified: get_opt_str(map, "http_last_modified"),
    };

    let mut warnings = Vec::new();
    if let Some(lu_val) = map.get("last_updated")
        && !lu_val.is_null()
    {
        match lu_val.as_str().and_then(|s| parse_iso_datetime(s).ok()) {
            Some(ts) => source.last_updated = Some(ts),
            None => warnings.push(format!("Data aggiornamento non valida per {}", source.url)),
        }
    }

    let source_id = source.id();
    if let Some(raw_items_val) = map.get("items") {
        match raw_items_val.as_array() {
            Some(raw_items) => {
                for item_val in raw_items {
                    match deserialize_item(item_val, &source_id) {
                        Ok(item) => source.items.push(item),
                        Err(err) => {
                            warnings.push(format!("Articolo ignorato (dati non validi): {err}"));
                        }
                    }
                }
            }
            None => {
                warnings.push(format!("Lista articoli non valida per {}", source.url));
            }
        }
    }

    Ok((source, warnings))
}

fn deserialize_item(data: &Value, source_id: &str) -> Result<FeedItem, String> {
    let map = data
        .as_object()
        .ok_or_else(|| "Articolo non oggetto".to_string())?;

    for name in ["id", "title", "link", "summary", "author", "guid"] {
        if let Some(v) = map.get(name)
            && !v.is_string()
        {
            return Err(format!("{name} articolo non stringa"));
        }
    }

    let id = map
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Identità articolo vuota".to_string())?
        .to_string();

    let read = match map.get("read") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| "read non booleano".to_string())?,
    };

    let published_str = map
        .get("published")
        .and_then(Value::as_str)
        .ok_or_else(|| "published mancante o non stringa".to_string())?;
    let published = parse_iso_datetime(published_str)?;

    let title = map
        .get("title")
        .and_then(Value::as_str)
        .ok_or_else(|| "title mancante".to_string())?
        .to_string();

    Ok(FeedItem {
        id,
        source_id: source_id.to_string(),
        title,
        link: get_opt_str(map, "link"),
        summary: get_opt_str(map, "summary"),
        published,
        author: get_opt_str(map, "author"),
        guid: get_opt_str(map, "guid"),
        read,
    })
}

fn get_opt_str(map: &Map<String, Value>, key: &str) -> String {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Parse ISO-8601 datetime strings (with timezone offset, `Z`, or naive UTC).
pub fn parse_iso_datetime(value: &str) -> Result<Timestamp, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("data vuota".to_string());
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
