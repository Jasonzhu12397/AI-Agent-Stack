//! Five-field UTC cron expressions used by workflow schedules.
//!
//! Supports `*`, numbers, ranges, lists and `/step` suffixes in every field.
//! Day-of-month and day-of-week follow the usual cron OR rule when both are
//! restricted. Expressions are evaluated in UTC; there is no local-time
//! conversion in this module.

use chrono::{DateTime, Datelike, Duration, Timelike, Utc};

#[derive(Debug, Clone)]
pub struct CronSchedule {
    minutes: Vec<u8>,
    hours: Vec<u8>,
    days: Vec<u8>,
    months: Vec<u8>,
    weekdays: Vec<u8>,
    day_wildcard: bool,
    weekday_wildcard: bool,
}

fn parse_item(item: &str, min: u8, max: u8, wrap_seven: bool) -> Result<Vec<u8>, String> {
    let (range, step) = match item.split_once('/') {
        Some((range, step)) => {
            let step = step
                .parse::<u8>()
                .map_err(|_| format!("invalid step in '{item}'"))?;
            if step == 0 {
                return Err(format!("step in '{item}' must be positive"));
            }
            (range, step)
        }
        None => (item, 1),
    };
    let (start, end) = if range == "*" {
        (min, max)
    } else if let Some((start, end)) = range.split_once('-') {
        let start = start
            .parse::<u8>()
            .map_err(|_| format!("invalid range in '{item}'"))?;
        let end = end
            .parse::<u8>()
            .map_err(|_| format!("invalid range in '{item}'"))?;
        (start, end)
    } else {
        let value = range
            .parse::<u8>()
            .map_err(|_| format!("invalid value in '{item}'"))?;
        (value, value)
    };
    if start < min || end > max || start > end {
        return Err(format!("'{item}' is outside {min}-{max}"));
    }
    let mut values = Vec::new();
    let mut value = start;
    while value <= end {
        values.push(if wrap_seven && value == 7 { 0 } else { value });
        value = match value.checked_add(step) {
            Some(next) => next,
            None => break,
        };
    }
    Ok(values)
}

fn parse_field(field: &str, min: u8, max: u8, wrap_seven: bool) -> Result<(Vec<u8>, bool), String> {
    if field.is_empty() {
        return Err("empty cron field".to_string());
    }
    let wildcard = field == "*";
    let mut values = Vec::new();
    for item in field.split(',') {
        values.extend(parse_item(item, min, max, wrap_seven)?);
    }
    values.sort_unstable();
    values.dedup();
    Ok((values, wildcard))
}

impl CronSchedule {
    pub fn parse(expression: &str) -> Result<Self, String> {
        let expression = expression.trim();
        if expression.is_empty() || expression.len() > 120 {
            return Err("cron must be 1-120 characters".to_string());
        }
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err("cron must have five fields: minute hour day month weekday".to_string());
        }
        let (minutes, _) = parse_field(fields[0], 0, 59, false)?;
        let (hours, _) = parse_field(fields[1], 0, 23, false)?;
        let (days, day_wildcard) = parse_field(fields[2], 1, 31, false)?;
        let (months, _) = parse_field(fields[3], 1, 12, false)?;
        let (weekdays, weekday_wildcard) = parse_field(fields[4], 0, 7, true)?;
        if [&minutes, &hours, &days, &months, &weekdays]
            .iter()
            .any(|values| values.is_empty())
        {
            return Err("cron field selects no values".to_string());
        }
        Ok(Self {
            minutes,
            hours,
            days,
            months,
            weekdays,
            day_wildcard,
            weekday_wildcard,
        })
    }

    fn matches(&self, at: DateTime<Utc>) -> bool {
        let minute = at.minute() as u8;
        let hour = at.hour() as u8;
        let day = at.day() as u8;
        let month = at.month() as u8;
        let weekday = at.weekday().num_days_from_sunday() as u8;
        let day_match = self.days.binary_search(&day).is_ok();
        let weekday_match = self.weekdays.binary_search(&weekday).is_ok();
        let calendar_match = if self.day_wildcard || self.weekday_wildcard {
            day_match && weekday_match
        } else {
            day_match || weekday_match
        };
        self.minutes.binary_search(&minute).is_ok()
            && self.hours.binary_search(&hour).is_ok()
            && self.months.binary_search(&month).is_ok()
            && calendar_match
    }

    /// First matching minute strictly after `from`, bounded to 366 days.
    pub fn next_after(&self, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut at = from.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
        for _ in 0..=527_040 {
            if self.matches(at) {
                return Some(at);
            }
            at += Duration::minutes(1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lists_ranges_and_steps() {
        assert!(CronSchedule::parse("*/15 9-17 * * 1-5").is_ok());
        assert!(CronSchedule::parse("0 0 1,15 * *").is_ok());
        assert!(CronSchedule::parse("0 0 * * 7").is_ok());
        assert!(CronSchedule::parse("60 * * * *").is_err());
        assert!(CronSchedule::parse("* * * *").is_err());
    }

    #[test]
    fn next_run_respects_weekdays_and_steps() {
        let cron = CronSchedule::parse("*/15 9-17 * * 1-5").unwrap();
        // 2026-12-04 is a Friday.
        let from = "2026-12-04T08:07:30Z".parse::<DateTime<Utc>>().unwrap();
        let next = cron.next_after(from).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-12-04T09:00:00+00:00");
        let weekend = "2026-12-04T18:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let next = cron.next_after(weekend).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-12-07T09:00:00+00:00");
    }

    #[test]
    fn day_of_month_and_weekday_use_the_or_rule() {
        let cron = CronSchedule::parse("0 0 1 * 1").unwrap();
        let from = "2026-12-02T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        // Next Monday is 2026-12-07, before the next first-of-month.
        assert_eq!(
            cron.next_after(from).unwrap().to_rfc3339(),
            "2026-12-07T00:00:00+00:00"
        );
    }
}
