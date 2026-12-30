//! Watches vendor status feeds and HTTP probes: pauses and resumes the
//! workflows that declare them and starts the trigger events those buffered.

use futures_util::{StreamExt, stream};
use http::Method;
use janusly_core::upstream_feed::{ParseResult, fail_open, parse_feed};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::upstream::{self as db_up, UpstreamHealthSourceRow};
use janusly_db::{run_lifecycle as db_rl, workflow_meta as db_meta};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::run_engine::backfill_buffered_trigger_events;

const FEED_MAX_BYTES: usize = 256 * 1024;
const FEED_TIMEOUT_MS: u64 = 10_000;
const SWEEP_LIMIT: i64 = 200;
const FETCH_CONCURRENCY: usize = 20;
const BACKFILL_WORKFLOW_LIMIT: i64 = 20;
const ACTOR: &str = "system:upstream-health";

pub(crate) struct PollOutcome {
    pub parse: ParseResult,
    pub paused_workflow_ids: Vec<String>,
    pub resumed_workflow_ids: Vec<String>,
    pub failed_open: bool,
    pub consecutive_failures: i32,
    pub failure_threshold: i32,
}

/// Where the last sweep stopped draining buffered events, as organization and
/// workflow: workflows whose backfill keeps failing must not starve the rest.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BackfillCursor {
    org_id: String,
    workflow_id: String,
}

pub(crate) fn expected_components(raw: &Value) -> Vec<String> {
    raw.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the source still watches this target, so its recorded health holds.
pub(crate) fn same_target(
    source: &UpstreamHealthSourceRow,
    kind: &str,
    url: &str,
    components: &[String],
) -> bool {
    source.kind == kind
        && source.url == url
        && expected_components(&source.expected_components.0) == components
}

/// The flag marks a probe failure that counts toward the source's threshold.
async fn fetch_source(source: &UpstreamHealthSourceRow) -> (ParseResult, bool) {
    let is_probe = source.kind == "http_probe";
    let fetched = fetch_http_target(
        &source.url,
        FetchOptions {
            method: Method::GET,
            timeout_ms: Some(FEED_TIMEOUT_MS),
            max_response_bytes: Some(FEED_MAX_BYTES),
            discard_body: is_probe,
            ..FetchOptions::default()
        },
    )
    .await;
    match fetched {
        Err(err) if err.is_target_blocked() => (fail_open("target_blocked"), false),
        Err(_) => (fail_open("unreachable"), is_probe),
        Ok(res) if is_probe && !(200..300).contains(&res.status_code) => {
            (fail_open("http_status"), true)
        }
        Ok(res) => {
            let document = serde_json::from_str::<Value>(&res.body).ok();
            let components = expected_components(&source.expected_components.0);
            let parse = parse_feed(
                &source.kind,
                &components,
                document.as_ref(),
                res.status_code,
            );
            (parse, false)
        }
    }
}

/// A problem with the feed is part of the outcome. The next sweep starts the
/// events that a resumed workflow buffered.
pub(crate) async fn poll_source(pool: &PgPool, source: &UpstreamHealthSourceRow) -> PollOutcome {
    let (parse, count_failure) = fetch_source(source).await;
    record_poll(pool, source, parse, count_failure).await
}

async fn record_poll(
    pool: &PgPool,
    source: &UpstreamHealthSourceRow,
    parse: ParseResult,
    count_failure: bool,
) -> PollOutcome {
    let mut outcome = PollOutcome {
        failed_open: !parse.ok && !count_failure,
        parse,
        paused_workflow_ids: Vec::new(),
        resumed_workflow_ids: Vec::new(),
        consecutive_failures: source.consecutive_failures,
        failure_threshold: source.failure_threshold,
    };
    let changed = match record_poll_tx(pool, source, count_failure, &mut outcome).await {
        Ok(changed) => changed,
        Err(error) => {
            tracing::warn!(source_id = source.id, %error, "upstream poll not recorded");
            return outcome;
        }
    };
    let mut metadata = Map::from_iter([
        ("sourceName".to_owned(), json!(source.name)),
        ("sourceKind".to_owned(), json!(source.kind)),
        ("status".to_owned(), json!(outcome.parse.status)),
    ]);
    let action = if outcome.parse.degraded {
        metadata.insert("components".to_owned(), json!(outcome.parse.components));
        "workflow.paused.upstream"
    } else {
        "workflow.resumed.upstream"
    };
    let metadata = Value::Object(metadata);
    for workflow_id in &changed {
        write_audit(pool, &source.org_id, workflow_id, action, &metadata).await;
    }
    if outcome.parse.degraded {
        outcome.paused_workflow_ids = changed;
    } else {
        outcome.resumed_workflow_ids = changed;
    }
    outcome
}

/// Returns the workflows it paused or resumed.
async fn record_poll_tx(
    pool: &PgPool,
    source: &UpstreamHealthSourceRow,
    count_failure: bool,
    outcome: &mut PollOutcome,
) -> Result<Vec<String>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (org_id, id) = (source.org_id.as_str(), source.id.as_str());
    // The source may have been edited or deleted while the fetch was in flight.
    let components = expected_components(&source.expected_components.0);
    let Some(locked) = db_up::lock_upstream_health_source_tx(&mut tx, org_id, id)
        .await?
        .filter(|locked| {
            locked.enabled
                && locked.name == source.name
                && same_target(locked, &source.kind, &source.url, &components)
        })
    else {
        return Ok(Vec::new());
    };
    outcome.consecutive_failures = locked.consecutive_failures;
    outcome.failure_threshold = locked.failure_threshold;

    let reason = (!outcome.parse.ok).then_some(outcome.parse.reason);
    if count_failure {
        let counts =
            db_up::increment_upstream_probe_failure_tx(&mut tx, org_id, id, reason).await?;
        outcome.consecutive_failures = counts.consecutive_failures;
        outcome.failure_threshold = counts.failure_threshold;
        if counts.consecutive_failures < counts.failure_threshold {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        outcome.parse = ParseResult {
            ok: true,
            status: "major_outage",
            degraded: true,
            components: Vec::new(),
            reason: "",
        };
    }
    if !outcome.parse.ok {
        db_up::record_upstream_poll_error_tx(&mut tx, org_id, id, reason).await?;
        tx.commit().await?;
        return Ok(Vec::new());
    }

    let (status, degraded) = (outcome.parse.status, outcome.parse.degraded);
    db_up::record_upstream_status_tx(&mut tx, org_id, id, status, degraded).await?;
    let changed = if degraded {
        let reason = format!("Upstream \"{}\" degraded ({status})", locked.name);
        db_up::pause_workflows_for_upstream_tx(&mut tx, org_id, &locked.name, &reason).await?
    } else {
        db_meta::resume_upstream_paused_workflows_tx(&mut tx, org_id, None, Some(&locked.name))
            .await?
    };
    tx.commit().await?;
    if !degraded {
        outcome.consecutive_failures = 0;
    }
    Ok(changed)
}

async fn write_audit(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    action: &str,
    metadata: &Value,
) {
    let id = Uuid::new_v4().to_string();
    let row = NewAuditLog {
        id: &id,
        org_id,
        user_id: Some(ACTOR),
        action,
        target_type: Some("workflow"),
        target_id: Some(workflow_id),
        metadata,
    };
    if let Err(error) = insert_audit_log_row(pool, row).await {
        tracing::warn!(action, %error, "upstream health audit not written");
    }
}

/// Polls every due source, makes the pauses match the recorded health, and only
/// then starts buffered events: none starts against a source known to be down.
pub async fn sweep(pool: &PgPool, cursor: &mut BackfillCursor) -> Result<usize, String> {
    let sources = db_up::claim_due_upstream_health_sources(pool, SWEEP_LIMIT)
        .await
        .map_err(|e| format!("claim upstream sources: {e}"))?;
    let count = sources.len();
    // Fetches run together. Recording is one at a time, so pauses never deadlock.
    let mut fetched = stream::iter(sources)
        .map(|source| async move {
            let (parse, count_failure) = fetch_source(&source).await;
            (source, parse, count_failure)
        })
        .buffer_unordered(FETCH_CONCURRENCY);
    while let Some((source, parse, count_failure)) = fetched.next().await {
        record_poll(pool, &source, parse, count_failure).await;
    }

    // A new subscription, or a pause that raced the resume of another source.
    for row in db_up::pause_unpaused_upstream_workflows(pool)
        .await
        .map_err(|e| format!("reconcile missing pauses: {e}"))?
    {
        let metadata = json!({
            "via": "reconcile_sweep",
            "sourceName": row.source_name,
            "sourceKind": row.source_kind,
            "status": row.last_status,
        });
        let action = "workflow.paused.upstream";
        write_audit(pool, &row.org_id, &row.id, action, &metadata).await;
    }
    let resumed = db_up::resume_orphaned_upstream_pauses(pool)
        .await
        .map_err(|e| format!("reconcile orphaned pauses: {e}"));
    for (org_id, workflow_id) in resumed.as_deref().unwrap_or_default() {
        let metadata = json!({ "via": "orphan_reconcile_sweep" });
        let action = "workflow.resumed.upstream";
        write_audit(pool, org_id, workflow_id, action, &metadata).await;
    }
    let drained = drain_buffered_workflows(pool, cursor).await;
    resumed?;
    drained?;
    Ok(count)
}

async fn drain_buffered_workflows(
    pool: &PgPool,
    cursor: &mut BackfillCursor,
) -> Result<(), String> {
    let list = async |after: &BackfillCursor| {
        db_rl::list_active_workflows_with_buffered_triggers(
            pool,
            &after.org_id,
            &after.workflow_id,
            BACKFILL_WORKFLOW_LIMIT,
        )
        .await
        .map_err(|e| format!("list buffered workflows: {e}"))
    };
    let mut workflows = list(cursor).await?;
    if workflows.is_empty() && *cursor != BackfillCursor::default() {
        *cursor = BackfillCursor::default();
        workflows = list(cursor).await?;
    }
    let mut problems = Vec::new();
    for (org_id, workflow_id) in &workflows {
        let outcome = match backfill_buffered_trigger_events(pool, org_id, workflow_id, ACTOR).await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                problems.push(format!("backfill {workflow_id}: {e}"));
                continue;
            }
        };
        // Released events come back every sweep, so only a settled one is audited.
        if outcome.backfilled > 0 || outcome.discarded > 0 {
            let metadata = json!({
                "backfilled": outcome.backfilled,
                "failed": outcome.failed,
                "discarded": outcome.discarded,
                "remaining": outcome.remaining,
            });
            let action = "workflow.trigger_backfill";
            write_audit(pool, org_id, workflow_id, action, &metadata).await;
        }
        if outcome.failed > 0 {
            tracing::warn!(
                org_id,
                workflow_id,
                failed = outcome.failed,
                remaining = outcome.remaining,
                "buffered trigger backfill had failures"
            );
        }
    }
    *cursor = match workflows.last() {
        Some((org_id, workflow_id)) if workflows.len() as i64 == BACKFILL_WORKFLOW_LIMIT => {
            BackfillCursor {
                org_id: org_id.clone(),
                workflow_id: workflow_id.clone(),
            }
        }
        _ => BackfillCursor::default(),
    };
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}
