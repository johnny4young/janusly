//! The hourly retention pass: expired history per organization, the stored files
//! of what it purged, and short-lived bookkeeping rows.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use futures_util::future::join_all;
use janusly_core::orgconfig::{get_definition, resolve_one};
use janusly_core::wire::format_rfc3339_nano;
use janusly_db::background_loops as db_bg;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::retention::{self as db, ClaimedStoredObject};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::background_loops::memory_purge_delay_from_env;
use crate::objectstore;

const BATCH_ROWS: i64 = 10_000;
/// Runaway stop for one table of one organization.
const MAX_BATCHES: usize = 1_000;
const EVAL_BATCH: i64 = 100;
const EVAL_MAX_BATCHES: usize = 100;
const AUTHORING_BATCH: i64 = 1_000;
const SESSION_BATCH: i64 = 200;
const SESSION_DAYS: i64 = 14;
const GATE_CONTENT_DAYS: i64 = 7;
const OAUTH_REFRESH_DAYS: i64 = 91;

const FILE_BATCH: i64 = 100;
const FILE_DELETERS: usize = 8;
const FILE_PASS_LIMIT: Duration = Duration::from_secs(5 * 60);
const FILE_DELETE_TIMEOUT: Duration = Duration::from_secs(10);
/// This many failures without one success mean that the store is down.
const FILE_OUTAGE_FAILURES: usize = 8;

const ARCHIVE_NEEDS_STORE: &str = "run_events archival requires a configured object store (set JANUSLY_OBJECT_STORE_PROVIDER=local|s3 and its settings)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Table {
    RunEvents,
    AuditLogs,
    UsageEvents,
    DeadLetters,
    Runs,
    TriggerEvents,
    TriggerResourceDedupes,
    RecoveryFeedback,
    MemoryEntries,
}

/// Events and dead letters go first because they keep their run alive.
const TABLES: [Table; 9] = [
    Table::RunEvents,
    Table::AuditLogs,
    Table::UsageEvents,
    Table::DeadLetters,
    Table::Runs,
    Table::TriggerEvents,
    Table::TriggerResourceDedupes,
    Table::RecoveryFeedback,
    Table::MemoryEntries,
];

/// Position of the stored files in `FAILURES`, after the tables.
const FILES: usize = TABLES.len();
static FAILURES: [AtomicU64; TABLES.len() + 1] = [const { AtomicU64::new(0) }; TABLES.len() + 1];
static ORGS_SKIPPED: AtomicU64 = AtomicU64::new(0);

impl Table {
    fn name(self) -> &'static str {
        match self {
            Self::RunEvents => "run_events",
            Self::AuditLogs => "audit_logs",
            Self::UsageEvents => "usage_events",
            Self::DeadLetters => "dead_letters",
            Self::Runs => "runs",
            Self::TriggerEvents => "trigger_events",
            Self::TriggerResourceDedupes => "trigger_resource_dedupes",
            Self::RecoveryFeedback => "recovery_feedback",
            Self::MemoryEntries => "memory_entries",
        }
    }

    fn window_key(self) -> &'static str {
        match self {
            Self::RunEvents => "retention.runEventsDays",
            Self::AuditLogs => "retention.auditLogsDays",
            Self::UsageEvents => "retention.usageEventsDays",
            Self::DeadLetters => "retention.deadLettersDays",
            Self::Runs | Self::TriggerEvents | Self::TriggerResourceDedupes => "retention.runsDays",
            Self::RecoveryFeedback => "retention.recoveryFeedbackDays",
            Self::MemoryEntries => "retention.memoryEntriesDays",
        }
    }
}

/// Failed passes per table since the process started.
pub fn failures() -> impl Iterator<Item = (&'static str, u64)> {
    let names = TABLES.iter().map(|table| table.name());
    names
        .chain(["stored_objects"])
        .zip(FAILURES.iter().map(|count| count.load(Ordering::Relaxed)))
}

/// Organizations with a failed or skipped table in the last pass.
pub fn orgs_skipped() -> u64 {
    ORGS_SKIPPED.load(Ordering::Relaxed)
}

#[derive(Debug, Default, Clone)]
pub struct RetentionSweep {
    pub workflows_purged: i64,
    /// Rows purged per `<organization>/<table>`.
    pub rows: BTreeMap<String, u64>,
    pub files_deleted: usize,
}

type Settings = HashMap<String, Value>;

/// `None` when the setting gives no usable window: skipping is safer than
/// purging with a wrong one. Zero is only valid where it means "no window".
fn window_days(settings: &Settings, key: &str) -> Option<i64> {
    let def = get_definition(key)?;
    let env = |name: &str| std::env::var(name).ok();
    let days = resolve_one(def, settings, &env).0.as_f64()?;
    (days >= def.min?).then_some(days as i64)
}

fn archives_run_events(settings: &Settings) -> bool {
    let env = |name: &str| std::env::var(name).ok();
    get_definition("retention.archiveRunEvents")
        .and_then(|def| resolve_one(def, settings, &env).0.as_bool())
        .unwrap_or(false)
}

/// One full pass. A failing step does not stop the next ones, and `stopping`
/// ends the pass between two batches.
pub async fn sweep(
    pool: &PgPool,
    default_workflow_days: i64,
    stopping: &watch::Receiver<bool>,
) -> Result<RetentionSweep, String> {
    let mut done = RetentionSweep::default();
    let mut problems = Vec::new();
    let settings = match db::list_retention_config_rows(pool).await {
        Ok(rows) => {
            let mut by_org: HashMap<String, Settings> = HashMap::new();
            for row in rows {
                let org = by_org.entry(row.org_id).or_default();
                org.insert(row.key, row.value_json.0);
            }
            Some(by_org)
        }
        // Without the settings every organization would get the default windows.
        Err(err) => {
            problems.push(format!("read retention settings: {err}"));
            None
        }
    };
    if let Some(settings) = &settings {
        purge_deleted_workflows(
            pool,
            settings,
            default_workflow_days,
            &mut done,
            &mut problems,
        )
        .await;
    }
    purge_bookkeeping(pool, stopping, &mut problems).await;
    if let Some(settings) = &settings
        && !*stopping.borrow()
    {
        purge_history(pool, settings, stopping, &mut done, &mut problems).await;
    }
    if !*stopping.borrow() {
        match sweep_files(pool, stopping).await {
            Ok(deleted) => done.files_deleted = deleted,
            Err((deleted, problem)) => {
                done.files_deleted = deleted;
                FAILURES[FILES].fetch_add(1, Ordering::Relaxed);
                problems.push(format!("stored files: {problem}"));
            }
        }
    }
    if problems.is_empty() {
        Ok(done)
    } else {
        Err(problems.join("; "))
    }
}

async fn purge_deleted_workflows(
    pool: &PgPool,
    settings: &HashMap<String, Settings>,
    default_days: i64,
    done: &mut RetentionSweep,
    problems: &mut Vec<String>,
) {
    let orgs = match db_bg::list_orgs_with_soft_deleted_workflows(pool).await {
        Ok(orgs) => orgs,
        Err(err) => return problems.push(format!("list deleted workflows: {err}")),
    };
    let none = Settings::new();
    for org_id in orgs {
        let own = settings.get(&org_id).unwrap_or(&none);
        let days =
            window_days(own, "retention.deletedWorkflowsDays").unwrap_or(default_days.max(1));
        let cutoff = Utc::now() - ChronoDuration::days(days);
        match db_bg::purge_expired_soft_deleted_workflows_for_org(pool, &org_id, cutoff).await {
            Ok(purged) => done.workflows_purged += purged,
            Err(err) => problems.push(format!("{org_id}/workflows: {err}")),
        }
    }
}

/// Rows that carry their own expiry or belong to nobody any more.
async fn purge_bookkeeping(
    pool: &PgPool,
    stopping: &watch::Receiver<bool>,
    problems: &mut Vec<String>,
) {
    let now = Utc::now();
    let ago = |hours: i64| now - ChronoDuration::hours(hours);
    let mut check = |what: &str, result: Result<u64, sqlx::Error>| {
        if let Err(err) = result {
            problems.push(format!("{what}: {err}"));
        }
    };
    check(
        "rate windows",
        db_bg::cleanup_expired_rate_windows(pool).await,
    );
    check("sso nonces", db_bg::cleanup_expired_sso_nonces(pool).await);
    check(
        "worker instances",
        db_bg::delete_silent_worker_instances(pool).await,
    );

    for _ in 0..EVAL_MAX_BATCHES {
        let deleted = db::purge_expired_eval_datasets(pool, now, EVAL_BATCH).await;
        let full = matches!(deleted, Ok(count) if count >= EVAL_BATCH);
        check("eval datasets", deleted.map(|count| count as u64));
        if !full || *stopping.borrow() {
            break;
        }
    }
    let grace = ChronoDuration::from_std(memory_purge_delay_from_env())
        .unwrap_or_else(|_| ChronoDuration::days(7));
    check(
        "authoring experiences",
        db::purge_authoring_experiences(pool, now, now - grace, AUTHORING_BATCH).await,
    );
    for _ in 0..MAX_BATCHES {
        let cutoff = ago(24 * SESSION_DAYS);
        let deleted = db_bg::delete_expired_agent_sessions_batch(pool, cutoff, SESSION_BATCH).await;
        let full = matches!(deleted, Ok(count) if count >= SESSION_BATCH as u64);
        check("agent sessions", deleted);
        if !full || *stopping.borrow() {
            break;
        }
    }
    // Registrations nobody used, requests past their life, consents whose code
    // was never exchanged, and rotated tokens older than any grant.
    check(
        "oauth clients",
        db::delete_unused_oauth_clients(pool, ago(24)).await,
    );
    check(
        "oauth requests",
        db::delete_expired_oauth_requests(pool, ago(24)).await,
    );
    check(
        "oauth consents",
        db::revoke_unexchanged_oauth_clients(pool, now - ChronoDuration::minutes(10)).await,
    );
    check(
        "oauth refresh history",
        db::delete_old_oauth_refresh_history(pool, ago(24 * OAUTH_REFRESH_DAYS)).await,
    );
    check("agent gates", db::expire_agent_gates(pool, now).await);
    check(
        "agent gate content",
        db::clear_expired_agent_gate_content(pool, ago(24 * GATE_CONTENT_DAYS)).await,
    );
}

/* ------------------------- History per organization ----------------------- */

enum Failure {
    /// The organization archives its events and there is no object store.
    NoArchive,
    Other(String),
}

impl From<sqlx::Error> for Failure {
    fn from(err: sqlx::Error) -> Self {
        Self::Other(err.to_string())
    }
}

/// Settings of the organization that one table needs besides its own window.
struct OrgScope<'a> {
    org_id: &'a str,
    archive_events: bool,
    /// A run keeps its history until its events have aged out too.
    events_cutoff: DateTime<Utc>,
}

async fn purge_history(
    pool: &PgPool,
    settings: &HashMap<String, Settings>,
    stopping: &watch::Receiver<bool>,
    done: &mut RetentionSweep,
    problems: &mut Vec<String>,
) {
    let orgs = match db::list_orgs_with_retainable_data(pool).await {
        Ok(orgs) => orgs,
        Err(err) => return problems.push(format!("list organizations: {err}")),
    };
    let none = Settings::new();
    let (mut orgs_skipped, mut without_archive) = (0, 0);
    'orgs: for org_id in &orgs {
        let own = settings.get(org_id).unwrap_or(&none);
        let events_days = window_days(own, "retention.runEventsDays");
        let scope = OrgScope {
            org_id,
            archive_events: archives_run_events(own),
            events_cutoff: events_days.map_or(DateTime::UNIX_EPOCH, |days| {
                Utc::now() - ChronoDuration::days(days)
            }),
        };
        let mut skipped = false;
        for (position, table) in TABLES.into_iter().enumerate() {
            if *stopping.borrow() {
                break 'orgs;
            }
            let Some(days) = window_days(own, table.window_key()) else {
                skipped = true;
                continue;
            };
            let cutoff = (days > 0).then(|| Utc::now() - ChronoDuration::days(days));
            let (rows, result) = purge_table(pool, &scope, table, cutoff, stopping).await;
            let label = format!("{org_id}/{}", table.name());
            if rows > 0 {
                tracing::info!(scope = %label, rows, ?cutoff, "retention purged expired rows");
                done.rows.insert(label.clone(), rows);
                if table == Table::MemoryEntries {
                    audit_memory_purge(pool, org_id, rows, cutoff).await;
                }
            }
            let Err(failure) = result else { continue };
            skipped = true;
            FAILURES[position].fetch_add(1, Ordering::Relaxed);
            match failure {
                // A setting that waits for an object store is not an outage.
                Failure::NoArchive => without_archive += 1,
                Failure::Other(problem) => problems.push(format!("{label}: {problem}")),
            }
        }
        orgs_skipped += u64::from(skipped);
    }
    ORGS_SKIPPED.store(orgs_skipped, Ordering::Relaxed);
    if without_archive > 0 {
        tracing::warn!(
            orgs = without_archive,
            "keeping run events: {ARCHIVE_NEEDS_STORE}"
        );
    }
}

/// Rows gone, also when a later batch failed.
async fn purge_table(
    pool: &PgPool,
    scope: &OrgScope<'_>,
    table: Table,
    cutoff: Option<DateTime<Utc>>,
    stopping: &watch::Receiver<bool>,
) -> (u64, Result<(), Failure>) {
    let mut total = 0;
    for _ in 0..MAX_BATCHES {
        match purge_batch(pool, scope, table, cutoff).await {
            Ok(deleted) => {
                total += deleted;
                if deleted < BATCH_ROWS as u64 || *stopping.borrow() {
                    break;
                }
            }
            Err(failure) => return (total, Err(failure)),
        }
    }
    (total, Ok(()))
}

async fn purge_batch(
    pool: &PgPool,
    scope: &OrgScope<'_>,
    table: Table,
    cutoff: Option<DateTime<Utc>>,
) -> Result<u64, Failure> {
    let org = scope.org_id;
    if table == Table::MemoryEntries {
        return Ok(db::delete_expired_memory_entries(pool, org, cutoff, BATCH_ROWS).await?);
    }
    let Some(cutoff) = cutoff else { return Ok(0) };
    Ok(match table {
        Table::RunEvents if scope.archive_events => archive_run_events(pool, org, cutoff).await?,
        Table::RunEvents => db::delete_expired_run_events(pool, org, cutoff, BATCH_ROWS).await?,
        Table::AuditLogs => db::delete_expired_audit_logs(pool, org, cutoff, BATCH_ROWS).await?,
        Table::UsageEvents => {
            db::delete_expired_usage_events(pool, org, cutoff, BATCH_ROWS).await?
        }
        Table::DeadLetters => {
            db::delete_expired_dead_letters(pool, org, cutoff, BATCH_ROWS).await?
        }
        Table::Runs => purge_runs(pool, scope, cutoff).await?,
        Table::TriggerEvents => {
            db::delete_expired_orphan_trigger_events(pool, org, cutoff, BATCH_ROWS).await? as u64
        }
        // A lapsed dedupe window blocks nothing, so it goes as soon as it ends.
        Table::TriggerResourceDedupes => {
            db::delete_expired_trigger_resource_dedupes(pool, org, Utc::now(), BATCH_ROWS).await?
        }
        Table::RecoveryFeedback => {
            db::delete_expired_recovery_feedback(pool, org, cutoff, BATCH_ROWS).await?
        }
        Table::MemoryEntries => 0,
    })
}

/// The runs stay locked until they are deleted, so none can become the source of
/// a new run in between. One that got a child just before its lock stays, and
/// the next ones take its place: a short batch reads as the end of the backlog.
async fn purge_runs(
    pool: &PgPool,
    scope: &OrgScope<'_>,
    cutoff: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let mut wanted = BATCH_ROWS;
    let mut total = 0;
    while wanted > 0 {
        let ids = db::lock_expired_runs(
            &mut tx,
            scope.org_id,
            cutoff,
            scope.archive_events,
            scope.events_cutoff,
            wanted,
        )
        .await?;
        if ids.is_empty() {
            break;
        }
        let deleted = db::delete_locked_runs(&mut tx, scope.org_id, &ids).await?;
        total += deleted;
        if deleted == 0 || (ids.len() as i64) < wanted {
            break;
        }
        wanted -= deleted as i64;
    }
    tx.commit().await?;
    Ok(total)
}

async fn audit_memory_purge(pool: &PgPool, org_id: &str, rows: u64, cutoff: Option<DateTime<Utc>>) {
    let mut metadata = json!({ "entries": rows, "reason": "retention" });
    if let Some(cutoff) = cutoff {
        metadata["cutoffAt"] = json!(cutoff.to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    let written = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &Uuid::new_v4().to_string(),
            org_id,
            user_id: Some("system:memory-purge"),
            action: "memory.bulk.purged",
            target_type: Some("org"),
            target_id: Some(org_id),
            metadata: &metadata,
        },
    )
    .await;
    if let Err(err) = written {
        tracing::error!(error = %err, org_id, "memory purge audit failed");
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchivedEvent<'a> {
    actor: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<&'a str>,
    payload: Option<&'a RawValue>,
    run_id: &'a str,
    seq: i64,
    #[serde(rename = "type")]
    event_type: &'a str,
}

/// Exports one batch and deletes exactly the rows of the stored object.
async fn archive_run_events(
    pool: &PgPool,
    org_id: &str,
    cutoff: DateTime<Utc>,
) -> Result<u64, Failure> {
    let configured = objectstore::configured();
    let limit = if configured { BATCH_ROWS } else { 1 };
    let rows = db::select_expired_run_events(pool, org_id, cutoff, limit).await?;
    let Some(first) = rows.first() else {
        return Ok(0);
    };
    if !configured {
        return Err(Failure::NoArchive);
    }
    let key = format!(
        "orgs/{org_id}/archive/run-events/{}/{}.jsonl",
        cutoff.format("%Y-%m-%d"),
        first.id
    );
    let mut body = Vec::new();
    for row in &rows {
        let record = ArchivedEvent {
            actor: &row.actor,
            created_at: row.created_at.map(format_rfc3339_nano),
            id: &row.id,
            node_id: row.node_id.as_deref(),
            payload: row.payload.as_ref().map(|payload| &*payload.0),
            run_id: &row.run_id,
            seq: row.seq,
            event_type: &row.event_type,
        };
        serde_json::to_writer(&mut body, &record)
            .map_err(|err| Failure::Other(format!("encode archived run event: {err}")))?;
        body.push(b'\n');
    }
    let stored = objectstore::put(&key, &body, "application/x-ndjson").await;
    if !stored.ok {
        return Err(Failure::Other(format!(
            "archive run events: {}",
            stored.error
        )));
    }
    let ids: Vec<String> = rows.into_iter().map(|row| row.id).collect();
    Ok(db::delete_run_events_by_id(pool, &ids).await?)
}

/* ------------------------------ Stored files ------------------------------ */

#[derive(Default)]
struct FileDeletes {
    next: usize,
    deleted: Vec<String>,
    failed: usize,
    first_error: Option<String>,
}

impl FileDeletes {
    fn store_is_down(&self) -> bool {
        self.deleted.is_empty() && self.failed >= FILE_OUTAGE_FAILURES
    }
}

/// Deletes the files whose run or event is gone. A row leaves only after its
/// file is confirmed gone, so a crash or an outage costs a retry.
async fn sweep_files(
    pool: &PgPool,
    stopping: &watch::Receiver<bool>,
) -> Result<usize, (usize, String)> {
    let (location, problem) = match objectstore::locate(false).await {
        Ok(location) => (location, None),
        Err(_) if !objectstore::configured() => (String::new(), None),
        Err((prefix, problem)) if prefix.is_empty() => return Err((0, problem)),
        Err((prefix, problem)) => (prefix, Some(problem)),
    };
    let deadline = Instant::now() + FILE_PASS_LIMIT;
    let (mut deleted, mut failed, mut elsewhere) = (0, 0, 0);
    let mut first_error = None;
    for _ in 0..MAX_BATCHES {
        if *stopping.borrow() || Instant::now() >= deadline {
            break;
        }
        let claimed = claim_files(pool, &location, problem.as_deref())
            .await
            .map_err(|problem| (deleted, problem))?;
        let last = (claimed.len() as i64) < FILE_BATCH;
        let (due, other): (Vec<_>, Vec<_>) = claimed
            .into_iter()
            .filter(|row| row.orphaned)
            .partition(|row| row.reachable);
        elsewhere += other.len();
        let result = delete_files(&due, deadline, stopping).await;
        failed += result.failed;
        let down = result.store_is_down();
        first_error = first_error.or(result.first_error);
        if !result.deleted.is_empty() {
            db::delete_stored_objects(pool, &result.deleted)
                .await
                .map_err(|err| (deleted, format!("record deleted files: {err}")))?;
            deleted += result.deleted.len();
        }
        if last || down {
            break;
        }
    }
    if deleted > 0 {
        tracing::info!(count = deleted, "retention deleted stored files");
    }
    if elsewhere > 0 {
        let provider = objectstore::provider();
        tracing::warn!(
            count = elsewhere,
            provider,
            "keeping files of another object store"
        );
    }
    match first_error {
        None => Ok(deleted),
        Some(error) => Err((
            deleted,
            format!("{failed} stored files could not be deleted: {error}"),
        )),
    }
}

/// Leases the due rows in one short transaction, so no lock is held while the
/// store answers. With `problem`, `location` is only a prefix, and a file that
/// belongs there fails the claim and stays due.
async fn claim_files(
    pool: &PgPool,
    location: &str,
    problem: Option<&str>,
) -> Result<Vec<ClaimedStoredObject>, String> {
    let failed = |err: sqlx::Error| format!("claim stored files: {err}");
    let mut tx = pool.begin().await.map_err(failed)?;
    let ids = db::lock_due_stored_objects(&mut tx, FILE_BATCH)
        .await
        .map_err(failed)?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let claimed = db::claim_stored_objects(&mut tx, objectstore::provider(), location, &ids)
        .await
        .map_err(failed)?;
    if let Some(problem) = problem
        && claimed
            .iter()
            .any(|row| row.orphaned && row.location.starts_with(location))
    {
        return Err(format!("locate object store: {problem}"));
    }
    tx.commit().await.map_err(failed)?;
    Ok(claimed)
}

/// A row that this does not reach stays leased and comes back in a later pass.
async fn delete_files(
    rows: &[ClaimedStoredObject],
    deadline: Instant,
    stopping: &watch::Receiver<bool>,
) -> FileDeletes {
    let state = Mutex::new(FileDeletes::default());
    let lock = || {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    let take = || {
        let mut state = lock();
        if *stopping.borrow() || Instant::now() >= deadline || state.store_is_down() {
            return None;
        }
        state.next += 1;
        rows.get(state.next - 1)
    };
    join_all((0..FILE_DELETERS.min(rows.len())).map(|_| async {
        while let Some(row) = take() {
            let result = delete_file(row).await;
            let mut state = lock();
            match result {
                Ok(()) => state.deleted.push(row.id.clone()),
                Err(problem) => {
                    state.failed += 1;
                    state.first_error.get_or_insert(problem);
                }
            }
        }
    }))
    .await;
    state
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn delete_file(row: &ClaimedStoredObject) -> Result<(), String> {
    let folder = if row.root_run_id.is_some() {
        "pdf"
    } else {
        "email"
    };
    // The table checks this too; archives and other tenants must stay out of
    // reach even of a hand-edited row.
    if !row
        .object_key
        .starts_with(&format!("orgs/{}/{folder}/", row.org_id))
    {
        return Err("stored object key is outside its owner's folder".to_owned());
    }
    let delete = objectstore::delete(&row.location, &row.object_key);
    tokio::time::timeout(FILE_DELETE_TIMEOUT, delete)
        .await
        .unwrap_or_else(|_| Err("object store delete timed out".to_owned()))
}
