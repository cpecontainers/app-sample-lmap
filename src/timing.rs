//! When an LMAP event occurs: periodic and calendar timers and one-off
//! times, as RFC 8193 defines them and TR-181 models them in
//! `Device.LMAP.Event.{i}.`. All times are UTC seconds since the epoch.

use crate::time;
use std::hash::{BuildHasher, Hasher};

pub const DAY: u64 = 86_400;

/// A calendar timer. Each field is a set of allowed values as a bit mask.
#[derive(Debug, Clone, PartialEq)]
pub struct Calendar {
    pub start: Option<u64>,
    pub end: Option<u64>,
    months: u64,
    days_of_month: u64,
    days_of_week: u64,
    hours: u64,
    minutes: u64,
    seconds: u64,
    /// Seconds added to UTC to give the time the fields are read in.
    offset: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Timing {
    Periodic {
        start: Option<u64>,
        end: Option<u64>,
        interval: u64,
    },
    Calendar(Calendar),
    OneOff(u64),
    /// Once, as soon as the event is configured. Startup is taken the same
    /// way: the agent holds no configuration across a restart, so it first
    /// sees a Startup event when a Controller configures it.
    Once,
    /// Events this agent has no trigger for, and timers with nothing set.
    Never,
}

const MONTHS: &[&str] = &[
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const WEEKDAYS: &[&str] = &[
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];

/// Parses a calendar field: `*`, or a comma-separated list of numbers from
/// `lo` to `hi` or, where `names` is given, the names for `lo` upwards.
/// An empty field takes `empty`.
fn field(s: &str, lo: u64, hi: u64, names: &[&str], empty: &str) -> Result<u64, String> {
    let s = s.trim();
    let s = if s.is_empty() { empty } else { s };
    if s == "*" {
        return Ok((lo..=hi).fold(0, |m, v| m | 1 << v));
    }
    let mut mask = 0;
    for item in s.split(',').map(str::trim) {
        let v = match item.parse::<u64>() {
            Ok(v) => v,
            Err(_) => names
                .iter()
                .position(|n| n.eq_ignore_ascii_case(item))
                .map(|i| lo + i as u64)
                .ok_or_else(|| format!("{item} is not a value from {lo} to {hi}"))?,
        };
        if !(lo..=hi).contains(&v) {
            return Err(format!("{v} is not from {lo} to {hi}"));
        }
        mask |= 1 << v;
    }
    Ok(mask)
}

/// A dateTime parameter: None when empty or an unknown time.
fn at(s: &str) -> Option<u64> {
    time::parse_us(s).map(|us| us / 1_000_000)
}

impl Calendar {
    #[allow(clippy::too_many_arguments)]
    pub fn parse(
        start: &str,
        end: &str,
        months: &str,
        days_of_month: &str,
        days_of_week: &str,
        hours: &str,
        minutes: &str,
        seconds: &str,
        offset_hours: Option<i64>,
    ) -> Result<Calendar, String> {
        // An empty minute or second is taken as 0, not every one: a timer
        // set to the hour 1 means once at 01:00:00, not 3,600 times.
        Ok(Calendar {
            start: at(start),
            end: at(end),
            months: field(months, 1, 12, MONTHS, "*")?,
            days_of_month: field(days_of_month, 1, 31, &[], "*")?,
            days_of_week: field(days_of_week, 1, 7, WEEKDAYS, "*")?,
            hours: field(hours, 0, 23, &[], "*")?,
            minutes: field(minutes, 0, 59, &[], "0")?,
            seconds: field(seconds, 0, 59, &[], "0")?,
            offset: offset_hours.unwrap_or(0) * 3600,
        })
    }

    /// The first second at or after `from` that every field allows.
    fn next(&self, from: u64) -> Option<u64> {
        let from = from.max(self.start.unwrap_or(0));
        let local = (from as i64 + self.offset).max(0) as u64;
        let first_day = local / DAY;
        // Four years and a day hold every combination of month, day of
        // month and day of week there is.
        for day in first_day..first_day + 4 * 366 {
            let (_, m, d) = time::civil_from_days(day as i64);
            let weekday = (day + 4) % 7 + 1; // 1970-01-01 was a Thursday; Sunday is 1
            if self.months & 1 << m == 0
                || self.days_of_month & 1 << d == 0
                || self.days_of_week & 1 << weekday == 0
            {
                continue;
            }
            for h in (0..24).filter(|h| self.hours & 1 << h != 0) {
                for mi in (0..60).filter(|mi| self.minutes & 1 << mi != 0) {
                    for s in (0..60).filter(|s| self.seconds & 1 << s != 0) {
                        let t = day * DAY + h * 3600 + mi * 60 + s;
                        if t < local {
                            continue;
                        }
                        let utc = (t as i64 - self.offset) as u64;
                        return self.end.map_or(Some(utc), |e| (utc < e).then_some(utc));
                    }
                }
            }
        }
        None
    }
}

impl Timing {
    /// The first occurrence at or after `from`, if there is one.
    pub fn next(&self, from: u64) -> Option<u64> {
        match self {
            Timing::Periodic {
                start,
                end,
                interval,
            } => {
                if *interval == 0 {
                    return None;
                }
                // With no start time the occurrences fall on multiples of
                // the interval, so every agent given the event agrees.
                let start = start.unwrap_or(0);
                let t = if from <= start {
                    start
                } else {
                    start + (from - start).div_ceil(*interval) * interval
                };
                end.map_or(Some(t), |e| (t < e).then_some(t))
            }
            Timing::Calendar(c) => c.next(from),
            Timing::OneOff(t) => (*t >= from).then_some(*t),
            Timing::Once => Some(from),
            Timing::Never => None,
        }
    }
}

/// RFC 8193's cycle number: the multiple of the cycle interval closest to
/// the event's time, as `YYYYMMDD.HHMMSS`, or empty with no interval.
pub fn cycle_number(event: u64, interval: u64) -> String {
    if interval == 0 {
        return String::new();
    }
    let n = (event + interval / 2) / interval * interval;
    let s = time::format(n);
    // 2026-12-14T01:00:00Z
    format!(
        "{}{}{}.{}{}{}",
        &s[0..4],
        &s[5..7],
        &s[8..10],
        &s[11..13],
        &s[14..16],
        &s[17..19]
    )
}

/// A delay drawn uniformly from 0 to `spread` seconds, for
/// RandomnessSpread. The standard library's hasher keys come from the
/// kernel, which works where a container has no `/dev/urandom`.
pub fn spread(spread: u64) -> u64 {
    if spread == 0 {
        return 0;
    }
    let r = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    r % (spread + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3600;
    // 2026-12-14T00:00:00Z, a Monday.
    const D: u64 = 20_801 * DAY;

    fn cal(months: &str, dom: &str, dow: &str, h: &str, m: &str, s: &str) -> Timing {
        Timing::Calendar(Calendar::parse("", "", months, dom, dow, h, m, s, None).unwrap())
    }

    #[test]
    fn periodic_occurrences() {
        let p = |start, end, interval| Timing::Periodic {
            start,
            end,
            interval,
        };
        assert_eq!(p(None, None, H).next(D + 10), Some(D + H));
        assert_eq!(p(None, None, H).next(D), Some(D));
        assert_eq!(p(Some(D + 90), None, 60).next(D), Some(D + 90));
        assert_eq!(p(Some(D + 90), None, 60).next(D + 91), Some(D + 150));
        assert_eq!(p(None, Some(D + H), H).next(D + 1), None);
        assert_eq!(p(None, None, 0).next(D), None);
    }

    #[test]
    fn calendar_at_one_in_the_morning() {
        let c = cal("*", "*", "*", "1", "", "");
        assert_eq!(c.next(D), Some(D + H));
        assert_eq!(c.next(D + H), Some(D + H));
        assert_eq!(c.next(D + H + 1), Some(D + DAY + H));
    }

    #[test]
    fn calendar_days_of_week_and_names() {
        // Mondays and Wednesdays at 02:30. D is a Monday.
        let c = cal("*", "*", "monday,4", "2", "30", "0");
        let a = c.next(D + 3 * H).unwrap();
        assert_eq!(a, D + 2 * DAY + 2 * H + 1800);
        assert_eq!(c.next(a + 1), Some(D + 7 * DAY + 2 * H + 1800));
    }

    #[test]
    fn calendar_every_minute_with_seconds() {
        let c = cal("*", "*", "*", "*", "*", "15,45");
        assert_eq!(c.next(D + 16), Some(D + 45));
        assert_eq!(c.next(D + 46), Some(D + 60 + 15));
    }

    #[test]
    fn calendar_leap_days_and_months() {
        // 29 February: next is 2028.
        let c = cal("february", "29", "*", "0", "0", "0");
        assert_eq!(time::format(c.next(D).unwrap()), "2028-02-29T00:00:00Z");
        // A day no month has never occurs.
        assert_eq!(
            cal("*", "30", "*", "0", "", "").next(D).map(|t| t % DAY),
            Some(0)
        );
        assert_eq!(cal("february", "30", "*", "0", "", "").next(D), None);
    }

    #[test]
    fn calendar_timezone_and_bounds() {
        // 01:00 at UTC+2 is 23:00 UTC the day before.
        let c = Timing::Calendar(
            Calendar::parse("", "", "*", "*", "*", "1", "0", "0", Some(2)).unwrap(),
        );
        assert_eq!(c.next(D), Some(D + 23 * H));
        let start = time::format(D + 3 * DAY);
        let end = time::format(D + 4 * DAY);
        let b = Timing::Calendar(
            Calendar::parse(&start, &end, "*", "*", "*", "1", "0", "0", None).unwrap(),
        );
        assert_eq!(b.next(D), Some(D + 3 * DAY + H));
        assert_eq!(b.next(D + 3 * DAY + H + 1), None);
    }

    #[test]
    fn calendar_fields_are_checked() {
        for (h, dow) in [("24", "*"), ("1", "funday"), ("x", "*"), ("1", "8")] {
            assert!(
                Calendar::parse("", "", "*", "*", dow, h, "0", "0", None).is_err(),
                "{h} {dow}"
            );
        }
    }

    #[test]
    fn one_off_and_once() {
        assert_eq!(Timing::OneOff(D + 5).next(D), Some(D + 5));
        assert_eq!(Timing::OneOff(D + 5).next(D + 6), None);
        assert_eq!(Timing::Once.next(D), Some(D));
        assert_eq!(Timing::Never.next(D), None);
    }

    #[test]
    fn cycle_numbers_round_to_the_interval() {
        assert_eq!(cycle_number(D + H + 1799, H), "20261214.010000");
        assert_eq!(cycle_number(D + H + 1800, H), "20261214.020000");
        assert_eq!(cycle_number(D, 0), "");
    }

    #[test]
    fn spread_stays_in_range() {
        assert_eq!(spread(0), 0);
        let draws: Vec<u64> = (0..200).map(|_| spread(10)).collect();
        assert!(draws.iter().all(|d| *d <= 10));
        assert!(draws.iter().any(|d| *d != draws[0]));
    }
}
