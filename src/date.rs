//! Timestamps: Git's raw date format and the `git log` date display.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};

const SECONDS_PER_DAY: i64 = 86_400;
/// 9999-12-31T23:59:59Z: keeps all date arithmetic far from overflow.
const MAX_SECONDS: i64 = 253_402_300_799;
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A moment in time plus the UTC offset it was recorded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    /// Seconds since 1970-01-01T00:00:00Z.
    pub seconds: i64,
    /// Offset from UTC in minutes (`+0530` is `330`).
    pub offset_minutes: i32,
}

impl Timestamp {
    /// The current time, recorded in UTC.
    pub fn now() -> Result<Self> {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::InvalidDate("system clock is set before 1970".to_owned()))?;
        Ok(Self {
            seconds: i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
            offset_minutes: 0,
        })
    }

    /// Parses Git's raw form: `[@]<unix seconds>[ <+|-HHMM>]`.
    ///
    /// ISO-8601 and other human formats are not supported.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().trim_start_matches('@').split_whitespace();
        let seconds: i64 = parts.next()?.parse().ok()?;
        if !(0..=MAX_SECONDS).contains(&seconds) {
            return None;
        }
        let offset_minutes = match parts.next() {
            Some(tz) => parse_offset(tz)?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            seconds,
            offset_minutes,
        })
    }
}

impl fmt::Display for Timestamp {
    /// The form stored inside commit objects: `1700000000 +0530`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.seconds, format_offset(self.offset_minutes))
    }
}

fn parse_offset(tz: &str) -> Option<i32> {
    let sign = match tz.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = &tz[1..]; // the first byte is ASCII, so this is a char boundary
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    if minutes >= 60 {
        return None;
    }
    Some(sign * (hours * 60 + minutes))
}

/// Formats an offset in minutes as `+HHMM` / `-HHMM`.
pub fn format_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.unsigned_abs();
    format!("{sign}{:02}{:02}", abs / 60, abs % 60)
}

/// Formats a date exactly like `git log`: `Tue Nov 14 22:13:20 2023 +0000`.
///
/// The wall-clock fields are shown in the timestamp's own offset, and the day
/// of the month is not zero-padded.
pub fn format_log_date(when: &Timestamp) -> String {
    let local = when
        .seconds
        .saturating_add(i64::from(when.offset_minutes) * 60);
    let days = local.div_euclid(SECONDS_PER_DAY);
    let secs = local.rem_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(days);

    // 1970-01-01 was a Thursday (index 4); rem_euclid keeps pre-1970 dates valid.
    let weekday = WEEKDAYS[(days + 4).rem_euclid(7) as usize];
    let month_name = MONTHS[(month - 1) as usize];
    format!(
        "{weekday} {month_name} {day} {:02}:{:02}:{:02} {year} {}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60,
        format_offset(when.offset_minutes)
    )
}

/// Converts days since 1970-01-01 to a (year, month, day) civil date.
///
/// This is Howard Hinnant's `civil_from_days` algorithm: it shifts the calendar
/// so years start in March, which puts the leap day at the end of the year.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(seconds: i64, offset_minutes: i32) -> Timestamp {
        Timestamp {
            seconds,
            offset_minutes,
        }
    }

    #[test]
    fn formats_a_known_timestamp() {
        assert_eq!(
            format_log_date(&ts(1_700_000_000, 0)),
            "Tue Nov 14 22:13:20 2023 +0000"
        );
    }

    #[test]
    fn applies_the_offset_to_the_wall_clock() {
        assert_eq!(
            format_log_date(&ts(1_700_000_000, 330)),
            "Wed Nov 15 03:43:20 2023 +0530"
        );
        assert_eq!(format_offset(-480), "-0800");
        assert_eq!(format_offset(330), "+0530");
    }

    #[test]
    fn day_of_month_is_not_padded() {
        assert_eq!(
            format_log_date(&ts(1_709_999_999, 0)),
            "Sat Mar 9 15:59:59 2024 +0000"
        );
    }

    #[test]
    fn handles_dates_before_the_epoch() {
        assert_eq!(
            format_log_date(&ts(-1, 0)),
            "Wed Dec 31 23:59:59 1969 +0000"
        );
    }

    #[test]
    fn parses_raw_git_dates() {
        assert_eq!(
            Timestamp::parse("1700000000 +0530"),
            Some(ts(1_700_000_000, 330))
        );
        assert_eq!(
            Timestamp::parse("@1700000000 -0800"),
            Some(ts(1_700_000_000, -480))
        );
        assert_eq!(Timestamp::parse("1700000000"), Some(ts(1_700_000_000, 0)));
    }

    #[test]
    fn rejects_malformed_dates() {
        for bad in [
            "",
            "abc",
            "1700000000 0530",
            "1700000000 +05",
            "1700000000 +0560",
            "1 +0000 extra",
            "-5 +0000",
        ] {
            assert_eq!(Timestamp::parse(bad), None, "accepted {bad:?}");
        }
    }
}
