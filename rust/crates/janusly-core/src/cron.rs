use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use serde::Serialize;

pub const MAX_HISTORY_DAYS: i64 = 90;
pub const MAX_FIRE_ROWS: usize = 5_000;
pub const NEXT_FIRES_COUNT: usize = 5;

#[derive(Debug, Clone)]
pub struct Schedule {
    minute: [bool; 60],
    hour: [bool; 24],
    day_of_month: [bool; 32],
    month: [bool; 13],
    day_of_week: [bool; 7],
    dom_restricted: bool,
    dow_restricted: bool,
}

#[derive(Debug, Clone)]
pub struct CronFire {
    pub at: DateTime<Utc>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HeatmapCell {
    pub day_of_week: i32,
    pub hour: i32,
    pub total: i32,
    pub succeeded: i32,
    pub failed: i32,
    pub in_progress: i32,
    pub anomaly: bool,
}

struct FieldSpec {
    name: &'static str,
    min: i32,
    max: i32,
}

const FIELD_SPECS: [FieldSpec; 5] = [
    FieldSpec {
        name: "minute",
        min: 0,
        max: 59,
    },
    FieldSpec {
        name: "hour",
        min: 0,
        max: 23,
    },
    FieldSpec {
        name: "day-of-month",
        min: 1,
        max: 31,
    },
    FieldSpec {
        name: "month",
        min: 1,
        max: 12,
    },
    FieldSpec {
        name: "day-of-week",
        min: 0,
        max: 6,
    },
];

pub fn parse(expression: &str) -> Result<Schedule, String> {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(
            "cron expression must have 5 fields (minute hour day month weekday)".to_owned(),
        );
    }

    let (minute_vals, _) = parse_field(fields[0], &FIELD_SPECS[0])?;
    let (hour_vals, _) = parse_field(fields[1], &FIELD_SPECS[1])?;
    let (dom_vals, dom_wild) = parse_field(fields[2], &FIELD_SPECS[2])?;
    let (month_vals, _) = parse_field(fields[3], &FIELD_SPECS[3])?;
    let (dow_vals, dow_wild) = parse_field(fields[4], &FIELD_SPECS[4])?;

    let mut minute = [false; 60];
    for v in minute_vals {
        minute[v as usize] = true;
    }
    let mut hour = [false; 24];
    for v in hour_vals {
        hour[v as usize] = true;
    }
    let mut day_of_month = [false; 32];
    for v in dom_vals {
        day_of_month[v as usize] = true;
    }
    let mut month = [false; 13];
    for v in month_vals {
        month[v as usize] = true;
    }
    let mut day_of_week = [false; 7];
    for v in dow_vals {
        day_of_week[v as usize] = true;
    }

    Ok(Schedule {
        minute,
        hour,
        day_of_month,
        month,
        day_of_week,
        dom_restricted: !dom_wild,
        dow_restricted: !dow_wild,
    })
}

fn parse_field(field: &str, spec: &FieldSpec) -> Result<(Vec<i32>, bool), String> {
    let mut values = Vec::new();
    let mut is_wildcard = true;

    for part in field.split(',') {
        let (range_part, step) = if let Some((before, after)) = part.split_once('/') {
            let parsed = after
                .parse::<i32>()
                .map_err(|_| format!("invalid cron step in {} field: {part:?}", spec.name))?;
            if parsed < 1 {
                return Err(format!(
                    "invalid cron step in {} field: {part:?}",
                    spec.name
                ));
            }
            (before, parsed)
        } else {
            (part, 1)
        };

        let (low, high) = if range_part == "*" {
            (spec.min, spec.max)
        } else if let Some((a_str, b_str)) = range_part.split_once('-') {
            let a = a_str
                .parse::<i32>()
                .map_err(|_| format!("invalid cron range in {} field: {part:?}", spec.name))?;
            let b = b_str
                .parse::<i32>()
                .map_err(|_| format!("invalid cron range in {} field: {part:?}", spec.name))?;
            if a > b {
                return Err(format!(
                    "invalid cron range in {} field: {part:?}",
                    spec.name
                ));
            }
            is_wildcard = false;
            (a, b)
        } else {
            let value = range_part
                .parse::<i32>()
                .map_err(|_| format!("invalid cron value in {} field: {part:?}", spec.name))?;
            is_wildcard = false;
            (value, value)
        };

        if step > 1 {
            is_wildcard = false;
        }
        if low < spec.min || high > spec.max {
            return Err(format!(
                "{} field out of range {}-{}: {part:?}",
                spec.name, spec.min, spec.max
            ));
        }

        let mut value = low;
        while value <= high {
            values.push(value);
            value += step;
        }
    }

    if values.is_empty() {
        return Err(format!("empty {} field", spec.name));
    }
    Ok((values, is_wildcard))
}

impl Schedule {
    fn matches_day(&self, t: DateTime<Utc>) -> bool {
        let dom_match = self.day_of_month[t.day() as usize];
        let dow_match = self.day_of_week[t.weekday().num_days_from_sunday() as usize];
        if self.dom_restricted && self.dow_restricted {
            dom_match || dow_match
        } else {
            dom_match && dow_match
        }
    }

    /// Returns the first UTC instant strictly after `after` matching this
    /// schedule, bounded to four years so impossible dates (e.g. Feb 30) fail.
    pub fn next(&self, after: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
        let base = Utc
            .with_ymd_and_hms(
                after.year(),
                after.month(),
                after.day(),
                after.hour(),
                after.minute(),
                0,
            )
            .single()
            .ok_or_else(|| "invalid UTC timestamp".to_owned())?;
        let mut t = base + Duration::minutes(1);
        let limit = add_years_utc(after, 4);

        while t < limit {
            if !self.month[t.month() as usize] {
                let (next_year, next_month) = if t.month() == 12 {
                    (t.year() + 1, 1)
                } else {
                    (t.year(), t.month() + 1)
                };
                t = Utc
                    .with_ymd_and_hms(next_year, next_month, 1, 0, 0, 0)
                    .single()
                    .ok_or_else(|| "cron date overflow".to_owned())?;
                continue;
            }
            if !self.matches_day(t) {
                t = Utc
                    .with_ymd_and_hms(t.year(), t.month(), t.day(), 0, 0, 0)
                    .single()
                    .ok_or_else(|| "cron date overflow".to_owned())?
                    + Duration::days(1);
                continue;
            }
            if !self.hour[t.hour() as usize] {
                t = Utc
                    .with_ymd_and_hms(t.year(), t.month(), t.day(), t.hour(), 0, 0)
                    .single()
                    .ok_or_else(|| "cron date overflow".to_owned())?
                    + Duration::hours(1);
                continue;
            }
            if !self.minute[t.minute() as usize] {
                t += Duration::minutes(1);
                continue;
            }
            return Ok(t);
        }

        Err("cron expression never fires within 4 years".to_owned())
    }
}

fn add_years_utc(dt: DateTime<Utc>, years: i32) -> DateTime<Utc> {
    let target_year = dt.year() + years;
    let time = dt.time();
    if let Some(naive) = chrono::NaiveDate::from_ymd_opt(target_year, dt.month(), dt.day()) {
        return Utc.from_utc_datetime(&naive.and_time(time));
    }
    // Mirrors Go's time.AddDate normalization (e.g. Feb 29 -> Mar 1 on non-leap year).
    let march_first =
        chrono::NaiveDate::from_ymd_opt(target_year, 3, 1).expect("valid March 1 date");
    Utc.from_utc_datetime(&march_first.and_time(time))
}

pub fn validate(expression: &str) -> Result<(), String> {
    let schedule = parse(expression)?;
    schedule.next(Utc::now()).map(|_| ())
}

pub fn next_fires(expression: &str, from: DateTime<Utc>, count: usize) -> Vec<DateTime<Utc>> {
    let Ok(schedule) = parse(expression) else {
        return Vec::new();
    };
    let count = if count == 0 || count > 20 {
        NEXT_FIRES_COUNT
    } else {
        count
    };
    let mut fires = Vec::with_capacity(count);
    let mut cursor = from;
    while fires.len() < count {
        match schedule.next(cursor) {
            Ok(next) => {
                fires.push(next);
                cursor = next;
            }
            Err(_) => break,
        }
    }
    fires
}

pub fn build_heatmap(fires: &[CronFire]) -> Vec<HeatmapCell> {
    let capped = if fires.len() > MAX_FIRE_ROWS {
        &fires[..MAX_FIRE_ROWS]
    } else {
        fires
    };

    let mut totals: BTreeMap<(i32, i32), HeatmapCell> = BTreeMap::new();
    let mut overall_finished = capped.len() as i32;
    let mut overall_failed = 0_i32;

    for fire in capped {
        let day = fire.at.weekday().num_days_from_sunday() as i32;
        let hour = fire.at.hour() as i32;
        let cell = totals.entry((day, hour)).or_insert(HeatmapCell {
            day_of_week: day,
            hour,
            total: 0,
            succeeded: 0,
            failed: 0,
            in_progress: 0,
            anomaly: false,
        });
        cell.total += 1;
        match fire.status.as_str() {
            "succeeded" => cell.succeeded += 1,
            "failed" => {
                cell.failed += 1;
                overall_failed += 1;
            }
            "created" | "running" | "waiting" => {
                cell.in_progress += 1;
                overall_finished -= 1;
            }
            _ => {}
        }
    }

    let overall_rate = if overall_finished > 0 {
        f64::from(overall_failed) / f64::from(overall_finished)
    } else {
        0.0
    };

    totals
        .into_values()
        .map(|mut cell| {
            cell.anomaly =
                is_anomalous_cell(cell.total - cell.in_progress, cell.failed, overall_rate);
            cell
        })
        .collect()
}

fn is_anomalous_cell(finished: i32, failed: i32, overall_rate: f64) -> bool {
    if finished < 3 || failed == 0 {
        return false;
    }
    let rate = f64::from(failed) / f64::from(finished);
    rate >= 0.5 && rate >= overall_rate * 2.0 && rate - overall_rate >= 0.25
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_next_fires_and_impossible_date() {
        let from = Utc.with_ymd_and_hms(2026, 5, 1, 8, 30, 15).unwrap();
        let fires = next_fires("0 9 * * *", from, 3);
        assert_eq!(fires.len(), 3);
        assert_eq!(fires[0], Utc.with_ymd_and_hms(2026, 5, 1, 9, 0, 0).unwrap());
        assert_eq!(fires[1], Utc.with_ymd_and_hms(2026, 5, 2, 9, 0, 0).unwrap());
        assert_eq!(fires[2], Utc.with_ymd_and_hms(2026, 5, 3, 9, 0, 0).unwrap());

        assert!(next_fires("0 0 30 2 *", from, 3).is_empty());
        assert!(parse("nope").is_err());
    }

    #[test]
    fn cron_dom_and_dow_combine_with_or_when_both_restricted() {
        let from = Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap();
        // 2026-05-01 is Friday (5). Day 15 OR Sunday (0): first match is Sunday 2026-05-03.
        let schedule = parse("0 12 15 * 0").unwrap();
        let first = schedule.next(from).unwrap();
        assert_eq!(first, Utc.with_ymd_and_hms(2026, 5, 3, 12, 0, 0).unwrap());
    }

    #[test]
    fn heatmap_flags_concentrated_failure_cell() {
        let mut fires = Vec::new();
        // 10 succeeded fires on Monday 10:00 UTC.
        let mon = Utc.with_ymd_and_hms(2026, 5, 4, 10, 0, 0).unwrap();
        for _ in 0..10 {
            fires.push(CronFire {
                at: mon,
                status: "succeeded".to_owned(),
            });
        }
        // 3 failed fires on Tuesday 14:00 UTC (100% failure vs 3/13 overall ~23%).
        let tue = Utc.with_ymd_and_hms(2026, 5, 5, 14, 0, 0).unwrap();
        for _ in 0..3 {
            fires.push(CronFire {
                at: tue,
                status: "failed".to_owned(),
            });
        }
        let cells = build_heatmap(&fires);
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0].day_of_week, 1);
        assert!(!cells[0].anomaly);
        assert_eq!(cells[1].day_of_week, 2);
        assert!(cells[1].anomaly);
    }
}
