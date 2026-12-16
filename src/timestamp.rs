use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike, Utc};

use crate::config::TimezoneMode;

/// Parse a timestamp string, trying multiple formats:
/// 1. RFC 3339 (e.g., "2026-02-20T10:00:00.000Z")
/// 2. Unix seconds (10-digit integer)
/// 3. Unix milliseconds (13-digit integer)
pub fn parse_timestamp(s: &str) -> Option<DateTime<Utc>> {
    // RFC 3339 (most common)
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.to_utc());
    }

    // Try as numeric timestamp
    if let Ok(n) = s.parse::<i64>() {
        return parse_timestamp_numeric(n);
    }

    None
}

/// Parse a numeric timestamp, auto-detecting seconds vs milliseconds.
pub fn parse_timestamp_numeric(n: i64) -> Option<DateTime<Utc>> {
    if n > 1_000_000_000_000 {
        // Milliseconds
        DateTime::from_timestamp_millis(n)
    } else if n > 1_000_000_000 {
        // Seconds
        DateTime::from_timestamp(n, 0)
    } else {
        None
    }
}

/// Parse a millisecond timestamp directly.
pub fn parse_timestamp_millis(ms: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms)
}

/// Parse a floating-point Unix timestamp, auto-detecting seconds vs milliseconds.
#[must_use]
pub fn parse_timestamp_f64(value: f64) -> Option<DateTime<Utc>> {
    if !value.is_finite() || value <= 1_000_000_000.0 {
        return None;
    }

    let seconds_total = if value > 1_000_000_000_000.0 {
        value / 1_000.0
    } else {
        value
    };

    let mut secs = seconds_total.trunc() as i64;
    let mut nanos = (seconds_total.fract() * 1_000_000_000.0).round() as u32;
    if nanos >= 1_000_000_000 {
        secs = secs.checked_add(1)?;
        nanos = 0;
    }

    DateTime::from_timestamp(secs, nanos)
}

// ── Period start-date helpers ─────────────────────────────────────────────

/// Convert a UTC instant into a calendar date under `tz`.
#[must_use]
pub fn date_for(ts: DateTime<Utc>, tz: TimezoneMode) -> NaiveDate {
    match tz {
        TimezoneMode::Utc => ts.date_naive(),
        TimezoneMode::Local => ts.with_timezone(&Local).date_naive(),
        TimezoneMode::Iana(iana) => ts.with_timezone(&iana).date_naive(),
    }
}

/// Convert a UTC instant into `(hour, minute)` in the given timezone.
#[must_use]
pub fn hour_minute_in(ts: DateTime<Utc>, tz: TimezoneMode) -> (u32, u32) {
    match tz {
        TimezoneMode::Utc => (ts.hour(), ts.minute()),
        TimezoneMode::Local => {
            let local = ts.with_timezone(&Local);
            (local.hour(), local.minute())
        }
        TimezoneMode::Iana(iana) => {
            let zoned = ts.with_timezone(&iana);
            (zoned.hour(), zoned.minute())
        }
    }
}

/// Format a UTC instant as `HH:MM` in the given timezone.
#[must_use]
pub fn format_hhmm_in(ts: DateTime<Utc>, tz: TimezoneMode) -> String {
    match tz {
        TimezoneMode::Utc => ts.format("%H:%M").to_string(),
        TimezoneMode::Local => ts.with_timezone(&Local).format("%H:%M").to_string(),
        TimezoneMode::Iana(iana) => ts.with_timezone(&iana).format("%H:%M").to_string(),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn resolve_midnight_with_resolver<F>(date: NaiveDate, mut resolve: F) -> DateTime<Utc>
where
    F: FnMut(chrono::NaiveDateTime) -> Option<DateTime<Utc>>,
{
    for hour in 0..=2 {
        if let Some(naive) = date.and_hms_opt(hour, 0, 0) {
            if let Some(dt) = resolve(naive) {
                return dt;
            }
        }
    }
    date.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc()
}

fn resolve_midnight<Tz: TimeZone>(tz: &Tz, date: NaiveDate) -> DateTime<Utc> {
    resolve_midnight_with_resolver(date, |naive| {
        tz.from_local_datetime(&naive)
            .earliest()
            .map(|dt| dt.to_utc())
    })
}

/// Return the start of `date` in the given timezone, as a UTC instant.
#[must_use]
pub fn day_start_utc(date: NaiveDate, tz: TimezoneMode) -> DateTime<Utc> {
    match tz {
        TimezoneMode::Utc => date.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc(),
        TimezoneMode::Local => resolve_midnight(&Local, date),
        TimezoneMode::Iana(iana) => resolve_midnight(&iana, date),
    }
}

/// Return the start of the calendar day containing `ts` under `tz`, as a UTC instant.
#[must_use]
pub fn start_of_day_in(ts: DateTime<Utc>, tz: TimezoneMode) -> DateTime<Utc> {
    day_start_utc(date_for(ts, tz), tz)
}

/// Return today's date in the given timezone.
#[must_use]
pub fn today_in(tz: TimezoneMode) -> NaiveDate {
    date_for(Utc::now(), tz)
}

/// Return the Monday of the current ISO week in the given timezone.
#[must_use]
pub fn start_of_week_in(tz: TimezoneMode) -> NaiveDate {
    let today = today_in(tz);
    today - chrono::Duration::days(i64::from(today.weekday().num_days_from_monday()))
}

/// Return the first day of the current month in the given timezone.
#[must_use]
pub fn start_of_month_in(tz: TimezoneMode) -> NaiveDate {
    let today = today_in(tz);
    NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today)
}

/// Return today's date (UTC).
#[must_use]
#[cfg_attr(not(test), allow(dead_code))]
pub fn start_of_today() -> NaiveDate {
    today_in(TimezoneMode::Utc)
}

/// Return the Monday of the current ISO week (UTC).
#[must_use]
#[allow(dead_code)]
pub fn start_of_week() -> NaiveDate {
    start_of_week_in(TimezoneMode::Utc)
}

/// Return the first day of the current month (UTC).
#[must_use]
#[allow(dead_code)]
pub fn start_of_month() -> NaiveDate {
    start_of_month_in(TimezoneMode::Utc)
}

/// Extract a session ID from a file path (stem without extension).
pub fn extract_session_id(path: &std::path::Path) -> Option<String> {
    path.file_stem()?.to_str().map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rfc3339() {
        let ts = parse_timestamp("2026-02-20T10:00:05.000Z");
        assert!(ts.is_some());
        assert!(ts.unwrap().to_rfc3339().starts_with("2026-02-20"));
    }

    #[test]
    fn test_unix_seconds() {
        let ts = parse_timestamp("1740052800");
        assert!(ts.is_some());
    }

    #[test]
    fn test_unix_millis() {
        let ts = parse_timestamp("1740052800000");
        assert!(ts.is_some());
    }

    #[test]
    fn test_invalid() {
        assert!(parse_timestamp("not-a-date").is_none());
        assert!(parse_timestamp("").is_none());
        assert!(parse_timestamp("123").is_none()); // Too small for Unix
    }

    #[test]
    fn test_numeric_detection() {
        // 10-digit = seconds
        let s = parse_timestamp_numeric(1740052800);
        assert!(s.is_some());

        // 13-digit = milliseconds
        let ms = parse_timestamp_numeric(1740052800000);
        assert!(ms.is_some());

        // Should produce same instant
        assert_eq!(s.unwrap(), ms.unwrap());
    }

    #[test]
    fn test_f64_timestamp_detection() {
        let secs = parse_timestamp_f64(1_774_803_402.027_99).unwrap();
        assert_eq!(secs.timestamp(), 1_774_803_402);
        assert!(secs.timestamp_subsec_nanos() > 27_000_000);

        let millis = parse_timestamp_f64(1_740_052_800_000.0).unwrap();
        assert_eq!(millis, parse_timestamp_numeric(1_740_052_800).unwrap());

        let rollover = parse_timestamp_f64(1_740_052_800.999_999_999_9).unwrap();
        assert_eq!(rollover.timestamp(), 1_740_052_801);
        assert_eq!(rollover.timestamp_subsec_nanos(), 0);

        assert!(parse_timestamp_f64(f64::NAN).is_none());
        assert!(parse_timestamp_f64(f64::INFINITY).is_none());
        assert!(parse_timestamp_f64(0.0).is_none());
        assert!(parse_timestamp_f64(-1.0).is_none());
    }

    #[test]
    fn test_date_for_utc_matches_naive_date() {
        let ts = DateTime::parse_from_rfc3339("2026-06-15T23:30:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            date_for(ts, TimezoneMode::Utc),
            NaiveDate::from_ymd_opt(2026, 6, 15).unwrap()
        );
        assert_eq!(hour_minute_in(ts, TimezoneMode::Utc), (23, 30));
        assert_eq!(format_hhmm_in(ts, TimezoneMode::Utc), "23:30");
        assert_eq!(
            start_of_day_in(ts, TimezoneMode::Utc),
            DateTime::parse_from_rfc3339("2026-06-15T00:00:00Z")
                .unwrap()
                .to_utc()
        );
    }

    #[test]
    fn iana_timezone_handles_midnight_boundary_and_dst_transitions() {
        let ny = TimezoneMode::Iana(chrono_tz::America::New_York);
        // 2026-06-15 03:30 UTC is 2026-06-14 23:30 EDT in New York
        let late_utc = DateTime::parse_from_rfc3339("2026-06-15T03:30:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            date_for(late_utc, ny),
            NaiveDate::from_ymd_opt(2026, 6, 14).unwrap()
        );
        assert_eq!(hour_minute_in(late_utc, ny), (23, 30));
        assert_eq!(format_hhmm_in(late_utc, ny), "23:30");

        // Sao Paulo 2018-11-04 sprang forward right at 00:00 -> 01:00 (-02:00)
        let sp = TimezoneMode::Iana(chrono_tz::America::Sao_Paulo);
        let dst_date = NaiveDate::from_ymd_opt(2018, 11, 4).unwrap();
        let start = day_start_utc(dst_date, sp);
        assert_eq!(
            start,
            DateTime::parse_from_rfc3339("2018-11-04T03:00:00Z")
                .unwrap()
                .to_utc()
        );

        // Fall-back day in New York (2026-11-01): still starts at EDT 04:00Z
        let fallback_date = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        assert_eq!(
            day_start_utc(fallback_date, ny),
            DateTime::parse_from_rfc3339("2026-11-01T04:00:00Z")
                .unwrap()
                .to_utc()
        );
    }
}
