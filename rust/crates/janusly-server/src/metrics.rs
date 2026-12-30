//! Process-wide counters and histograms behind `GET /metrics`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Utc;
use janusly_db::run_lifecycle::NewRunEventRow;
use sqlx::{Postgres, Transaction};

/// Sweep labels, a closed set that the alert rules name one by one.
pub const SWEEP_NAMES: [&str; 11] = [
    "retention",
    "schedule-sweep",
    "stalled-node-reaper",
    "subworkflow-terminal-reconciler",
    "auto-healing",
    "confidence-calibration",
    "memory-consent-purge",
    "run-summary-memory",
    "upstream-health",
    "replay-campaign-pump",
    "weekly-digest",
];

struct Family {
    name: &'static str,
    help: &'static str,
    labels: &'static [&'static str],
    /// Every value of the one label, when the set is closed. They start at zero,
    /// or `increase()` would miss the first event.
    known: &'static [&'static str],
    /// Upper bounds of a histogram; empty for a counter.
    buckets: Vec<f64>,
}

#[derive(Default, Clone)]
struct Series {
    count: u64,
    sum: f64,
    buckets: Vec<u64>,
}

type SeriesByLabels = BTreeMap<Vec<String>, Series>;

static STARTED_AT: LazyLock<f64> = LazyLock::new(|| Utc::now().timestamp_millis() as f64 / 1000.0);
static FAMILIES: LazyLock<Vec<Family>> = LazyLock::new(families);
static SERIES: LazyLock<Mutex<BTreeMap<&'static str, SeriesByLabels>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

const NODE_COMPLETIONS: &str = "janusly_node_completions_total";
const NODE_RETRIES: &str = "janusly_node_retries_total";
const RUNS_TERMINAL: &str = "janusly_runs_terminal_total";
const NODE_EXECUTION: &str = "janusly_node_execution_seconds";
const QUEUE_WAIT: &str = "janusly_queue_wait_seconds";
const HTTP_REQUESTS: &str = "janusly_http_requests_total";
const HTTP_DURATION: &str = "janusly_http_request_seconds";
const SWEEP_PASS: &str = "janusly_sweep_pass_seconds";

fn exponential(start: f64, factor: f64, count: i32) -> Vec<f64> {
    (0..count).map(|n| start * factor.powi(n)).collect()
}

fn families() -> Vec<Family> {
    let family = |name, help, labels, buckets| Family {
        name,
        help,
        labels,
        known: &[],
        buckets,
    };
    vec![
        Family {
            known: &["succeeded", "failed", "skipped", "cancelled"],
            ..family(
                NODE_COMPLETIONS,
                "Terminal node transitions by outcome.",
                &["outcome"],
                Vec::new(),
            )
        },
        family(
            NODE_RETRIES,
            "Retry requeues scheduled by the failure ladder.",
            &[],
            Vec::new(),
        ),
        Family {
            known: &["succeeded", "failed", "cancelled"],
            ..family(
                RUNS_TERMINAL,
                "Run-level terminal transitions by status.",
                &["status"],
                Vec::new(),
            )
        },
        family(
            NODE_EXECUTION,
            "Executor wall time per claimed node.",
            &["node_type"],
            exponential(0.001, 2.5, 12),
        ),
        family(
            QUEUE_WAIT,
            "Time a workflow node spent eligible but unclaimed.",
            &[],
            exponential(0.001, 3.0, 14),
        ),
        family(
            HTTP_REQUESTS,
            "HTTP requests served by the public listener, by route pattern and status.",
            &["pattern", "status"],
            Vec::new(),
        ),
        family(
            HTTP_DURATION,
            "HTTP request duration by route pattern; long-lived streams are excluded.",
            &["pattern"],
            vec![
                0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
            ],
        ),
        family(
            SWEEP_PASS,
            "Wall time of one completed background-loop pass.",
            &["sweep"],
            exponential(0.001, 3.0, 12),
        ),
    ]
}

fn series() -> MutexGuard<'static, BTreeMap<&'static str, SeriesByLabels>> {
    SERIES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Adds one event; `value` only matters for a histogram.
fn record(name: &'static str, labels: &[&str], value: f64) {
    let Some(family) = FAMILIES.iter().find(|family| family.name == name) else {
        return;
    };
    let labels: Vec<String> = labels.iter().map(|label| (*label).to_owned()).collect();
    let mut all = series();
    let entry = all.entry(name).or_default().entry(labels).or_default();
    entry.count += 1;
    entry.sum += value;
    entry.buckets.resize(family.buckets.len(), 0);
    for (count, bound) in entry.buckets.iter_mut().zip(&family.buckets) {
        *count += u64::from(value <= *bound);
    }
}

/// Commits a transaction and only then counts the transitions it made, so a
/// replayed or failed commit is never counted.
pub(crate) async fn commit_with_events(
    tx: Transaction<'_, Postgres>,
    events: &[NewRunEventRow],
) -> Result<(), sqlx::Error> {
    tx.commit().await?;
    for event in events {
        match event.event_type.split_once('.') {
            Some(("node", "retry")) => record(NODE_RETRIES, &[], 0.0),
            Some(("node", outcome @ ("succeeded" | "failed" | "skipped" | "cancelled"))) => {
                record(NODE_COMPLETIONS, &[outcome], 0.0);
            }
            Some(("run", status @ ("succeeded" | "failed" | "cancelled"))) => {
                record(RUNS_TERMINAL, &[status], 0.0);
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn observe_queue_wait(seconds: f64) {
    record(QUEUE_WAIT, &[], seconds);
}

pub(crate) fn observe_node_execution(node_type: &str, elapsed: Duration) {
    record(NODE_EXECUTION, &[node_type], elapsed.as_secs_f64());
}

pub(crate) fn observe_sweep_pass(sweep: &str, elapsed: Duration) {
    record(SWEEP_PASS, &[sweep], elapsed.as_secs_f64());
}

/// `pattern` is the registered route, never the path of the request.
pub(crate) fn observe_http_request(pattern: &str, status: u16, elapsed: Duration) {
    record(HTTP_REQUESTS, &[pattern, &status.to_string()], 0.0);
    if !pattern.contains("/stream") {
        record(HTTP_DURATION, &[pattern], elapsed.as_secs_f64());
    }
}

/// Fixes the process start time; the first scrape would otherwise set it.
pub fn mark_process_start() {
    LazyLock::force(&STARTED_AT);
}

pub(crate) fn prom_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn label_set(names: &[&str], values: &[String], le: Option<&str>) -> String {
    let mut pairs: Vec<String> = names
        .iter()
        .zip(values)
        .map(|(name, value)| format!("{name}=\"{}\"", prom_escape(value)))
        .collect();
    pairs.extend(le.map(|bound| format!("le=\"{bound}\"")));
    if pairs.is_empty() {
        String::new()
    } else {
        format!("{{{}}}", pairs.join(","))
    }
}

pub(crate) fn render(out: &mut String) {
    let _ = writeln!(
        out,
        "# HELP process_start_time_seconds Start time of the process since unix epoch in seconds.\n\
         # TYPE process_start_time_seconds gauge\n\
         process_start_time_seconds {}",
        *STARTED_AT
    );
    let all = series().clone();
    for family in FAMILIES.iter() {
        let mut rows = all.get(family.name).cloned().unwrap_or_default();
        let unlabeled = family.labels.is_empty().then(Vec::new);
        let known = family.known.iter().map(|value| vec![(*value).to_owned()]);
        for labels in unlabeled.into_iter().chain(known) {
            rows.entry(labels).or_insert_with(|| Series {
                buckets: vec![0; family.buckets.len()],
                ..Series::default()
            });
        }
        if rows.is_empty() {
            continue;
        }
        let histogram = !family.buckets.is_empty();
        let kind = if histogram { "histogram" } else { "counter" };
        let name = family.name;
        let _ = writeln!(out, "# HELP {name} {}\n# TYPE {name} {kind}", family.help);
        for (values, series) in &rows {
            let labels = label_set(family.labels, values, None);
            if !histogram {
                let _ = writeln!(out, "{name}{labels} {}", series.count);
                continue;
            }
            for (bound, count) in family.buckets.iter().zip(&series.buckets) {
                let labels = label_set(family.labels, values, Some(&bound.to_string()));
                let _ = writeln!(out, "{name}_bucket{labels} {count}");
            }
            let last = label_set(family.labels, values, Some("+Inf"));
            let _ = writeln!(
                out,
                "{name}_bucket{last} {count}\n{name}_sum{labels} {}\n{name}_count{labels} {count}",
                series.sum,
                count = series.count
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_label_set_starts_at_zero() {
        let mut out = String::new();
        render(&mut out);
        for line in [
            "janusly_node_completions_total{outcome=\"skipped\"} 0",
            "janusly_runs_terminal_total{status=\"cancelled\"} 0",
        ] {
            assert!(out.contains(line), "{line} is missing\n{out}");
        }
        assert!(!out.contains("janusly_http_requests_total{"));
    }
}
