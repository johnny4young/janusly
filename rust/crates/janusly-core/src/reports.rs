use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::drills::{RecoveryValidationBreakdown, RecoveryValidationReport};
use crate::evidence::format_canonical_value;
use crate::orgconfig::scrub_secret_shapes;
use crate::signature::{self, FailureCluster, SignatureContext};
use crate::wire::format_rfc3339_nano;

pub const RUN_EXPLAIN_TIMELINE_CAP: usize = 50;
pub const MAX_BRIEF_ACTIONS: usize = 3;
pub const MAX_BRIEF_SOURCE_ROWS: i32 = 100;

/* ----------------------------- run explain ----------------------------- */

#[derive(Debug, Clone)]
pub struct RunExplainRun {
    pub id: String,
    pub status: String,
    pub workflow_version_id: String,
    pub parent_run_id: String,
    pub replay_mode: String,
    pub validation_evidence_level: String,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct RunExplainNode {
    pub node_id: String,
    pub status: String,
    pub attempts: i32,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub node_type: String,
    pub error_json: Option<String>,
    pub safe_error_json: Option<String>,
    pub safe_signature: String,
}

#[derive(Debug, Clone)]
pub struct RunExplainEvent {
    pub node_id: String,
    pub event_type: String,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct RunExplainAudit {
    pub created_at: Option<DateTime<Utc>>,
    pub metadata: Option<String>,
}

fn safe_text(value: &str, max_len: usize) -> String {
    let scrubbed = scrub_secret_shapes(value);
    if scrubbed.len() <= max_len {
        return scrubbed;
    }
    // Match Go's byte slice [:maxLen] safely on UTF-8 boundary.
    let mut end = max_len;
    while end > 0 && !scrubbed.is_char_boundary(end) {
        end -= 1;
    }
    scrubbed[..end].to_owned()
}

fn next_action_for_owner(owner: &str) -> Option<&'static str> {
    match owner {
        "ops" => Some(
            "Set the missing secret or credential in the environment, then replay the run from the Recovery Queue.",
        ),
        "workflow_author" => Some(
            "Review the failing node's config and the suggested patch (if any), apply a fix in AI Studio, then replay.",
        ),
        "platform" => Some(
            "File a platform incident — the failure is in shared infrastructure (LLM provider, ingress, runtime).",
        ),
        _ => None,
    }
}

fn nil_if_empty(value: &str) -> Value {
    if value.is_empty() {
        Value::Null
    } else {
        Value::String(value.to_owned())
    }
}

fn markdown_escape(value: &str) -> String {
    value.replace('`', "\\`")
}

pub fn build_run_explain_report(
    run: &RunExplainRun,
    nodes: &[RunExplainNode],
    events: &[RunExplainEvent],
    audit: Option<&RunExplainAudit>,
    now: DateTime<Utc>,
) -> (Value, String) {
    let is_failure = run.status == "failed";

    let mut failed: Option<&RunExplainNode> = None;
    let mut failed_stamp = String::new();
    for node in nodes {
        if node.status != "failed" {
            continue;
        }
        let stamp = if let Some(f) = node.finished_at {
            format_rfc3339_nano(f)
        } else if let Some(s) = node.started_at {
            format_rfc3339_nano(s)
        } else {
            String::new()
        };
        if failed.is_none() || stamp > failed_stamp {
            failed = Some(node);
            failed_stamp = stamp;
        }
    }

    let mut root_cause_owner: Option<&'static str> = None;
    let root_cause: Value = if let Some(f) = failed
        && let Some(err_raw) = f.error_json.as_deref()
        && !err_raw.is_empty()
    {
        let result = signature::normalize_json(
            Some(err_raw),
            SignatureContext {
                node_id: &f.node_id,
                node_type: &f.node_type,
                tool_name: "",
            },
        );
        root_cause_owner = Some(result.suggested_owner);
        let sig_source = if !f.safe_signature.is_empty() {
            f.safe_signature.as_str()
        } else {
            result.signature.as_str()
        };
        json!({
            "category": result.category,
            "signature": safe_text(sig_source, 240),
            "suggestedOwner": result.suggested_owner,
        })
    } else {
        Value::Null
    };

    let failed_block: Value = if let Some(f) = failed {
        let mut message = "(no error message recorded)".to_owned();
        let err_source = f
            .safe_error_json
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(f.error_json.as_deref());
        if let Some(raw) = err_source
            && let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(raw)
        {
            for key in ["message", "error", "code"] {
                if let Some(s) = payload.get(key).and_then(Value::as_str)
                    && !s.is_empty()
                {
                    message = s.to_owned();
                    break;
                }
            }
        }
        json!({
            "attempts": f.attempts.max(1),
            "errorSummary": safe_text(&message, 240),
            "finishedAt": f.finished_at.map(format_rfc3339_nano),
            "nodeId": safe_text(&f.node_id, 120),
            "startedAt": f.started_at.map(format_rfc3339_nano),
            "status": f.status,
        })
    } else {
        Value::Null
    };

    // Stable ascending sort by formatted RFC3339Nano string (matching Go insertion sort).
    let mut sorted: Vec<&RunExplainEvent> = events.iter().collect();
    sorted.sort_by(|a, b| {
        let left = a.created_at.map(format_rfc3339_nano).unwrap_or_default();
        let right = b.created_at.map(format_rfc3339_nano).unwrap_or_default();
        left.cmp(&right)
    });
    let truncated = sorted.len() > RUN_EXPLAIN_TIMELINE_CAP;
    if truncated {
        sorted = sorted[sorted.len() - RUN_EXPLAIN_TIMELINE_CAP..].to_vec();
    }
    let timeline: Vec<Value> = sorted
        .into_iter()
        .map(|ev| {
            let node_id = if ev.node_id.is_empty() {
                Value::Null
            } else {
                Value::String(safe_text(&ev.node_id, 120))
            };
            json!({
                "at": ev.created_at.map(format_rfc3339_nano),
                "nodeId": node_id,
                "type": safe_text(&ev.event_type, 120),
            })
        })
        .collect();

    let suggested_fix: Value = if let Some(a) = audit
        && let Some(raw) = a.metadata.as_deref()
        && !raw.is_empty()
    {
        let meta = serde_json::from_str::<Map<String, Value>>(raw).unwrap_or_default();
        let mode = match meta.get("mode").and_then(Value::as_str) {
            Some("ai") => "ai",
            _ => "fallback",
        };
        let patch_style = match meta.get("patchStyle").and_then(Value::as_str) {
            Some("structural") => "structural",
            Some("config_only") => "config_only",
            _ => "unknown",
        };
        let label = meta
            .get("topApproachLabel")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("(unknown)");
        let envelope = meta
            .get("envelopeKind")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("(unknown)");
        let count = meta
            .get("suggestionsCount")
            .and_then(Value::as_f64)
            .filter(|&c| c > 0.0)
            .map(|c| c as i64)
            .unwrap_or(0);
        json!({
            "envelopeKind": safe_text(envelope, 120),
            "mode": mode,
            "patchStyle": patch_style,
            "suggestedAt": a.created_at.map(format_rfc3339_nano),
            "suggestionsCount": count,
            "topApproachLabel": safe_text(label, 120),
        })
    } else {
        Value::Null
    };

    let next_action = if is_failure {
        root_cause_owner.and_then(next_action_for_owner).unwrap_or(
            "Inspect the run timeline and node state for the failure cause, then iterate.",
        )
    } else {
        "Run succeeded — no operator action required."
    };

    let report = json!({
        "failedNode": failed_block,
        "generatedAt": format_rfc3339_nano(now),
        "nextAction": next_action,
        "rootCause": root_cause,
        "suggestedFix": suggested_fix,
        "summary": {
            "createdAt": run.created_at.map(format_rfc3339_nano),
            "isFailure": is_failure,
            "parentRunId": nil_if_empty(&run.parent_run_id),
            "replayMode": nil_if_empty(&run.replay_mode),
            "runId": run.id,
            "status": run.status,
            "validationEvidenceLevel": nil_if_empty(&run.validation_evidence_level),
            "workflowVersionId": nil_if_empty(&run.workflow_version_id),
        },
        "timeline": timeline,
        "timelineTruncated": truncated,
    });
    let md = render_run_explain_markdown(&report);
    (report, md)
}

pub fn render_run_explain_markdown(report: &Value) -> String {
    let summary = &report["summary"];
    let run_id = summary["runId"].as_str().unwrap_or("");
    let status = summary["status"].as_str().unwrap_or("");
    let generated_at = report["generatedAt"].as_str().unwrap_or("");

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!(
        "# Run Explain Report — {}",
        markdown_escape(run_id)
    ));
    lines.push(String::new());
    lines.push(format!("> Generated {generated_at}"));
    lines.push(String::new());
    lines.push("## Summary".to_owned());
    lines.push(format!("- **Run id:** `{}`", markdown_escape(run_id)));
    lines.push(format!("- **Status:** {status}"));
    if let Some(v) = summary["workflowVersionId"].as_str() {
        lines.push(format!("- **Workflow version:** `{}`", markdown_escape(v)));
    }
    if let Some(v) = summary["createdAt"].as_str() {
        lines.push(format!("- **Created at:** {v}"));
    }
    if let Some(v) = summary["parentRunId"].as_str() {
        lines.push(format!("- **Parent run:** `{}`", markdown_escape(v)));
    }
    if let Some(v) = summary["replayMode"].as_str() {
        lines.push(format!(
            "- **Replay mode:** {v} (sandbox — not a production run)"
        ));
    }
    if let Some(v) = summary["validationEvidenceLevel"].as_str() {
        lines.push(format!("- **Validation evidence:** {v}"));
    }
    lines.push(String::new());

    if let Some(rc) = report["rootCause"].as_object() {
        lines.push("## Root cause".to_owned());
        lines.push(format!(
            "- **Signature:** {}",
            markdown_escape(rc["signature"].as_str().unwrap_or(""))
        ));
        lines.push(format!(
            "- **Category:** {}",
            format_canonical_value(&rc["category"])
        ));
        lines.push(format!(
            "- **Suggested owner:** {}",
            format_canonical_value(&rc["suggestedOwner"])
        ));
        lines.push(String::new());
    }

    if let Some(failed) = report["failedNode"].as_object() {
        lines.push("## Failed node".to_owned());
        lines.push(format!(
            "- **Node id:** `{}`",
            markdown_escape(failed["nodeId"].as_str().unwrap_or(""))
        ));
        lines.push(format!(
            "- **Status:** {}",
            format_canonical_value(&failed["status"])
        ));
        lines.push(format!(
            "- **Attempts:** {}",
            failed["attempts"].as_i64().unwrap_or(1)
        ));
        if let Some(v) = failed["startedAt"].as_str() {
            lines.push(format!("- **Started:** {v}"));
        }
        if let Some(v) = failed["finishedAt"].as_str() {
            lines.push(format!("- **Finished:** {v}"));
        }
        lines.push(String::new());
        lines.push("**Error summary** (redacted):".to_owned());
        lines.push(String::new());
        lines.push("```".to_owned());
        lines.push(markdown_escape(
            failed["errorSummary"].as_str().unwrap_or(""),
        ));
        lines.push("```".to_owned());
        lines.push(String::new());
    }

    lines.push("## Timeline".to_owned());
    let timeline = report["timeline"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if timeline.is_empty() {
        lines.push("_No events recorded yet._".to_owned());
    } else {
        if report["timelineTruncated"].as_bool().unwrap_or(false) {
            lines.push(format!(
                "_Showing the last {RUN_EXPLAIN_TIMELINE_CAP} events. Older events were trimmed for readability._"
            ));
            lines.push(String::new());
        }
        for entry in timeline {
            let stamp = entry["at"].as_str().unwrap_or("(unknown time)");
            let node = entry["nodeId"]
                .as_str()
                .map(|n| format!(" node=`{}`", markdown_escape(n)))
                .unwrap_or_default();
            let ev_type = markdown_escape(entry["type"].as_str().unwrap_or(""));
            lines.push(format!("- {stamp} — **{ev_type}**{node}"));
        }
    }
    lines.push(String::new());

    lines.push("## Suggested fix".to_owned());
    if let Some(fix) = report["suggestedFix"].as_object() {
        lines.push(format!(
            "- **Mode:** {}",
            format_canonical_value(&fix["mode"])
        ));
        lines.push(format!(
            "- **Approach:** {}",
            format_canonical_value(&fix["topApproachLabel"])
        ));
        lines.push(format!(
            "- **Envelope:** {}",
            format_canonical_value(&fix["envelopeKind"])
        ));
        lines.push(format!(
            "- **Patch style:** {}",
            format_canonical_value(&fix["patchStyle"])
        ));
        lines.push(format!(
            "- **Alternatives proposed:** {}",
            fix["suggestionsCount"].as_i64().unwrap_or(0)
        ));
        if let Some(v) = fix["suggestedAt"].as_str() {
            lines.push(format!("- **Suggested at:** {v}"));
        }
    } else {
        lines.push(
            "_No prior recovery suggestion exists for this run. Open the Recovery Queue to request one._"
                .to_owned(),
        );
    }
    lines.push(String::new());
    lines.push("## Next action".to_owned());
    lines.push(report["nextAction"].as_str().unwrap_or("").to_owned());
    lines.push(String::new());
    lines.join("\n")
}

/* ------------------------ filenames & exports ------------------------ */

pub fn report_attachment_name(prefix: &str, id: &str, status: &str, format: &str) -> String {
    let short = if id.len() > 8 { &id[..8] } else { id };
    let ext = if format == "json" { "json" } else { "md" };
    format!("{prefix}-{short}-{status}.{ext}")
}

pub fn recovery_validation_filename(
    org_id: &str,
    report: &RecoveryValidationReport,
    format: &str,
) -> String {
    let short_org = if org_id.len() > 8 {
        &org_id[..8]
    } else {
        org_id
    };
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in short_org.to_lowercase().chars() {
        let valid = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        if valid {
            slug.push(ch);
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let org_slug = slug.trim_matches('-');
    let org_slug = if org_slug.is_empty() { "org" } else { org_slug };
    let date = if report.generated_at.len() > 10 {
        &report.generated_at[..10]
    } else {
        &report.generated_at
    };
    let ext = if format == "json" { "json" } else { "md" };
    format!(
        "janusly-recovery-validation-{org_slug}-{date}-{}d.{ext}",
        report.window_days
    )
}

fn validation_percent(value: &Option<Value>) -> String {
    let Some(v) = value.as_ref().and_then(Value::as_f64) else {
        return "not enough completed evidence".to_owned();
    };
    format!("{v:.1}%")
}

fn validation_duration(value: Option<i64>) -> String {
    let Some(ms) = value else {
        return "not enough completed evidence".to_owned();
    };
    if ms < 1000 {
        return format!("{ms} ms");
    }
    let total_secs = ((ms as f64) / 1000.0).round() as i64;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let mut parts = Vec::with_capacity(3);
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if secs > 0 || parts.is_empty() {
        parts.push(format!("{secs}s"));
    }
    parts.join(" ")
}

fn markdown_cell(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace(['\r', '\n'], " ")
}

fn append_validation_breakdown(
    out: &mut String,
    title: &str,
    entries: &[RecoveryValidationBreakdown],
) {
    let _ = writeln!(out, "## {title}\n");
    if entries.is_empty() {
        out.push_str("No controlled drill evidence in this window.\n\n");
        return;
    }
    out.push_str("| Category | Drills | Completed | Recovered | Accepted loss | Recovery rate |\n");
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: |\n");
    for entry in entries {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} |",
            markdown_cell(&entry.key),
            entry.total,
            entry.completed,
            entry.recovered,
            entry.accepted_loss,
            validation_percent(&entry.recovery_rate_percent)
        );
    }
    out.push('\n');
}

pub fn build_recovery_validation_markdown(
    org_id: &str,
    report: &RecoveryValidationReport,
) -> String {
    let mut out = String::with_capacity(4096 + report.samples.len() * 160);
    let _ = writeln!(
        out,
        "# Recovery Validation Dossier — last {} days\n",
        report.window_days
    );
    out.push_str("> **Scope:** controlled recovery drills for one organization. This dossier does not measure external partner count or setup time and is not proof that private-beta acceptance is complete.\n\n");
    let _ = writeln!(
        out,
        "_Organization: {} · Generated: {}_\n",
        markdown_cell(org_id),
        report.generated_at
    );
    out.push_str("## Evidence summary\n\n");
    let _ = write!(
        out,
        "- **Controlled drills observed**: {}",
        report.totals.drills
    );
    if report.sample_capped {
        let _ = write!(out, " (newest {}; sample capped)", report.sample_limit);
    }
    out.push('\n');
    let _ = writeln!(
        out,
        "- **Completed outcomes**: {}/{} ({})",
        report.totals.completed,
        report.totals.drills,
        validation_percent(&report.totals.completion_rate_percent)
    );
    let _ = writeln!(
        out,
        "- **Recovery rate among completed outcomes**: {}/{} ({})",
        report.totals.recovered,
        report.totals.completed,
        validation_percent(&report.totals.recovery_rate_percent)
    );
    let _ = writeln!(out, "- **Accepted loss**: {}", report.totals.accepted_loss);
    let _ = writeln!(
        out,
        "- **Awaiting action / replay in progress**: {} / {}",
        report.totals.awaiting_action, report.totals.replay_in_progress
    );
    let _ = writeln!(
        out,
        "- **Incomplete / missing evidence**: {} / {}",
        report.totals.measurement_incomplete, report.totals.missing_evidence
    );
    let _ = writeln!(
        out,
        "- **Median measured recovery time**: {} (recovered outcomes; n={})",
        validation_duration(report.timing.median_elapsed_ms),
        report.timing.sample_size
    );
    let _ = writeln!(
        out,
        "- **p90 measured recovery time**: {} (recovered outcomes; n={})",
        validation_duration(report.timing.p90_elapsed_ms),
        report.timing.sample_size
    );
    let _ = writeln!(
        out,
        "- **Average / p95 measured recovery time**: {} / {} (recovered outcomes; n={})\n",
        validation_duration(report.timing.average_elapsed_ms),
        validation_duration(report.timing.p95_elapsed_ms),
        report.timing.sample_size
    );

    out.push_str("## Resolution ownership\n\n");
    let _ = writeln!(
        out,
        "- **Operator-resolved**: {}",
        report.resolution.operator
    );
    let _ = writeln!(out, "- **Automated**: {}", report.resolution.automated);
    let _ = writeln!(out, "- **Unknown actor**: {}", report.resolution.unknown);
    let _ = writeln!(
        out,
        "- **Operator intervention among known actors**: {}\n",
        validation_percent(&report.resolution.operator_intervention_rate_percent)
    );

    append_validation_breakdown(&mut out, "Failure-mode coverage", &report.by_failure_mode);
    append_validation_breakdown(&mut out, "Recovery-path coverage", &report.by_recovery_path);

    out.push_str("## Drill evidence\n\n");
    if report.samples.is_empty() {
        out.push_str("No controlled drill evidence in this window.\n\n");
    } else {
        out.push_str("| Run | Pack / fixture | Failure mode | Recovery path | Outcome | Resolution | Elapsed | Evidence |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- | ---: | --- |\n");
        for sample in &report.samples {
            let (status, evidence, elapsed) = match sample.outcome.as_ref() {
                Some(o) => (o.status, o.evidence.unwrap_or("none"), o.elapsed_ms),
                None => ("missing_evidence", "none", None),
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {} |",
                markdown_cell(&sample.run_id),
                markdown_cell(&format!("{} / {}", sample.pack_id, sample.fixture_id)),
                markdown_cell(&sample.failure_mode),
                markdown_cell(&sample.recovery_path),
                status,
                sample.resolution_mode,
                validation_duration(elapsed),
                evidence
            );
        }
        out.push('\n');
    }

    out.push_str("## Interpretation boundaries\n\n");
    out.push_str("- Recovery requires an immutable terminal impact event; enqueueing a replay is not recovery.\n");
    out.push_str("- Recovery rate uses completed outcomes only: recovered / (recovered + accepted loss). Pending, incomplete, and missing evidence remain visible but stay out of that denominator.\n");
    out.push_str("- Recovery-time statistics use verified recovered outcomes only; accepted loss is not recovery-time evidence.\n");
    out.push_str(
        "- Operator intervention excludes completed outcomes whose actor cannot be identified.\n",
    );
    out.push_str("- Partner recruitment, production onboarding time, and willingness-to-pay remain external validation evidence.\n");
    out
}

pub fn render_value_dashboard_markdown(window_days: i32, metrics: &Value) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "# Janusly value dashboard\n\nWindow: last {window_days} days\n\n"
    );
    out.push_str("| Metric | Value |\n");
    out.push_str("| --- | --- |\n");
    if let Some(map) = metrics.as_object() {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        for key in keys {
            let _ = writeln!(out, "| {key} | {} |", format_canonical_value(&map[key]));
        }
    }
    out
}

pub fn render_evidence_markdown(report: &Value) -> String {
    let incident = &report["incident"];
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!(
        "# Incident Evidence — {}",
        incident["id"].as_str().unwrap_or("")
    ));
    lines.push(String::new());
    lines.push(format!(
        "> Generated {}",
        report["generatedAt"].as_str().unwrap_or("")
    ));
    if let Some(digest) = report["integrity"]["sha256"].as_str()
        && !digest.is_empty()
    {
        lines.push(format!("> Canonical JSON Digest (SHA-256): `{digest}`"));
    }
    lines.push(String::new());
    lines.push("## Incident".to_owned());
    lines.push(format!(
        "- **Status:** {}",
        format_canonical_value(&incident["status"])
    ));
    lines.push(format!(
        "- **Severity:** {}",
        format_canonical_value(&incident["severity"])
    ));
    lines.push(format!(
        "- **Owner:** {}",
        format_canonical_value(&incident["owner"])
    ));
    lines.push(format!(
        "- **Resolution:** {}",
        format_canonical_value(&incident["resolutionReason"])
    ));
    lines.push(String::new());

    if let Some(dl) = report["deadLetter"].as_object() {
        lines.push("## Dead letter".to_owned());
        lines.push(format!("- **Id:** `{}`", format_canonical_value(&dl["id"])));
        lines.push(format!(
            "- **Run:** `{}` node `{}` attempt {}",
            format_canonical_value(&dl["runId"]),
            format_canonical_value(&dl["nodeId"]),
            format_canonical_value(&dl["attempt"])
        ));
        lines.push(format!(
            "- **Status:** {}",
            format_canonical_value(&dl["status"])
        ));
        lines.push(format!(
            "- **Signature:** {}",
            format_canonical_value(&dl["signature"])
        ));
        lines.push(String::new());
    }

    if let Some(val) = report["validationRun"].as_object() {
        lines.push("## Sandbox validation".to_owned());
        lines.push(format!(
            "- **Run:** `{}` — {} (evidence: {})",
            format_canonical_value(&val["runId"]),
            format_canonical_value(&val["status"]),
            format_canonical_value(&val["evidenceLevel"])
        ));
        lines.push(String::new());
    }

    if let Some(trail) = report["auditTrail"].as_array() {
        lines.push("## Audit trail".to_owned());
        let total = report["auditTrailTotal"].as_i64().unwrap_or(0);
        if report["auditTrailTruncated"].as_bool().unwrap_or(false) {
            lines.push(format!(
                "> Warning: Audit trail truncated — showing {} of {} entries (earliest and latest entries retained).",
                trail.len(),
                total
            ));
            lines.push(String::new());
        }
        let gap_after = report["auditTrailGapAfter"].as_u64().map(|n| n as usize);
        for (idx, row) in trail.iter().enumerate() {
            if gap_after == Some(idx) {
                lines.push(format!(
                    "- … {} entries omitted …",
                    total - trail.len() as i64
                ));
            }
            lines.push(format!(
                "- {} — **{}** {} `{}`",
                format_canonical_value(&row["at"]),
                format_canonical_value(&row["action"]),
                format_canonical_value(&row["targetType"]),
                format_canonical_value(&row["targetId"])
            ));
        }
        lines.push(String::new());
    }

    lines.join("\n")
}

/* ------------------------- operations brief ------------------------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionSurface {
    Api,
    Mcp,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationsEvidence {
    pub kind: String,
    pub id: String,
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationsTarget {
    pub kind: String,
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workflow_id: String,
    pub destination: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationsAction {
    pub id: String,
    pub kind: String,
    pub priority: usize,
    pub severity: String,
    pub title_key: String,
    pub body_key: String,
    pub cta_key: String,
    pub params: Map<String, Value>,
    pub evidence: Vec<OperationsEvidence>,
    pub target: OperationsTarget,
    pub allowed_actions: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationsBrief {
    pub version: String,
    pub generated_at: String,
    pub actions: Vec<OperationsAction>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RankedAction {
    pub action: OperationsAction,
    pub category_rank: i32,
    pub severity_rank: i32,
    pub created_at: DateTime<Utc>,
}

pub fn severity_score(severity: &str) -> i32 {
    match severity {
        "critical" => 4,
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

pub fn rank_actions(mut candidates: Vec<RankedAction>) -> Vec<OperationsAction> {
    candidates.sort_by(|a, b| {
        a.category_rank
            .cmp(&b.category_rank)
            .then_with(|| b.severity_rank.cmp(&a.severity_rank))
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.action.id.cmp(&b.action.id))
    });
    candidates
        .into_iter()
        .take(MAX_BRIEF_ACTIONS)
        .enumerate()
        .map(|(idx, mut item)| {
            item.action.priority = idx + 1;
            item.action
        })
        .collect()
}

pub fn project_allowed_actions(surface: ActionSurface, actions: Vec<String>) -> Vec<String> {
    if surface == ActionSurface::Api {
        return actions;
    }
    let mut projected = Vec::with_capacity(actions.len());
    let mut seen: HashSet<&'static str> = HashSet::new();
    for action in &actions {
        let mapped: &'static str = match action.as_str() {
            "recovery.cases.inspect" => "recovery.cases.inspect",
            "recovery.cases.diagnose" | "recovery.cases.candidates" => "recovery.cases.diagnose",
            "recovery.cases.validate" => "recovery.cases.validate",
            "recovery.cases.apply" => "recovery.cases.apply",
            "runs.inspect" => "runs.inspect",
            "dlq.redrive" => "dlq.redrive",
            "dlq.inspect" => "dlq.list",
            _ => continue,
        };
        if seen.insert(mapped) {
            projected.push(mapped.to_owned());
        }
    }
    projected
}

#[derive(Debug, Clone)]
pub struct BriefRecoveryCaseInput {
    pub id: String,
    pub run_id: String,
    pub workflow_id: Option<String>,
    pub detector_id: String,
    pub detector_kind: String,
    pub action: String,
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub fn recovery_case_actions(
    rows: &[BriefRecoveryCaseInput],
    permissions: &HashSet<String>,
    now: DateTime<Utc>,
    human_approval: bool,
) -> Vec<RankedAction> {
    let mut actions = Vec::with_capacity(rows.len());
    let recurrence_cutoff = now - Duration::days(30);
    for row in rows {
        match row.state.as_str() {
            "awaiting_approval" => actions.push(build_recovery_case_action(
                row,
                permissions,
                human_approval,
                1,
                "high",
                "recovery_approval",
                "operations.brief.recoveryApproval",
            )),
            "detected" | "contained" | "diagnosed" | "candidates_ready" | "validating" => {
                let severity = if row.action == "quarantine" {
                    "critical"
                } else {
                    "high"
                };
                actions.push(build_recovery_case_action(
                    row,
                    permissions,
                    human_approval,
                    2,
                    severity,
                    "semantic_case",
                    "operations.brief.semanticCase",
                ));
            }
            "recurred" => {
                if row.updated_at < recurrence_cutoff {
                    continue;
                }
                actions.push(build_recovery_case_action(
                    row,
                    permissions,
                    human_approval,
                    4,
                    "high",
                    "recovery_regression",
                    "operations.brief.regression",
                ));
            }
            _ => {}
        }
    }
    actions
}

fn build_recovery_case_action(
    row: &BriefRecoveryCaseInput,
    permissions: &HashSet<String>,
    human_approval: bool,
    category: i32,
    severity: &str,
    kind: &str,
    key_prefix: &str,
) -> RankedAction {
    let mut allowed = vec!["recovery.cases.inspect".to_owned()];
    if permissions.contains("recovery.write") {
        match row.state.as_str() {
            "detected" | "contained" => allowed.push("recovery.cases.diagnose".to_owned()),
            "diagnosed" => allowed.push("recovery.cases.candidates".to_owned()),
            "candidates_ready" => allowed.push("recovery.cases.validate".to_owned()),
            "awaiting_approval" => {
                if human_approval {
                    allowed.push("recovery.cases.approve".to_owned());
                }
                allowed.push("recovery.cases.apply".to_owned());
            }
            _ => {}
        }
    }
    let mut params = Map::new();
    params.insert("action".to_owned(), Value::String(row.action.clone()));
    params.insert("state".to_owned(), Value::String(row.state.clone()));

    RankedAction {
        category_rank: category,
        severity_rank: severity_score(severity),
        created_at: row.created_at,
        action: OperationsAction {
            id: format!("recovery-case:{}", row.id),
            kind: kind.to_owned(),
            priority: 0,
            severity: severity.to_owned(),
            title_key: format!("{key_prefix}.title"),
            body_key: format!("{key_prefix}.body"),
            cta_key: format!("{key_prefix}.cta"),
            params,
            evidence: vec![
                OperationsEvidence {
                    kind: "recovery_case".to_owned(),
                    id: row.id.clone(),
                    key: "state".to_owned(),
                    value: Value::String(row.state.clone()),
                },
                OperationsEvidence {
                    kind: "semantic_detector".to_owned(),
                    id: row.detector_id.clone(),
                    key: "detectorKind".to_owned(),
                    value: Value::String(row.detector_kind.clone()),
                },
            ],
            target: OperationsTarget {
                kind: "recovery_case".to_owned(),
                id: row.id.clone(),
                run_id: row.run_id.clone(),
                workflow_id: row.workflow_id.clone().unwrap_or_default(),
                destination: "recoveryCase".to_owned(),
            },
            allowed_actions: allowed,
            created_at: format_rfc3339_nano(row.created_at),
        },
    }
}

pub fn run_approval_action(
    run_id: &str,
    node_id: &str,
    workflow_id: &str,
    created_at: DateTime<Utc>,
    permissions: &HashSet<String>,
) -> RankedAction {
    let mut allowed = vec!["runs.inspect".to_owned()];
    if permissions.contains("runs.start") {
        allowed.push("runs.approve".to_owned());
    }
    RankedAction {
        category_rank: 1,
        severity_rank: severity_score("high"),
        created_at,
        action: OperationsAction {
            id: format!("run-approval:{run_id}:{node_id}"),
            kind: "run_approval".to_owned(),
            priority: 0,
            severity: "high".to_owned(),
            title_key: "operations.brief.runApproval.title".to_owned(),
            body_key: "operations.brief.runApproval.body".to_owned(),
            cta_key: "operations.brief.runApproval.cta".to_owned(),
            params: Map::new(),
            evidence: vec![OperationsEvidence {
                kind: "run_node".to_owned(),
                id: format!("{run_id}:{node_id}"),
                key: "status".to_owned(),
                value: Value::String("waiting".to_owned()),
            }],
            target: OperationsTarget {
                kind: "run_node".to_owned(),
                id: node_id.to_owned(),
                run_id: run_id.to_owned(),
                workflow_id: workflow_id.to_owned(),
                destination: "runs".to_owned(),
            },
            allowed_actions: allowed,
            created_at: format_rfc3339_nano(created_at),
        },
    }
}

fn short_hash(value: &str) -> String {
    let sum = Sha256::digest(value.as_bytes());
    hex::encode(&sum[..8])
}

pub fn cluster_action(cluster: &FailureCluster, permissions: &HashSet<String>) -> RankedAction {
    let severity = if cluster.recurred_after_recovery || cluster.frequency >= 5 {
        "high"
    } else {
        "medium"
    };
    let mut allowed = vec!["dlq.inspect".to_owned()];
    if permissions.contains("dlq.replay") {
        allowed.push("dlq.redrive".to_owned());
    }
    let first_seen = DateTime::parse_from_rfc3339(&cluster.first_seen)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    let cluster_id = short_hash(&cluster.signature);
    let run_id = cluster
        .samples
        .first()
        .map(|s| s.run_id.clone())
        .unwrap_or_default();
    let workflow_id = cluster
        .affected_workflows
        .first()
        .map(|w| w.workflow_id.clone())
        .unwrap_or_default();

    let mut params = Map::new();
    params.insert(
        "category".to_owned(),
        Value::String(cluster.category.to_owned()),
    );
    params.insert("count".to_owned(), json!(cluster.frequency));

    RankedAction {
        category_rank: 3,
        severity_rank: severity_score(severity),
        created_at: first_seen,
        action: OperationsAction {
            id: format!("failure-cluster:{cluster_id}"),
            kind: "failure_cluster".to_owned(),
            priority: 0,
            severity: severity.to_owned(),
            title_key: "operations.brief.failureCluster.title".to_owned(),
            body_key: "operations.brief.failureCluster.body".to_owned(),
            cta_key: "operations.brief.failureCluster.cta".to_owned(),
            params,
            evidence: vec![OperationsEvidence {
                kind: "failure_cluster".to_owned(),
                id: cluster_id.clone(),
                key: "frequency".to_owned(),
                value: json!(cluster.frequency),
            }],
            target: OperationsTarget {
                kind: "failure_cluster".to_owned(),
                id: cluster_id,
                run_id,
                workflow_id,
                destination: "recover".to_owned(),
            },
            allowed_actions: allowed,
            created_at: cluster.first_seen.clone(),
        },
    }
}

pub fn dead_letter_action(
    id: &str,
    run_id: &str,
    status: &str,
    created_at: Option<DateTime<Utc>>,
    permissions: &HashSet<String>,
) -> RankedAction {
    let ts = created_at.unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    let mut allowed = vec!["dlq.inspect".to_owned()];
    if permissions.contains("dlq.replay") {
        allowed.push("dlq.redrive".to_owned());
    }
    RankedAction {
        category_rank: 5,
        severity_rank: severity_score("medium"),
        created_at: ts,
        action: OperationsAction {
            id: format!("dead-letter:{id}"),
            kind: "routine_triage".to_owned(),
            priority: 0,
            severity: "medium".to_owned(),
            title_key: "operations.brief.routineTriage.title".to_owned(),
            body_key: "operations.brief.routineTriage.body".to_owned(),
            cta_key: "operations.brief.routineTriage.cta".to_owned(),
            params: Map::new(),
            evidence: vec![OperationsEvidence {
                kind: "dead_letter".to_owned(),
                id: id.to_owned(),
                key: "status".to_owned(),
                value: Value::String(status.to_owned()),
            }],
            target: OperationsTarget {
                kind: "dead_letter".to_owned(),
                id: id.to_owned(),
                run_id: run_id.to_owned(),
                workflow_id: String::new(),
                destination: "recover".to_owned(),
            },
            allowed_actions: allowed,
            created_at: format_rfc3339_nano(ts),
        },
    }
}

pub fn dedupe_sorted_warnings(warnings: Vec<String>) -> Vec<String> {
    let mut out = warnings;
    out.sort();
    out
}

pub fn count_by_key<T>(items: &[T], f: impl Fn(&T) -> &str) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for item in items {
        *counts.entry(f(item).to_owned()).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn run_explain_succeeded_and_failed_markdown() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let run = RunExplainRun {
            id: "run-123456789".into(),
            status: "failed".into(),
            workflow_version_id: "wv-1".into(),
            parent_run_id: String::new(),
            replay_mode: String::new(),
            validation_evidence_level: String::new(),
            created_at: Some(now),
        };
        let node = RunExplainNode {
            node_id: "fetch".into(),
            status: "failed".into(),
            attempts: 2,
            started_at: Some(now),
            finished_at: Some(now),
            node_type: "http".into(),
            error_json: Some(r#"{"message":"HTTP 503 Service Unavailable"}"#.into()),
            safe_error_json: None,
            safe_signature: String::new(),
        };
        let (report, md) = build_run_explain_report(&run, &[node], &[], None, now);
        assert_eq!(report["summary"]["isFailure"], true);
        assert_eq!(report["rootCause"]["category"], "http_error");
        assert!(md.contains("# Run Explain Report — run-123456789"));
        assert!(md.contains("## Root cause"));
        assert!(md.contains("HTTP 503 Service Unavailable"));
    }

    #[test]
    fn brief_ranks_category_severity_age_and_bounds_to_three() {
        let t1 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 6, 1, 11, 0, 0).unwrap();
        let perms: HashSet<String> = ["runs.start", "dlq.replay"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let candidates = vec![
            dead_letter_action("dl-1", "r-1", "open", Some(t1), &perms),
            run_approval_action("r-2", "n-2", "wf-2", t2, &perms),
            run_approval_action("r-1", "n-1", "wf-1", t1, &perms),
            dead_letter_action("dl-2", "r-3", "open", Some(t2), &perms),
        ];
        let ranked = rank_actions(candidates);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].id, "run-approval:r-1:n-1");
        assert_eq!(ranked[0].priority, 1);
        assert_eq!(ranked[1].id, "run-approval:r-2:n-2");
        assert_eq!(ranked[2].id, "dead-letter:dl-1");
    }

    #[test]
    fn value_dashboard_markdown_canonical_format() {
        let md = render_value_dashboard_markdown(30, &json!({ "b": [1, 2], "a": { "k": null } }));
        assert!(md.contains("| a | map[k:<nil>] |"));
        assert!(md.contains("| b | [1 2] |"));
    }
}
