//! TR-181 dateTime values: RFC 3339 in UTC, with or without a fraction of
//! a second.

/// Microseconds since the epoch, or None for a value that is not a time,
/// including the unknown times firmware reports before a test has run
/// (`0001-01-01T00:00:00Z`, `0000-00-00T00:00:00Z` and the epoch itself).
pub fn parse_us(s: &str) -> Option<u64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.splitn(3, ':').map(|p| p.parse::<u64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let us: u64 = format!("{frac:0<6}")[..6].parse().ok()?;
    let days = days_from_civil(y, m, day);
    if days <= 0 {
        return None;
    }
    Some(((days as u64 * 86_400) + hh * 3600 + mm * 60 + ss) * 1_000_000 + us)
}

/// Seconds since the epoch as a dateTime.
pub fn format(secs: u64) -> String {
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let t = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

// Howard Hinnant's algorithms for the proleptic Gregorian calendar.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_firmware_times() {
        // prplOS: nanoseconds. RDK-B: whole seconds.
        let a = parse_us("2026-12-14T00:00:09.324753418Z").unwrap();
        let b = parse_us("2026-12-14T00:00:09Z").unwrap();
        assert_eq!(a - b, 324_753);
        assert_eq!(b / 1_000_000, 20_801 * 86_400 + 9);
        assert_eq!(parse_us("2026-12-14T00:00:09.5Z").unwrap() - b, 500_000);
    }

    #[test]
    fn unknown_times_are_none() {
        for s in [
            "",
            "0001-01-01T00:00:00Z",
            "0000-00-00T00:00:00Z",
            "1970-01-01T00:00:00Z",
            "2026-12-14 00:00:09Z",
            "2026-12-14T00:00:09",
            "2026-13-01T00:00:00Z",
            "2026-12-14T00:00:09.x1Z",
        ] {
            assert_eq!(parse_us(s), None, "{s}");
        }
    }

    #[test]
    fn formats_and_round_trips() {
        assert_eq!(format(20_801 * 86_400 + 3723), "2026-12-14T01:02:03Z");
        for s in [86_400, 951_782_400, 1_766_000_000, 4_102_444_800] {
            assert_eq!(parse_us(&format(s)), Some(s * 1_000_000));
        }
    }
}
