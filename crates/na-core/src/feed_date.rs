//! Lenient parser for the date formats found in real-world feeds.

use jiff::Timestamp;
use jiff::civil;
use jiff::tz::Offset;

/// Parse ISO-8601, RFC 822/2822 and their common malformed variants.
///
/// The weekday is ignored, dates without a zone are treated as UTC, and
/// unknown zone names fall back to UTC instead of discarding the date.
pub fn parse_feed_date(raw: &str) -> Option<Timestamp> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }

    let bytes = text.as_bytes();
    // Zero-alloc ISO-8601 fast path when input starts with `YYYY-`.
    if bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && bytes[3].is_ascii_digit()
        && let Some(ts) = try_parse_iso_fast(bytes)
    {
        return Some(ts);
    }

    // Zero-alloc RFC 822/2822 fast path (ignores weekday, supports numeric and named zones).
    if let Some(ts) = try_parse_rfc2822_fast(bytes) {
        return Some(ts);
    }

    parse_feed_date_lenient(text)
}

/// Fast zero-allocation parser for ISO-8601 dates and datetimes:
/// `YYYY-MM-DD`, `YYYY-MM-DD[T|t| ]HH:MM[:SS[.frac]][ ][Z|z|±HH[:]MM|ZONE]`
fn try_parse_iso_fast(bytes: &[u8]) -> Option<Timestamp> {
    let len = bytes.len();
    if len < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = parse_year_4(&bytes[0..4])?;
    let month = parse_u8_2(bytes[5], bytes[6])?;
    let day = parse_u8_2(bytes[8], bytes[9])?;

    if len == 10 {
        return civil::DateTime::new(year, month, day, 0, 0, 0, 0)
            .ok()
            .and_then(|dt| Offset::UTC.to_timestamp(dt).ok());
    }

    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let mut i = 11;
    if i + 5 > len {
        return None;
    }
    let raw_hour = parse_u8_2(bytes[i], bytes[i + 1])?;
    if bytes[i + 2] != b':' {
        return None;
    }
    let minute = parse_u8_2(bytes[i + 3], bytes[i + 4])?;
    i += 5;

    let mut raw_second = 0i8;
    let mut nanos = 0i32;
    if i < len && bytes[i] == b':' {
        i += 1;
        if i + 2 > len {
            return None;
        }
        raw_second = parse_u8_2(bytes[i], bytes[i + 1])?;
        i += 2;

        if i < len && matches!(bytes[i], b'.' | b',') {
            i += 1;
            let mut scale = 100_000_000i32;
            let mut frac_digits = 0usize;
            while i < len && bytes[i].is_ascii_digit() {
                if frac_digits < 9 {
                    nanos += (bytes[i] - b'0') as i32 * scale;
                    scale /= 10;
                }
                frac_digits += 1;
                i += 1;
            }
            if frac_digits == 0 || frac_digits > 9 {
                return None;
            }
        }
    }

    i = skip_ascii_ws(bytes, i);
    let offset = if i == len {
        Offset::UTC
    } else {
        let rest = &bytes[i..];
        if rest == b"Z" || rest == b"z" {
            Offset::UTC
        } else if rest.iter().any(u8::is_ascii_whitespace) {
            // Multiple trailing tokens (e.g. "+0800 CST"): use lenient path.
            return None;
        } else {
            let zone_str = std::str::from_utf8(rest).ok()?;
            parse_zone(zone_str)?
        }
    };

    let hour = if raw_hour == 24 { 0 } else { raw_hour };
    let second = if raw_second == 60 { 59 } else { raw_second };
    civil::DateTime::new(year, month, day, hour, minute, second, nanos)
        .ok()
        .and_then(|dt| offset.to_timestamp(dt).ok())
}

#[inline]
fn parse_u8_2(a: u8, b: u8) -> Option<i8> {
    if a.is_ascii_digit() && b.is_ascii_digit() {
        Some(((a - b'0') * 10 + (b - b'0')) as i8)
    } else {
        None
    }
}

#[inline]
fn parse_year_4(s: &[u8]) -> Option<i16> {
    if s.len() == 4 && s.iter().all(u8::is_ascii_digit) {
        Some(
            (s[0] - b'0') as i16 * 1000
                + (s[1] - b'0') as i16 * 100
                + (s[2] - b'0') as i16 * 10
                + (s[3] - b'0') as i16,
        )
    } else {
        None
    }
}

#[inline]
fn skip_ascii_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Fast zero-allocation parser for standard RFC 2822 / RFC 822 dates:
/// `[Weekday,] D[D] Mon YY[YY] HH:MM[:SS] [ZONE]`
fn try_parse_rfc2822_fast(bytes: &[u8]) -> Option<Timestamp> {
    let len = bytes.len();
    let mut i = 0usize;

    // Optional leading weekday: 2..=3 ASCII letters followed by ',' and whitespace.
    if len >= 5 && bytes[0].is_ascii_alphabetic() {
        let mut j = 1;
        while j < len && j < 4 && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        if j < len && bytes[j] == b',' {
            i = skip_ascii_ws(bytes, j + 1);
        } else {
            // Starts with letters but no comma -> e.g. "Nov 5, 2026 ..."; use lenient path.
            return None;
        }
    }

    // Day: 1 or 2 ASCII digits (1..=31)
    if i >= len || !bytes[i].is_ascii_digit() {
        return None;
    }
    let day = if i + 1 < len && bytes[i + 1].is_ascii_digit() {
        let d = ((bytes[i] - b'0') * 10 + (bytes[i + 1] - b'0')) as i8;
        i += 2;
        d
    } else {
        let d = (bytes[i] - b'0') as i8;
        i += 1;
        d
    };
    if !(1..=31).contains(&day) || i >= len || !bytes[i].is_ascii_whitespace() {
        return None;
    }
    i = skip_ascii_ws(bytes, i);

    // Month: 3 ASCII letters followed by whitespace
    if i + 3 >= len {
        return None;
    }
    let month = parse_month_bytes(&bytes[i..i + 3])?;
    i += 3;
    if i >= len || !bytes[i].is_ascii_whitespace() {
        return None;
    }
    i = skip_ascii_ws(bytes, i);

    // Year: 4 or 2 ASCII digits followed by whitespace
    let year_start = i;
    while i < len && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let year = match i - year_start {
        4 => parse_year_4(&bytes[year_start..i])?,
        2 => {
            let n = parse_u8_2(bytes[year_start], bytes[year_start + 1])? as i16;
            if n <= 49 { n + 2000 } else { n + 1900 }
        }
        _ => return None,
    };
    if i >= len || !bytes[i].is_ascii_whitespace() {
        return None;
    }
    i = skip_ascii_ws(bytes, i);

    // Time: HH:MM[:SS]
    let hour_start = i;
    while i < len && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let raw_hour = match i - hour_start {
        2 => parse_u8_2(bytes[hour_start], bytes[hour_start + 1])?,
        1 => (bytes[hour_start] - b'0') as i8,
        _ => return None,
    };
    if i >= len || bytes[i] != b':' {
        return None;
    }
    i += 1;
    if i + 2 > len {
        return None;
    }
    let minute = parse_u8_2(bytes[i], bytes[i + 1])?;
    i += 2;
    let raw_second = if i < len && bytes[i] == b':' {
        i += 1;
        if i + 2 > len {
            return None;
        }
        let s = parse_u8_2(bytes[i], bytes[i + 1])?;
        i += 2;
        s
    } else {
        0
    };

    // Must be at end or followed by whitespace (anything glued like `+0100`/`PM`/`AEST` uses lenient)
    let offset = if i == len {
        Offset::UTC
    } else if bytes[i].is_ascii_whitespace() {
        i = skip_ascii_ws(bytes, i);
        if i == len {
            Offset::UTC
        } else {
            let zone_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if skip_ascii_ws(bytes, i) != len {
                // Multiple trailing tokens (e.g. "+0800 CST" or "GMT+0100 (CET)") -> lenient path
                return None;
            }
            let zone_str = std::str::from_utf8(&bytes[zone_start..i]).ok()?;
            parse_zone(zone_str)?
        }
    } else {
        return None;
    };

    let hour = if raw_hour == 24 { 0 } else { raw_hour };
    let second = if raw_second == 60 { 59 } else { raw_second };
    civil::DateTime::new(year, month, day, hour, minute, second, 0)
        .ok()
        .and_then(|dt| offset.to_timestamp(dt).ok())
}

fn parse_feed_date_lenient(text: &str) -> Option<Timestamp> {
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut time = None;
    let mut offset = None;
    let mut offset_is_numeric = false;
    let mut starts_with_mar = false;
    let mut index = 0usize;

    let mut process = |token: &str| -> Option<()> {
        let idx = index;
        index += 1;

        if token.contains(':') && token.starts_with(|c: char| c.is_ascii_digit()) && time.is_none()
        {
            let (clock, suffix) = split_time_suffix(token);
            let parsed_time = parse_time(clock)?;
            time = Some(parsed_time);
            if is_meridiem(suffix) {
                time = to_24_hours(parsed_time, suffix);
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
                starts_with_mar = idx == 0 && number == 3;
            }
        }
        Some(())
    };

    for token in text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
    {
        if let Some((date, clock)) = token.split_once('T')
            && parse_iso_date(date).is_some()
        {
            process(date)?;
            process(clock)?;
        } else if token.starts_with(|c: char| c.is_ascii_digit())
            && token.contains(|c: char| c.is_ascii_alphabetic())
            && token.bytes().filter(|&b| b == b'-').count() == 2
            && !token.contains(':')
        {
            // "30-Nov-2026"
            for part in token.split('-') {
                process(part)?;
            }
        } else {
            process(token)?;
        }
    }

    let (hour, minute, second) = time.unwrap_or((0, 0, 0));
    civil::DateTime::new(year?, month?, day?, hour, minute, second, 0)
        .ok()
        .and_then(|dt| offset.unwrap_or(Offset::UTC).to_timestamp(dt).ok())
}

fn parse_iso_date(token: &str) -> Option<civil::Date> {
    let b = token.as_bytes();
    if b.len() == 10 && matches!(b[4], b'-' | b'/') && matches!(b[7], b'-' | b'/') {
        let year = parse_year_4(&b[0..4])?;
        let month = parse_u8_2(b[5], b[6])?;
        let day = parse_u8_2(b[8], b[9])?;
        return civil::Date::new(year, month, day).ok();
    }
    None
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
    let mut buf = [0u8; 2];
    let mut n = 0usize;
    for b in token.bytes() {
        if b == b'.' {
            continue;
        }
        if n >= 2 {
            return false;
        }
        buf[n] = b.to_ascii_lowercase();
        n += 1;
    }
    n == 2 && (buf == *b"am" || buf == *b"pm")
}

fn to_24_hours((hour, minute, second): (i8, i8, i8), meridiem: &str) -> Option<(i8, i8, i8)> {
    if !(0..=12).contains(&hour) {
        // "17:00 PM" is already on the 24 hour clock.
        return Some((hour, minute, second));
    }
    let afternoon = meridiem.starts_with(['p', 'P']);
    Some((hour % 12 + if afternoon { 12 } else { 0 }, minute, second))
}

#[inline]
fn parse_month_bytes(b: &[u8]) -> Option<i8> {
    if b.len() < 3 || !b[0].is_ascii() || !b[1].is_ascii() || !b[2].is_ascii() {
        return None;
    }
    let prefix = [
        b[0].to_ascii_lowercase(),
        b[1].to_ascii_lowercase(),
        b[2].to_ascii_lowercase(),
    ];
    Some(match &prefix {
        b"jan" | b"gen" => 1,
        b"feb" => 2,
        b"mar" => 3,
        b"apr" => 4,
        b"may" | b"mag" => 5,
        b"jun" | b"giu" => 6,
        b"jul" | b"lug" => 7,
        b"aug" | b"ago" => 8,
        b"sep" | b"set" => 9,
        b"oct" | b"ott" => 10,
        b"nov" => 11,
        b"dec" | b"dic" => 12,
        _ => return None,
    })
}

/// English month names plus the Italian abbreviations that differ from them.
fn parse_month(token: &str) -> Option<i8> {
    parse_month_bytes(token.as_bytes())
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
    let b = token.as_bytes();
    if b.is_empty() || b.len() > 4 || !b.is_ascii() {
        return None;
    }
    let mut upper = [0u8; 4];
    for (dst, &src) in upper.iter_mut().zip(b.iter()) {
        *dst = src.to_ascii_uppercase();
    }
    let hours = match &upper[..b.len()] {
        b"Z" | b"UT" | b"UTC" | b"GMT" | b"WET" => 0,
        b"CET" | b"MET" | b"BST" | b"WEST" => 1,
        b"CEST" | b"MEST" | b"EET" => 2,
        b"EEST" | b"MSK" => 3,
        b"EDT" => -4,
        b"EST" | b"CDT" => -5,
        b"CST" | b"MDT" => -6,
        b"MST" | b"PDT" => -7,
        b"PST" => -8,
        b"JST" | b"KST" => 9,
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
