//! Supervised background maintenance, scheduler, stalled-node reaper, subworkflow reconciler,
//! replay campaign pump, retention, memory consent purge, run-summary memory, calibration,
//! upstream health poller, auto-healing watcher, and `GateHub` LISTEN loops.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use http::Method;
use janusly_core::config::ReaperConfig;
use janusly_core::cron;
use janusly_core::dag_exec::ExecError;
use janusly_core::orgconfig::{get_definition, resolve_one};
use janusly_core::secretstore::CredentialMasterKeyRing;
use janusly_core::upstream_feed::{is_degraded_status, parse_feed};
use janusly_core::wire::format_rfc3339_nano;
use janusly_core::workflow::parse_workflow;
use janusly_db::background_loops as db_bg;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::dag_worker::{self as db_dw, ClaimedNodeRow};
use janusly_db::run_lifecycle as db_rl;
use janusly_db::workflow_meta as db_meta;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::ai_runtime::{MemoryCommitInput, memory_commit, memory_enabled};
use crate::dag_engine::DagEngine;
use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::run_engine::{
    RawStartInput, RedriveOptions, after_run_settled, redrive_dead_letter_with_options, start_run,
};

const GATE_NOTIFY_CHANNEL: &str = "janusly_agent_gate";
const CALIBRATION_WINDOW_DAYS: i32 = 30;
const CALIBRATION_MIN_SAMPLES: usize = 10;
const DEFAULT_RETENTION_DAYS: i64 = 30;
const DEFAULT_AGENT_SESSION_RETENTION_DAYS: i64 = 30;

/* -------------------------- Sweep Health Registry ------------------------- */

#[derive(Debug, Clone, Default)]
pub struct SweepStatus {
    pub last_started_at: Option<String>,
    pub last_succeeded_at: Option<String>,
    pub last_error: Option<String>,
    pub last_duration_ms: u64,
    pub runs: u64,
    pub failures: u64,
}

#[derive(Debug, Clone, Default)]
pub struct SweepHealthRegistry {
    inner: Arc<Mutex<HashMap<String, SweepStatus>>>,
}

impl SweepHealthRegistry {
    pub fn record_pass(&self, name: &str, started: Instant, err: Option<&str>) {
        let now_str = format_rfc3339_nano(Utc::now());
        let dur_ms = started.elapsed().as_millis() as u64;
        if let Ok(mut map) = self.inner.lock() {
            let entry = map.entry(name.to_owned()).or_default();
            entry.last_started_at = Some(now_str.clone());
            entry.last_duration_ms = dur_ms;
            entry.runs = entry.runs.saturating_add(1);
            match err {
                None => {
                    entry.last_succeeded_at = Some(now_str);
                    entry.last_error = None;
                }
                Some(msg) => {
                    entry.failures = entry.failures.saturating_add(1);
                    entry.last_error = Some(msg.to_owned());
                }
            }
        }
    }

    pub fn snapshot(&self) -> HashMap<String, SweepStatus> {
        self.inner.lock().map(|m| m.clone()).unwrap_or_default()
    }
}

/* -------------------------- Agent Gate Hub -------------------------------- */

#[derive(Debug, Clone)]
pub struct GateHub {
    tx: broadcast::Sender<String>,
}

impl Default for GateHub {
    fn default() -> Self {
        Self::new()
    }
}

impl GateHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.tx.subscribe()
    }

    pub async fn listen_loop(&self, pool: &PgPool, mut shutdown_rx: watch::Receiver<bool>) {
        while !*shutdown_rx.borrow() {
            match self.listen_once(pool, &mut shutdown_rx).await {
                Ok(()) => return,
                Err(err) => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                    tracing::warn!(error = %err, "agent-gate-hub listener lost; retrying");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                        _ = shutdown_rx.changed() => {}
                    }
                }
            }
        }
    }

    async fn listen_once(
        &self,
        pool: &PgPool,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), sqlx::Error> {
        let mut listener = PgListener::connect_with(pool).await?;
        listener.listen(GATE_NOTIFY_CHANNEL).await?;
        loop {
            tokio::select! {
                notif = listener.recv() => {
                    let n = notif?;
                    let _ = self.tx.send(n.payload().to_owned());
                }
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        return Ok(());
                    }
                }
            }
        }
    }
}

/* ------------------------- Background Supervisor -------------------------- */

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub instance_id: String,
    pub build_commit: String,
    pub worker_concurrency: usize,
    pub poll_interval: Duration,
    pub reaper: ReaperConfig,
    pub retention_days: i64,
    pub enable_gate_hub: bool,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            instance_id: format!("janusly-{}", Uuid::new_v4()),
            build_commit: String::new(),
            worker_concurrency: 4,
            poll_interval: Duration::from_millis(250),
            reaper: ReaperConfig::default(),
            retention_days: retention_days_from_env(),
            enable_gate_hub: false,
        }
    }
}

/// Supervises every background loop in the single-binary runtime and guarantees
/// deterministic graceful drain before PostgreSQL pools close.
pub struct BackgroundSupervisor {
    shutdown_tx: watch::Sender<bool>,
    handles: Vec<(String, JoinHandle<()>)>,
    pub sweeps: SweepHealthRegistry,
    pub gate_hub: GateHub,
}

impl BackgroundSupervisor {
    pub fn start_all(
        api_pool: PgPool,
        worker_pool: PgPool,
        engine: DagEngine,
        cfg: SupervisorConfig,
    ) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let engine = engine.with_reaper_threshold(cfg.reaper.effective_threshold());
        let sweeps = SweepHealthRegistry::default();
        let gate_hub = GateHub::new();
        let mut sup = Self {
            shutdown_tx,
            handles: Vec::new(),
            sweeps: sweeps.clone(),
            gate_hub: gate_hub.clone(),
        };

        // 1. DAG workers (LISTEN + wakeup sweeper + N workers)
        {
            let eng = engine.clone();
            let rx = shutdown_rx.clone();
            let conc = cfg.worker_concurrency;
            let poll = cfg.poll_interval;
            sup.spawn_supervised("workers", rx, move |r| {
                let eng = eng.clone();
                async move { eng.run_workers(r, conc, poll).await }
            });
        }

        // 2. Worker heartbeat
        {
            let eng = engine.clone();
            let rx = shutdown_rx.clone();
            let iid = cfg.instance_id.clone();
            let conc = cfg.worker_concurrency as i32;
            let commit = cfg.build_commit.clone();
            sup.spawn_supervised("worker-heartbeat", rx, move |r| {
                let eng = eng.clone();
                let iid = iid.clone();
                let commit = commit.clone();
                async move {
                    let c = (!commit.is_empty()).then_some(commit);
                    eng.run_worker_heartbeat(r, iid, conc, c).await
                }
            });
        }

        // 3. Replay campaign pump
        sup.spawn_periodic(
            "replay-campaign-pump",
            cfg.poll_interval,
            shutdown_rx.clone(),
            {
                let p = worker_pool.clone();
                let sw = sweeps.clone();
                let eng = engine.clone();
                move || {
                    let eng = eng.clone();
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let mut err_msg = None;
                        for _ in 0..32 {
                            match process_due_replay_campaign_step(&p, eng.master_keys()).await {
                                Ok(true) => continue,
                                Ok(false) => break,
                                Err(e) => {
                                    err_msg = Some(e);
                                    break;
                                }
                            }
                        }
                        sw.record_pass("replay-campaign-pump", started, err_msg.as_deref());
                    }
                }
            },
        );

        // 4. Retention sweep
        sup.spawn_periodic(
            "retention",
            Duration::from_secs(3600),
            shutdown_rx.clone(),
            {
                let p = worker_pool.clone();
                let sw = sweeps.clone();
                let days = cfg.retention_days;
                move || {
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res = run_retention_sweep_once(&p, days).await;
                        sw.record_pass("retention", started, res.err().as_deref());
                    }
                }
            },
        );

        // 5. Upstream health poller
        sup.spawn_periodic(
            "upstream-health",
            Duration::from_secs(60),
            shutdown_rx.clone(),
            {
                let p = api_pool.clone();
                let sw = sweeps.clone();
                move || {
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res = sweep_upstream_health_once(&p).await;
                        sw.record_pass("upstream-health", started, res.err().as_deref());
                    }
                }
            },
        );

        // 6. Subworkflow terminal reconciler
        sup.spawn_periodic(
            "subworkflow-reconciler",
            Duration::from_secs(60),
            shutdown_rx.clone(),
            {
                let p = worker_pool.clone();
                let sw = sweeps.clone();
                move || {
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res = reconcile_subworkflow_terminals_once(&p).await;
                        sw.record_pass("subworkflow-reconciler", started, res.err().as_deref());
                    }
                }
            },
        );

        // 7. Schedule sweep
        sup.spawn_periodic("schedule", Duration::from_secs(15), shutdown_rx.clone(), {
            let p = worker_pool.clone();
            let sw = sweeps.clone();
            move || {
                let p = p.clone();
                let sw = sw.clone();
                async move {
                    let started = Instant::now();
                    let res = sweep_due_schedules_once(&p).await;
                    sw.record_pass("schedule", started, res.err().as_deref());
                }
            }
        });

        // 8. Auto-healing sweep
        sup.spawn_periodic(
            "auto-healing",
            Duration::from_secs(300),
            shutdown_rx.clone(),
            {
                let p = worker_pool.clone();
                let sw = sweeps.clone();
                move || {
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res = sweep_auto_healing_once(&p).await;
                        sw.record_pass("auto-healing", started, res.err().as_deref());
                    }
                }
            },
        );

        // 9. Confidence calibration sweep
        sup.spawn_periodic(
            "calibration",
            Duration::from_secs(24 * 3600),
            shutdown_rx.clone(),
            {
                let p = worker_pool.clone();
                let sw = sweeps.clone();
                move || {
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res = run_calibration_sweep_once(&p).await;
                        sw.record_pass("calibration", started, res.err().as_deref());
                    }
                }
            },
        );

        // 10. Memory consent purge sweep
        sup.spawn_periodic(
            "memory-consent-purge",
            Duration::from_secs(3600),
            shutdown_rx.clone(),
            {
                let p = worker_pool.clone();
                let sw = sweeps.clone();
                move || {
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res =
                            sweep_memory_consent_purges_once(&p, memory_purge_delay_from_env())
                                .await;
                        sw.record_pass("memory-consent-purge", started, res.err().as_deref());
                    }
                }
            },
        );

        // 11. Run summary memory sweep
        sup.spawn_periodic(
            "run-summary-memory",
            Duration::from_secs(1),
            shutdown_rx.clone(),
            {
                let p = worker_pool.clone();
                let sw = sweeps.clone();
                move || {
                    let p = p.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res = process_run_summary_memory_once(&p).await;
                        sw.record_pass("run-summary-memory", started, res.err().as_deref());
                    }
                }
            },
        );

        // 12. Stalled-node reaper
        sup.spawn_periodic(
            "stalled-node-reaper",
            cfg.reaper.interval,
            shutdown_rx.clone(),
            {
                let eng = engine.clone();
                let sw = sweeps.clone();
                let threshold = cfg.reaper.effective_threshold();
                move || {
                    let eng = eng.clone();
                    let sw = sw.clone();
                    async move {
                        let started = Instant::now();
                        let res = reap_stalled_nodes_once(&eng, threshold, 50).await;
                        sw.record_pass("stalled-node-reaper", started, res.err().as_deref());
                    }
                }
            },
        );

        // Optional: Agent GateHub LISTEN
        if cfg.enable_gate_hub {
            let hub = gate_hub.clone();
            let p = api_pool.clone();
            let rx = shutdown_rx.clone();
            sup.spawn_supervised("agent-gate-hub", rx, move |r| {
                let hub = hub.clone();
                let p = p.clone();
                async move { hub.listen_loop(&p, r).await }
            });
        }

        sup
    }

    fn spawn_supervised<F, Fut>(
        &mut self,
        name: &str,
        mut shutdown_rx: watch::Receiver<bool>,
        factory: F,
    ) where
        F: Fn(watch::Receiver<bool>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let label = name.to_owned();
        let handle = tokio::spawn(async move {
            while !*shutdown_rx.borrow() {
                let rx = shutdown_rx.clone();
                let inner = tokio::spawn(factory(rx));
                match inner.await {
                    Ok(()) => return,
                    Err(join_err) => {
                        tracing::error!(loop_name = %label, error = %join_err, "supervised loop panicked; restarting");
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                            res = shutdown_rx.changed() => {
                                if res.is_err() || *shutdown_rx.borrow() {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        });
        self.handles.push((name.to_owned(), handle));
    }

    fn spawn_periodic<F, Fut>(
        &mut self,
        name: &str,
        every: Duration,
        mut shutdown_rx: watch::Receiver<bool>,
        tick_fn: F,
    ) where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let label = name.to_owned();
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(every.max(Duration::from_millis(50)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate tick at t=0 so startup isn't flooded.
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let inner = tokio::spawn(tick_fn());
                        if let Err(err) = inner.await {
                            tracing::error!(loop_name = %label, error = %err, "periodic sweep panicked");
                        }
                    }
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            return;
                        }
                    }
                }
            }
        });
        self.handles.push((name.to_owned(), handle));
    }

    /// Signals every supervised loop to stop immediately without waiting for join.
    pub fn signal_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Signals every supervised loop to stop and awaits full drain before pools close.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for (name, handle) in self.handles {
            if let Err(err) = handle.await {
                tracing::warn!(loop_name = %name, error = %err, "supervised loop join error on shutdown");
            }
        }
    }

    /// Signals every supervised loop to stop, waits up to `timeout` for graceful drain,
    /// and aborts any remaining handles before returning so detached tasks never touch closed pools.
    pub async fn shutdown_with_timeout(self, timeout: Duration) {
        let _ = self.shutdown_tx.send(true);
        let deadline = tokio::time::Instant::now() + timeout;
        for (name, mut handle) in self.handles {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                tracing::warn!(loop_name = %name, "shutdown drain timeout elapsed; aborting loop");
                handle.abort();
                continue;
            }
            match tokio::time::timeout(remaining, &mut handle).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(loop_name = %name, error = %err, "supervised loop join error on shutdown");
                }
                Err(_) => {
                    tracing::warn!(loop_name = %name, "shutdown drain timeout elapsed; aborting loop");
                    handle.abort();
                }
            }
        }
    }
}

/* ------------------------ Config Helpers ---------------------------------- */

pub fn retention_days_from_env() -> i64 {
    std::env::var("JANUSLY_RETENTION_DELETED_WORKFLOWS_DAYS")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|d| *d >= 1)
        .unwrap_or(DEFAULT_RETENTION_DAYS)
}

pub fn memory_purge_delay_from_env() -> Duration {
    std::env::var("JANUSLY_MEMORY_PURGE_DELAY_HOURS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|h| *h <= 24 * 30)
        .map(|h| Duration::from_secs(h * 3600))
        .unwrap_or_else(|| Duration::from_secs(7 * 24 * 3600))
}

async fn load_org_number(pool: &PgPool, org_id: &str, key: &str) -> Option<i64> {
    let rows = db_meta::list_org_config_rows(pool, org_id).await.ok()?;
    let mut tenant = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    get_definition(key)
        .map(|def| resolve_one(def, &tenant, &lookup_env).0)
        .and_then(|v| v.as_i64())
}

async fn load_org_bool(pool: &PgPool, org_id: &str, key: &str) -> bool {
    let rows = db_meta::list_org_config_rows(pool, org_id)
        .await
        .unwrap_or_default();
    let mut tenant = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    get_definition(key)
        .map(|def| resolve_one(def, &tenant, &lookup_env).0)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/* ------------------------ 1. Schedule Sweep ------------------------------- */

pub async fn sweep_due_schedules_once(pool: &PgPool) -> Result<(usize, usize), String> {
    let now = Utc::now();
    let lease = now + ChronoDuration::minutes(1);
    let due = db_bg::claim_due_schedule_entries(pool, now, lease, 200)
        .await
        .map_err(|e| format!("claim due schedules: {e}"))?;
    let mut fired = 0usize;
    let mut dropped = 0usize;
    let mut failed: Vec<String> = Vec::new();
    for entry in due {
        match fire_schedule_entry(pool, &entry, now).await {
            Ok(true) => fired += 1,
            Ok(false) => dropped += 1,
            Err(err) => failed.push(err),
        }
    }
    if let Some(first) = failed.first() {
        return Err(format!(
            "{} schedule ticks failed and will retry: {first}",
            failed.len()
        ));
    }
    Ok((fired, dropped))
}

async fn audit_dropped_tick(pool: &PgPool, entry: &db_bg::ClaimedScheduleEntryRow, reason: &str) {
    let metadata = json!({
        "workflowId": entry.workflow_id,
        "nodeId": entry.node_id,
        "status": reason,
        "reason": reason,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &Uuid::new_v4().to_string(),
            org_id: &entry.org_id,
            user_id: Some("system:scheduler"),
            action: "schedule.tick.dropped",
            target_type: Some("workflow"),
            target_id: Some(&entry.workflow_id),
            metadata: &metadata,
        },
    )
    .await;
}

/// Handles one due tick and reports whether a run started. An error is
/// transient: the tick keeps its claim and retries after the lease.
async fn fire_schedule_entry(
    pool: &PgPool,
    entry: &db_bg::ClaimedScheduleEntryRow,
    now: DateTime<Utc>,
) -> Result<bool, String> {
    let Ok(_sched) = cron::parse(&entry.cron_expression) else {
        let _ = db_bg::disable_schedule_entry(pool, &entry.id).await;
        let audit_id = Uuid::new_v4().to_string();
        let meta = json!({ "reason": "invalid_cron", "workflowId": entry.workflow_id });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &entry.org_id,
                user_id: Some("system:scheduler"),
                action: "schedule.entry.disabled",
                target_type: Some("schedule_entry"),
                target_id: Some(&entry.id),
                metadata: &meta,
            },
        )
        .await;
        return Ok(false);
    };
    let Some(next) = cron::next_fires(&entry.cron_expression, now, 1)
        .into_iter()
        .next()
    else {
        let _ = db_bg::disable_schedule_entry(pool, &entry.id).await;
        return Ok(false);
    };

    // Check workflow active & non-deleted; paused workflows drop the tick loudly.
    let wf_state = db_bg::get_workflow_state_for_schedule(pool, &entry.org_id, &entry.workflow_id)
        .await
        .map_err(|e| format!("read schedule workflow state: {e}"))?;
    let Some(wf_state) = wf_state else {
        let _ = db_bg::disable_schedule_entry(pool, &entry.id).await;
        return Ok(false);
    };
    if wf_state.deleted_at.is_some() || wf_state.status != "active" {
        let advanced =
            db_bg::advance_schedule_entry(pool, &entry.id, next, now, "", entry.claimed_due_at)
                .await
                .unwrap_or(0);
        if advanced > 0 {
            audit_dropped_tick(pool, entry, &wf_state.status).await;
        }
        return Ok(false);
    }

    let Some(ver) = db_rl::get_workflow_version_by_id(
        pool,
        &entry.org_id,
        &entry.workflow_id,
        &entry.workflow_version_id,
    )
    .await
    .map_err(|e| format!("load schedule workflow version: {e}"))?
    else {
        let _ = db_bg::disable_schedule_entry(pool, &entry.id).await;
        return Ok(false);
    };
    let Ok(wf) = parse_workflow(ver.dag_json.0.get().as_bytes()) else {
        let _ = db_bg::disable_schedule_entry(pool, &entry.id).await;
        return Ok(false);
    };
    let due_at = entry.due_at.unwrap_or(now);
    let idem_key = format!("schedule:{}:{}", entry.id, due_at.to_rfc3339());
    let run_res = start_run(
        pool,
        RawStartInput {
            org_id: &entry.org_id,
            workflow: &wf,
            workflow_version_id: &entry.workflow_version_id,
            input: Some(json!({
                "scheduledAt": due_at.to_rfc3339(),
                "cronExpression": entry.cron_expression,
                "nodeId": entry.node_id,
            })),
            created_by: "system:scheduler",
            started_by: "system:scheduler",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: &idem_key,
            idempotency_request_hash: "",
            idempotency_actor: "system:scheduler",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await;

    let run_id = match run_res {
        Ok(id) => id,
        Err(crate::run_engine::RawStartError::IdempotencyReplay { run_id, .. }) => run_id,
        Err(crate::run_engine::RawStartError::InputInvalid(_)) => {
            // The document refuses this input on every attempt: drop the tick.
            let advanced =
                db_bg::advance_schedule_entry(pool, &entry.id, next, now, "", entry.claimed_due_at)
                    .await
                    .map_err(|e| format!("advance schedule entry {}: {e}", entry.id))?;
            if advanced > 0 {
                audit_dropped_tick(pool, entry, "input_invalid").await;
            }
            return Ok(false);
        }
        Err(err) => return Err(format!("start scheduled run: {err:?}")),
    };
    db_bg::advance_schedule_entry(pool, &entry.id, next, now, &run_id, entry.claimed_due_at)
        .await
        .map_err(|e| format!("advance schedule entry {}: {e}", entry.id))?;
    Ok(true)
}

/* ----------------------- 2. Stalled Node Reaper --------------------------- */

pub async fn reap_stalled_nodes_once(
    engine: &DagEngine,
    threshold: Duration,
    batch_size: i64,
) -> Result<usize, String> {
    let rows = db_bg::find_stalled_running_nodes(
        engine.pool(),
        threshold.as_secs_f64(),
        batch_size.max(1),
    )
    .await
    .map_err(|e| format!("find stalled nodes: {e}"))?;

    let mut reaped = 0usize;
    let minutes = (threshold.as_secs() / 60).max(1);
    for row in rows {
        let claim = ClaimedNodeRow {
            id: row.id.clone(),
            run_id: row.run_id.clone(),
            org_id: row.org_id.clone(),
            node_id: row.node_id.clone(),
            attempt: row.attempt,
            queue_publication_generation: row.queue_publication_generation,
            queue_wait_seconds: 0.0,
        };
        if row.run_status == "cancelled" {
            engine.cancel_claim(&claim).await;
            after_run_settled(engine.pool(), &row.run_id).await;
            reaped += 1;
            continue;
        }
        let since = row
            .heartbeat_at
            .or(row.started_at)
            .map(format_rfc3339_nano)
            .unwrap_or_else(|| "unknown".to_owned());
        let mut err = ExecError::coded(
            "worker_stalled",
            format!(
                "Node was left running since {since}, past the {minutes}-minute stall threshold — failed by the stalled-node reaper into the dead-letter queue."
            ),
        );
        err.name = "WorkerStalledError".to_owned();
        if engine.fail_node(&claim, None, &err).await.is_ok() {
            after_run_settled(engine.pool(), &row.run_id).await;
            reaped += 1;
        }
    }
    Ok(reaped)
}

/* ------------------- 3. Subworkflow Terminal Reconciler ------------------- */

pub async fn reconcile_subworkflow_terminals_once(pool: &PgPool) -> Result<usize, String> {
    let now = Utc::now();
    let lease = now + ChronoDuration::seconds(60);
    let due = db_bg::claim_due_parent_notifications(pool, now, lease, 500)
        .await
        .map_err(|e| format!("claim due parent notifications: {e}"))?;
    let count = due.len();
    for row in due {
        after_run_settled(pool, &row.id).await;
    }
    Ok(count)
}

/* ---------------------- 4. Replay Campaign Pump --------------------------- */

pub async fn process_due_replay_campaign_step(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
) -> Result<bool, String> {
    let Some(campaign) = db_bg::claim_due_replay_campaign(pool)
        .await
        .map_err(|e| format!("claim replay campaign: {e}"))?
    else {
        return Ok(false);
    };

    let claim_token = Uuid::new_v4().to_string();
    let Some(item) = db_bg::claim_next_replay_campaign_item(pool, &campaign.id, &claim_token)
        .await
        .map_err(|e| format!("claim campaign item: {e}"))?
    else {
        if let Ok(Some(done)) =
            db_bg::complete_replay_campaign_if_exhausted(pool, &campaign.id).await
        {
            audit_campaign_completed(pool, &done).await;
        }
        return Ok(true);
    };

    // Hold campaign at this item if its workflow is paused.
    if let Ok(Some(wf_status)) =
        db_bg::get_dead_letter_workflow_status(pool, &campaign.org_id, &item.dead_letter_id).await
        && wf_status != "active"
    {
        let _ = db_bg::release_replay_campaign_item(pool, &item.id, &claim_token).await;
        return Ok(true);
    }

    let (status, err_text) = match redrive_dead_letter_with_options(
        pool,
        master_keys,
        &campaign.org_id,
        &item.dead_letter_id,
        RedriveOptions {
            actor: campaign.created_by.clone(),
            ..Default::default()
        },
    )
    .await
    {
        Ok(()) => ("replayed", None),
        Err(err) => ("failed", Some(format!("{err:?}"))),
    };

    let settled = db_bg::settle_replay_campaign_item(
        pool,
        &item.id,
        &claim_token,
        status,
        err_text.as_deref(),
    )
    .await
    .map_err(|e| format!("settle campaign item: {e}"))?;

    if settled > 0 {
        let audit_id = Uuid::new_v4().to_string();
        let action = if status == "replayed" {
            "recovery.campaign.item_replayed"
        } else {
            "recovery.campaign.item_failed"
        };
        let meta = json!({
            "campaignId": campaign.id,
            "position": item.position,
            "error": err_text,
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &campaign.org_id,
                user_id: Some(&campaign.created_by),
                action,
                target_type: Some("dlq"),
                target_id: Some(&item.dead_letter_id),
                metadata: &meta,
            },
        )
        .await;
    }

    if let Ok(Some(done)) = db_bg::complete_replay_campaign_if_exhausted(pool, &campaign.id).await {
        audit_campaign_completed(pool, &done).await;
    }
    Ok(true)
}

async fn audit_campaign_completed(pool: &PgPool, c: &db_bg::ReplayCampaignRow) {
    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "replayed": c.replayed_count,
        "failed": c.failed_count,
        "cancelled": c.cancelled_count,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &c.org_id,
            user_id: Some("system:replay-campaign"),
            action: "recovery.campaign.completed",
            target_type: Some("replay_campaign"),
            target_id: Some(&c.id),
            metadata: &meta,
        },
    )
    .await;
}

/* ------------------------- 5. Retention Sweep ----------------------------- */

#[derive(Debug, Default, Clone)]
pub struct RetentionSweepCounts {
    pub workflows_purged: i64,
    pub rate_windows_deleted: u64,
    pub sso_nonces_deleted: u64,
    pub worker_instances_deleted: u64,
    pub agent_sessions_deleted: u64,
}

pub async fn run_retention_sweep_once(
    pool: &PgPool,
    default_days: i64,
) -> Result<RetentionSweepCounts, String> {
    let mut counts = RetentionSweepCounts::default();
    let orgs = db_bg::list_orgs_with_soft_deleted_workflows(pool)
        .await
        .map_err(|e| format!("list soft-deleted workflow orgs: {e}"))?;
    for org_id in orgs {
        let days = load_org_number(pool, &org_id, "retention.deletedWorkflowsDays")
            .await
            .filter(|d| *d >= 1)
            .unwrap_or(default_days.max(1));
        let cutoff = Utc::now() - ChronoDuration::days(days);
        if let Ok(n) =
            db_bg::purge_expired_soft_deleted_workflows_for_org(pool, &org_id, cutoff).await
        {
            counts.workflows_purged += n;
        }
    }
    counts.rate_windows_deleted = db_bg::cleanup_expired_rate_windows(pool)
        .await
        .map_err(|e| format!("cleanup rate windows: {e}"))?;
    counts.sso_nonces_deleted = db_bg::cleanup_expired_sso_nonces(pool)
        .await
        .map_err(|e| format!("cleanup sso nonces: {e}"))?;
    counts.worker_instances_deleted = db_bg::delete_silent_worker_instances(pool)
        .await
        .map_err(|e| format!("cleanup silent workers: {e}"))?;
    let sess_cutoff = Utc::now() - ChronoDuration::days(DEFAULT_AGENT_SESSION_RETENTION_DAYS);
    counts.agent_sessions_deleted =
        db_bg::delete_expired_agent_sessions_batch(pool, sess_cutoff, 200)
            .await
            .map_err(|e| format!("cleanup agent sessions: {e}"))?;
    Ok(counts)
}

/* ----------------------- 6. Memory Consent Purge -------------------------- */

pub async fn sweep_memory_consent_purges_once(
    pool: &PgPool,
    delay: Duration,
) -> Result<usize, String> {
    let cutoff =
        Utc::now() - ChronoDuration::from_std(delay).unwrap_or_else(|_| ChronoDuration::days(7));
    let orgs = db_bg::list_memory_consent_revoked_orgs(pool, cutoff)
        .await
        .map_err(|e| format!("list revoked memory orgs: {e}"))?;
    let mut purged = 0usize;
    for row in orgs {
        let entries = db_bg::purge_memory_entries_for_org(pool, &row.org_id)
            .await
            .map_err(|e| format!("purge memory entries: {e}"))?;
        let experiences = db_bg::purge_authoring_experiences_for_org(pool, &row.org_id)
            .await
            .unwrap_or(0);
        if entries == 0 && experiences == 0 {
            continue;
        }
        purged += 1;
        let audit_id = Uuid::new_v4().to_string();
        let meta = json!({
            "entries": entries,
            "authoringExperiences": experiences,
            "reason": "consent_revoked",
            "revokedAt": row.updated_at.to_rfc3339(),
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &row.org_id,
                user_id: Some("system:memory-purge"),
                action: "memory.bulk.purged",
                target_type: Some("org"),
                target_id: Some(&row.org_id),
                metadata: &meta,
            },
        )
        .await;
    }
    Ok(purged)
}

/* ----------------------- 7. Run Summary Memory ---------------------------- */

pub async fn process_run_summary_memory_once(pool: &PgPool) -> Result<bool, String> {
    let lease_token = Uuid::new_v4().to_string();
    let Some(job) = db_bg::claim_run_summary_memory_job(pool, &lease_token, 30.0)
        .await
        .map_err(|e| format!("claim run summary job: {e}"))?
    else {
        return Ok(false);
    };

    let run = match db_dw::get_run_execution(pool, &job.run_id).await {
        Ok(Some(r)) if r.org_id == job.org_id => r,
        Ok(_) => {
            let _ = db_bg::complete_run_summary_memory_job(
                pool,
                &job.org_id,
                &job.run_id,
                &job.lease_token,
                "source_unavailable",
            )
            .await;
            return Ok(true);
        }
        Err(_) => {
            let delay =
                (1u64 << (job.attempts.saturating_sub(1).clamp(0, 8) as u32)).min(300) as f64;
            let _ = db_bg::retry_run_summary_memory_job(
                pool,
                &job.org_id,
                &job.run_id,
                &job.lease_token,
                delay,
                "source_read_failed",
            )
            .await;
            return Ok(true);
        }
    };

    if run.replay_mode.as_deref().is_some_and(|m| !m.is_empty())
        || (run.status != "succeeded" && run.status != "failed")
    {
        let _ = db_bg::complete_run_summary_memory_job(
            pool,
            &job.org_id,
            &job.run_id,
            &job.lease_token,
            "source_ineligible",
        )
        .await;
        return Ok(true);
    }
    if !memory_enabled(pool, &job.org_id).await {
        let _ = db_bg::complete_run_summary_memory_job(
            pool,
            &job.org_id,
            &job.run_id,
            &job.lease_token,
            "memory_disabled",
        )
        .await;
        return Ok(true);
    }
    if db_bg::has_run_summary_memory_entry(pool, &job.org_id, &job.run_id)
        .await
        .unwrap_or(false)
    {
        let _ = db_bg::complete_run_summary_memory_job(
            pool,
            &job.org_id,
            &job.run_id,
            &job.lease_token,
            "",
        )
        .await;
        return Ok(true);
    }

    let wf_id = run
        .input_json
        .as_ref()
        .and_then(|j| serde_json::from_str::<Value>(j.0.get()).ok())
        .and_then(|v| v.get("workflow")?.get("id")?.as_str().map(str::to_owned))
        .unwrap_or_default();
    let summary = format!(
        "Run {} for workflow {} finished with status {}.",
        job.run_id, wf_id, run.status
    );
    let committed = memory_commit(
        pool,
        MemoryCommitInput {
            org_id: job.org_id.clone(),
            workflow_id: wf_id,
            run_id: job.run_id.clone(),
            kind: "run_summary".to_owned(),
            content: summary,
            metadata: json!({ "status": run.status }),
            redacted_values: Vec::new(),
        },
    )
    .await;

    if committed {
        let _ = db_bg::complete_run_summary_memory_job(
            pool,
            &job.org_id,
            &job.run_id,
            &job.lease_token,
            "",
        )
        .await;
    } else {
        let delay = (1u64 << (job.attempts.saturating_sub(1).clamp(0, 8) as u32)).min(300) as f64;
        let _ = db_bg::retry_run_summary_memory_job(
            pool,
            &job.org_id,
            &job.run_id,
            &job.lease_token,
            delay,
            "commit_failed",
        )
        .await;
    }
    Ok(true)
}

/* --------------------- 8. Confidence Calibration -------------------------- */

fn fit_linear_calibration(samples: &[(f64, bool)]) -> Option<(f64, f64, f64)> {
    if samples.len() < CALIBRATION_MIN_SAMPLES {
        return None;
    }
    let n = samples.len() as f64;
    let sum_x: f64 = samples.iter().map(|(x, _)| *x).sum();
    let sum_y: f64 = samples
        .iter()
        .map(|(_, y)| if *y { 1.0 } else { 0.0 })
        .sum();
    let mean_x = sum_x / n;
    let mean_y = sum_y / n;
    let mut num = 0.0;
    let mut den = 0.0;
    for (x, y) in samples {
        let dx = x - mean_x;
        let dy = (if *y { 1.0 } else { 0.0 }) - mean_y;
        num += dx * dy;
        den += dx * dx;
    }
    let slope = if den > 1e-9 { num / den } else { 0.0 };
    if slope < 0.0 {
        return None;
    }
    let intercept = mean_y - slope * mean_x;
    Some((mean_y, slope, intercept))
}

pub async fn run_calibration_sweep_once(pool: &PgPool) -> Result<usize, String> {
    let mut written = 0usize;
    let mut after: Option<String> = None;
    loop {
        let orgs = db_bg::list_orgs_with_feedback(pool, CALIBRATION_WINDOW_DAYS, after.as_deref())
            .await
            .map_err(|e| format!("list feedback orgs: {e}"))?;
        if orgs.is_empty() {
            break;
        }
        for org_id in &orgs {
            if !load_org_bool(pool, org_id, "ai.confidenceCalibrationEnabled").await {
                continue;
            }
            let Ok(approaches) =
                db_bg::list_calibratable_approaches(pool, org_id, CALIBRATION_WINDOW_DAYS).await
            else {
                continue;
            };
            for approach in approaches {
                let Ok(rows) = db_bg::list_calibration_samples(
                    pool,
                    org_id,
                    &approach,
                    CALIBRATION_WINDOW_DAYS,
                )
                .await
                else {
                    continue;
                };
                let samples: Vec<(f64, bool)> = rows
                    .into_iter()
                    .filter_map(|r| r.raw_confidence.map(|c| (f64::from(c), r.accepted)))
                    .collect();
                let Some((accept_rate, slope, intercept)) = fit_linear_calibration(&samples) else {
                    continue;
                };
                if db_bg::upsert_confidence_calibration(
                    pool,
                    &Uuid::new_v4().to_string(),
                    org_id,
                    &approach,
                    accept_rate as f32,
                    samples.len() as i32,
                    slope as f32,
                    intercept as f32,
                )
                .await
                .is_ok()
                {
                    written += 1;
                }
            }
        }
        after = orgs.last().cloned();
    }
    Ok(written)
}

/* --------------------- 9. Upstream Health Poller -------------------------- */

pub async fn sweep_upstream_health_once(pool: &PgPool) -> Result<usize, String> {
    let sources = db_bg::claim_due_upstream_health_sources(pool, 100)
        .await
        .map_err(|e| format!("claim upstream sources: {e}"))?;
    let count = sources.len();
    for src in sources {
        let expected: Vec<String> = src
            .expected_components
            .0
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let (status, err_reason) = match fetch_http_target(
            &src.url,
            FetchOptions {
                method: Method::GET,
                headers: vec![("Accept".to_owned(), "application/json".to_owned())],
                body: None,
                timeout_ms: Some(10_000),
                max_response_bytes: Some(512 * 1024),
                max_redirects: Some(3),
                disable_redirects: false,
                discard_body: false,
                extra_sensitive_headers: Vec::new(),
                dispatched: None,
            },
        )
        .await
        {
            Ok(resp) => {
                let doc = serde_json::from_str::<Value>(&resp.body).ok();
                let parsed = parse_feed(&src.kind, &expected, doc.as_ref(), resp.status_code);
                let reason = (!parsed.reason.is_empty()).then(|| parsed.reason.to_owned());
                (parsed.status.to_owned(), reason)
            }
            Err(err) => ("unknown".to_owned(), Some(err.to_string())),
        };

        let probe_degraded = is_degraded_status(&status);
        let consecutive = if probe_degraded {
            src.consecutive_failures.saturating_add(1)
        } else {
            0
        };
        let now_degraded = probe_degraded && consecutive >= src.failure_threshold.max(1);
        let _ = db_bg::record_upstream_status(
            pool,
            &src.org_id,
            &src.id,
            &status,
            now_degraded,
            consecutive,
            err_reason.as_deref(),
        )
        .await;
    }
    Ok(count)
}

/* ------------------------ 10. Auto-Healing Watcher ------------------------ */

pub async fn sweep_auto_healing_once(pool: &PgPool) -> Result<(usize, usize), String> {
    let rows = db_rl::list_validating_auto_healing_runs(pool)
        .await
        .map_err(|e| format!("list validating healing runs: {e}"))?;
    let mut promoted = 0usize;
    let mut rejected = 0usize;
    for row in rows {
        let next_status = if row.run_status == "succeeded" {
            "validated"
        } else {
            "validation_failed"
        };
        let Ok(changed) = db_rl::set_auto_healing_validation_outcome(
            pool,
            &row.org_id,
            &row.id,
            next_status,
            row.validation_evidence_level.as_deref(),
        )
        .await
        else {
            continue;
        };
        if changed == 0 {
            continue;
        }
        if next_status == "validated" {
            promoted += 1;
        } else {
            rejected += 1;
            let audit_id = Uuid::new_v4().to_string();
            let _ = insert_audit_log_row(
                pool,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &row.org_id,
                    user_id: Some("system:auto-healing"),
                    action: "auto_healing.failed",
                    target_type: Some("auto_healing_run"),
                    target_id: Some(&row.id),
                    metadata: &json!({
                        "reason": "validation_failed",
                        "runStatus": row.run_status,
                    }),
                },
            )
            .await;
        }
    }
    Ok((promoted, rejected))
}
