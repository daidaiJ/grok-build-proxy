use super::types::{SchedulerError, TaskSchedule};

const MINIMUM_INTERVAL_SECS: u64 = 60;

/// Parse a task schedule: an interval (`5m`, `2h`, `1d`) or a local wall-clock time
/// (`19:00` every day, `weekdays 19:00` Monday through Friday; `7pm` also works).
pub fn parse_schedule(s: &str) -> Result<TaskSchedule, SchedulerError> {
    if let Ok(seconds) = parse_interval(s) {
        return Ok(TaskSchedule::Interval { seconds });
    }
    if let Some((weekdays, hour, minute)) = parse_wall_clock(s) {
        return Ok(if weekdays {
            TaskSchedule::Weekdays { hour, minute }
        } else {
            TaskSchedule::Daily { hour, minute }
        });
    }
    Err(SchedulerError::InvalidInterval(format!(
        "invalid schedule {s:?}: use an interval (5m, 2h, 1d), a daily time (19:00), \
         or a weekday time (weekdays 19:00)"
    )))
}

/// Parse the wall-clock forms accepted by [`parse_schedule`]. Tokens may appear in any order,
/// so "every weekday at 7pm", "weekdays 19:00", and "19:00 weekdays" all mean the same thing.
fn parse_wall_clock(s: &str) -> Option<(bool, u8, u8)> {
    let mut weekdays = false;
    let mut time = None;
    for token in s.split_whitespace() {
        match token.to_ascii_lowercase().as_str() {
            "every" | "at" | "on" => {}
            "daily" | "day" | "everyday" => weekdays = false,
            "weekday" | "weekdays" | "workday" | "workdays" | "mon-fri"
            | "monday-friday" => weekdays = true,
            other => {
                if time.is_some() {
                    return None;
                }
                time = Some(parse_time_token(other)?);
            }
        }
    }
    let (hour, minute) = time?;
    Some((weekdays, hour, minute))
}

fn parse_time_token(token: &str) -> Option<(u8, u8)> {
    let lower = token.to_ascii_lowercase();
    let (body, meridiem) = if let Some(body) = lower.strip_suffix("am") {
        (body, Some(false))
    } else if let Some(body) = lower.strip_suffix("pm") {
        (body, Some(true))
    } else {
        (lower.as_str(), None)
    };
    let (hour_str, minute_str) = match body.split_once(':') {
        Some((hour, minute)) => (hour, minute),
        // "7pm" carries its own minute; a bare "7" is too ambiguous to accept.
        None if meridiem.is_some() => (body, "0"),
        None => return None,
    };
    if hour_str.is_empty() || minute_str.is_empty() {
        return None;
    }
    let mut hour: u8 = hour_str.parse().ok()?;
    let minute: u8 = minute_str.parse().ok()?;
    if minute > 59 {
        return None;
    }
    match meridiem {
        Some(true) if hour > 12 => return None,
        Some(true) if hour < 12 => hour += 12,
        Some(false) if hour > 12 => return None,
        Some(false) if hour == 12 => hour = 0,
        _ => {}
    }
    if hour > 23 {
        return None;
    }
    Some((hour, minute))
}

/// Human-readable schedule, shared by tool output, notifications, and the pager.
pub fn schedule_to_human(schedule: TaskSchedule) -> String {
    match schedule {
        TaskSchedule::Interval { seconds } => interval_to_human(seconds),
        TaskSchedule::Daily { hour, minute } => {
            format!("every day at {hour:02}:{minute:02}")
        }
        TaskSchedule::Weekdays { hour, minute } => {
            format!("every weekday at {hour:02}:{minute:02}")
        }
    }
}

/// Parse an interval string like "5m", "2h", "30s", "1d" into seconds.
/// Minimum interval is 60 seconds; values below are clamped.
pub fn parse_interval(s: &str) -> Result<u64, SchedulerError> {
    let s = s.trim();
    if s.is_empty() {
        return Err(SchedulerError::InvalidInterval(
            "interval cannot be empty".into(),
        ));
    }

    let (digits, suffix) = s.split_at(s.len() - 1);
    let value: u64 = digits.parse().map_err(|_| {
        SchedulerError::InvalidInterval(format!(
            "invalid interval format: {s:?} (expected e.g. 5m, 2h, 1d)"
        ))
    })?;

    if value == 0 {
        return Err(SchedulerError::InvalidInterval(
            "interval value must be greater than 0".into(),
        ));
    }

    let unit_secs: u64 = match suffix {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => {
            return Err(SchedulerError::InvalidInterval(format!(
                "invalid interval suffix: {suffix:?} (expected s, m, h, or d)"
            )));
        }
    };

    let secs = value
        .checked_mul(unit_secs)
        .ok_or_else(|| SchedulerError::InvalidInterval(format!("interval too large: {s:?}")))?;

    Ok(secs.max(MINIMUM_INTERVAL_SECS))
}

/// Convert seconds to a human-readable interval string.
/// e.g. 300 -> "every 5 minutes", 3600 -> "every 1 hour"
pub fn interval_to_human(secs: u64) -> String {
    if secs.is_multiple_of(86400) {
        let n = secs / 86400;
        if n == 1 {
            "every 1 day".into()
        } else {
            format!("every {n} days")
        }
    } else if secs.is_multiple_of(3600) {
        let n = secs / 3600;
        if n == 1 {
            "every 1 hour".into()
        } else {
            format!("every {n} hours")
        }
    } else if secs.is_multiple_of(60) {
        let n = secs / 60;
        if n == 1 {
            "every 1 minute".into()
        } else {
            format!("every {n} minutes")
        }
    } else if secs == 1 {
        "every 1 second".into()
    } else {
        format!("every {secs} seconds")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_schedule_keeps_interval_syntax() {
        assert_eq!(
            parse_schedule("5m").unwrap(),
            TaskSchedule::Interval { seconds: 300 }
        );
        assert_eq!(
            parse_schedule("30s").unwrap(),
            TaskSchedule::Interval { seconds: 60 },
            "intervals below the minimum are still clamped"
        );
    }

    #[test]
    fn parse_schedule_daily_wall_clock() {
        assert_eq!(
            parse_schedule("19:00").unwrap(),
            TaskSchedule::Daily {
                hour: 19,
                minute: 0
            }
        );
        assert_eq!(
            parse_schedule("9:30").unwrap(),
            TaskSchedule::Daily {
                hour: 9,
                minute: 30
            }
        );
        assert_eq!(
            parse_schedule("every day at 7pm").unwrap(),
            TaskSchedule::Daily {
                hour: 19,
                minute: 0
            }
        );
    }

    #[test]
    fn parse_schedule_weekday_wall_clock() {
        for input in [
            "weekdays 19:00",
            "workdays at 19:00",
            "mon-fri 19:00",
            "every weekday at 7pm",
            "19:00 weekdays",
        ] {
            assert_eq!(
                parse_schedule(input).unwrap(),
                TaskSchedule::Weekdays {
                    hour: 19,
                    minute: 0
                },
                "{input:?}"
            );
        }
    }

    #[test]
    fn parse_schedule_rejects_invalid_wall_clock() {
        for input in [
            "25:00",
            "19:60",
            "weekdays",
            "0 19 * * 1-5",
            "19:00 20:00",
            "13pm",
        ] {
            assert!(parse_schedule(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn schedule_to_human_covers_all_variants() {
        assert_eq!(
            schedule_to_human(TaskSchedule::Interval { seconds: 300 }),
            "every 5 minutes"
        );
        assert_eq!(
            schedule_to_human(TaskSchedule::Daily {
                hour: 19,
                minute: 0
            }),
            "every day at 19:00"
        );
        assert_eq!(
            schedule_to_human(TaskSchedule::Weekdays {
                hour: 9,
                minute: 5
            }),
            "every weekday at 09:05"
        );
    }

    #[test]
    fn parse_minutes() {
        assert_eq!(parse_interval("5m").unwrap(), 300);
        assert_eq!(parse_interval("10m").unwrap(), 600);
        assert_eq!(parse_interval("1m").unwrap(), 60);
    }

    #[test]
    fn parse_hours() {
        assert_eq!(parse_interval("2h").unwrap(), 7200);
        assert_eq!(parse_interval("1h").unwrap(), 3600);
    }

    #[test]
    fn parse_days() {
        assert_eq!(parse_interval("1d").unwrap(), 86400);
        assert_eq!(parse_interval("7d").unwrap(), 604800);
    }

    #[test]
    fn parse_seconds_clamped_to_minimum() {
        assert_eq!(parse_interval("30s").unwrap(), 60);
        assert_eq!(parse_interval("1s").unwrap(), 60);
        assert_eq!(parse_interval("60s").unwrap(), 60);
        assert_eq!(parse_interval("120s").unwrap(), 120);
    }

    #[test]
    fn parse_empty_returns_error() {
        assert!(parse_interval("").is_err());
    }

    #[test]
    fn parse_invalid_format_returns_error() {
        assert!(parse_interval("abc").is_err());
        assert!(parse_interval("5x").is_err());
        assert!(parse_interval("m").is_err());
    }

    #[test]
    fn parse_zero_returns_error() {
        assert!(parse_interval("0m").is_err());
        assert!(parse_interval("0s").is_err());
    }

    #[test]
    fn parse_overflow_returns_error() {
        // Digits parse as u64 but the unit multiplication overflows — must
        // surface an error rather than panicking (debug) or wrapping (release).
        assert!(parse_interval("1000000000000000000d").is_err());
        assert!(parse_interval(&format!("{}s", u64::MAX)).is_ok());
        assert!(parse_interval(&format!("{}d", u64::MAX)).is_err());
    }

    #[test]
    fn human_readable_minutes() {
        assert_eq!(interval_to_human(300), "every 5 minutes");
        assert_eq!(interval_to_human(60), "every 1 minute");
        assert_eq!(interval_to_human(600), "every 10 minutes");
    }

    #[test]
    fn human_readable_hours() {
        assert_eq!(interval_to_human(3600), "every 1 hour");
        assert_eq!(interval_to_human(7200), "every 2 hours");
    }

    #[test]
    fn human_readable_days() {
        assert_eq!(interval_to_human(86400), "every 1 day");
        assert_eq!(interval_to_human(172800), "every 2 days");
    }

    #[test]
    fn human_readable_seconds() {
        assert_eq!(interval_to_human(45), "every 45 seconds");
        assert_eq!(interval_to_human(1), "every 1 second");
    }

    #[test]
    fn parse_with_whitespace() {
        assert_eq!(parse_interval("  5m  ").unwrap(), 300);
    }
}
