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
    let mut offset = None;
    let mut offset_is_numeric = false;
    let mut starts_with_mar = false;

    let tokens = text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .flat_map(|token| match token.split_once('T') {
            Some((date, clock)) if parse_iso_date(date).is_some() => vec![date, clock],
            // "30-Nov-2026"
            _ if token.starts_with(|c: char| c.is_ascii_digit())
                && token.contains(|c: char| c.is_ascii_alphabetic())
                && token.matches('-').count() == 2
                && !token.contains(':') =>
            {
                token.split('-').collect()
            }
            _ => vec![token],
        });
    for (index, token) in tokens.enumerate() {
        if token.contains(':') && token.starts_with(|c: char| c.is_ascii_digit()) && time.is_none()
        {
            let (clock, suffix) = split_time_suffix(token);
            time = Some(parse_time(clock)?);
            if is_meridiem(suffix) {
                time = to_24_hours(time?, suffix);
            } else if !suffix.is_empty() {
                offset = parse_zone(suffix);
                offset_is_numeric = suffix.starts_with(['+', '-']);
            }
        } else if let Some(clock) = time
            && is_meridiem(token)
        {
            time = to_24_hours(clock, token);
        } else if let Some(date) = parse_iso_date(token) {
            (year, month, day) = (Some(date.year()), Some(date.month()), Some(date.day()));
        } else if let Some(zone) = (time.is_some()).then(|| parse_zone(token)).flatten() {
            // "+0800 CST": the number is exact, the name is ambiguous.
            if !offset_is_numeric {
                offset = Some(zone);
                offset_is_numeric = token.contains(['+', '-']);
            }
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
        } else if let Some(number) = parse_month(token) {
            // "Mar" opening the date may be the Italian/French/Spanish Tuesday.
            if month.is_none() || starts_with_mar {
                month = Some(number);
                starts_with_mar = index == 0 && number == 3;
            }
        }
    }

    let (hour, minute, second) = time.unwrap_or((0, 0, 0));
    civil::DateTime::new(year?, month?, day?, hour, minute, second, 0)
        .ok()
        .and_then(|dt| offset.unwrap_or(Offset::UTC).to_timestamp(dt).ok())
}

fn parse_iso_date(token: &str) -> Option<civil::Date> {
    token.replace('/', "-").parse().ok()
}

fn parse_time(token: &str) -> Option<(i8, i8, i8)> {
    let mut parts = token.split(':');
    let hour = parts.next()?.parse().ok()?;
    let minute = parts.next()?.parse().ok()?;
    let second = match parts.next() {
        Some(raw) => raw.split('.').next()?.parse().ok()?,
        None => 0,
    };
    // Midnight written as 24 and leap seconds are valid in feeds but not in a civil time.
    let hour = if hour == 24 { 0 } else { hour };
    let second: i8 = if second == 60 { 59 } else { second };
    Some((hour, minute, second))
}

/// Split `10:00:00+0100`, `10:00Z` or `5:00PM` after the clock digits.
fn split_time_suffix(token: &str) -> (&str, &str) {
    let end = token
        .find(|c: char| !c.is_ascii_digit() && !matches!(c, ':' | '.'))
        .unwrap_or(token.len());
    token.split_at(end)
}

fn is_meridiem(token: &str) -> bool {
    let letters = token.replace('.', "");
    letters.eq_ignore_ascii_case("am") || letters.eq_ignore_ascii_case("pm")
}

fn to_24_hours((hour, minute, second): (i8, i8, i8), meridiem: &str) -> Option<(i8, i8, i8)> {
    if !(0..=12).contains(&hour) {
        // "17:00 PM" is already on the 24 hour clock.
        return Some((hour, minute, second));
    }
    let afternoon = meridiem.starts_with(['p', 'P']);
    Some((hour % 12 + if afternoon { 12 } else { 0 }, minute, second))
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
    // "GMT+0100" and "UTC+2" carry the same number as "+0100".
    let token = ["GMT", "UTC"]
        .into_iter()
        .find_map(|name| token.strip_prefix(name))
        .filter(|rest| rest.starts_with(['+', '-']))
        .unwrap_or(token);
    if let Some(digits) = token.strip_prefix(['+', '-']) {
        // "+01:00", "+0100", "+100", "+01", "+1"
        let (hours, minutes) = match digits.split_once(':') {
            Some(parts) => parts,
            None if digits.len() > 2 && digits.is_ascii() => digits.split_at(digits.len() - 2),
            None => (digits, "0"),
        };
        let valid =
            |part: &str| matches!(part.len(), 1 | 2) && part.bytes().all(|b| b.is_ascii_digit());
        if !valid(hours) || !valid(minutes) {
            return None;
        }
        let hours: i32 = hours.parse().ok()?;
        let minutes: i32 = minutes.parse().ok()?;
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
        check("Mar, 24 Nov 2026 10:00:00 +0100", "2026-11-24T09:00:00Z");
        check("Martedì 5 gennaio 2026", "2026-01-05T00:00:00Z");
        check("Mar 5, 2026 10:00:00 UTC", "2026-03-05T10:00:00Z");
        check("mar, 3 mar 2026 10:00:00 GMT", "2026-03-03T10:00:00Z");
        check("2026-11-30 10:00:00 +0800 CST", "2026-11-30T02:00:00Z");
        check("Mon, 30 Nov 2026 24:00:00 GMT", "2026-11-30T00:00:00Z");
        check("Mon, 30 Nov 2026 10:00:60 GMT", "2026-11-30T10:00:59Z");
        check("2026-11-30T24:00:00Z", "2026-11-30T00:00:00Z");
        check("Mon, 30 Nov 2026 10:00:00+0100", "2026-11-30T09:00:00Z");
        check("Mon, 30 Nov 2026 10:00:00Z", "2026-11-30T10:00:00Z");
        check("Nov 5, 2026 5:00 PM", "2026-11-05T17:00:00Z");
        check("Nov 5, 2026 12:30am", "2026-11-05T00:30:00Z");
        check("Nov 5, 2026 5:00 p.m.", "2026-11-05T17:00:00Z");
        check(
            "Mon Nov 30 2026 10:00:00 GMT+0100 (CET)",
            "2026-11-30T09:00:00Z",
        );
        check("30 Nov 2026, 10:00:00 UTC+2", "2026-11-30T08:00:00Z");
        check("30 Nov 2026, 10:00:00 -5", "2026-11-30T15:00:00Z");
        check("Mon, 30-Nov-2026 10:00:00 GMT", "2026-11-30T10:00:00Z");
        check("2026/11/30 10:00:00", "2026-11-30T10:00:00Z");
        check("2026-11-30T10:00:00+1:00", "2026-11-30T09:00:00Z");
        check("Mon, 30 Nov 2026 10:00:00AEST", "2026-11-30T10:00:00Z");
    }

    #[test]
    fn rejects_text_without_a_date() {
        for raw in [
            "",
            "domani",
            "10:00:00",
            "Nov 2026",
            "45 Nov 2026",
            "30 Nov 2026 10:xx",
        ] {
            assert_eq!(parse_feed_date(raw), None, "{raw}");
        }
    }
}
