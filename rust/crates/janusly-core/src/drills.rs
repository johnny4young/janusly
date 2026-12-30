use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::orgconfig::json_number;
use crate::wire::format_millis_utc;

pub const RECOVERY_DRILL_REPLAY_CHAIN_LIMIT: i32 = 100;
pub const RECOVERY_VALIDATION_SAMPLE_LIMIT: usize = 100;
pub const RECURRENCE_WINDOW_DAYS: i64 = 7;

#[derive(Debug, Clone)]
pub struct DrillOutcomeFacts {
    pub root_created_at: Option<DateTime<Utc>>,
    pub root_status: String,
    pub latest_dead_letter_id: String,
    pub latest_status: String,
    pub attempt_count: i32,
    pub chain_capped: bool,
    pub replay_started_at: Option<DateTime<Utc>>,
    pub recovered_at: Option<DateTime<Utc>>,
    pub accepted_item_at: Option<DateTime<Utc>>,
    pub accepted_audit_at: Option<DateTime<Utc>>,
    pub recurred_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DrillRecurrence {
    pub status: &'static str,
    pub window_ends_at: Option<String>,
    pub recurred_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DrillOutcome {
    pub status: &'static str,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub elapsed_ms: Option<i64>,
    pub evidence: Option<&'static str>,
    pub attempt_count: i32,
    pub latest_dead_letter_id: String,
    pub chain_capped: bool,
    pub recurrence: DrillRecurrence,
}

fn earliest(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (left, right) {
        (None, r) => r,
        (l, None) => l,
        (Some(l), Some(r)) => Some(if l <= r { l } else { r }),
    }
}

pub fn build_recovery_drill_outcome(facts: &DrillOutcomeFacts, now: DateTime<Utc>) -> DrillOutcome {
    let accepted_at = earliest(facts.accepted_item_at, facts.accepted_audit_at);
    let recovered = facts.recovered_at.is_some();
    let accepted = !recovered
        && (facts.accepted_item_at.is_some()
            || (facts.accepted_audit_at.is_some() && facts.latest_status != "open")
            || facts.latest_status == "resolved");

    let completed_at = if facts.chain_capped {
        None
    } else if recovered {
        facts.recovered_at
    } else if accepted {
        accepted_at
    } else {
        None
    };

    let status = if facts.chain_capped {
        "measurement_incomplete"
    } else if recovered {
        "recovered"
    } else if accepted {
        "accepted_loss"
    } else if facts.latest_status == "open" {
        "awaiting_action"
    } else if facts.replay_started_at.is_some() {
        "replay_in_progress"
    } else {
        "awaiting_action"
    };

    let recurrence = if let Some(rec_at) = facts.recovered_at
        && !facts.chain_capped
    {
        let window_end = rec_at + Duration::days(RECURRENCE_WINDOW_DAYS);
        let window_iso = Some(format_millis_utc(window_end));
        if let Some(recurred_at) = facts.recurred_at {
            DrillRecurrence {
                status: "recurred",
                window_ends_at: window_iso,
                recurred_at: Some(format_millis_utc(recurred_at)),
            }
        } else if now >= window_end {
            DrillRecurrence {
                status: "clear",
                window_ends_at: window_iso,
                recurred_at: None,
            }
        } else {
            DrillRecurrence {
                status: "monitoring",
                window_ends_at: window_iso,
                recurred_at: None,
            }
        }
    } else {
        DrillRecurrence {
            status: "not_applicable",
            window_ends_at: None,
            recurred_at: None,
        }
    };

    let elapsed_ms = match (facts.root_created_at, completed_at) {
        (Some(start), Some(end)) => Some((end - start).num_milliseconds().max(0)),
        _ => None,
    };

    let evidence = if facts.chain_capped {
        None
    } else if recovered {
        Some("terminal_impact")
    } else if accepted {
        Some("explicit_resolution")
    } else {
        None
    };

    let attempt_count = facts
        .attempt_count
        .clamp(1, RECOVERY_DRILL_REPLAY_CHAIN_LIMIT);
    DrillOutcome {
        status,
        started_at: facts.root_created_at.map(format_millis_utc),
        completed_at: completed_at.map(format_millis_utc),
        elapsed_ms,
        evidence,
        attempt_count,
        latest_dead_letter_id: facts.latest_dead_letter_id.clone(),
        chain_capped: facts.chain_capped,
        recurrence,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryValidationSample {
    pub run_id: String,
    pub run_created_at: String,
    pub pack_id: String,
    pub fixture_id: String,
    pub failure_mode: String,
    pub recovery_path: String,
    pub resolution_mode: &'static str,
    pub outcome: Option<DrillOutcome>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryValidationBreakdown {
    pub key: String,
    pub total: usize,
    pub completed: usize,
    pub recovered: usize,
    pub accepted_loss: usize,
    pub recovery_rate_percent: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryValidationTotals {
    pub drills: usize,
    pub completed: usize,
    pub recovered: usize,
    pub accepted_loss: usize,
    pub awaiting_action: usize,
    pub replay_in_progress: usize,
    pub measurement_incomplete: usize,
    pub missing_evidence: usize,
    pub completion_rate_percent: Option<Value>,
    pub recovery_rate_percent: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryValidationResolution {
    pub operator: usize,
    pub automated: usize,
    pub unknown: usize,
    pub operator_intervention_rate_percent: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryValidationTiming {
    pub median_elapsed_ms: Option<i64>,
    pub p90_elapsed_ms: Option<i64>,
    pub average_elapsed_ms: Option<i64>,
    pub p95_elapsed_ms: Option<i64>,
    pub sample_size: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryValidationReport {
    pub generated_at: String,
    pub window_days: i32,
    pub sample_limit: usize,
    pub sample_capped: bool,
    pub totals: RecoveryValidationTotals,
    pub resolution: RecoveryValidationResolution,
    pub timing: RecoveryValidationTiming,
    pub by_failure_mode: Vec<RecoveryValidationBreakdown>,
    pub by_recovery_path: Vec<RecoveryValidationBreakdown>,
    pub samples: Vec<RecoveryValidationSample>,
}

fn rounded_percent(numerator: usize, denominator: usize) -> Option<Value> {
    if denominator == 0 {
        return None;
    }
    let val = ((numerator as f64) / (denominator as f64) * 1000.0).round() / 10.0;
    Some(json_number(val))
}

fn percentile_i64(sorted: &[i64], pct: f64) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = (((sorted.len() as f64) * pct).ceil() as isize - 1).max(0) as usize;
    sorted.get(idx).copied()
}

fn median_i64(sorted: &[i64]) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((((sorted[mid - 1] + sorted[mid]) as f64) / 2.0).round() as i64)
    }
}

fn build_breakdown(
    samples: &[RecoveryValidationSample],
    key_fn: impl Fn(&RecoveryValidationSample) -> &str,
) -> Vec<RecoveryValidationBreakdown> {
    let mut groups: HashMap<String, (usize, usize, usize, usize)> = HashMap::new();
    for sample in samples {
        let key = key_fn(sample).to_owned();
        let entry = groups.entry(key).or_insert((0, 0, 0, 0));
        entry.0 += 1;
        if let Some(ref outcome) = sample.outcome {
            match outcome.status {
                "recovered" => {
                    entry.1 += 1;
                    entry.2 += 1;
                }
                "accepted_loss" => {
                    entry.1 += 1;
                    entry.3 += 1;
                }
                _ => {}
            }
        }
    }
    let mut result: Vec<RecoveryValidationBreakdown> = groups
        .into_iter()
        .map(
            |(key, (total, completed, recovered, accepted_loss))| RecoveryValidationBreakdown {
                key,
                total,
                completed,
                recovered,
                accepted_loss,
                recovery_rate_percent: rounded_percent(recovered, completed),
            },
        )
        .collect();
    result.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.key.cmp(&b.key)));
    result
}

pub fn build_recovery_validation_report(
    samples: Vec<RecoveryValidationSample>,
    requested_window_days: i32,
    generated_at: DateTime<Utc>,
    sample_capped: bool,
) -> RecoveryValidationReport {
    let window_days = requested_window_days.clamp(1, 90);
    let extra = samples.len() > RECOVERY_VALIDATION_SAMPLE_LIMIT;
    let bounded: Vec<RecoveryValidationSample> = samples
        .into_iter()
        .take(RECOVERY_VALIDATION_SAMPLE_LIMIT)
        .collect();

    let mut recovered = 0_usize;
    let mut accepted_loss = 0_usize;
    let mut awaiting_action = 0_usize;
    let mut replay_in_progress = 0_usize;
    let mut measurement_incomplete = 0_usize;
    let mut missing_evidence = 0_usize;
    let mut operator = 0_usize;
    let mut automated = 0_usize;
    let mut unknown = 0_usize;
    let mut elapsed: Vec<i64> = Vec::new();

    for sample in &bounded {
        let Some(ref outcome) = sample.outcome else {
            missing_evidence += 1;
            continue;
        };
        match outcome.status {
            "recovered" => recovered += 1,
            "accepted_loss" => accepted_loss += 1,
            "awaiting_action" => awaiting_action += 1,
            "replay_in_progress" => replay_in_progress += 1,
            _ => measurement_incomplete += 1,
        }
        if outcome.status == "recovered" || outcome.status == "accepted_loss" {
            match sample.resolution_mode {
                "operator" => operator += 1,
                "automated" => automated += 1,
                _ => unknown += 1,
            }
        }
        if outcome.status == "recovered"
            && let Some(ms) = outcome.elapsed_ms
        {
            elapsed.push(ms.max(0));
        }
    }

    let drills = bounded.len();
    let completed = recovered + accepted_loss;
    elapsed.sort_unstable();
    let average = if elapsed.is_empty() {
        None
    } else {
        let sum: i64 = elapsed.iter().sum();
        Some(((sum as f64) / (elapsed.len() as f64)).round() as i64)
    };

    let by_failure_mode = build_breakdown(&bounded, |s| &s.failure_mode);
    let by_recovery_path = build_breakdown(&bounded, |s| &s.recovery_path);

    RecoveryValidationReport {
        generated_at: format_millis_utc(generated_at),
        window_days,
        sample_limit: RECOVERY_VALIDATION_SAMPLE_LIMIT,
        sample_capped: sample_capped || extra,
        totals: RecoveryValidationTotals {
            drills,
            completed,
            recovered,
            accepted_loss,
            awaiting_action,
            replay_in_progress,
            measurement_incomplete,
            missing_evidence,
            completion_rate_percent: rounded_percent(completed, drills),
            recovery_rate_percent: rounded_percent(recovered, completed),
        },
        resolution: RecoveryValidationResolution {
            operator,
            automated,
            unknown,
            operator_intervention_rate_percent: rounded_percent(operator, operator + automated),
        },
        timing: RecoveryValidationTiming {
            median_elapsed_ms: median_i64(&elapsed),
            p90_elapsed_ms: percentile_i64(&elapsed, 0.9),
            average_elapsed_ms: average,
            p95_elapsed_ms: percentile_i64(&elapsed, 0.95),
            sample_size: elapsed.len(),
        },
        by_failure_mode,
        by_recovery_path,
        samples: bounded,
    }
}

pub fn validation_resolution_mode(actor: Option<&str>) -> &'static str {
    let Some(a) = actor.filter(|s| !s.is_empty()) else {
        return "unknown";
    };
    if a == "system" || a.starts_with("system:") {
        "automated"
    } else {
        "operator"
    }
}

pub fn replay_item_failure_code(message: &str) -> &'static str {
    match message {
        "for_each replay requires confirming both changed loop inputs and retrying items with unknown write outcomes"
        | "for_each replay requires confirming retry of items with unknown write outcomes"
        | "for_each replay requires confirming changed loop inputs over previously succeeded items" => {
            "loop_confirmation_required"
        }
        "this step already ran in a related rerun; open the latest run instead of replaying it" => {
            "rerun_exists"
        }
        "cannot replay a step whose parent workflow run was cancelled" => "parent_cancelled",
        "dead letter replay already claimed" => "already_claimed",
        "dead letter not found" => "not_found",
        _ => "replay_failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn drill_outcome_precedence_and_recurrence_window() {
        let start = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
        let rec = Utc.with_ymd_and_hms(2026, 6, 1, 10, 2, 0).unwrap();
        let now_monitoring = Utc.with_ymd_and_hms(2026, 6, 3, 10, 0, 0).unwrap();

        let out = build_recovery_drill_outcome(
            &DrillOutcomeFacts {
                root_created_at: Some(start),
                root_status: "replayed".into(),
                latest_dead_letter_id: "dl-1".into(),
                latest_status: "replayed".into(),
                attempt_count: 1,
                chain_capped: false,
                replay_started_at: Some(start),
                recovered_at: Some(rec),
                accepted_item_at: None,
                accepted_audit_at: None,
                recurred_at: None,
            },
            now_monitoring,
        );
        assert_eq!(out.status, "recovered");
        assert_eq!(out.elapsed_ms, Some(120_000));
        assert_eq!(out.evidence, Some("terminal_impact"));
        assert_eq!(out.recurrence.status, "monitoring");
    }

    #[test]
    fn validation_report_empty_shapes() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let report = build_recovery_validation_report(vec![], 30, now, false);
        assert_eq!(report.totals.drills, 0);
        assert!(report.totals.completion_rate_percent.is_none());
        assert!(report.samples.is_empty());
    }
}
