//! Schedule expression parsing, IANA timezone evaluation (jiff), DST rules,
//! active hours and schedule forecasting.

use std::collections::BTreeSet;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Datelike, NaiveDateTime, SecondsFormat, Timelike, Utc};
use jiff::civil;
use jiff::tz::TimeZone;

use super::job::{ActiveHours, ScheduleSpec};
use super::{
    MIN_INTERVAL_SECONDS, DEFAULT_GRACE_SECONDS, DEFAULT_RECURRING_MAX_LATENESS_SECONDS,
};

/// Parse an RFC3339 timestamp into unix milliseconds.
pub fn parse_rfc3339_ms(input: &str) -> Result<i64> {
    let dt = DateTime::parse_from_rfc3339(input.trim())
        .with_context(|| format!("invalid RFC3339 timestamp '{input}'"))?;
    Ok(dt.timestamp_millis())
}

/// Format unix milliseconds as RFC3339 UTC with `Z`.
pub fn format_ms_rfc3339(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|| format!("{ms}"))
}

/// The system's IANA timezone name, when the platform can report one.
pub fn local_timezone_name() -> Option<String> {
    TimeZone::system().iana_name().map(str::to_string)
}

fn timezone_or_system(timezone: Option<&str>) -> Result<String> {
    if let Some(name) = timezone.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(name.to_string());
    }
    local_timezone_name().ok_or_else(|| {
        anyhow!(
            "timezone is required: pass --timezone <IANA name> (the system timezone has no IANA identifier)"
        )
    })
}

/// Timezone to store in a calendar schedule: explicit flag, else system IANA.
pub fn resolve_timezone_for_calendar(timezone: Option<&str>) -> Result<String> {
    let name = timezone_or_system(timezone)?;
    load_tz(&name)?;
    Ok(name)
}

pub fn load_tz(name: &str) -> Result<TimeZone> {
    if name.trim().is_empty() {
        bail!("timezone must be a non-empty IANA name");
    }
    TimeZone::get(name).map_err(|e| anyhow!("unknown IANA timezone '{name}': {e}"))
}

/// Parse `60s`, `5m`, `2h`, `7d` into seconds.
pub fn parse_duration_seconds(input: &str) -> Result<u64> {
    let s = input.trim();
    if s.is_empty() {
        bail!("duration must not be empty");
    }
    let (num_part, multiplier) = match s.chars().last() {
        Some('s' | 'S') => (s.get(..s.len().saturating_sub(1)).unwrap_or(""), 1u64),
        Some('m' | 'M') => (s.get(..s.len().saturating_sub(1)).unwrap_or(""), 60),
        Some('h' | 'H') => (s.get(..s.len().saturating_sub(1)).unwrap_or(""), 3600),
        Some('d' | 'D') => (s.get(..s.len().saturating_sub(1)).unwrap_or(""), 86400),
        Some(c) if c.is_ascii_digit() => (s, 1),
        Some(_) => bail!("invalid duration '{input}' (use e.g. 60s, 5m, 2h, 1d)"),
        None => bail!("duration must not be empty"),
    };
    let value: u64 = num_part
        .trim()
        .parse()
        .with_context(|| format!("invalid duration '{input}'"))?;
    if value == 0 {
        bail!("duration must be greater than zero");
    }
    value
        .checked_mul(multiplier)
        .ok_or_else(|| anyhow!("duration '{input}' overflows"))
}

/// Human duration for display.
pub fn format_duration_seconds(seconds: u64) -> String {
    if seconds >= 86400 && seconds % 86400 == 0 {
        format!("{}d", seconds / 86400)
    } else if seconds >= 3600 && seconds % 3600 == 0 {
        format!("{}h", seconds / 3600)
    } else if seconds >= 60 && seconds % 60 == 0 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

/// Parse `HH:MM` into minutes after midnight.
pub fn parse_hhmm(input: &str) -> Result<u16> {
    let s = input.trim();
    let (h, m) = s
        .split_once(':')
        .ok_or_else(|| anyhow!("invalid time '{input}' (expected HH:MM)"))?;
    if m.len() != 2 {
        bail!("invalid time '{input}' (expected HH:MM)");
    }
    let hour: u16 = h
        .parse()
        .with_context(|| format!("invalid hour in '{input}'"))?;
    let minute: u16 = m
        .parse()
        .with_context(|| format!("invalid minute in '{input}'"))?;
    if hour > 23 || minute > 59 {
        bail!("invalid time '{input}' (hour 00-23, minute 00-59)");
    }
    Ok(hour * 60 + minute)
}

fn format_hhmm(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Resolve a `--at` value: RFC3339 as-is, or `YYYY-MM-DD HH:MM[:SS]` in the
/// given/system IANA timezone, normalized to RFC3339 UTC.
pub fn resolve_at_rfc3339(input: &str, timezone: Option<&str>) -> Result<String> {
    let trimmed = input.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    let naive = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S"))
        .map_err(|e| {
            anyhow!(
                "invalid --at value '{input}': {e} (use RFC3339 with offset, or \"YYYY-MM-DD HH:MM\" with --timezone)"
            )
        })?;
    let tz_name = timezone_or_system(timezone)?;
    let tz = load_tz(&tz_name)?;
    let dt = civil::DateTime::new(
        naive.year() as i16,
        naive.month() as i8,
        naive.day() as i8,
        naive.hour() as i8,
        naive.minute() as i8,
        naive.second() as i8,
        0,
    )
    .map_err(|e| anyhow!("invalid local datetime: {e}"))?;
    let zoned = tz
        .to_ambiguous_zoned(dt)
        .compatible()
        .map_err(|e| anyhow!("cannot resolve local time in {tz_name}: {e}"))?;
    if zoned.datetime() != dt {
        bail!(
            "local time {trimmed} does not exist in {tz_name} (daylight-saving gap); pick another time"
        );
    }
    Ok(format_ms_rfc3339(zoned.timestamp().as_millisecond()))
}

/// Parse `--active-hours "09:00-18:00"` with a timezone (explicit or system).
pub fn parse_active_hours_arg(input: &str, timezone: Option<&str>) -> Result<ActiveHours> {
    let (start, end) = input
        .split_once('-')
        .ok_or_else(|| anyhow!("invalid --active-hours '{input}' (expected START-END, e.g. 09:00-18:00)"))?;
    let start_minutes = parse_hhmm(start.trim())?;
    let end_minutes = parse_hhmm(end.trim())?;
    if start_minutes == end_minutes {
        bail!("active hours start and end must differ (use an explicit range, e.g. 09:00-18:00)");
    }
    let tz = resolve_timezone_for_calendar(timezone)?;
    Ok(ActiveHours {
        start: format_hhmm(start_minutes),
        end: format_hhmm(end_minutes),
        timezone: tz,
    })
}

#[derive(Debug, Clone)]
struct CronSpec {
    minutes: BTreeSet<u8>,
    hours: BTreeSet<u8>,
    doms: BTreeSet<u8>,
    months: BTreeSet<u8>,
    dows: BTreeSet<u8>,
    dom_restricted: bool,
    dow_restricted: bool,
}

fn parse_cron_field(raw: &str, min: u8, max: u8, is_dow: bool) -> Result<(BTreeSet<u8>, bool)> {
    if raw.is_empty() {
        bail!("empty cron field");
    }
    let restricted = !raw.starts_with('*');
    let mut set = BTreeSet::new();
    for part in raw.split(',') {
        if part.is_empty() {
            bail!("empty list item in cron field '{raw}'");
        }
        let (range_part, step) = match part.split_once('/') {
            Some((range, step_str)) => {
                let step_val: u16 = step_str
                    .parse()
                    .with_context(|| format!("invalid cron step in '{part}'"))?;
                if step_val == 0 {
                    bail!("cron step must be > 0 in '{part}'");
                }
                (range, Some(step_val))
            }
            None => (part, None),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_cron_value(a, min, max)?;
            let end = parse_cron_value(b, min, max)?;
            if start > end {
                bail!("cron range start > end in '{part}'");
            }
            (start, end)
        } else {
            let value = parse_cron_value(range_part, min, max)?;
            (value, value)
        };
        let step = step.unwrap_or(1);
        let mut value = start as u16;
        let end_u = end as u16;
        while value <= end_u {
            let raw_v = u8::try_from(value).map_err(|_| anyhow!("cron value out of range"))?;
            let normalized = if is_dow && raw_v == 0 { 7 } else { raw_v };
            if normalized >= min && normalized <= max {
                set.insert(normalized);
            }
            value = value.saturating_add(step);
        }
    }
    if set.is_empty() {
        bail!("cron field '{raw}' matches nothing");
    }
    Ok((set, restricted))
}

fn parse_cron_value(raw: &str, min: u8, max: u8) -> Result<u8> {
    let value: u16 = raw
        .parse()
        .with_context(|| format!("invalid cron value '{raw}'"))?;
    if value > max as u16 || value < min as u16 {
        bail!("cron value {value} outside {min}..={max}");
    }
    Ok(value as u8)
}

fn parse_cron(expr: &str) -> Result<CronSpec> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        bail!("cron must have exactly 5 fields (minute hour day-of-month month day-of-week)");
    }
    let min_s = parts
        .first()
        .copied()
        .context("cron missing minute field")?;
    let hour_s = parts
        .get(1)
        .copied()
        .context("cron missing hour field")?;
    let dom_s = parts
        .get(2)
        .copied()
        .context("cron missing day-of-month field")?;
    let month_s = parts
        .get(3)
        .copied()
        .context("cron missing month field")?;
    let dow_s = parts
        .get(4)
        .copied()
        .context("cron missing day-of-week field")?;
    let (minutes, _) = parse_cron_field(min_s, 0, 59, false)?;
    let (hours, _) = parse_cron_field(hour_s, 0, 23, false)?;
    let (doms, dom_restricted) = parse_cron_field(dom_s, 1, 31, false)?;
    let (months, _) = parse_cron_field(month_s, 1, 12, false)?;
    let (dows, dow_restricted) = parse_cron_field(dow_s, 0, 7, true)?;
    Ok(CronSpec {
        minutes,
        hours,
        doms,
        months,
        dows,
        dom_restricted,
        dow_restricted,
    })
}

/// Whether the given civil date matches (DOM/DOW OR semantics).
fn cron_day_matches(
    spec: &CronSpec,
    month: i8,
    day: i8,
    dow_cron: u8,
    dom_restricted: bool,
    dow_restricted: bool,
) -> bool {
    let month_ok = u8::try_from(month).map(|m| spec.months.contains(&m)).unwrap_or(false);
    let day_ok = u8::try_from(day).map(|d| spec.doms.contains(&d)).unwrap_or(false);
    let dow_ok = spec.dows.contains(&dow_cron);
    let day_field = match (dom_restricted, dow_restricted) {
        (true, true) => day_ok || dow_ok,
        (true, false) => day_ok,
        (false, true) => dow_ok,
        (false, false) => true,
    };
    month_ok && day_field
}

fn chrono_dow_cron(year: i16, month: i8, day: i8) -> u8 {
    chrono::NaiveDate::from_ymd_opt(year as i32, month as u32, day as u32)
        .map(|d| d.weekday().num_days_from_monday() as u8 + 1)
        .unwrap_or(7)
}

fn next_cron_occurrence_ms(expr: &str, timezone: &str, after_ms: i64) -> Result<Option<i64>> {
    let spec = parse_cron(expr)?;
    let tz = load_tz(timezone)?;
    let after_ts = jiff::Timestamp::from_millisecond(after_ms)
        .map_err(|e| anyhow!("invalid timestamp: {e}"))?;
    let local_dt = tz.to_offset(after_ts).to_datetime(after_ts);
    let mut date = local_dt.date();
    for _day in 0..(366 * 8) {
        let year = date.year();
        let month = date.month();
        let day = date.day();
        let dow = chrono_dow_cron(year, month, day);
        if cron_day_matches(
            &spec,
            month,
            day,
            dow,
            spec.dom_restricted,
            spec.dow_restricted,
        ) {
            for hour in &spec.hours {
                for minute in &spec.minutes {
                    let Ok(dt) = civil::DateTime::new(
                        year,
                        month,
                        day,
                        *hour as i8,
                        *minute as i8,
                        0,
                        0,
                    ) else {
                        continue;
                    };
                    let Ok(zoned) = tz.to_ambiguous_zoned(dt).compatible() else {
                        continue;
                    };
                    // A nonexistent local time (spring-forward gap) resolves to a
                    // shifted instant; skip it instead of firing at the wrong wall time.
                    if zoned.datetime() != dt {
                        continue;
                    }
                    let ts_ms = zoned.timestamp().as_millisecond();
                    if ts_ms > after_ms {
                        return Ok(Some(ts_ms));
                    }
                }
            }
        }
        date = match date.tomorrow() {
            Ok(next) => next,
            Err(_) => return Ok(None),
        };
    }
    Ok(None)
}

/// Validate schedule schema constraints (no creation-time checks).
pub fn validate_schedule_schema(spec: &ScheduleSpec) -> Result<()> {
    match spec {
        ScheduleSpec::Once { at } => {
            parse_rfc3339_ms(at)?;
        }
        ScheduleSpec::Interval {
            every_seconds,
            anchor_at,
        } => {
            if *every_seconds < MIN_INTERVAL_SECONDS {
                bail!(
                    "interval every_seconds must be >= {MIN_INTERVAL_SECONDS} (got {every_seconds})"
                );
            }
            parse_rfc3339_ms(anchor_at)?;
        }
        ScheduleSpec::Calendar { cron, timezone } => {
            parse_cron(cron)?;
            load_tz(timezone)?;
        }
    }
    Ok(())
}

/// Schema + creation-time checks (future one-shot, future occurrence, active-hours reachability).
pub fn validate_schedule_for_create(
    spec: &ScheduleSpec,
    active_hours: Option<&ActiveHours>,
    now: i64,
) -> Result<()> {
    validate_schedule_schema(spec)?;
    match spec {
        ScheduleSpec::Once { at } => {
            let at_ms = parse_rfc3339_ms(at)?;
            if at_ms <= now {
                bail!("once.at must be in the future");
            }
        }
        ScheduleSpec::Interval { .. } => {}
        ScheduleSpec::Calendar { cron, timezone } => {
            let first = next_cron_occurrence_ms(cron, timezone, now)?;
            if first.is_none() {
                bail!("calendar expression has no future occurrence");
            }
            if let Some(ah) = active_hours {
                let mut cursor = now;
                let mut found_in_window = false;
                let mut found_any = false;
                for _ in 0..32 {
                    match next_cron_occurrence_ms(cron, timezone, cursor)? {
                        Some(ts) => {
                            found_any = true;
                            if active_hours_contains(ah, ts)? {
                                found_in_window = true;
                                break;
                            }
                            cursor = ts;
                        }
                        None => break,
                    }
                }
                if !found_any {
                    bail!("calendar expression has no future occurrence");
                }
                if !found_in_window {
                    bail!("calendar occurrences never fall within the requested active hours");
                }
            }
        }
    }
    Ok(())
}

/// Next occurrence strictly after `after_ms` (no active-hours adjustment).
pub fn next_occurrence_ms(spec: &ScheduleSpec, after_ms: i64) -> Result<Option<i64>> {
    match spec {
        ScheduleSpec::Once { at } => {
            let at_ms = parse_rfc3339_ms(at)?;
            Ok((at_ms > after_ms).then_some(at_ms))
        }
        ScheduleSpec::Interval {
            every_seconds,
            anchor_at,
        } => {
            if *every_seconds < MIN_INTERVAL_SECONDS {
                bail!(
                    "interval every_seconds must be >= {MIN_INTERVAL_SECONDS} (got {every_seconds})"
                );
            }
            let anchor_ms = parse_rfc3339_ms(anchor_at)?;
            if anchor_ms > after_ms {
                return Ok(Some(anchor_ms));
            }
            let step_ms = every_seconds
                .checked_mul(1000)
                .ok_or_else(|| anyhow!("interval step overflow"))?;
            let delta = after_ms.saturating_sub(anchor_ms);
            let steps = delta / step_ms + 1;
            let offset = steps
                .checked_mul(step_ms)
                .ok_or_else(|| anyhow!("interval overflow"))?;
            let next = anchor_ms
                .checked_add(offset)
                .ok_or_else(|| anyhow!("interval timestamp overflow"))?;
            Ok(Some(next))
        }
        ScheduleSpec::Calendar { cron, timezone } => {
            next_cron_occurrence_ms(cron, timezone, after_ms)
        }
    }
}

/// Validate active-hours schema and timezone.
pub fn validate_active_hours_schema(ah: &ActiveHours) -> Result<()> {
    let start = parse_hhmm(&ah.start)?;
    let end = parse_hhmm(&ah.end)?;
    if start == end {
        bail!("active_hours start and end must differ");
    }
    load_tz(&ah.timezone)?;
    Ok(())
}

/// Whether `ts_ms` falls inside the active-hours window (in the window's timezone).
pub fn active_hours_contains(ah: &ActiveHours, ts_ms: i64) -> Result<bool> {
    let start = parse_hhmm(&ah.start)?;
    let end = parse_hhmm(&ah.end)?;
    let tz = load_tz(&ah.timezone)?;
    let ts = jiff::Timestamp::from_millisecond(ts_ms)
        .map_err(|e| anyhow!("invalid timestamp: {e}"))?;
    let dt = tz.to_offset(ts).to_datetime(ts);
    let minute = dt.hour() as u16 * 60 + dt.minute() as u16;
    Ok(if start < end {
        minute >= start && minute < end
    } else {
        minute >= start || minute < end
    })
}

/// Shift an interval occurrence that falls outside active hours to the next
/// window start.
pub fn shift_into_active_hours(ah: &ActiveHours, ts_ms: i64) -> Result<i64> {
    if active_hours_contains(ah, ts_ms)? {
        return Ok(ts_ms);
    }
    let start = parse_hhmm(&ah.start)?;
    let tz = load_tz(&ah.timezone)?;
    let ts = jiff::Timestamp::from_millisecond(ts_ms)
        .map_err(|e| anyhow!("invalid timestamp: {e}"))?;
    let local_dt = tz.to_offset(ts).to_datetime(ts);
    let mut date = local_dt.date();
    let start_h = (start / 60) as i8;
    let start_m = (start % 60) as i8;
    for _ in 0..8 {
        let Ok(dt) = civil::DateTime::new(
            date.year(),
            date.month(),
            date.day(),
            start_h,
            start_m,
            0,
            0,
        ) else {
            date = date
                .tomorrow()
                .map_err(|e| anyhow!("date overflow: {e}"))?;
            continue;
        };
        if let Ok(zoned) = tz.to_ambiguous_zoned(dt).compatible() {
            let candidate = zoned.timestamp().as_millisecond();
            if candidate > ts_ms && active_hours_contains(ah, candidate)? {
                return Ok(candidate);
            }
        }
        date = date
            .tomorrow()
            .map_err(|e| anyhow!("date overflow: {e}"))?;
    }
    Ok(ts_ms)
}

/// Next occurrence after `after_ms`, with interval active-hours shifting.
pub fn next_after_with_active(
    spec: &ScheduleSpec,
    active: Option<&ActiveHours>,
    after_ms: i64,
) -> Result<Option<i64>> {
    let mut next = next_occurrence_ms(spec, after_ms)?;
    if let (Some(t), Some(ah)) = (next, active) {
        if matches!(spec, ScheduleSpec::Interval { .. }) && !active_hours_contains(ah, t)? {
            next = Some(shift_into_active_hours(ah, t)?);
        }
    }
    Ok(next)
}

/// How many theoretical occurrences fall in `[first_scheduled_at, now]` (for coalescing).
pub fn count_due_occurrences(
    spec: &ScheduleSpec,
    first_scheduled_at: i64,
    now_ms: i64,
) -> Result<i64> {
    if now_ms < first_scheduled_at {
        return Ok(0);
    }
    match spec {
        ScheduleSpec::Once { .. } => Ok(1),
        ScheduleSpec::Interval { every_seconds, .. } => {
            if *every_seconds <= 0 {
                return Ok(1);
            }
            let step_ms = every_seconds
                .checked_mul(1000)
                .ok_or_else(|| anyhow!("interval step overflow"))?;
            Ok((now_ms - first_scheduled_at) / step_ms + 1)
        }
        ScheduleSpec::Calendar { cron, timezone } => {
            let mut count = 0i64;
            let mut cursor = Some(first_scheduled_at);
            while let Some(ts) = cursor {
                if ts > now_ms {
                    break;
                }
                count += 1;
                if count >= 10_000 {
                    break;
                }
                cursor = next_cron_occurrence_ms(cron, timezone, ts)?;
            }
            Ok(count.max(1))
        }
    }
}

/// Next `n` occurrence timestamps for display (interval includes active-hours shift).
pub fn forecast_occurrences(
    spec: &ScheduleSpec,
    active: Option<&ActiveHours>,
    now_ms: i64,
    n: usize,
) -> Result<Vec<i64>> {
    let mut out = Vec::new();
    let mut cursor = now_ms;
    for _ in 0..n {
        match next_after_with_active(spec, active, cursor)? {
            Some(ts) => {
                out.push(ts);
                cursor = ts;
            }
            None => break,
        }
    }
    Ok(out)
}

/// One-line human description of a schedule.
pub fn describe_schedule(spec: &ScheduleSpec) -> String {
    match spec {
        ScheduleSpec::Once { at } => format!("once at {at}"),
        ScheduleSpec::Interval {
            every_seconds,
            anchor_at,
        } => format!(
            "every {} (anchor {anchor_at})",
            format_duration_seconds((*every_seconds).max(0) as u64)
        ),
        ScheduleSpec::Calendar { cron, timezone } => format!("cron \"{cron}\" ({timezone})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::job::{Misfire, MisfirePolicy};

    fn recurring_defaults() -> Misfire {
        Misfire {
            policy: MisfirePolicy::Latest,
            grace_seconds: DEFAULT_GRACE_SECONDS,
            max_lateness_seconds: DEFAULT_RECURRING_MAX_LATENESS_SECONDS,
        }
    }

    #[test]
    fn duration_and_hhmm_parsing() {
        assert_eq!(parse_duration_seconds("60s").unwrap(), 60);
        assert_eq!(parse_duration_seconds("5m").unwrap(), 300);
        assert_eq!(parse_duration_seconds("2h").unwrap(), 7200);
        assert_eq!(parse_duration_seconds("1d").unwrap(), 86400);
        assert!(parse_duration_seconds("0s").is_err());
        assert_eq!(parse_hhmm("19:00").unwrap(), 19 * 60);
        assert!(parse_hhmm("24:00").is_err());
        assert!(parse_hhmm("9:0").is_err());
        let _ = recurring_defaults();
    }

    #[test]
    fn weekdays_cron_next_occurrence_in_shanghai() {
        let spec = ScheduleSpec::Calendar {
            cron: "0 19 * * 1-5".into(),
            timezone: "Asia/Shanghai".into(),
        };
        // 2026-12-14 (Monday) 10:00Z = 18:00 Shanghai -> next 19:00 Shanghai = 11:00Z.
        let after = parse_rfc3339_ms("2026-12-14T10:00:00Z").unwrap();
        let expected = parse_rfc3339_ms("2026-12-14T11:00:00Z").unwrap();
        assert_eq!(next_occurrence_ms(&spec, after).unwrap(), Some(expected));
        // Friday 19:00 Shanghai passed -> next Monday 19:00 Shanghai.
        let fri_after = parse_rfc3339_ms("2026-12-18T11:00:00Z").unwrap();
        let mon_expected = parse_rfc3339_ms("2026-12-21T11:00:00Z").unwrap();
        assert_eq!(
            next_occurrence_ms(&spec, fri_after).unwrap(),
            Some(mon_expected)
        );
    }

    #[test]
    fn dst_gap_is_skipped_and_fold_takes_earlier_once() {
        // America/New_York springs forward 2024-03-10 02:00 -> 03:00.
        let gap_spec = ScheduleSpec::Calendar {
            cron: "30 2 * * *".into(),
            timezone: "America/New_York".into(),
        };
        let start = parse_rfc3339_ms("2024-03-10T05:00:00Z").unwrap(); // 00:00 EST
        let expected = parse_rfc3339_ms("2024-03-11T06:30:00Z").unwrap(); // 02:30 EDT next day
        assert_eq!(
            next_occurrence_ms(&gap_spec, start).unwrap(),
            Some(expected)
        );

        // Fall back 2024-11-03 01:00-02:00 repeats; pick the earlier (EDT) instant once.
        let fold_spec = ScheduleSpec::Calendar {
            cron: "30 1 * * *".into(),
            timezone: "America/New_York".into(),
        };
        let start = parse_rfc3339_ms("2024-11-03T04:00:00Z").unwrap(); // 00:00 EDT
        let earlier = parse_rfc3339_ms("2024-11-03T05:30:00Z").unwrap(); // 01:30 EDT
        assert_eq!(next_occurrence_ms(&fold_spec, start).unwrap(), Some(earlier));
        let next_day = parse_rfc3339_ms("2024-11-04T06:30:00Z").unwrap(); // 01:30 EST
        assert_eq!(
            next_occurrence_ms(&fold_spec, earlier).unwrap(),
            Some(next_day)
        );
    }

    #[test]
    fn interval_anchor_stays_absolute() {
        let spec = ScheduleSpec::Interval {
            every_seconds: 3600,
            anchor_at: "2026-12-14T00:00:00Z".into(),
        };
        let anchor = parse_rfc3339_ms("2026-12-14T00:00:00Z").unwrap();
        assert_eq!(
            next_occurrence_ms(&spec, anchor).unwrap(),
            Some(anchor + 3_600_000)
        );
        assert_eq!(
            next_occurrence_ms(&spec, anchor + 3_600_000).unwrap(),
            Some(anchor + 7_200_000)
        );
        let before = anchor - 1;
        assert_eq!(
            next_occurrence_ms(&spec, before).unwrap(),
            Some(anchor)
        );
    }

    #[test]
    fn active_hours_cross_midnight_and_shift() {
        let ah = ActiveHours {
            start: "22:00".into(),
            end: "06:00".into(),
            timezone: "Asia/Shanghai".into(),
        };
        let inside = parse_rfc3339_ms("2026-12-14T15:00:00Z").unwrap(); // 23:00 Shanghai
        let outside = parse_rfc3339_ms("2026-12-14T04:00:00Z").unwrap(); // 12:00 Shanghai
        assert!(active_hours_contains(&ah, inside).unwrap());
        assert!(!active_hours_contains(&ah, outside).unwrap());
        let shifted = shift_into_active_hours(&ah, outside).unwrap();
        // Should move to 22:00 Shanghai same day = 14:00Z.
        assert_eq!(shifted, parse_rfc3339_ms("2026-12-14T14:00:00Z").unwrap());
    }

    #[test]
    fn coalesce_count_for_interval() {
        let spec = ScheduleSpec::Interval {
            every_seconds: 3600,
            anchor_at: "2026-12-14T00:00:00Z".into(),
        };
        let anchor = parse_rfc3339_ms("2026-12-14T00:00:00Z").unwrap();
        let now = anchor + 3 * 3_600_000 - 1000;
        assert_eq!(count_due_occurrences(&spec, anchor, now).unwrap(), 3);
    }

    #[test]
    fn creation_checks_reject_past_once_and_bad_fields() {
        let now = parse_rfc3339_ms("2026-12-14T00:00:00Z").unwrap();
        let past = ScheduleSpec::Once {
            at: "2020-01-01T00:00:00Z".into(),
        };
        assert!(validate_schedule_for_create(&past, None, now).is_err());
        let too_fast = ScheduleSpec::Interval {
            every_seconds: 30,
            anchor_at: "2026-12-14T00:00:00Z".into(),
        };
        assert!(validate_schedule_for_create(&too_fast, None, now).is_err());
        let bad_tz = ScheduleSpec::Calendar {
            cron: "0 19 * * *".into(),
            timezone: "Not/AZone".into(),
        };
        assert!(validate_schedule_for_create(&bad_tz, None, now).is_err());
    }
}
