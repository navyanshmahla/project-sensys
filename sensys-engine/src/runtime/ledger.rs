//! Time parsing and proposed-event validation reasons.

/// Why a proposed event cannot be decided against the run state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Malformed {
    NotProposed,
    NonMonotonicStep { last: u64, got: u64 },
    RunIdMismatch,
    DuplicateToolCallId,
    InvalidTimestamp,
    NonMonotonicTimestamp,
}

/// Parses RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)`) into UTC
/// microseconds since the Unix epoch. Fractions beyond microseconds are truncated.
pub fn parse_rfc3339_micros(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || !value.is_ascii() {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = &value[range];
        if part.bytes().all(|b| b.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);

    let mut index = 19;
    let mut micros = 0i64;
    if bytes[index] == b'.' {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let digits = &value[start..index];
        if digits.is_empty() {
            return None;
        }
        let mut padded: String = digits.chars().take(6).collect();
        while padded.len() < 6 {
            padded.push('0');
        }
        micros = padded.parse().ok()?;
    }

    let offset_seconds = match &value[index..] {
        "Z" | "z" => 0,
        rest if rest.len() == 6 && rest.as_bytes()[3] == b':' => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let hours = num(index + 1..index + 3)?;
            let minutes = num(index + 4..index + 6)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            sign * (hours * 3_600 + minutes * 60)
        }
        _ => return None,
    };

    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second
        - offset_seconds;
    seconds.checked_mul(1_000_000)?.checked_add(micros)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

// Howard Hinnant's days-from-civil algorithm. It returns days since Unix epoch.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses a window literal (`500ms`, `30s`, `5m`, `2h`, `1d`) into microseconds.
/// Rejects zero, negative, and overflowing windows.
pub fn parse_window_micros(value: &str) -> Option<i64> {
    // "ms" must be tried before "m" and "s".
    const UNITS: [(&str, i64); 5] = [
        ("ms", 1_000),
        ("s", 1_000_000),
        ("m", 60 * 1_000_000),
        ("h", 3_600 * 1_000_000),
        ("d", 86_400 * 1_000_000),
    ];
    let (number, unit_micros) = UNITS
        .iter()
        .find_map(|(suffix, micros)| value.strip_suffix(suffix).map(|number| (number, *micros)))?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed: i64 = number.parse().ok()?;
    if parsed == 0 {
        return None;
    }
    parsed.checked_mul(unit_micros)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_variants() {
        let base = parse_rfc3339_micros("2026-09-26T10:00:00Z").unwrap();
        assert_eq!(
            parse_rfc3339_micros("2026-09-26T10:00:00.5Z"),
            Some(base + 500_000)
        );
        assert_eq!(
            parse_rfc3339_micros("2026-09-26T12:00:00+02:00"),
            Some(base)
        );
        assert_eq!(
            parse_rfc3339_micros("2026-09-26T09:30:00-00:30"),
            Some(base)
        );
        assert_eq!(parse_rfc3339_micros("2026-02-30T10:00:00Z"), None);
        assert_eq!(parse_rfc3339_micros("2026-09-26T10:00:00"), None);
        assert_eq!(parse_rfc3339_micros("2026-09-26T10:00:00.Z"), None);
    }

    #[test]
    fn parses_windows_exactly() {
        assert_eq!(parse_window_micros("5ms"), Some(5_000));
        assert_eq!(parse_window_micros("2m"), Some(120_000_000));
        assert_eq!(parse_window_micros("-5m"), None);
        assert_eq!(parse_window_micros("0s"), None);
        assert_eq!(parse_window_micros("99999999999999999d"), None);
    }
}
