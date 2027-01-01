use super::*;
use crate::services::trigger_schedule::compute::{resolve_wall_time, timezone};
use chrono::{DateTime, Datelike};

// The workspace service accepts five fields with lists, ranges and steps.
// A step on a single value runs from that value through the end of the field.
fn field(text: &str, min: u32, max: u32, names: &[&str]) -> Option<Vec<u32>> {
    let value = |s: &str| {
        if let Some(index) = names.iter().position(|name| name.eq_ignore_ascii_case(s)) {
            return Some(min + index as u32);
        }
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok().filter(|n| (min..=max).contains(n))
    };
    let mut selected = [false; 60];
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (
                range,
                Some(step.parse::<u32>().ok().filter(|n| (1..=max).contains(n))?),
            ),
            None => (part, None),
        };
        let (first, last) = match range.split_once('-') {
            _ if range == "*" => (min, max),
            Some((a, b)) => (value(a)?, value(b)?),
            None => {
                let start = value(range)?;
                (start, if step.is_some() { max } else { start })
            }
        };
        if first > last {
            return None;
        }
        for n in (first..=last).step_by(step.unwrap_or(1) as usize) {
            selected[n as usize] = true;
        }
    }
    Some((min..=max).filter(|&i| selected[i as usize]).collect())
}

pub(super) fn next_start(source: &Value, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let zone = timezone(source["time_zone"].as_str()?).ok()?;
    let cron = source["cron"].as_str()?;
    if cron.len() > 256 {
        return None;
    }
    let parts: Vec<_> = cron.split_ascii_whitespace().collect();
    let [minute, hour, day, month, weekday] = parts[..] else {
        return None;
    };
    let minutes = field(minute, 0, 59, &[])?;
    let hours = field(hour, 0, 23, &[])?;
    let days = field(day, 1, 31, &[])?;
    let months = field(
        month,
        1,
        12,
        &[
            "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
        ],
    )?;
    let weekdays = field(
        weekday,
        0,
        7,
        &["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"],
    )?;
    if minutes.windows(2).any(|pair| pair[1] - pair[0] < 5)
        || (minutes.first()? + 60 - minutes.last()? < 5
            && hours.iter().any(|h| hours.contains(&((h + 1) % 24))))
    {
        return None;
    }
    let either = !day.starts_with('*') && !weekday.starts_with('*');
    let mut date = now.with_timezone(&zone).date_naive();
    // Leap days can be eight years apart. Match the service's nine-year search.
    for _ in 0..366 * 9 {
        let dom = days.contains(&date.day());
        let weekday = date.weekday().num_days_from_sunday();
        let dow = weekdays.contains(&weekday) || (weekday == 0 && weekdays.contains(&7));
        let day_matches = if either { dom || dow } else { dom && dow };
        if months.contains(&date.month()) && day_matches {
            for &h in &hours {
                for &m in &minutes {
                    let at = resolve_wall_time(zone, date.and_hms_opt(h, m, 0)?).ok()?;
                    if at > now {
                        return Some(at);
                    }
                }
            }
        }
        date = date.succ_opt()?;
    }
    None
}
