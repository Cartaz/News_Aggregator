//! Lenient parser for the date formats found in real-world feeds.

use jiff::Timestamp;
use jiff::civil;
use jiff::tz::Offset;

use crate::feed_serializer::parse_iso_datetime;

/// Parse ISO-8601, RFC 822/2822 and their common malformed variants.
///
/// The weekday is ignored, dates without a zone are treated as UTC, and
/// unknown zone names fall back to UTC instead of discarding the date.
pub fn parse_feed_date(raw: &str) -> Option<Timestamp> {
    let text = raw.trim();
    if let Ok(ts) = parse_iso_datetime(text) {
        return Some(ts);
    }

    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut time = None;
    let mut offset = Offset::UTC;

    for token in text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
    {
        if token.contains(':') && !token.starts_with(['+', '-']) && time.is_none() {
            time = parse_time(token);
        } else if let Some(date) = parse_iso_date(token) {
            (year, month, day) = (Some(date.year()), Some(date.month()), Some(date.day()));
        } else if let Some(zone) = (time.is_some()).then(|| parse_zone(token)).flatten() {
            offset = zone;
        } else if let Ok(number) = token.parse::<i16>() {
            if day.is_none() && (1..=31).contains(&number) {
                day = Some(number as i8);
            } else if year.is_none() {
                year = Some(match number {
                    0..=49 => number + 2000,
                    50..=99 => number + 1900,
                    _ => number,
                });
            }
        } else if month.is_none() {
            month = parse_month(token);
        }
    }

    let (hour, minute, second) = time.unwrap_or((0, 0, 0));
    civil::DateTime::new(year?, month?, day?, hour, minute, second, 0)
        .ok()
        .and_then(|dt| offset.to_timestamp(dt).ok())
}

fn parse_iso_date(token: &str) -> Option<civil::Date> {
    token.parse().ok()
}

fn parse_time(token: &str) -> Option<(i8, i8, i8)> {
    let mut parts = token.split(':');
    let hour = parts.next()?.parse().ok()?;
    let minute = parts.next()?.parse().ok()?;
    let second = match parts.next() {
        Some(raw) => raw.split('.').next()?.parse().ok()?,
        None => 0,
    };
    Some((hour, minute, second))
}

/// English month names plus the Italian abbreviations that differ from them.
fn parse_month(token: &str) -> Option<i8> {
    let prefix: String = token.chars().take(3).collect::<String>().to_lowercase();
    Some(match prefix.as_str() {
        "jan" | "gen" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" | "mag" => 5,
        "jun" | "giu" => 6,
        "jul" | "lug" => 7,
        "aug" | "ago" => 8,
        "sep" | "set" => 9,
        "oct" | "ott" => 10,
        "nov" => 11,
        "dec" | "dic" => 12,
        _ => return None,
    })
}

fn parse_zone(token: &str) -> Option<Offset> {
    if let Some(digits) = token.strip_prefix(['+', '-']) {
        let digits: String = digits.chars().filter(|c| *c != ':').collect();
        if !matches!(digits.len(), 2 | 4) || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let hours: i32 = digits[..2].parse().ok()?;
        let minutes: i32 = digits.get(2..4).map_or(Ok(0), str::parse).ok()?;
        let seconds = (hours * 60 + minutes) * 60;
        let signed = if token.starts_with('-') {
            -seconds
        } else {
            seconds
        };
        return Offset::from_seconds(signed).ok();
    }
    let hours = match token.to_ascii_uppercase().as_str() {
        "Z" | "UT" | "UTC" | "GMT" | "WET" => 0,
        "CET" | "MET" | "BST" | "WEST" => 1,
        "CEST" | "MEST" | "EET" => 2,
        "EEST" | "MSK" => 3,
        "EDT" => -4,
        "EST" | "CDT" => -5,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" => -8,
        "JST" | "KST" => 9,
        _ => return None,
    };
    Offset::from_hours(hours).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(raw: &str, expected: &str) {
        assert_eq!(
            parse_feed_date(raw),
            Some(expected.parse().unwrap()),
            "{raw}"
        );
    }

    #[test]
    fn parses_standard_and_malformed_dates() {
        check("Mon, 30 Nov 2026 10:00:00 +0100", "2026-11-30T09:00:00Z");
        check("Mon, 30 Nov 2026 10:00:00 -0530", "2026-11-30T15:30:00Z");
        check("Mon, 30 Nov 2026 10:00:00 CET", "2026-11-30T09:00:00Z");
        check("Mon, 30 Nov 2026 10:00:00 CEST", "2026-11-30T08:00:00Z");
        check("Tue, 30 Nov 2026 10:00:00 EST", "2026-11-30T15:00:00Z");
        check("Mon, 30 Nov 2026 10:00:00", "2026-11-30T10:00:00Z");
        check("Mon, 30 Nov 2026 10:00 +01:00", "2026-11-30T09:00:00Z");
        check("30 Nov 26 10:00:00 GMT", "2026-11-30T10:00:00Z");
        check("Lun, 30 nov 2026 10:00:00 +0100", "2026-11-30T09:00:00Z");
        check("1 gennaio 2026", "2026-01-01T00:00:00Z");
        check("Nov 5, 2026 10:00:00 UTC", "2026-11-05T10:00:00Z");
        check("2026-11-30T10:00:00+01:00", "2026-11-30T09:00:00Z");
        check("2026-11-30T10:00:00.250Z", "2026-11-30T10:00:00.25Z");
        check("2026-11-30 10:00:00", "2026-11-30T10:00:00Z");
        check("2026-11-30 10:00:00 +0100", "2026-11-30T09:00:00Z");
        check("2026-11-30", "2026-11-30T00:00:00Z");
    }

    #[test]
    fn rejects_text_without_a_date() {
        for raw in ["", "domani", "10:00:00", "Nov 2026", "45 Nov 2026"] {
            assert_eq!(parse_feed_date(raw), None, "{raw}");
        }
    }
}
