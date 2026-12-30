use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::StreamExt;
use http::Method;
use janusly_core::ai::{STATE_JSON_MAX_BYTES, redact_sensitive_keys, safe_persist_payload};
use janusly_core::config::ReaperConfig;
use janusly_core::dag_exec::{
    AuthoredExpressions, ExecError, MAX_RECORDED_UNRESOLVED_PATHS, MIN_REDACTED_LENGTH,
    RenderOptions, RouterPlan, SecondPass, TextLimit, WaitingSignal, deps_doomed, deps_satisfied,
    execute_approval_config, execute_human_form_config, execute_pure_builtin_tool,
    execute_router_deterministic, execute_wait_until_config, format_millis_z, is_open_node_status,
    materialize_approval_waiting_metadata, node_failure_handled, parse_retry_policy,
    redact_then_cut, redact_values, render_template_with_redactions, resolve_join_sources,
    resolve_parallel_fork_branches, retry_delay_ms, should_retry, template_spans,
};
use janusly_core::grammar::{CatalogAnswers, Scope, validate_stored_expression};
use janusly_core::hookwire::env_ref_allowed;
use janusly_core::orgconfig::{
    TOOL_APPROVAL_POLICY_KEY, get_definition, parse_tool_approval_policy, resolve_one,
    scrub_secret_shapes,
};
use janusly_core::runstart::loop_config_digest;
use janusly_core::secretstore::CredentialMasterKeyRing;
use janusly_core::semantic_recovery::{evaluate_semantic_outcome, stable_semantic_id};
use janusly_core::signature::normalize as normalize_error_value;
use janusly_core::ssrf::host_allowed;
use janusly_core::tokenhmac::{
    RESUME_TOKEN_DEFAULT_TTL_SECONDS, RESUME_TOKEN_MIN_TTL_SECONDS, ResumeTokenBinding,
    SigningKeyRing,
};
use janusly_core::tool_validation::{InputValidationOptions, validate_tool_input};
use janusly_core::wire::format_rfc3339_nano;
use janusly_core::workflow::{
    AGENT_WRITE_GATE, Node, Workflow, agent_step_ceiling, parse_workflow,
};
use janusly_db::dag_worker::{self as db_dw, ClaimedNodeRow, RunNodeContextRow};
use janusly_db::engine_extras as db_ex;
use janusly_db::mcp_server as db_mcp;
use janusly_db::org_admin as db_org;
use janusly_db::run_lifecycle::{self as db_rl, NewRunEventRow};
use janusly_db::trigger_ingest as db_ti;
use janusly_db::workflow_meta as db_meta;
use rand::Rng;
use serde_json::{Map, Value, json};
use sqlx::postgres::PgListener;
use sqlx::{PgConnection, PgPool};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::AppState;
use crate::ai_executors::{
    AgentAuthority, AgentWriteBudget, execute_agent_loop, execute_ai_node,
    execute_multi_agent_node, execute_router_llm_node, literal_agent_http_requests,
};
use crate::alerts::{dispatch_alert, maybe_trip_circuit_breaker};
use crate::catalog_calls::{CatalogDb, CatalogSession, edge_allows_run, project_declared_outputs};
use crate::exec_scope::{ApprovedCredentials, ExecScope};
use crate::extended_tools::{
    execute_extended_tool, http_method_write_side, is_extended_tool, is_write_side_tool,
    load_org_config_string, tool_call_write_side,
};
use crate::integration_tools::{enforce_family_limit, execute_integration_tool};
use crate::mcp_client::{McpToolCall, check_write_gate, execute_mcp_tool};
use crate::metrics::{self, commit_with_events};
use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::recovery_item_hook::{NewIncident, auto_create_recovery_item};
use crate::routes::credentials::{
    resolve_credential_secret_ref, resolve_credential_secret_ref_checked,
};
use crate::routes::org_catalog::{LookupError, lookup_coalesce};
use crate::routes::runmap::{
    exclude_requesters, load_approvals_require_second_person, tool_approval_deciders,
};
use crate::run_engine::{
    after_run_settled, flip_run_terminal_tx, resolve_workflow_rollout_assignment,
};
use crate::semantic_recovery_engine::record_recovery_impact_tx;
use crate::telemetry;

const ENGINE_ACTOR_ID: &str = "engine";
const WAKE_CHANNEL: &str = "janusly_wake";
const CANCEL_CHANNEL: &str = "janusly_run_cancel";
const IDLE_POLL_BACKOFF_STEPS: u32 = 4;
const IDLE_POLL_BACKOFF_MAX: Duration = Duration::from_secs(2);
const DEAD_LETTER_ERROR_MAX_BYTES: usize = 32 * 1024;
const EVENT_PAYLOAD_MAX_BYTES: usize = 16 * 1024;
const NODE_SUCCEEDED_OUTPUT_MAX_BYTES: usize = 8_000;
const HTTP_JSON_PROJECTION_MAX: usize = 64 * 1024;
const PERSIST_ATTEMPTS: u32 = 6;
const PERSIST_BASE_DELAY: Duration = Duration::from_millis(250);
const PERSIST_MAX_DELAY: Duration = Duration::from_secs(4);
const NODE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const SUBWORKFLOW_DEPTH_WALKER_MAX: usize = 100;
const WORKER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct DagEngine {
    pool: PgPool,
    state: Option<AppState>,
    signing_keys: SigningKeyRing,
    in_flight: Arc<Mutex<HashMap<String, Vec<watch::Sender<bool>>>>>,
    reaper_threshold: Duration,
}

impl DagEngine {
    pub fn new(pool: PgPool, state: Option<AppState>, signing_keys: SigningKeyRing) -> Self {
        Self {
            pool,
            state,
            signing_keys,
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            reaper_threshold: ReaperConfig::default().effective_threshold(),
        }
    }

    /// Node deadlines and heartbeats stay below the age at which the reaper acts.
    pub fn with_reaper_threshold(mut self, threshold: Duration) -> Self {
        self.reaper_threshold = threshold;
        self
    }

    pub(crate) fn state(&self) -> Option<&AppState> {
        self.state.as_ref()
    }

    pub(crate) fn master_keys(&self) -> Option<&CredentialMasterKeyRing> {
        self.state.as_ref()?.master_keys.as_ref()
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Runs the full worker pool (LISTEN wakeups/cancellations, waiting wakeup sweeper,
    /// and N concurrent claim/execute workers) until `shutdown_rx` turns true, draining
    /// any already-claimed node before returning.
    pub async fn run_workers(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
        concurrency: usize,
        poll_interval: Duration,
    ) {
        let concurrency = concurrency.max(1);
        let mut wake_txs = Vec::with_capacity(concurrency);
        let mut wake_rxs = Vec::with_capacity(concurrency);
        let idle_flags: Arc<Vec<AtomicBool>> =
            Arc::new((0..concurrency).map(|_| AtomicBool::new(false)).collect());
        for _ in 0..concurrency {
            let (tx, rx) = mpsc::channel::<()>(1);
            wake_txs.push(tx);
            wake_rxs.push(rx);
        }
        let fanout = Arc::new(WakeFanout {
            wakes: wake_txs,
            idle: idle_flags.clone(),
            next: Mutex::new(0),
        });

        let mut handles = Vec::with_capacity(concurrency + 2);

        // 1. LISTEN janusly_wake + janusly_run_cancel
        {
            let engine = self.clone();
            let fanout = fanout.clone();
            let rx = shutdown_rx.clone();
            handles.push(tokio::spawn(async move {
                restart_on_panic("wakeup listener", || {
                    engine.listen_for_wakeups(rx.clone(), fanout.clone())
                })
                .await;
            }));
        }

        // 2. Waiting & retry wakeup sweeper
        {
            let engine = self.clone();
            let fanout = fanout.clone();
            let rx = shutdown_rx.clone();
            handles.push(tokio::spawn(async move {
                restart_on_panic("wakeup sweeper", || {
                    engine.sweep_wakeups_loop(rx.clone(), fanout.clone(), poll_interval)
                })
                .await;
            }));
        }

        // 3. N worker loops
        for (idx, wake_rx) in wake_rxs.into_iter().enumerate() {
            let engine = self.clone();
            let idle_flags = idle_flags.clone();
            let rx = shutdown_rx.clone();
            handles.push(tokio::spawn(async move {
                engine
                    .worker_loop(rx, wake_rx, idle_flags, idx, poll_interval)
                    .await;
            }));
        }

        // Wait until shutdown requested, then drain all worker/listener tasks.
        while !*shutdown_rx.borrow() {
            if shutdown_rx.changed().await.is_err() {
                break;
            }
        }
        for handle in handles {
            let _ = handle.await;
        }
    }

    /// Beats worker_instances every 15s until shutdown.
    pub async fn run_worker_heartbeat(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
        instance_id: String,
        concurrency: i32,
        build_commit: Option<String>,
    ) {
        let mut ticker = tokio::time::interval(WORKER_HEARTBEAT_INTERVAL);
        loop {
            let _ = db_dw::upsert_worker_heartbeat(
                &self.pool,
                &instance_id,
                concurrency,
                build_commit.as_deref(),
            )
            .await;
            tokio::select! {
                _ = ticker.tick() => {}
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    }

    /// Claims and executes one batch of up to 1 node (useful for tests & step-wise verification).
    pub async fn step_once(&self) -> Result<bool, String> {
        let claims = self.claim_batch(1).await?;
        let Some(claim) = claims.into_iter().next() else {
            return Ok(false);
        };
        self.execute_claim(claim).await;
        Ok(true)
    }

    /// Processes due waiting wakeups and sweeps expired retry wakeups once.
    pub async fn sweep_wakeups_once(&self) -> usize {
        let processed = self.process_due_waiting_wakeups().await;
        let swept = db_dw::sweep_due_wakeups(&self.pool).await.unwrap_or(0) as usize;
        processed + swept
    }

    async fn worker_loop(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
        mut wake_rx: mpsc::Receiver<()>,
        idle_flags: Arc<Vec<AtomicBool>>,
        idx: usize,
        poll: Duration,
    ) {
        let mut misses: u32 = 0;
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            let claims = match self.claim_batch(1).await {
                Ok(c) => c,
                Err(err) => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                    tracing::error!(error = %err, "dag worker claim failed");
                    Vec::new()
                }
            };
            if let Some(claim) = claims.into_iter().next() {
                misses = 0;
                // Claimed work finishes even if shutdown arrives mid-node.
                let (run_id, node_id) = (claim.run_id.clone(), claim.node_id.clone());
                if catch_panic(self.execute_claim(claim)).await.is_err() {
                    tracing::error!(%run_id, %node_id, "claim handling panicked; the reaper settles the node");
                }
                continue;
            }
            misses = misses.saturating_add(1);
            idle_flags[idx].store(true, Ordering::Release);
            let wait = idle_poll_interval(poll, misses);
            tokio::select! {
                _ = wake_rx.recv() => {
                    misses = 0;
                }
                _ = tokio::time::sleep(wait) => {}
                res = shutdown_rx.changed() => {
                    idle_flags[idx].store(false, Ordering::Release);
                    if res.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                }
            }
            idle_flags[idx].store(false, Ordering::Release);
        }
    }

    async fn listen_for_wakeups(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
        fanout: Arc<WakeFanout>,
    ) {
        while !*shutdown_rx.borrow() {
            match self.listen_once(&mut shutdown_rx, &fanout).await {
                Ok(()) => return,
                Err(err) => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                    tracing::warn!(error = %err, "wake listener lost; polling carries queue");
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
        shutdown_rx: &mut watch::Receiver<bool>,
        fanout: &WakeFanout,
    ) -> Result<(), sqlx::Error> {
        let mut listener = PgListener::connect_with(&self.pool).await?;
        listener.listen(WAKE_CHANNEL).await?;
        listener.listen(CANCEL_CHANNEL).await?;
        loop {
            tokio::select! {
                notif = listener.recv() => {
                    let n = notif?;
                    if n.channel() == CANCEL_CHANNEL {
                        self.cancel_in_flight_run(n.payload());
                    } else {
                        fanout.wake(wake_count_from_payload(n.payload()));
                    }
                }
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn sweep_wakeups_loop(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
        fanout: Arc<WakeFanout>,
        poll: Duration,
    ) {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(poll) => {}
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                }
            }
            let total = self.sweep_wakeups_once().await;
            if total > 0 {
                fanout.wake(total);
            }
        }
    }

    fn register_in_flight(&self, run_id: &str) -> (watch::Receiver<bool>, InFlightGuard) {
        let (tx, rx) = watch::channel(false);
        {
            let mut map = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(run_id.to_owned()).or_default().push(tx.clone());
        }
        (
            rx,
            InFlightGuard {
                in_flight: self.in_flight.clone(),
                run_id: run_id.to_owned(),
                tx,
            },
        )
    }

    fn cancel_in_flight_run(&self, run_id: &str) {
        let senders = {
            let map = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            map.get(run_id).cloned().unwrap_or_default()
        };
        for tx in senders {
            let _ = tx.send(true);
        }
    }

    pub async fn claim_batch(&self, batch_size: i32) -> Result<Vec<ClaimedNodeRow>, String> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| format!("begin claim tx: {e}"))?;
        let ids = db_dw::lock_claimable_run_nodes_tx(&mut tx, batch_size)
            .await
            .map_err(|e| format!("lock claimable nodes: {e}"))?;
        if ids.is_empty() {
            let _ = tx.commit().await;
            return Ok(Vec::new());
        }
        let rows = db_dw::mark_locked_nodes_running_tx(&mut tx, &ids)
            .await
            .map_err(|e| format!("mark locked nodes running: {e}"))?;
        tx.commit()
            .await
            .map_err(|e| format!("commit claim tx: {e}"))?;
        for row in &rows {
            metrics::observe_queue_wait(row.queue_wait_seconds);
        }

        let now = event_now();
        for row in &rows {
            let ev = NewRunEventRow {
                id: new_uuid_v7(),
                run_id: row.run_id.clone(),
                org_id: row.org_id.clone(),
                node_id: Some(row.node_id.clone()),
                event_type: "node.running".to_owned(),
                payload: json!({ "attempt": row.attempt }),
                created_at: now,
                actor: ENGINE_ACTOR_ID.to_owned(),
            };
            let _ = insert_single_event_best_effort(&self.pool, &ev).await;
        }
        Ok(rows)
    }

    async fn execute_claim(&self, claim: ClaimedNodeRow) {
        let (mut cancel_rx, _guard) = self.register_in_flight(&claim.run_id);

        let run = match db_dw::get_run_execution(&self.pool, &claim.run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(err) => {
                tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %err, "load run for claim failed; releasing claim back to queue");
                match db_dw::release_claimed_node_to_queued(
                    &self.pool,
                    &claim.run_id,
                    &claim.node_id,
                    claim.attempt,
                    claim.queue_publication_generation,
                )
                .await
                {
                    Ok(0) => {
                        tracing::warn!(run_id = %claim.run_id, node_id = %claim.node_id, "claim already lost; nothing released");
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %err, "release claim failed; the reaper settles the node");
                    }
                }
                return;
            }
        };
        if run.status == "cancelled" {
            self.cancel_claim(&claim).await;
            return;
        }
        let raw_input_json = run.input_json.as_ref().map(|j| j.0.get()).unwrap_or("{}");
        let (wf, run_input) = match workflow_from_run_input(raw_input_json) {
            Ok(v) => v,
            Err(err) => {
                self.fail_claim(&claim, None, &ExecError::plain(err)).await;
                after_run_settled(&self.pool, &claim.run_id).await;
                return;
            }
        };
        let Some(node) = wf.nodes.iter().find(|n| n.id == claim.node_id).cloned() else {
            self.fail_claim(
                &claim,
                Some(&wf),
                &ExecError::plain(format!(
                    "node {} not in run workflow snapshot",
                    claim.node_id
                )),
            )
            .await;
            after_run_settled(&self.pool, &claim.run_id).await;
            return;
        };

        if *cancel_rx.borrow() {
            self.cancel_claim(&claim).await;
            return;
        }

        let replay_mode = run.replay_mode.as_deref().unwrap_or("");
        if let Some(stand_in) =
            draft_test_stand_in(replay_mode, raw_input_json, &node.id, &node.node_type)
        {
            if let Err(err) = self
                .persist_outcome("complete", &claim, || {
                    self.complete_node(&claim, &wf, &run_input, replay_mode, stand_in.clone())
                })
                .await
            {
                tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %err, "complete stand-in node failed");
            }
            after_run_settled(&self.pool, &claim.run_id).await;
            return;
        }

        // Spawn heartbeat task to keep heartbeat_at fresh and detect claim loss.
        let (claim_lost_tx, mut claim_lost_rx) = watch::channel(false);
        let hb_pool = self.pool.clone();
        let hb_run_id = claim.run_id.clone();
        let hb_node_id = claim.node_id.clone();
        let hb_gen = claim.queue_publication_generation;
        let hb_interval =
            NODE_HEARTBEAT_INTERVAL.min((self.reaper_threshold / 4).max(Duration::from_millis(10)));
        // Aborts on every exit: a heartbeat that outlives its executor would
        // hide the node from the reaper.
        let heartbeat = AbortOnDrop(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(hb_interval);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                match db_dw::touch_run_node_heartbeat(&hb_pool, &hb_run_id, &hb_node_id, hb_gen)
                    .await
                {
                    Ok(0) => {
                        let _ = claim_lost_tx.send(true);
                        return;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(run_id = %hb_run_id, node_id = %hb_node_id, error = %err, "node heartbeat failed");
                    }
                }
            }
        }));

        let scope = ExecScope::default();
        let deadline = node_deadline(&node.node_type, self.reaper_threshold);
        let execution_started = std::time::Instant::now();
        let span = telemetry::node_span(&claim, &node.node_type, run.trace_id.as_deref());
        let exec_outcome = tokio::select! {
            res = tokio::time::timeout(
                deadline,
                span.scope(catch_panic(self.dispatch_node(
                    &claim, &node, &wf, &run_input, replay_mode, &scope,
                ))),
            ) => {
                match res {
                    Ok(Ok(outcome)) => ExecRace::Finished(outcome),
                    Ok(Err(panic)) => {
                        tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, panic = %scope.redact_text(&panic), "executor panicked");
                        let mut err = ExecError::plain("executor panicked");
                        err.write_side = scope.may_have_written();
                        ExecRace::Finished(Err(err))
                    }
                    Err(_) => ExecRace::Timeout,
                }
            }
            _ = cancel_rx.changed() => ExecRace::Cancelled,
            _ = claim_lost_rx.changed() => ExecRace::ClaimLost,
        };
        metrics::observe_node_execution(&node.node_type, execution_started.elapsed());
        // Only a code goes on the span: the message can carry provider text.
        match &exec_outcome {
            ExecRace::Finished(Ok(_)) => span.ok(),
            ExecRace::Finished(Err(err)) => span.fail(&err.code),
            ExecRace::Timeout => span.fail("NODE_TIMEOUT"),
            ExecRace::Cancelled => span.fail("cancelled"),
            ExecRace::ClaimLost => span.fail("claim_lost"),
        }
        drop(span);
        drop(heartbeat);

        match exec_outcome {
            ExecRace::ClaimLost => {
                tracing::warn!(run_id = %claim.run_id, node_id = %claim.node_id, "node claim lost while executing");
            }
            ExecRace::Cancelled => {
                self.cancel_claim(&claim).await;
            }
            ExecRace::Timeout => {
                let mut err = ExecError::coded(
                    "NODE_TIMEOUT",
                    format!(
                        "Node execution exceeded deadline of {}ms",
                        deadline.as_millis()
                    ),
                );
                err.write_side = scope.may_have_written();
                if let Err(retry_err) = self
                    .persist_outcome("retry", &claim, || {
                        self.retry_or_fail(&claim, &node, &wf, &err)
                    })
                    .await
                {
                    tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %retry_err, "retry_or_fail on timeout failed");
                }
                after_run_settled(&self.pool, &claim.run_id).await;
            }
            ExecRace::Finished(Err(mut err)) => {
                // The error of one agent turn hides the write of an earlier one.
                if matches!(node.node_type.as_str(), "agent" | "multi_agent") {
                    err.write_side |= scope.may_have_written();
                }
                if err.code == janusly_core::dag_exec::LOOP_SUPERSEDED_CODE {
                    return;
                }
                if let Err(retry_err) = self
                    .persist_outcome("retry", &claim, || {
                        self.retry_or_fail(&claim, &node, &wf, &err)
                    })
                    .await
                {
                    tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %retry_err, "retry_or_fail failed");
                }
                after_run_settled(&self.pool, &claim.run_id).await;
            }
            ExecRace::Finished(Ok(NodeOutcome::AlreadyCheckpointed)) => {}
            ExecRace::Finished(Ok(NodeOutcome::Waiting(signal))) => {
                if let Err(err) = self
                    .persist_outcome("waiting", &claim, || {
                        self.mark_node_waiting(&claim, signal.clone())
                    })
                    .await
                {
                    tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %err, "mark waiting failed");
                }
            }
            ExecRace::Finished(Ok(NodeOutcome::Router(plan))) => {
                if let Err(err) = self
                    .persist_outcome("complete", &claim, || {
                        self.complete_router_node(
                            &claim,
                            &wf,
                            &run_input,
                            replay_mode,
                            plan.clone(),
                        )
                    })
                    .await
                {
                    tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %err, "complete router failed");
                }
                after_run_settled(&self.pool, &claim.run_id).await;
            }
            ExecRace::Finished(Ok(NodeOutcome::Succeeded(output))) => {
                if let Err(err) = self
                    .persist_outcome("complete", &claim, || {
                        self.complete_node(&claim, &wf, &run_input, replay_mode, output.clone())
                    })
                    .await
                {
                    tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %err, "complete node failed");
                }
                after_run_settled(&self.pool, &claim.run_id).await;
            }
        }
    }

    /// Runs an outcome transaction until it commits, fails for good or spends
    /// the retry budget. Each one is fenced by the claim, so a replay is safe.
    async fn persist_outcome<F, Fut>(
        &self,
        op: &str,
        claim: &ClaimedNodeRow,
        commit: F,
    ) -> Result<(), PersistError>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<(), PersistError>>,
    {
        let mut delay = PERSIST_BASE_DELAY;
        let mut attempt = 1;
        loop {
            let err = match commit().await {
                Ok(()) => return Ok(()),
                Err(err) => err,
            };
            if attempt >= PERSIST_ATTEMPTS || !err.transient {
                return Err(err);
            }
            tracing::warn!(op, run_id = %claim.run_id, node_id = %claim.node_id, attempt, error = %err, "outcome persistence retried after a transient database error");
            let jitter = rand::random::<f64>() / 2.0;
            tokio::time::sleep(delay.mul_f64(1.0 + jitter)).await;
            delay = (delay * 2).min(PERSIST_MAX_DELAY);
            attempt += 1;
        }
    }

    async fn fail_claim(&self, claim: &ClaimedNodeRow, wf: Option<&Workflow>, cause: &ExecError) {
        if let Err(err) = self
            .persist_outcome("fail", claim, || self.fail_node(claim, wf, cause))
            .await
        {
            tracing::error!(run_id = %claim.run_id, node_id = %claim.node_id, error = %err, "fail node failed");
        }
    }

    /* --------------------- Node Dispatch & Executors --------------------- */

    async fn dispatch_node(
        &self,
        claim: &ClaimedNodeRow,
        node: &Node,
        wf: &Workflow,
        run_input: &Value,
        replay_mode: &str,
        scope: &ExecScope,
    ) -> Result<NodeOutcome, ExecError> {
        let rows = db_dw::list_run_nodes_for_context(&self.pool, &claim.run_id)
            .await
            .map_err(|e| ExecError::plain(format!("load run context: {e}")))?;
        let mut run_context = run_context_from_rows(&rows);
        if !run_context.contains_key("input") {
            run_context.insert(
                "input".to_owned(),
                if run_input.is_null() {
                    Value::Object(Map::new())
                } else {
                    run_input.clone()
                },
            );
        }

        let mut raw_config = Value::Object(node.config.clone());
        let mut expressions = AuthoredExpressions::hold(&node.node_type, &mut raw_config);
        if node.node_type == "condition"
            && let Some(expr) = expressions.text("/expression")
        {
            let check = validate_stored_expression(expr);
            if check.syntax_error() {
                return Err(ExecError::plain(check.message));
            }
        }

        let mut deferred_roots: Vec<&str> = Vec::new();
        if node.node_type == "loop" {
            deferred_roots.extend(["item", "index", "idempotencyKey"]);
        } else if node.node_type == "multi_agent" {
            deferred_roots.push("previousAgents");
        } else if is_inbound_trigger_type(&node.node_type) {
            deferred_roots.push("trigger");
        }

        // Pre-resolve any {{secret.<name>}} references in config.
        let secret_map = self
            .preload_template_secrets(&claim.org_id, &raw_config)
            .await?;
        for secret in secret_map.values() {
            scope.register_secret(secret);
        }

        let bindings = json!({
            "context": Value::Object(run_context.clone()),
            "inputs": raw_config.clone(),
        });
        let lookup_env = |name: &str| {
            env_ref_allowed(name)
                .then(|| std::env::var(name).ok())
                .flatten()
        };
        let mut catalog = CatalogSession::new(CatalogDb::Pool(&self.pool), &claim.org_id);
        let render_out = catalog
            .run(|answers| {
                let opts = RenderOptions {
                    deferred_roots: &deferred_roots,
                    lookup_secret: Some(&|name| secret_map.get(name).cloned()),
                    lookup_env: Some(&lookup_env),
                    catalog: Some(answers),
                    second_pass: None,
                    authored_inputs: matches!(
                        node.node_type.as_str(),
                        "transform" | "loop" | "multi_agent"
                    ),
                };
                render_template_with_redactions(&raw_config, &bindings, &opts)
            })
            .await
            .map_err(|e| ExecError::plain(e.to_string()))?
            .map_err(ExecError::plain)?;

        report_unresolved_paths(&self.pool, claim, wf, &render_out.unresolved_paths).await?;

        let mut rendered = render_out.rendered;
        expressions.restore(&mut rendered);
        let rendered_config = rendered.as_object().cloned().unwrap_or_default();
        let dry_run = replay_mode == "validation";
        let redacted_values = render_out.redacted_values;
        // Later renders resolve no secrets, so this covers loop items and agents.
        for secret in &redacted_values {
            scope.register_secret(secret);
        }
        let run_ctx_val = Value::Object(run_context);

        let result = self
            .execute_by_type(
                claim,
                node,
                wf,
                &rendered_config,
                &run_ctx_val,
                &expressions,
                dry_run,
                replay_mode,
                &redacted_values,
                &render_out.deferred_spans,
                scope,
            )
            .await;
        let mut redacted_values = redacted_values;
        redacted_values.extend(scope.secrets());

        // Scrub resolved secret/env values from every output or error before persistence.
        match result {
            Ok(NodeOutcome::Succeeded(val)) => Ok(NodeOutcome::Succeeded(redact_values(
                &val,
                &redacted_values,
            ))),
            Ok(NodeOutcome::Waiting(mut signal)) => {
                let metadata = redact_values(&Value::Object(signal.metadata), &redacted_values);
                signal.metadata = metadata.as_object().cloned().unwrap_or_default();
                Ok(NodeOutcome::Waiting(signal))
            }
            Ok(NodeOutcome::Router(mut plan)) => {
                // Not the node ids: a masked one would route nowhere.
                for key in ["strategy", "reason"] {
                    if let Some(text) = plan.decision.get_mut(key) {
                        *text = redact_values(text, &redacted_values);
                    }
                }
                Ok(NodeOutcome::Router(plan))
            }
            Ok(NodeOutcome::AlreadyCheckpointed) => Ok(NodeOutcome::AlreadyCheckpointed),
            Err(mut err) => {
                if let Value::String(s) =
                    redact_values(&Value::String(err.message.clone()), &redacted_values)
                {
                    err.message = s;
                }
                if let Some(d) = err.details {
                    err.details = Some(redact_values(&d, &redacted_values));
                }
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_by_type(
        &self,
        claim: &ClaimedNodeRow,
        node: &Node,
        wf: &Workflow,
        config: &Map<String, Value>,
        run_context: &Value,
        expressions: &AuthoredExpressions,
        dry_run: bool,
        replay_mode: &str,
        redacted_values: &[String],
        deferred_spans: &HashSet<String>,
        scope: &ExecScope,
    ) -> Result<NodeOutcome, ExecError> {
        let policy = if matches!(
            node.node_type.as_str(),
            "tool" | "http" | "loop" | "agent" | "multi_agent"
        ) {
            self.tool_approval_policy(&claim.org_id).await?
        } else {
            HashSet::new()
        };
        match node.node_type.as_str() {
            #[cfg(test)]
            "test_panic" => panic!("boom {}", config["value"]),
            "noop" => Ok(NodeOutcome::Succeeded(json!({}))),
            // The mapping is already rendered: a second render would read run data.
            "transform" => Ok(NodeOutcome::Succeeded(
                config.get("mapping").cloned().unwrap_or_default(),
            )),
            "condition" => {
                if expressions.text("/expression").is_none() {
                    return Err(ExecError::plain("condition expression must be a string"));
                }
                let mut catalog = CatalogSession::new(CatalogDb::Pool(&self.pool), &claim.org_id);
                let matched = catalog
                    .run(|answers| {
                        let scope = Scope {
                            context: run_context.clone(),
                            inputs: Value::Object(config.clone()),
                            catalog: Some(answers),
                            ..Scope::default()
                        };
                        expressions.evaluate("/expression", scope)
                    })
                    .await
                    .map_err(|e| ExecError::plain(e.to_string()))?
                    .map_err(ExecError::plain)?;
                Ok(NodeOutcome::Succeeded(json!({ "result": matched })))
            }
            "parallel_fork" => {
                let branches = resolve_parallel_fork_branches(config)?;
                Ok(NodeOutcome::Succeeded(json!({ "branches": branches })))
            }
            "join" => {
                let sources = resolve_join_sources(config)?;
                let mut branches = Map::new();
                for (label, pred_id) in sources {
                    let out = run_context
                        .as_object()
                        .and_then(|c| c.get(&pred_id))
                        .and_then(Value::as_object)
                        .and_then(|e| e.get("output"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    branches.insert(label, out);
                }
                Ok(NodeOutcome::Succeeded(
                    json!({ "branches": Value::Object(branches) }),
                ))
            }
            "schedule" => {
                let cron_expr = config
                    .get("cronExpression")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                Ok(NodeOutcome::Succeeded(json!({
                    "triggeredAt": format_millis_z(Utc::now()),
                    "cronExpression": cron_expr,
                })))
            }
            "webhook_received" | "email_received" | "pagerduty_incident" | "file_dropped"
            | "mcp_server_event" => {
                let event = run_context
                    .as_object()
                    .and_then(|c| c.get("input"))
                    .and_then(Value::as_object)
                    .and_then(|i| i.get("event"))
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                Ok(NodeOutcome::Succeeded(json!({
                    "triggeredBy": node.node_type,
                    "triggeredAt": format_millis_z(Utc::now()),
                    "event": Value::Object(event),
                })))
            }
            "wait_until" => Ok(NodeOutcome::Waiting(execute_wait_until_config(
                config,
                Utc::now(),
            )?)),
            "webhook" => {
                let mut meta = Map::new();
                meta.insert("kind".to_owned(), json!("webhook"));
                meta.insert(
                    "resumeToken".to_owned(),
                    json!(format!("{}:{}", claim.run_id, claim.node_id)),
                );
                Ok(NodeOutcome::Waiting(WaitingSignal {
                    reason: "Waiting for external webhook resume".to_owned(),
                    metadata: meta,
                    wake_at: None,
                }))
            }
            "approval" => Ok(NodeOutcome::Waiting(execute_approval_config(
                &claim.run_id,
                &claim.node_id,
                config,
                Utc::now(),
            )?)),
            "human_form" => Ok(NodeOutcome::Waiting(execute_human_form_config(config)?)),
            "router" | "router_llm" => {
                let cand_ids: Vec<String> = config
                    .get("candidates")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|c| c.get("nodeId").and_then(Value::as_str))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let stats: HashMap<String, f64> =
                    db_dw::list_routing_stats_for_nodes(&self.pool, &claim.org_id, &cand_ids)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|r| (r.node_id, r.mean_reward as f64))
                        .collect();
                let plan = if node.node_type == "router_llm" {
                    execute_router_llm_node(
                        &self.pool,
                        claim,
                        wf,
                        node,
                        config,
                        run_context,
                        &stats,
                        expressions,
                        dry_run,
                        redacted_values,
                    )
                    .await?
                } else {
                    route_candidates(
                        &self.pool,
                        claim,
                        wf,
                        node,
                        config,
                        run_context,
                        &stats,
                        expressions,
                        redacted_values,
                    )
                    .await?
                };
                Ok(NodeOutcome::Router(plan))
            }
            "ai" => {
                let out = execute_ai_node(
                    &self.pool,
                    self.state.as_ref(),
                    claim,
                    wf,
                    config,
                    run_context,
                    dry_run,
                    redacted_values,
                )
                .await;
                Ok(NodeOutcome::Succeeded(out))
            }
            "agent" => {
                let wb = Arc::new(AgentWriteBudget::default());
                let authority = AgentAuthority {
                    write_refused_by: self.agent_write_refusal(claim, wf, node).await,
                    http_requests: vec![literal_agent_http_requests(&node.config, config)],
                };
                let policy = &policy;
                let dispatch = |tool_name: String, tool_input: Map<String, Value>| {
                    Box::pin(async move {
                        self.execute_unapproved_tool(
                            claim,
                            policy,
                            &tool_name,
                            &tool_input,
                            dry_run,
                            scope,
                        )
                        .await
                    }) as crate::ai_executors::ToolDispatchFuture<'_>
                };
                let out = execute_agent_loop(
                    &self.pool,
                    claim,
                    wf,
                    config,
                    run_context,
                    "agent",
                    dry_run,
                    redacted_values,
                    authority.write_refused_by.as_ref(),
                    &authority.http_requests[0],
                    wb,
                    &dispatch,
                )
                .await?;
                Ok(NodeOutcome::Succeeded(out))
            }
            "multi_agent" => {
                let authority = AgentAuthority {
                    write_refused_by: self.agent_write_refusal(claim, wf, node).await,
                    http_requests: Vec::new(),
                };
                let policy = &policy;
                let dispatch = |tool_name: String, tool_input: Map<String, Value>| {
                    Box::pin(async move {
                        self.execute_unapproved_tool(
                            claim,
                            policy,
                            &tool_name,
                            &tool_input,
                            dry_run,
                            scope,
                        )
                        .await
                    }) as crate::ai_executors::ToolDispatchFuture<'_>
                };
                let out = execute_multi_agent_node(
                    &self.pool,
                    claim,
                    wf,
                    &node.config,
                    config,
                    deferred_spans,
                    run_context,
                    dry_run,
                    redacted_values,
                    &authority,
                    &dispatch,
                )
                .await?;
                Ok(NodeOutcome::Succeeded(out))
            }
            "mcp_tool" => {
                self.mark_write_attempt(claim, scope);
                let out = self
                    .execute_mcp_tool_node(claim, &wf.id, config, dry_run, scope)
                    .await?;
                Ok(NodeOutcome::Succeeded(out))
            }
            "http" => {
                if let Some(waiting) = self
                    .gate_listed_call(
                        claim,
                        &policy,
                        "http.request",
                        config,
                        dry_run,
                        redacted_values,
                        scope,
                    )
                    .await?
                {
                    return Ok(NodeOutcome::Waiting(waiting));
                }
                self.mark_write_attempt(claim, scope);
                let out = self
                    .execute_http_node(claim, config, dry_run, scope)
                    .await?;
                Ok(NodeOutcome::Succeeded(out))
            }
            "tool" => {
                self.execute_tool_node_outcome(
                    claim,
                    config,
                    &policy,
                    dry_run,
                    redacted_values,
                    scope,
                )
                .await
            }
            "loop" => {
                let out = self
                    .execute_loop_node(
                        claim,
                        wf,
                        config,
                        expressions,
                        deferred_spans,
                        run_context,
                        &policy,
                        dry_run,
                        redacted_values,
                        scope,
                    )
                    .await?;
                Ok(NodeOutcome::Succeeded(out))
            }
            "subworkflow" => {
                self.execute_subworkflow_node(
                    claim,
                    config,
                    run_context,
                    replay_mode,
                    redacted_values,
                )
                .await
            }
            other => Err(ExecError::plain(format!(
                "No executor registered for node type: {other}"
            ))),
        }
    }

    async fn execute_http_node(
        &self,
        claim: &ClaimedNodeRow,
        config: &Map<String, Value>,
        dry_run: bool,
        scope: &ExecScope,
    ) -> Result<Value, ExecError> {
        let url = config
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ExecError::plain("HTTP node requires config.url"))?;
        let method_str = config
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .trim()
            .to_ascii_uppercase();
        let write_side = http_method_write_side(&method_str);
        if dry_run && write_side {
            return Ok(json!({
                "statusCode": 200,
                "ok": true,
                "skipped": true,
                "dryRun": true,
                "method": method_str,
                "url": url,
                "body": "",
                "json": Value::Null,
            }));
        }
        let method = Method::from_bytes(method_str.as_bytes())
            .map_err(|_| ExecError::plain(format!("Invalid HTTP method: {method_str}")))?;
        let mut headers = Vec::new();
        if let Some(hdrs) = config.get("headers").and_then(Value::as_object) {
            for (k, v) in hdrs {
                if let Some(s) = v.as_str() {
                    headers.push((k.clone(), s.to_owned()));
                }
            }
        }
        // First-class HTTP credential auth block.
        let mut extra_sensitive_headers: Vec<String> = Vec::new();
        if let Some(auth_obj) = config.get("auth").and_then(Value::as_object)
            && let Some(cred_name) = auth_obj.get("credential").and_then(Value::as_str)
            && !cred_name.is_empty()
        {
            if let Some(allowed) = auth_obj.get("allowedHosts").and_then(Value::as_array) {
                let patterns: Vec<String> = allowed
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                let target_host = url::Url::parse(url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_default();
                if !host_allowed(&target_host, &patterns) {
                    return Err(ExecError::coded(
                        "HTTP_AUTH_HOST_BLOCKED",
                        format!(
                            "HTTP auth credential {:?} is not allowed for host {:?}",
                            cred_name, target_host
                        ),
                    ));
                }
            }
            let secret = self
                .resolve_http_credential(&claim.org_id, cred_name, scope)
                .await
                .map_err(ExecError::plain)?;
            let secret = secret.trim();
            if secret.is_empty() || secret.contains(['\r', '\n']) {
                return Err(ExecError::plain(format!(
                    "HTTP auth credential {:?} has an invalid secret value",
                    cred_name
                )));
            }
            // A shorter value could not be redacted without mangling the output.
            if secret.len() < MIN_REDACTED_LENGTH {
                return Err(ExecError::plain(format!(
                    "credential secret missing or too short for {cred_name}"
                )));
            }
            scope.register_secret(secret);
            let bucket = format!("http.auth.{cred_name}");
            enforce_family_limit(
                self.state.as_ref(),
                &self.pool,
                &claim.org_id,
                &bucket,
                "http",
                600,
            )
            .await
            .map_err(|limit| ExecError {
                name: "HTTPRateLimitError".to_owned(),
                status_code: 429,
                details: Some(json!({
                    "bucket": limit.bucket, "retryAfterSec": limit.retry_after_sec,
                })),
                ..ExecError::coded("HTTP_AUTH_RATE_LIMITED", limit.to_string())
            })?;
            let kind = auth_obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("bearer");
            match kind {
                "bearer" => headers.push(("Authorization".to_owned(), format!("Bearer {secret}"))),
                "api_key_header" | "header" => {
                    let hname = auth_obj
                        .get("headerName")
                        .and_then(Value::as_str)
                        .unwrap_or("X-API-Key");
                    extra_sensitive_headers.push(hname.to_ascii_lowercase());
                    headers.push((hname.to_owned(), secret.to_owned()));
                }
                _ => headers.push(("Authorization".to_owned(), format!("Bearer {secret}"))),
            }
        }
        let body = match config.get("body") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_bytes().to_vec()),
            Some(other) => {
                if !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                {
                    headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
                }
                Some(serde_json::to_vec(other).unwrap_or_default())
            }
        };
        let bounds = self.http_bounds(&claim.org_id).await;
        let bound = |key: &str, index: usize| {
            config
                .get(key)
                .and_then(Value::as_u64)
                .unwrap_or(bounds[index])
        };
        let timeout_ms = bound("timeoutMs", 0).clamp(1, 600_000);
        let max_bytes = bound("maxResponseBytes", 1).clamp(1, 64 * 1_048_576) as usize;
        let max_redirects = bound("maxRedirects", 2).min(20) as usize;
        let streamed = config.get("bodyMode").and_then(Value::as_str) == Some("stream");
        let preview_bytes = bound("streamPreviewBytes", 3).clamp(1_024, 1_048_576) as usize;
        // A secret that crosses the end of the preview must be seen whole.
        let kept_bytes = preview_bytes + scope.longest_secret().saturating_sub(1);

        // Once sent, a mutating request may have been applied whatever comes back.
        let dispatched = Arc::new(AtomicBool::new(false));
        if write_side {
            scope.begin_write().await;
        }
        let resp = fetch_http_target(
            url,
            FetchOptions {
                method,
                headers,
                body,
                timeout_ms: Some(timeout_ms),
                max_response_bytes: Some(max_bytes),
                max_redirects: Some(max_redirects),
                disable_redirects: max_redirects == 0,
                discard_body: false,
                preview_bytes: streamed.then_some(kept_bytes),
                extra_sensitive_headers,
                dispatched: Some(dispatched.clone()),
            },
        )
        .await
        .map_err(|e| {
            let mut err = ExecError::plain(e.to_string());
            err.write_side = write_side && dispatched.load(Ordering::Acquire);
            if write_side && !err.write_side {
                scope.withdraw_write();
            }
            err
        })?;

        let body_text = resp.body;
        let cut_off = resp.total_bytes > resp.body_bytes.len();
        if !(200..300).contains(&resp.status_code) {
            let limit = TextLimit::Chars(500);
            let (preview, _) = scope.redact_then_cut(&body_text, cut_off, str::to_owned, limit);
            let mut details = json!({ "statusCode": resp.status_code, "body": preview });
            if write_side && resp.method_changed {
                details["effectOutcome"] = json!("unknown");
            }
            let mut err = ExecError::http_status(
                resp.status_code,
                format!("HTTP {} calling {url}", resp.status_code),
                Some(details),
            );
            err.write_side = write_side;
            return Err(err);
        }

        // A preview may stop in the middle of a document, so it is never parsed.
        if streamed {
            let limit = TextLimit::Bytes(preview_bytes);
            let (preview, _) = scope.redact_then_cut(&body_text, cut_off, str::to_owned, limit);
            return Ok(json!({
                "statusCode": resp.status_code,
                "ok": true,
                "body": preview,
                "streamed": true,
                "streamedBytes": resp.total_bytes,
                "streamTruncated": resp.total_bytes > preview_bytes,
            }));
        }

        let media_type = resp
            .content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let expects_json = media_type == "application/json" || media_type.ends_with("+json");
        let mut out = Map::new();
        out.insert("statusCode".to_owned(), json!(resp.status_code));
        out.insert("ok".to_owned(), json!(true));
        out.insert("body".to_owned(), json!(body_text));

        if body_text.len() > HTTP_JSON_PROJECTION_MAX {
            out.insert("json".to_owned(), Value::Null);
            if expects_json {
                out.insert("jsonParseSkipped".to_owned(), json!("body_too_large"));
            }
        } else {
            match serde_json::from_str::<Value>(&body_text) {
                Ok(parsed) => {
                    out.insert("json".to_owned(), parsed);
                }
                Err(_) => {
                    out.insert("json".to_owned(), Value::Null);
                    if expects_json {
                        out.insert("jsonParseError".to_owned(), json!(true));
                    }
                }
            }
        }
        Ok(Value::Object(out))
    }

    /// The organization's outbound bounds: timeout, response bytes, redirects
    /// and preview bytes.
    async fn http_bounds(&self, org_id: &str) -> [u64; 4] {
        let tenant_rows: HashMap<String, Value> = db_meta::list_org_config_rows(&self.pool, org_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row.key, row.value_json.0))
            .collect();
        let resolve = |key: &str, fallback: u64| {
            get_definition(key)
                .and_then(|def| {
                    resolve_one(def, &tenant_rows, &|k: &str| std::env::var(k).ok())
                        .0
                        .as_f64()
                })
                .map_or(fallback, |value| value as u64)
        };
        [
            resolve("http.timeoutMs", 30_000),
            resolve("http.maxResponseBytes", 1_000_000),
            resolve("http.maxRedirects", 5),
            resolve("http.streamPreviewBytes", 65_536),
        ]
    }

    async fn execute_mcp_tool_node(
        &self,
        claim: &ClaimedNodeRow,
        workflow_id: &str,
        config: &Map<String, Value>,
        dry_run: bool,
        scope: &ExecScope,
    ) -> Result<Value, ExecError> {
        let alias = config
            .get("connectionAlias")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ExecError::plain("mcp_tool requires config.connectionAlias"))?;
        let tool_name = config
            .get("toolName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ExecError::plain("mcp_tool requires config.toolName"))?;
        let input = config
            .get("input")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let timeout_ms = config
            .get("timeoutMs")
            .and_then(Value::as_u64)
            .unwrap_or(30_000);

        let _ = insert_single_event_best_effort(
            &self.pool,
            &NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: claim.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "mcp_tool.started".to_owned(),
                payload: scope.redact(&json!({ "connectionAlias": alias, "toolName": tool_name })),
                created_at: event_now(),
                actor: ENGINE_ACTOR_ID.to_owned(),
            },
        )
        .await;

        let env = execute_mcp_tool(
            self.state.as_ref(),
            &self.pool,
            &claim.org_id,
            McpToolCall {
                connection_alias: alias.to_owned(),
                tool_name: tool_name.to_owned(),
                input,
                timeout_ms,
                run_id: claim.run_id.clone(),
                node_id: claim.node_id.clone(),
                workflow_id: workflow_id.to_owned(),
            },
            dry_run,
            scope,
        )
        .await;

        let mut completed = Map::new();
        completed.insert("connectionAlias".to_owned(), json!(alias));
        completed.insert("toolName".to_owned(), json!(tool_name));
        completed.insert("ok".to_owned(), json!(env.ok));
        completed.insert("latencyMs".to_owned(), json!(env.latency_ms));
        completed.insert("writeSide".to_owned(), json!(env.write_side));
        if !env.error.is_empty() {
            completed.insert("error".to_owned(), json!(env.error));
        }
        if !env.sandbox_failure_code.is_empty() {
            completed.insert(
                "sandboxFailureCode".to_owned(),
                json!(env.sandbox_failure_code),
            );
        }
        if !env.stderr_tail.is_empty() {
            completed.insert("stderrTail".to_owned(), json!(env.stderr_tail));
        }
        let _ = insert_single_event_best_effort(
            &self.pool,
            &NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: claim.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "mcp_tool.completed".to_owned(),
                payload: scope.redact(&Value::Object(completed)),
                created_at: event_now(),
                actor: ENGINE_ACTOR_ID.to_owned(),
            },
        )
        .await;

        if !env.sandbox_failure_code.is_empty() {
            let _ = insert_single_event_best_effort(
                &self.pool,
                &NewRunEventRow {
                    id: new_uuid_v7(),
                    run_id: claim.run_id.clone(),
                    org_id: claim.org_id.clone(),
                    node_id: Some(claim.node_id.clone()),
                    event_type: "mcp.sandbox.terminated".to_owned(),
                    payload: scope.redact(&json!({
                        "connectionAlias": alias,
                        "toolName": tool_name,
                        "reason": env.sandbox_failure_code,
                        "stderrTail": (!env.stderr_tail.is_empty()).then_some(&env.stderr_tail),
                        "writeSide": env.write_side,
                    })),
                    created_at: event_now(),
                    actor: ENGINE_ACTOR_ID.to_owned(),
                },
            )
            .await;
        }

        if !env.ok {
            let err_txt = if env.error.is_empty() {
                "unknown"
            } else {
                env.error.as_str()
            };
            let mut err = ExecError::plain(format!("mcp_tool failed: {err_txt}"));
            err.write_side = env.write_side && scope.may_have_written();
            return Err(err);
        }
        Ok(json!({ "status": "completed", "output": env.output }))
    }

    /// Has the first write of this step leave a mark once its checks passed.
    fn mark_write_attempt(&self, claim: &ClaimedNodeRow, scope: &ExecScope) {
        let event = NewRunEventRow {
            id: new_uuid_v7(),
            run_id: claim.run_id.clone(),
            org_id: claim.org_id.clone(),
            node_id: Some(claim.node_id.clone()),
            event_type: "node.write.attempted".to_owned(),
            payload: json!({ "attempt": claim.attempt }),
            created_at: event_now(),
            actor: ENGINE_ACTOR_ID.to_owned(),
        };
        scope.record_first_write(&self.pool, event);
    }

    async fn execute_tool_node_outcome(
        &self,
        claim: &ClaimedNodeRow,
        config: &Map<String, Value>,
        policy: &HashSet<String>,
        dry_run: bool,
        redacted_values: &[String],
        scope: &ExecScope,
    ) -> Result<NodeOutcome, ExecError> {
        let tool_name = config
            .get("tool")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ExecError::plain("Tool node requires config.tool"))?;
        let input = config
            .get("input")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let result_policy = config
            .get("resultPolicy")
            .and_then(Value::as_str)
            .unwrap_or("require_ok");

        let explicit_require = config
            .get("requireApproval")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let waiting = if explicit_require && !dry_run {
            self.gate_tool_call(claim, tool_name, &input, redacted_values, scope)
                .await?
        } else {
            self.gate_listed_call(
                claim,
                policy,
                tool_name,
                &input,
                dry_run,
                redacted_values,
                scope,
            )
            .await?
        };
        if let Some(waiting) = waiting {
            return Ok(NodeOutcome::Waiting(waiting));
        }

        self.mark_write_attempt(claim, scope);
        let out = self
            .execute_raw_tool(claim, tool_name, &input, result_policy, dry_run, scope)
            .await?;
        Ok(NodeOutcome::Succeeded(json!({
            "tool": tool_name,
            "result": out,
        })))
    }

    /// Reads the tools whose every call waits for a person. An unreadable or
    /// malformed policy is an error, so no listed call slips through.
    async fn tool_approval_policy(&self, org_id: &str) -> Result<HashSet<String>, ExecError> {
        let unavailable =
            |message: &str| ExecError::coded("TOOL_APPROVAL_POLICY_UNAVAILABLE", message);
        let raw = db_org::get_org_config_value(&self.pool, org_id, TOOL_APPROVAL_POLICY_KEY)
            .await
            .map_err(|_| unavailable("tool approval policy is temporarily unavailable"))?;
        let Some(raw) = raw else {
            return Ok(HashSet::new());
        };
        let text = serde_json::from_str::<String>(raw.0.get()).map_err(|_| {
            unavailable("tool approval policy is malformed and cannot be evaluated")
        })?;
        parse_tool_approval_policy(&text)
            .map(|tools| tools.into_iter().collect())
            .map_err(|_| unavailable("tool approval policy is invalid and cannot be evaluated"))
    }

    /// The first key that keeps this agent step from writing, or `None`.
    async fn agent_write_refusal(
        &self,
        claim: &ClaimedNodeRow,
        wf: &Workflow,
        node: &Node,
    ) -> Option<Value> {
        let ceiling = agent_step_ceiling(wf, node);
        let result = check_write_gate(&self.pool, &claim.org_id, AGENT_WRITE_GATE)
            .await
            .with_ceiling(ceiling.is_none());
        AGENT_WRITE_GATE.refused_by(result, ceiling.unwrap_or(""))
    }

    /// Pauses a listed `tool` or `http` step. A request already raised for the
    /// step still decides it, so unlisting a tool cannot run a denied call.
    #[allow(clippy::too_many_arguments)]
    async fn gate_listed_call(
        &self,
        claim: &ClaimedNodeRow,
        policy: &HashSet<String>,
        tool_name: &str,
        input: &Map<String, Value>,
        dry_run: bool,
        redacted_values: &[String],
        scope: &ExecScope,
    ) -> Result<Option<WaitingSignal>, ExecError> {
        let listed =
            policy.contains(tool_name) && !(dry_run && tool_call_write_side(tool_name, input));
        let gated = listed
            || db_ex::has_live_tool_approval(&self.pool, &claim.run_id, &claim.node_id)
                .await
                .map_err(|e| ExecError::plain(format!("read tool approval: {e}")))?;
        if !gated {
            return Ok(None);
        }
        self.gate_tool_call(claim, tool_name, input, redacted_values, scope)
            .await
    }

    /// Runs a tool a loop or an agent picked. Neither can hold an approval, so
    /// a listed tool is refused; a validation run still skips the write.
    async fn execute_unapproved_tool(
        &self,
        claim: &ClaimedNodeRow,
        policy: &HashSet<String>,
        tool_name: &str,
        input: &Map<String, Value>,
        dry_run: bool,
        scope: &ExecScope,
    ) -> Result<Value, ExecError> {
        if policy.contains(tool_name) && !(dry_run && tool_call_write_side(tool_name, input)) {
            return Err(ExecError::coded(
                "TOOL_APPROVAL_REQUIRED",
                format!(
                    "Tool {tool_name} needs a person's approval and runs only as an approved tool or http step"
                ),
            ));
        }
        self.execute_raw_tool(claim, tool_name, input, "require_ok", dry_run, scope)
            .await
    }

    async fn gate_tool_call(
        &self,
        claim: &ClaimedNodeRow,
        tool_name: &str,
        input: &Map<String, Value>,
        redacted_values: &[String],
        scope: &ExecScope,
    ) -> Result<Option<WaitingSignal>, ExecError> {
        let original = Value::Object(input.clone());
        let masked = redact_sensitive_keys(&redact_values(&original, redacted_values));
        let mut masked_at = Vec::new();
        collect_masked_paths(&original, &masked, "", &mut masked_at);
        let params_val = json!({ "values": masked, "masked": masked_at });
        let params_bytes = serde_json::to_vec(&params_val).unwrap_or_default();
        if params_bytes.len() > 64_000 {
            let mut err = ExecError::coded(
                "TOOL_APPROVAL_UNREVIEWABLE",
                "Tool parameters are too large to review",
            );
            err.name = "ToolApprovalError".to_owned();
            return Err(err);
        }

        let named = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let mut credentials: BTreeSet<String> = BTreeSet::new();
        credentials.extend(named(input.get("auth").and_then(|a| a.get("credential"))));
        if let Some(name) = named(input.get("credential")) {
            credentials.insert(name);
        } else if tool_name == "email.send" {
            // The org default the tool falls back to is part of the call.
            let name = load_org_config_string(&self.pool, &claim.org_id, "email.credential").await;
            credentials.extend(Some(name.trim().to_owned()).filter(|n| !n.is_empty()));
        }

        // Read before the run lock, which must not wait for a second connection.
        let deciders = match self.state.as_ref().and_then(|state| state.auth.as_ref()) {
            Some(auth) => tool_approval_deciders(auth, &claim.org_id)
                .await
                .map_err(|e| ExecError::plain(format!("list tool approvers: {e}")))?,
            None => (Vec::new(), false),
        };
        let second_person = load_approvals_require_second_person(&self.pool, &claim.org_id).await;

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ExecError::plain(format!("tool approval tx: {e}")))?;
        db_rl::acquire_run_completion_lock_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| ExecError::plain(format!("tool approval lock: {e}")))?;
        let held = db_dw::get_run_node_claim_tx(&mut tx, &claim.run_id, &claim.node_id)
            .await
            .map_err(|e| ExecError::plain(format!("tool approval claim: {e}")))?;
        if !held.is_some_and(|row| {
            row.status == "running"
                && row.queue_publication_generation == claim.queue_publication_generation
        }) {
            return Err(ExecError::coded(
                janusly_core::dag_exec::LOOP_SUPERSEDED_CODE,
                "tool approval superseded by newer claim",
            ));
        }

        let mut cred_revs = Map::new();
        let mut pinned = ApprovedCredentials::new();
        for name in &credentials {
            match db_ex::get_credential_by_org_name_tx(&mut tx, &claim.org_id, name).await {
                Ok(Some(row)) => {
                    cred_revs.insert(
                        name.clone(),
                        json!([
                            row.id,
                            row.kind,
                            row.secret_ref,
                            format_rfc3339_nano(row.updated_at)
                        ]),
                    );
                    pinned.insert(name.clone(), Some((row.id, row.updated_at)));
                }
                Ok(None) => {
                    cred_revs.insert(name.clone(), Value::Null);
                    pinned.insert(name.clone(), None);
                }
                Err(e) => return Err(ExecError::plain(format!("credential lookup: {e}"))),
            }
        }
        let digest_input = serde_json::to_vec(&json!({
            "tool": tool_name,
            "input": input,
            "credentials": Value::Object(cred_revs),
        }))
        .unwrap_or_default();
        let digest = self
            .signing_keys
            .digest("janusly.tool-approval.v1", &digest_input);

        let mut live =
            match db_ex::get_live_tool_approval_tx(&mut tx, &claim.run_id, &claim.node_id)
                .await
                .map_err(|e| ExecError::plain(format!("read tool approval: {e}")))?
            {
                Some(row) => row,
                None => {
                    let requesters = db_ex::list_tool_approval_requesters_tx(
                        &mut tx,
                        &claim.run_id,
                        &claim.node_id,
                        32,
                    )
                    .await
                    .map_err(|e| ExecError::plain(format!("list requesters: {e}")))?;
                    let (members, known) = &deciders;
                    let eligible = known.then(|| {
                        let left = exclude_requesters(members, &requesters, second_person);
                        i32::try_from(left.len()).unwrap_or(i32::MAX)
                    });
                    db_ex::insert_tool_approval_tx(
                        &mut tx,
                        &Uuid::new_v4().to_string(),
                        &claim.org_id,
                        &claim.run_id,
                        &claim.node_id,
                        tool_name,
                        &params_val,
                        &digest,
                        &requesters,
                        eligible,
                    )
                    .await
                    .map_err(|e| ExecError::plain(format!("insert tool approval: {e}")))?
                }
            };

        if live.status == "pending" {
            let expired = db_ex::expire_tool_approval_tx(&mut tx, &live.id)
                .await
                .map_err(|e| ExecError::plain(format!("expire tool approval: {e}")))?;
            if expired == 0 {
                tx.commit()
                    .await
                    .map_err(|e| ExecError::plain(format!("commit tool approval: {e}")))?;
                let deadline = live.expires_at;
                let mut meta = Map::new();
                meta.insert("kind".to_owned(), json!("tool_approval"));
                meta.insert("approvalId".to_owned(), json!(live.id));
                meta.insert("tool".to_owned(), json!(live.tool));
                meta.insert(
                    "params".to_owned(),
                    live.params_json
                        .0
                        .get("values")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                );
                meta.insert(
                    "maskedPaths".to_owned(),
                    live.params_json
                        .0
                        .get("masked")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                );
                meta.insert("paramsDigest".to_owned(), json!(live.params_digest));
                meta.insert("requiredApprovals".to_owned(), json!(1));
                meta.insert("requesterIds".to_owned(), json!(live.requester_ids));
                meta.insert("deadlineAt".to_owned(), json!(format_millis_z(deadline)));
                meta.insert("onTimeout".to_owned(), json!("fail"));
                if let Some(el) = live.eligible_approvers {
                    meta.insert("eligibleApprovers".to_owned(), json!(el));
                }
                return Ok(Some(WaitingSignal {
                    reason: "Waiting for human approval".to_owned(),
                    metadata: meta,
                    wake_at: Some(deadline),
                }));
            }
            live.status = "expired".to_owned();
        }

        let in_time = db_ex::consume_tool_approval_tx(&mut tx, &live.id)
            .await
            .map_err(|e| ExecError::plain(format!("consume tool approval: {e}")))?
            .ok_or_else(|| {
                ExecError::plain(format!("tool approval {} was already spent", live.id))
            })?;
        tx.commit()
            .await
            .map_err(|e| ExecError::plain(format!("commit consume tool approval: {e}")))?;

        if live.status == "denied" {
            let mut err =
                ExecError::coded("TOOL_APPROVAL_DENIED", "An approver denied this tool call");
            err.name = "ToolApprovalError".to_owned();
            return Err(err);
        }
        if live.status != "approved" || !in_time {
            let mut err = ExecError::coded(
                "TOOL_APPROVAL_EXPIRED",
                "No approver decided before the request expired",
            );
            err.name = "ToolApprovalError".to_owned();
            return Err(err);
        }
        if !self.signing_keys.verify_digest(
            "janusly.tool-approval.v1",
            &digest_input,
            &live.params_digest,
        ) {
            let mut err = ExecError::coded(
                "TOOL_APPROVAL_PARAMS_CHANGED",
                "Tool parameters differ from the approved ones",
            );
            err.name = "ToolApprovalError".to_owned();
            return Err(err);
        }
        scope.pin_credentials(pinned);
        Ok(None)
    }

    /// Runs one tool and scrubs the secrets it resolved, so loops, agents and
    /// events only ever see a clean result.
    async fn execute_raw_tool(
        &self,
        claim: &ClaimedNodeRow,
        tool_name: &str,
        input: &Map<String, Value>,
        result_policy: &str,
        dry_run: bool,
        scope: &ExecScope,
    ) -> Result<Value, ExecError> {
        self.dispatch_tool(claim, tool_name, input, result_policy, dry_run, scope)
            .await
            .map(|out| scope.redact(&out))
            .map_err(|mut err| {
                err.message = scope.redact_text(&err.message);
                err.details = err.details.map(|d| scope.redact(&d));
                err
            })
    }

    async fn dispatch_tool(
        &self,
        claim: &ClaimedNodeRow,
        tool_name: &str,
        input: &Map<String, Value>,
        result_policy: &str,
        dry_run: bool,
        scope: &ExecScope,
    ) -> Result<Value, ExecError> {
        if let Some(res) = execute_pure_builtin_tool(tool_name, input) {
            return res;
        }
        if tool_name == "catalog.lookup" {
            let type_slug = input.get("type").and_then(Value::as_str).unwrap_or("");
            let key = input.get("key").and_then(Value::as_str).unwrap_or("");
            let fallback = input
                .get("fallbackKey")
                .and_then(Value::as_str)
                .unwrap_or("");
            let path = input.get("path").and_then(Value::as_str).unwrap_or("");
            let mut keys = vec![key];
            if !fallback.is_empty() {
                keys.push(fallback);
            }
            return match lookup_coalesce(&self.pool, &claim.org_id, type_slug, &keys, path).await {
                Ok(res) => Ok(json!({
                    "ok": true,
                    "found": res.found,
                    "type": res.type_slug,
                    "key": res.key,
                    "resolvedKey": res.resolved_key,
                    "path": res.path,
                    "hops": res.hops,
                    "cycleDetected": res.cycle_detected,
                    "usedDefault": !res.found && input.contains_key("default"),
                    "entry": res.entry,
                    "value": if res.found {
                        res.value
                    } else {
                        input.get("default").cloned().unwrap_or(Value::Null)
                    },
                })),
                Err(LookupError::Validation(e)) => Err(ExecError::plain(e.to_string())),
                Err(LookupError::Db) => Err(ExecError::plain("catalog lookup failed")),
            };
        }
        if tool_name == "http.request" {
            // Validation refuses `auth`: only an http step may name a credential.
            let mut checked = input.clone();
            checked.remove("bodyMode");
            checked.remove("streamPreviewBytes");
            validate_tool_input(
                tool_name,
                &checked,
                InputValidationOptions {
                    require_all: true,
                    allow_whole_templates: false,
                },
            )
            .map_err(ExecError::plain)?;
            return self.execute_http_node(claim, input, dry_run, scope).await;
        }

        // Core integration tools (`slack.post`, `github.create_issue`, `webhook.send`)
        if matches!(
            tool_name,
            "slack.post" | "github.create_issue" | "webhook.send"
        ) {
            if dry_run {
                return Ok(json!({
                    "ok": true,
                    "skipped": true,
                    "dryRun": true,
                    "tool": tool_name,
                }));
            }
            if let Err(err_msg) = validate_tool_input(
                tool_name,
                input,
                InputValidationOptions {
                    require_all: true,
                    allow_whole_templates: false,
                },
            ) {
                return Err(ExecError::plain(err_msg));
            }
            let Some(state) = self.state.as_ref() else {
                return Err(ExecError::plain(format!(
                    "Integration tool {tool_name} unavailable without server state"
                )));
            };
            let envelope = execute_integration_tool(
                state,
                &self.pool,
                &claim.org_id,
                &claim.run_id,
                &claim.node_id,
                tool_name,
                input,
                true,
                scope,
            )
            .await;
            let ok = envelope.get("ok").and_then(Value::as_bool).unwrap_or(false);
            if !ok && result_policy != "envelope" {
                let msg = envelope
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("integration tool failed");
                let mut err = ExecError::coded("TOOL_RESULT_NOT_OK", msg);
                err.write_side = true;
                err.details = Some(Value::Object(envelope));
                return Err(err);
            }
            return Ok(Value::Object(envelope));
        }

        // Extended integration/document/sheet/pagerduty/github/db/vector tools.
        if is_extended_tool(tool_name) {
            if !dry_run
                && let Err(err_msg) = validate_tool_input(
                    tool_name,
                    input,
                    InputValidationOptions {
                        require_all: true,
                        allow_whole_templates: false,
                    },
                )
            {
                return Err(ExecError::plain(err_msg));
            }
            let envelope = execute_extended_tool(
                self.state.as_ref(),
                &self.pool,
                &claim.org_id,
                &claim.run_id,
                &claim.node_id,
                tool_name,
                input,
                dry_run,
                scope,
            )
            .await;
            let ok = envelope.get("ok").and_then(Value::as_bool).unwrap_or(false);
            if !ok && result_policy != "envelope" {
                let msg = envelope
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("tool execution failed");
                let mut err = ExecError::coded("TOOL_RESULT_NOT_OK", msg);
                err.write_side = is_write_side_tool(tool_name);
                err.details = Some(envelope);
                return Err(err);
            }
            return Ok(envelope);
        }

        Err(ExecError::plain(format!("Unknown tool: {tool_name}")))
    }

    /// Runs one loop item between its two checkpoints. An error ends the loop.
    async fn run_loop_item(
        &self,
        claim: &ClaimedNodeRow,
        call: &LoopCall<'_>,
        index: usize,
        rendered: Result<(Map<String, Value>, String), ExecError>,
        previous: Option<&db_dw::RunLoopItemRow>,
    ) -> Result<LoopItem, ExecError> {
        let describe = |err: &ExecError| {
            let error = json!({ "message": err.message, "name": err.name, "code": err.code });
            redact_values(&error, call.redacted_values)
        };
        let (tool_input, input_hash) = match rendered {
            Ok(pair) => pair,
            Err(err) => {
                return Ok(LoopItem::Failed {
                    error: describe(&err),
                    unknown: false,
                });
            }
        };

        // Idempotent redrive: reuse checkpointed output for already-succeeded items.
        if !call.dry_run
            && let Some(prev) = previous
            && prev.status == "succeeded"
            && prev.tool == call.tool_name
            && prev.input_hash == input_hash
        {
            let cached = prev
                .result_json
                .as_ref()
                .and_then(|j| serde_json::from_str::<Value>(j.0.get()).ok())
                .unwrap_or(Value::Null);
            return Ok(LoopItem::Succeeded(cached));
        }

        let checkpoint = |saved: Result<u64, sqlx::Error>| match saved {
            Ok(0) => Err(ExecError::coded(
                janusly_core::dag_exec::LOOP_SUPERSEDED_CODE,
                "loop item execution superseded by newer claim",
            )),
            Ok(_) => Ok(()),
            Err(e) => {
                let message = format!("Loop checkpoint persistence failed: {e}");
                let mut err = ExecError::coded("LOOP_CHECKPOINT_FAILED", message);
                err.write_side = call.write_side;
                Err(err)
            }
        };
        if !call.dry_run {
            checkpoint(
                db_dw::mark_run_loop_item_in_flight(
                    &self.pool,
                    &claim.org_id,
                    &claim.run_id,
                    &claim.node_id,
                    index as i32,
                    call.tool_name,
                    &input_hash,
                    call.execution_id,
                )
                .await,
            )?;
        }

        let item = match self
            .execute_unapproved_tool(
                claim,
                call.policy,
                call.tool_name,
                &tool_input,
                call.dry_run,
                call.scope,
            )
            .await
        {
            Ok(out) => LoopItem::Succeeded(redact_values(&out, call.redacted_values)),
            Err(err) => LoopItem::Failed {
                error: describe(&err),
                unknown: !call.dry_run && !write_not_applied(&err),
            },
        };
        if !call.dry_run {
            let (status, stored, truncated) = match &item {
                LoopItem::Succeeded(out) => {
                    let size = serde_json::to_vec(out).unwrap_or_default().len();
                    let stored = safe_persist_value(out, LOOP_ITEM_MAX_BYTES);
                    ("succeeded", stored, size > LOOP_ITEM_MAX_BYTES)
                }
                LoopItem::Failed { error, unknown } => {
                    let status = if *unknown { "unknown" } else { "failed" };
                    (status, error.clone(), false)
                }
            };
            checkpoint(
                db_dw::save_run_loop_item_outcome(
                    &self.pool,
                    &claim.org_id,
                    &claim.run_id,
                    &claim.node_id,
                    index as i32,
                    call.execution_id,
                    status,
                    Some(&stored),
                    truncated,
                )
                .await,
            )?;
        }
        Ok(item)
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_loop_node(
        &self,
        claim: &ClaimedNodeRow,
        wf: &Workflow,
        config: &Map<String, Value>,
        expressions: &AuthoredExpressions,
        deferred_spans: &HashSet<String>,
        run_context: &Value,
        policy: &HashSet<String>,
        dry_run: bool,
        redacted_values: &[String],
        scope: &ExecScope,
    ) -> Result<Value, ExecError> {
        let items: Vec<Value> = match config.get("items") {
            Some(Value::Array(arr)) => arr.clone(),
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    Vec::new()
                } else if trimmed.starts_with('[')
                    && let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(trimmed)
                {
                    arr
                } else {
                    trimmed
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| Value::String(s.to_owned()))
                        .collect()
                }
            }
            _ => {
                return Err(ExecError::plain(
                    "loop requires config.items to resolve to an array",
                ));
            }
        };
        let mode = config.get("mode").and_then(Value::as_str).unwrap_or("map");
        let max_items = config
            .get("maxItems")
            .and_then(Value::as_u64)
            .unwrap_or(1000)
            .min(1000) as usize;
        if items.len() > max_items {
            return Err(ExecError::plain(format!(
                "loop items ({}) exceed maxItems ({max_items})",
                items.len()
            )));
        }

        let mut catalog = CatalogSession::new(CatalogDb::Pool(&self.pool), &claim.org_id);
        match mode {
            "map" => {
                let Some((template_key, template)) = ["mapping", "template"]
                    .into_iter()
                    .find_map(|key| Some((key, config.get(key)?)))
                else {
                    let count = items.len();
                    return Ok(json!({ "results": items, "items": items, "count": count }));
                };
                let mut results = Vec::with_capacity(items.len());
                let mut unresolved = BTreeSet::new();
                for (index, item) in items.iter().enumerate() {
                    let scope = json!({
                        "context": run_context,
                        "inputs": Value::Object(config.clone()),
                        "item": item,
                        "index": index,
                    });
                    let out = catalog
                        .run(|answers| {
                            let opts = second_pass(deferred_spans, &[&template_key], answers);
                            render_template_with_redactions(template, &scope, &opts)
                        })
                        .await
                        .map_err(|e| ExecError::plain(e.to_string()))?
                        .map_err(ExecError::plain)?;
                    unresolved.extend(out.unresolved_paths);
                    results.push(out.rendered);
                }
                let unresolved: Vec<String> = unresolved.into_iter().collect();
                report_unresolved_paths(&self.pool, claim, wf, &unresolved).await?;
                let count = results.len();
                Ok(json!({ "results": results, "items": results, "count": count }))
            }
            "filter" => {
                let pointer = ["/expression", "/condition"]
                    .into_iter()
                    .find(|pointer| expressions.text(pointer).is_some())
                    .ok_or_else(|| ExecError::plain("loop filter mode requires expression"))?;
                let mut results = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    let mut ctx_map = run_context.as_object().cloned().unwrap_or_default();
                    ctx_map.insert("item".to_owned(), item.clone());
                    ctx_map.insert("index".to_owned(), json!(index));
                    let ctx_val = Value::Object(ctx_map);
                    let keep = catalog
                        .run(|answers| {
                            let scope = Scope {
                                context: ctx_val.clone(),
                                inputs: json!({ "item": item, "index": index }),
                                catalog: Some(answers),
                                ..Scope::default()
                            };
                            expressions.evaluate(pointer, scope)
                        })
                        .await
                        .map_err(|e| ExecError::plain(e.to_string()))?
                        .map_err(ExecError::plain)?;
                    if keep {
                        results.push(item.clone());
                    }
                }
                let count = results.len();
                Ok(json!({ "results": results, "items": results, "count": count }))
            }
            "reduce" => {
                let initial = config.get("initial").cloned().unwrap_or(json!(0));
                let op = config
                    .get("operation")
                    .and_then(Value::as_str)
                    .unwrap_or("sum");
                let value = match op {
                    "count" => json!(items.len()),
                    "concat" => {
                        let mut acc = initial.as_array().cloned().unwrap_or_default();
                        for item in &items {
                            if let Some(arr) = item.as_array() {
                                acc.extend(arr.iter().cloned());
                            } else {
                                acc.push(item.clone());
                            }
                        }
                        Value::Array(acc)
                    }
                    _ => {
                        let mut sum = initial.as_f64().unwrap_or(0.0);
                        let field = config.get("field").and_then(Value::as_str);
                        for item in &items {
                            let val = match field {
                                Some(f) => item.get(f).and_then(Value::as_f64).unwrap_or(0.0),
                                None => item.as_f64().unwrap_or(0.0),
                            };
                            sum += val;
                        }
                        json!(sum)
                    }
                };
                Ok(json!({ "value": value, "count": items.len() }))
            }
            "for_each" => {
                let tool_name = config
                    .get("tool")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ExecError::plain("loop for_each mode requires config.tool"))?;
                let raw_input = config
                    .get("input")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let tolerated_count = config.get("toleratedFailureCount").and_then(Value::as_u64);
                let tolerated_percentage = config
                    .get("toleratedFailurePercentage")
                    .and_then(Value::as_f64);
                let total = items.len();
                let config_digest = loop_config_digest(config);
                let execution_id = new_uuid_v7();

                // Persist per-item loop checkpoints on live runs (dry_run writes 0 rows).
                let mut existing_items: HashMap<i32, db_dw::RunLoopItemRow> = HashMap::new();
                let mut confirm_changed_inputs = false;
                let mut confirm_unknown_items = false;
                if !dry_run {
                    let mut tx =
                        self.pool.begin().await.map_err(|e| {
                            ExecError::plain(format!("begin loop checkpoint tx: {e}"))
                        })?;
                    let begin = db_dw::begin_run_loop_execution_tx(
                        &mut tx,
                        &claim.org_id,
                        &claim.run_id,
                        &claim.node_id,
                        claim.queue_publication_generation,
                        &execution_id,
                        total as i32,
                        &config_digest,
                    )
                    .await
                    .map_err(|e| ExecError::plain(format!("begin loop execution: {e}")))?;
                    let Some(flags) = begin else {
                        return Err(ExecError::coded(
                            janusly_core::dag_exec::LOOP_SUPERSEDED_CODE,
                            "loop execution superseded by newer claim",
                        ));
                    };
                    confirm_changed_inputs = flags.confirm_changed_inputs;
                    confirm_unknown_items = flags.confirm_unknown_items;
                    db_dw::promote_in_flight_loop_items_to_unknown_tx(
                        &mut tx,
                        &claim.org_id,
                        &claim.run_id,
                        &claim.node_id,
                        &execution_id,
                    )
                    .await
                    .map_err(|e| ExecError::plain(format!("promote in-flight loop items: {e}")))?;
                    tx.commit()
                        .await
                        .map_err(|e| ExecError::plain(format!("commit loop start: {e}")))?;

                    let rows = db_dw::list_run_loop_items(
                        &self.pool,
                        &claim.org_id,
                        &claim.run_id,
                        &claim.node_id,
                    )
                    .await
                    .map_err(|e| ExecError::plain(format!("list loop items: {e}")))?;
                    for r in rows {
                        existing_items.insert(r.item_index, r);
                    }
                }

                // Render every item up front so input-change detection runs before any dispatch.
                type RenderedLoopItem = Result<(Map<String, Value>, String), ExecError>;
                let mut rendered_inputs: Vec<RenderedLoopItem> = Vec::with_capacity(total);
                let mut unresolved = BTreeSet::new();
                for (index, item) in items.iter().enumerate() {
                    let idem_key = format!("{}:{}:{index}", claim.run_id, claim.node_id);
                    let scope = json!({
                        "context": run_context,
                        "inputs": Value::Object(config.clone()),
                        "item": item,
                        "index": index,
                        "idempotencyKey": idem_key,
                    });
                    let rendered = catalog
                        .run(|answers| {
                            let opts = second_pass(deferred_spans, &[&"input"], answers);
                            render_template_with_redactions(&raw_input, &scope, &opts)
                        })
                        .await
                        .map_err(|e| ExecError::plain(e.to_string()))?;
                    match rendered {
                        Ok(rendered) => {
                            unresolved.extend(rendered.unresolved_paths);
                            let tool_input =
                                rendered.rendered.as_object().cloned().unwrap_or_default();
                            let hashed =
                                redact_values(&Value::Object(tool_input.clone()), redacted_values);
                            let input_hash =
                                sha256_hex(&serde_json::to_vec(&hashed).unwrap_or_default());
                            rendered_inputs.push(Ok((tool_input, input_hash)));
                        }
                        Err(e) => rendered_inputs.push(Err(ExecError::plain(e))),
                    }
                }

                let unresolved: Vec<String> = unresolved.into_iter().collect();
                report_unresolved_paths(&self.pool, claim, wf, &unresolved).await?;

                let loop_write_side = !dry_run
                    && if rendered_inputs.is_empty() {
                        is_write_side_tool(tool_name)
                    } else {
                        rendered_inputs
                            .iter()
                            .flatten()
                            .any(|(input, _)| tool_call_write_side(tool_name, input))
                    };
                let unknown: Vec<i32> = existing_items
                    .values()
                    .filter(|r| r.status == "unknown")
                    .map(|r| r.item_index)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if !dry_run && !confirm_unknown_items && !unknown.is_empty() {
                    let mut err = ExecError::coded(
                        "LOOP_AMBIGUOUS_ITEMS",
                        format!(
                            "Loop has {} item(s) with unknown write outcome; explicit replay confirmation is required before retrying them",
                            unknown.len()
                        ),
                    );
                    err.details = Some(json!({
                        "tool": tool_name,
                        "count": total,
                        "unknownCount": unknown.len(),
                        "unknownIndices": unknown,
                    }));
                    err.write_side = loop_write_side;
                    return Err(err);
                }

                if !dry_run && !confirm_changed_inputs {
                    for (index, rendered) in rendered_inputs.iter().enumerate() {
                        if let Some(prev) = existing_items.get(&(index as i32))
                            && prev.status == "succeeded"
                            && let Ok((_, ref input_hash)) = *rendered
                            && (prev.tool != tool_name || prev.input_hash != *input_hash)
                        {
                            return Err(ExecError::coded(
                                "LOOP_INPUTS_CHANGED",
                                format!(
                                    "Loop item {index} inputs changed since prior succeeded execution; confirm before re-executing"
                                ),
                            ));
                        }
                    }
                }

                let _ = insert_single_event_best_effort(
                    &self.pool,
                    &NewRunEventRow {
                        id: new_uuid_v7(),
                        run_id: claim.run_id.clone(),
                        org_id: claim.org_id.clone(),
                        node_id: Some(claim.node_id.clone()),
                        event_type: "loop.for_each.started".to_owned(),
                        payload: json!({
                            "tool": tool_name,
                            "count": total,
                            "itemCount": total,
                            "toleratedFailureCount": tolerated_count,
                            "toleratedFailurePercentage": tolerated_percentage,
                        }),
                        created_at: event_now(),
                        actor: ENGINE_ACTOR_ID.to_owned(),
                    },
                )
                .await;

                let mut results = Vec::with_capacity(total);
                let mut succeeded_count = 0usize;
                let mut failed_indices: Vec<usize> = Vec::new();
                let mut unknown_indices: Vec<usize> = Vec::new();
                let mut failures: Vec<Value> = Vec::new();

                // The rows of a sheet keep the order of the items. Calls to one
                // sheet wait for each other anyway.
                let concurrency = if tool_name == "sheet.append" {
                    1
                } else {
                    let asked = config.get("concurrency").and_then(Value::as_u64);
                    let asked = asked.unwrap_or(LOOP_DEFAULT_CONCURRENCY);
                    asked.clamp(1, LOOP_MAX_CONCURRENCY) as usize
                };
                let stopped = AtomicBool::new(false);
                let call = LoopCall {
                    tool_name,
                    execution_id: &execution_id,
                    write_side: loop_write_side,
                    policy,
                    dry_run,
                    redacted_values,
                    scope,
                };
                let calls = rendered_inputs
                    .into_iter()
                    .enumerate()
                    .map(|(index, rendered)| {
                        let (call, stopped) = (&call, &stopped);
                        let previous = existing_items.get(&(index as i32));
                        async move {
                            if stopped.load(Ordering::Acquire) {
                                return None;
                            }
                            let done = self
                                .run_loop_item(claim, call, index, rendered, previous)
                                .await;
                            if done.is_err() {
                                stopped.store(true, Ordering::Release);
                            }
                            Some((index, done))
                        }
                    });
                // An error stops new items; the ones on their way still finish.
                let mut done: Vec<_> = futures_util::stream::iter(calls)
                    .buffer_unordered(concurrency)
                    .filter_map(std::future::ready)
                    .collect()
                    .await;
                done.sort_unstable_by_key(|(index, _)| *index);
                for (index, item) in done {
                    match item? {
                        LoopItem::Succeeded(result) => {
                            succeeded_count += 1;
                            results.push(result);
                        }
                        LoopItem::Failed { error, unknown } => {
                            let mut failure = json!({ "index": index, "error": error });
                            if unknown {
                                failure["effectOutcome"] = json!("unknown");
                                unknown_indices.push(index);
                            }
                            failed_indices.push(index);
                            failures.push(failure);
                            results.push(Value::Null);
                        }
                    }
                }

                let failed_count = failed_indices.len();
                if !dry_run {
                    let _ = db_dw::settle_run_loop_replay(
                        &self.pool,
                        &claim.org_id,
                        &claim.run_id,
                        &claim.node_id,
                        &execution_id,
                        &config_digest,
                    )
                    .await;
                }
                if loop_budget_exceeded(failed_count, total, tolerated_count, tolerated_percentage)
                {
                    let details = json!({
                        "mode": "for_each",
                        "count": total,
                        "succeededCount": succeeded_count,
                        "failedCount": failed_count,
                        "unknownCount": unknown_indices.len(),
                        "toleratedFailureCount": tolerated_count,
                        "toleratedFailurePercentage": tolerated_percentage,
                        "failedIndices": failed_indices,
                        "unknownIndices": unknown_indices,
                        "failures": failures,
                    });
                    let _ = insert_single_event_best_effort(
                        &self.pool,
                        &NewRunEventRow {
                            id: new_uuid_v7(),
                            run_id: claim.run_id.clone(),
                            org_id: claim.org_id.clone(),
                            node_id: Some(claim.node_id.clone()),
                            event_type: "loop.failure_budget.exceeded".to_owned(),
                            payload: details.clone(),
                            created_at: event_now(),
                            actor: ENGINE_ACTOR_ID.to_owned(),
                        },
                    )
                    .await;
                    let mut err = ExecError::coded(
                        "LOOP_FAILURE_BUDGET_EXCEEDED",
                        format!(
                            "Loop failure budget exceeded: {failed_count} of {total} items failed"
                        ),
                    );
                    err.details = Some(details);
                    err.write_side = loop_write_side;
                    return Err(err);
                }

                let _ = insert_single_event_best_effort(
                    &self.pool,
                    &NewRunEventRow {
                        id: new_uuid_v7(),
                        run_id: claim.run_id.clone(),
                        org_id: claim.org_id.clone(),
                        node_id: Some(claim.node_id.clone()),
                        event_type: "loop.completed".to_owned(),
                        payload: json!({
                            "mode": "for_each",
                            "count": total,
                            "succeededCount": succeeded_count,
                            "failedCount": failed_count,
                            "failedIndices": failed_indices,
                        }),
                        created_at: event_now(),
                        actor: ENGINE_ACTOR_ID.to_owned(),
                    },
                )
                .await;

                Ok(json!({
                    "mode": "for_each",
                    "results": results,
                    "count": total,
                    "succeededCount": succeeded_count,
                    "failedCount": failed_count,
                    "unknownCount": unknown_indices.len(),
                    "failedIndices": failed_indices,
                    "unknownIndices": unknown_indices,
                }))
            }
            other => Err(ExecError::plain(format!("Unsupported loop mode: {other}"))),
        }
    }

    async fn execute_subworkflow_node(
        &self,
        claim: &ClaimedNodeRow,
        config: &Map<String, Value>,
        run_context: &Value,
        replay_mode: &str,
        redacted_values: &[String],
    ) -> Result<NodeOutcome, ExecError> {
        let workflow_id = config
            .get("workflowId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ExecError::plain("subworkflow.config.workflowId is required"))?;
        let pinned_version = match config.get("version") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let n = v.as_i64().filter(|n| *n >= 1).ok_or_else(|| {
                    ExecError::plain("subworkflow.config.version must be a positive integer")
                })?;
                Some(n as i32)
            }
        };

        // 1. Recursion depth guard.
        let depth = self.compute_subworkflow_depth(&claim.run_id).await?;
        let max_depth = self.resolve_subworkflow_max_depth(&claim.org_id).await;
        if depth >= max_depth {
            return Err(ExecError::plain(format!(
                "Subworkflow depth limit reached ({depth} >= {max_depth})"
            )));
        }

        // 2. Resolve child workflow version (pinned / rollout / latest).
        let dry_run = replay_mode == "validation";
        if !dry_run {
            let wf_row = db_mcp::get_active_workflow_basic(&self.pool, &claim.org_id, workflow_id)
                .await
                .map_err(|_| ExecError::plain("Subworkflow lookup failed"))?;
            let Some(wf_row) = wf_row else {
                return Err(ExecError::plain(format!(
                    "Subworkflow not found: {workflow_id} (org: {})",
                    claim.org_id
                )));
            };
            if wf_row.status != "active" {
                return Err(ExecError::plain(format!(
                    "Subworkflow is paused: {workflow_id} ({})",
                    wf_row.status
                )));
            }
        }

        let mut child_wf: Option<Workflow> = None;
        let mut child_version_id = String::new();
        let mut child_version = 0i32;
        let mut rollout_id: Option<String> = None;
        let mut rollout_variant: Option<String> = None;

        if pinned_version.is_none() && !dry_run {
            let key = format!("{}:{}", claim.run_id, claim.node_id);
            if let Ok(Some(assign)) =
                resolve_workflow_rollout_assignment(&self.pool, &claim.org_id, workflow_id, &key)
                    .await
            {
                child_wf = Some(*assign.workflow);
                child_version_id = assign.version_id.clone();
                child_version = sqlx::query_scalar::<_, i32>(
                    "SELECT version FROM workflow_versions WHERE id = $1",
                )
                .bind(&assign.version_id)
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten()
                .unwrap_or(0);
                rollout_id = Some(assign.rollout.id);
                rollout_variant = Some(assign.variant);
            }
        }
        if child_wf.is_none() {
            let rows = db_mcp::list_workflow_versions_mcp(
                &self.pool,
                &claim.org_id,
                workflow_id,
                pinned_version,
                1,
            )
            .await
            .map_err(|_| ExecError::plain("Subworkflow lookup failed"))?;
            let Some(ver) = rows.into_iter().next() else {
                return Err(ExecError::plain(format!(
                    "Subworkflow not found: {workflow_id} (org: {})",
                    claim.org_id
                )));
            };
            let parsed = parse_workflow(ver.dag_json.0.get().as_bytes()).map_err(|_| {
                ExecError::plain(format!(
                    "Subworkflow snapshot failed validation: {workflow_id}"
                ))
            })?;
            child_wf = Some(parsed);
            child_version_id = ver.id;
            child_version = ver.version;
        }
        let child_wf = child_wf.unwrap();

        let forwarded_raw = if let Some(cfg_in) = config.get("input") {
            if cfg_in.is_null() {
                json!({})
            } else {
                cfg_in.clone()
            }
        } else {
            run_context
                .get("input")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}))
        };
        let forwarded = redact_values(&forwarded_raw, redacted_values);

        // 3. Atomic transaction: insert child run + child nodes + parent waiting checkpoint.
        let child_run_id = Uuid::new_v4().to_string();
        let now = event_now();
        let child_envelope = json!({
            "workflow": &child_wf,
            "input": forwarded,
        });
        let parent_meta = json!({
            "reason": "Waiting for subworkflow completion",
            "kind": "subworkflow",
            "childRunId": child_run_id,
            "childWorkflowId": workflow_id,
            "childWorkflowVersionId": child_version_id,
            "childVersion": child_version,
            "waitingSince": format_millis_z(now),
        });
        let parent_state =
            safe_persist_value(&json!({ "waiting": parent_meta }), STATE_JSON_MAX_BYTES);

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ExecError::plain(format!("subworkflow tx begin: {e}")))?;
        db_rl::acquire_run_completion_lock_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| ExecError::plain(format!("parent lock: {e}")))?;
        let marked = db_dw::mark_run_node_waiting_tx(
            &mut tx,
            &claim.run_id,
            &claim.node_id,
            claim.queue_publication_generation,
            &parent_state,
        )
        .await
        .map_err(|e| ExecError::plain(format!("parent waiting checkpoint: {e}")))?;
        if marked == 0 {
            return Ok(NodeOutcome::AlreadyCheckpointed);
        }
        db_dw::delete_wakeup_tx(&mut tx, &claim.id)
            .await
            .map_err(|e| ExecError::plain(format!("clear wakeup: {e}")))?;

        let incoming: HashSet<&str> = child_wf.edges.iter().map(|e| e.to.as_str()).collect();
        let roots: HashSet<&str> = child_wf
            .nodes
            .iter()
            .filter(|n| !incoming.contains(n.id.as_str()))
            .map(|n| n.id.as_str())
            .collect();

        // The whole chain keeps the trace id of its root run.
        let trace_id: String = sqlx::query_scalar(
            "INSERT INTO runs (id, org_id, workflow_id, workflow_version_id, status, input_json, \
                               parent_run_id, parent_node_id, parent_link_kind, replay_mode, \
                               workflow_rollout_id, workflow_rollout_variant, trace_id) \
             VALUES ($1, $2, $3, $4, 'running', $5, $6, $7, 'subworkflow', $8, $9, $10, \
                     COALESCE((SELECT trace_id FROM runs WHERE id = $6), $11)) \
             RETURNING trace_id",
        )
        .bind(&child_run_id)
        .bind(&claim.org_id)
        .bind(workflow_id)
        .bind(&child_version_id)
        .bind(sqlx::types::Json(&child_envelope))
        .bind(&claim.run_id)
        .bind(&claim.node_id)
        .bind((!replay_mode.is_empty()).then_some(replay_mode))
        .bind(rollout_id.as_deref())
        .bind(rollout_variant.as_deref())
        .bind(Uuid::new_v4().to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| ExecError::plain(format!("insert child run: {e}")))?;
        let _span =
            telemetry::run_start_span(&child_run_id, &claim.org_id, &child_version_id, &trace_id);

        let mut events = vec![
            NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: claim.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "node.waiting".to_owned(),
                payload: safe_persist_value(
                    &json!({ "status": "waiting", "reason": "Waiting for subworkflow completion", "metadata": parent_meta }),
                    EVENT_PAYLOAD_MAX_BYTES,
                ),
                created_at: now,
                actor: ENGINE_ACTOR_ID.to_owned(),
            },
            NewRunEventRow {
                id: new_uuid_v7(),
                run_id: child_run_id.clone(),
                org_id: claim.org_id.clone(),
                node_id: None,
                event_type: "run.started".to_owned(),
                payload: json!({ "parentRunId": claim.run_id, "parentNodeId": claim.node_id }),
                created_at: now,
                actor: ENGINE_ACTOR_ID.to_owned(),
            },
        ];

        for (i, child_node) in child_wf.nodes.iter().enumerate() {
            let is_root = roots.contains(child_node.id.as_str());
            let status = if is_root { "queued" } else { "pending" };
            let attempts = if is_root { 1i32 } else { 0i32 };
            let rn_id = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO run_nodes (id, run_id, org_id, node_id, status, attempts, \
                                        enqueued_at, queue_publication_repair_after, queue_publication_generation) \
                 VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp(), \
                         CASE WHEN $7 THEN clock_timestamp() ELSE NULL END, \
                         CASE WHEN $7 THEN 1 ELSE 0 END)",
            )
            .bind(&rn_id)
            .bind(&child_run_id)
            .bind(&claim.org_id)
            .bind(&child_node.id)
            .bind(status)
            .bind(attempts)
            .bind(is_root)
            .execute(&mut *tx)
            .await
            .map_err(|e| ExecError::plain(format!("insert child run_node: {e}")))?;

            if is_root {
                events.push(NewRunEventRow {
                    id: new_uuid_v7(),
                    run_id: child_run_id.clone(),
                    org_id: claim.org_id.clone(),
                    node_id: Some(child_node.id.clone()),
                    event_type: "node.queued".to_owned(),
                    payload: json!({}),
                    created_at: now + ChronoDuration::milliseconds((i + 1) as i64),
                    actor: ENGINE_ACTOR_ID.to_owned(),
                });
            }
        }

        db_rl::insert_run_events_tx(&mut tx, &events)
            .await
            .map_err(|e| ExecError::plain(format!("insert subworkflow events: {e}")))?;
        let ready = roots.len().max(1) as i32;
        db_rl::notify_wake_tx(&mut tx, &child_run_id, ready)
            .await
            .map_err(|e| ExecError::plain(format!("notify child wake: {e}")))?;
        db_rl::notify_run_events_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| ExecError::plain(format!("notify parent events: {e}")))?;
        db_rl::notify_run_events_tx(&mut tx, &child_run_id)
            .await
            .map_err(|e| ExecError::plain(format!("notify child events: {e}")))?;
        commit_with_events(tx, &events)
            .await
            .map_err(|e| ExecError::plain(format!("commit subworkflow start: {e}")))?;

        Ok(NodeOutcome::AlreadyCheckpointed)
    }

    async fn compute_subworkflow_depth(&self, run_id: &str) -> Result<usize, ExecError> {
        let mut depth = 0usize;
        let mut current = run_id.to_owned();
        while !current.is_empty() {
            let Some(row) = db_dw::get_run_parent_link(&self.pool, &current)
                .await
                .map_err(|e| ExecError::plain(format!("depth walk: {e}")))?
            else {
                return Ok(depth);
            };
            let executable = row.parent_link_kind.as_deref() == Some("subworkflow")
                || (row.parent_link_kind.is_none()
                    && row.replay_mode.is_none()
                    && row.parent_node_id.is_some());
            let Some(parent_id) = row.parent_run_id.filter(|_| executable) else {
                return Ok(depth);
            };
            depth += 1;
            if depth > SUBWORKFLOW_DEPTH_WALKER_MAX {
                return Err(ExecError::plain(format!(
                    "Subworkflow depth walker bounded at {SUBWORKFLOW_DEPTH_WALKER_MAX} (cycle?)"
                )));
            }
            current = parent_id;
        }
        Ok(depth)
    }

    async fn resolve_subworkflow_max_depth(&self, org_id: &str) -> usize {
        if let Ok(Some(raw)) =
            db_org::get_org_config_value(&self.pool, org_id, "subworkflow.maxDepth").await
            && let Ok(n) = serde_json::from_str::<u64>(raw.0.get())
            && n >= 1
        {
            return n as usize;
        }
        if let Ok(raw) = std::env::var("JANUSLY_MAX_SUBWORKFLOW_DEPTH")
            && let Ok(n) = raw.trim().parse::<usize>()
            && n >= 1
        {
            return n;
        }
        5
    }

    /// Keyed by uppercase name. A name with no single usable credential is left
    /// out, and the render reports it as missing.
    async fn preload_template_secrets(
        &self,
        org_id: &str,
        value: &Value,
    ) -> Result<HashMap<String, String>, ExecError> {
        const UNAVAILABLE: &str = "secret store unavailable";
        let mut names = HashSet::new();
        collect_secret_names(value, &mut names);
        let mut out = HashMap::new();
        // Reserved platform names read as unset, as they do for variables.
        for name in names.into_iter().filter(|n| !n.starts_with("JANUSLY_")) {
            let rows = db_ti::list_template_secret_credentials(&self.pool, org_id, &name)
                .await
                .map_err(|_| ExecError::plain(UNAVAILABLE))?;
            let [row] = rows.as_slice() else {
                continue;
            };
            if row.expires_at.is_some_and(|exp| exp <= Utc::now()) {
                continue;
            }
            let state = self
                .state
                .as_ref()
                .ok_or_else(|| ExecError::plain(UNAVAILABLE))?;
            let secret = resolve_credential_secret_ref_checked(
                &self.pool,
                state.master_keys.as_ref(),
                org_id,
                &row.secret_ref,
            )
            .await
            .map_err(|_| ExecError::plain(UNAVAILABLE))?;
            // A shorter value could not be scrubbed from outputs.
            if let Some(secret) = secret.filter(|s| s.len() >= MIN_REDACTED_LENGTH) {
                out.insert(name, secret);
            }
        }
        Ok(out)
    }

    async fn resolve_http_credential(
        &self,
        org_id: &str,
        name: &str,
        scope: &ExecScope,
    ) -> Result<String, String> {
        let Some(state) = self.state.as_ref() else {
            return Err("credential decryption unavailable".to_owned());
        };
        for kind in ["http_credential", "http_bearer", "template_secret"] {
            if let Ok(Some(row)) =
                db_ti::get_webhook_credential_by_name_and_kind(&self.pool, org_id, kind, name).await
            {
                if let Some(problem) =
                    scope.credential_problem(name, &row.id, row.updated_at, row.expires_at)
                {
                    return Err(problem);
                }
                return resolve_credential_secret_ref(
                    &self.pool,
                    state.master_keys.as_ref(),
                    org_id,
                    &row.secret_ref,
                )
                .await
                .ok_or_else(|| format!("Credential secret missing for '{name}'"));
            }
        }
        Err(format!("Credential not found: {name}"))
    }

    /* --------------------- Completion, Retry, Failure & Waiting ---------- */

    async fn complete_node(
        &self,
        claim: &ClaimedNodeRow,
        wf: &Workflow,
        run_input: &Value,
        replay_mode: &str,
        output: Value,
    ) -> Result<(), PersistError> {
        self.complete_node_inner(claim, wf, run_input, replay_mode, output, None)
            .await
    }

    async fn complete_router_node(
        &self,
        claim: &ClaimedNodeRow,
        wf: &Workflow,
        run_input: &Value,
        replay_mode: &str,
        plan: RouterPlan,
    ) -> Result<(), PersistError> {
        let output = json!({ "decision": plan.decision });
        self.complete_node_inner(claim, wf, run_input, replay_mode, output, Some(plan))
            .await
    }

    async fn complete_node_inner(
        &self,
        claim: &ClaimedNodeRow,
        wf: &Workflow,
        run_input: &Value,
        replay_mode: &str,
        output: Value,
        router_plan: Option<RouterPlan>,
    ) -> Result<(), PersistError> {
        let output = if output.is_null() { json!({}) } else { output };
        let output_bytes = serde_json::to_vec(&output).unwrap_or_default();
        let state_json = safe_persist_value(&json!({ "output": &output }), STATE_JSON_MAX_BYTES);

        // Evaluate semantic outcome detectors before completion transaction.
        let violations = self
            .evaluate_semantic_outcome_for_node(claim, wf, replay_mode, &output)
            .await?;

        let event_payload = if output_bytes.len() <= NODE_SUCCEEDED_OUTPUT_MAX_BYTES {
            json!({ "output": &output, "attempt": claim.attempt })
        } else {
            json!({
                "outputBytes": output_bytes.len(),
                "outputTruncated": true,
                "attempt": claim.attempt,
            })
        };
        let event_json = safe_persist_value(&event_payload, EVENT_PAYLOAD_MAX_BYTES);
        let finished_at = event_now();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| PersistError::sql("begin completion tx", &e))?;
        db_rl::acquire_run_completion_lock_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("acquire lock", &e))?;

        let completed = db_dw::complete_run_node_tx(
            &mut tx,
            &claim.run_id,
            &claim.node_id,
            claim.queue_publication_generation,
            &state_json,
            finished_at,
        )
        .await
        .map_err(|e| PersistError::sql("complete node", &e))?;
        if completed == 0 {
            return Ok(());
        }

        if replay_mode.is_empty() && !claim.org_id.is_empty() {
            db_dw::record_routing_outcome_tx(
                &mut tx,
                &Uuid::new_v4().to_string(),
                &claim.org_id,
                &claim.node_id,
                1.0,
                1,
                0,
                finished_at,
            )
            .await
            .map_err(|e| PersistError::sql("record routing outcome", &e))?;
        }
        db_dw::delete_wakeup_tx(&mut tx, &claim.id)
            .await
            .map_err(|e| PersistError::sql("clear wakeup", &e))?;

        let mut events = Vec::new();
        if let Some(ref plan) = router_plan {
            let dec_payload = safe_persist_value(&plan.decision, EVENT_PAYLOAD_MAX_BYTES);
            events.push(NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: claim.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "decision.made".to_owned(),
                payload: dec_payload,
                created_at: finished_at,
                actor: ENGINE_ACTOR_ID.to_owned(),
            });
        } else {
            events.push(NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: claim.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "node.succeeded".to_owned(),
                payload: event_json,
                created_at: finished_at,
                actor: ENGINE_ACTOR_ID.to_owned(),
            });
        }

        let _ =
            record_recovery_impact_tx(&mut tx, &claim.run_id, &claim.node_id, finished_at).await;

        let mut quarantined = false;
        if !violations.is_empty() {
            quarantined = self
                .persist_semantic_violations_tx(
                    &mut tx,
                    &mut events,
                    claim,
                    wf,
                    &violations,
                    finished_at,
                )
                .await?;
        }

        if let Some(ref plan) = router_plan {
            let chosen = plan
                .decision
                .get("chosenNodeId")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !chosen.is_empty() {
                let reason = format!("Router {} chose {chosen}", claim.node_id);
                let skip_state = safe_persist_value(
                    &json!({ "skipped": { "reason": reason } }),
                    STATE_JSON_MAX_BYTES,
                );
                let skip_payload =
                    safe_persist_value(&json!({ "reason": reason }), EVENT_PAYLOAD_MAX_BYTES);
                for cand_id in &plan.candidate_node_ids {
                    if cand_id == chosen || !plan.successor_ids.contains(cand_id) {
                        continue;
                    }
                    let skipped = db_dw::skip_run_node_tx(
                        &mut tx,
                        &claim.run_id,
                        cand_id,
                        &skip_state,
                        finished_at,
                    )
                    .await
                    .map_err(|e| PersistError::sql("skip router loser", &e))?;
                    if skipped > 0 {
                        events.push(NewRunEventRow {
                            id: new_uuid_v7(),
                            run_id: claim.run_id.clone(),
                            org_id: claim.org_id.clone(),
                            node_id: Some(cand_id.clone()),
                            event_type: "node.skipped".to_owned(),
                            payload: skip_payload.clone(),
                            created_at: finished_at,
                            actor: ENGINE_ACTOR_ID.to_owned(),
                        });
                    }
                }
            }
        }

        if !quarantined {
            self.schedule_downstream_tx(
                &mut tx,
                &mut events,
                &claim.org_id,
                &claim.run_id,
                wf,
                run_input,
                finished_at,
            )
            .await?;
        }

        db_rl::insert_run_events_tx(&mut tx, &events)
            .await
            .map_err(|e| PersistError::sql("insert completion events", &e))?;
        db_rl::notify_run_events_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("notify run events", &e))?;
        commit_with_events(tx, &events)
            .await
            .map_err(|e| PersistError::sql("commit completion tx", &e))?;
        Ok(())
    }

    async fn evaluate_semantic_outcome_for_node(
        &self,
        claim: &ClaimedNodeRow,
        wf: &Workflow,
        replay_mode: &str,
        output: &Value,
    ) -> Result<Vec<janusly_core::semantic_recovery::SemanticOutcomeViolation>, PersistError> {
        if !replay_mode.is_empty() {
            return Ok(Vec::new());
        }
        let Some(contract) = wf.recovery.as_ref().and_then(|r| r.contract.as_ref()) else {
            return Ok(Vec::new());
        };
        if contract.version != "2" {
            return Ok(Vec::new());
        }
        let relevant = contract
            .failure
            .semantic
            .detectors
            .iter()
            .any(|d| d.source_node_id == claim.node_id);
        if !relevant {
            return Ok(Vec::new());
        }
        let rows = db_dw::list_run_nodes_for_context(&self.pool, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("load context for semantic eval", &e))?;
        let ctx_map = run_context_from_rows(&rows);
        let eval = evaluate_semantic_outcome(Some(contract), &claim.node_id, output, &ctx_map);
        Ok(eval.violations)
    }

    async fn persist_semantic_violations_tx(
        &self,
        tx: &mut PgConnection,
        events: &mut Vec<NewRunEventRow>,
        claim: &ClaimedNodeRow,
        wf: &Workflow,
        violations: &[janusly_core::semantic_recovery::SemanticOutcomeViolation],
        finished_at: DateTime<Utc>,
    ) -> Result<bool, PersistError> {
        let header = db_dw::get_run_header_tx(tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("read header", &e))?
            .ok_or_else(|| "run missing".to_owned())?;
        let wf_id_opt = (!wf.id.is_empty()).then_some(wf.id.as_str());
        for v in violations {
            let case_id =
                stable_semantic_id("sem", &[&header.org_id, &claim.run_id, &v.detector_id]);
            let state = if v.action == "quarantine" {
                "contained"
            } else {
                "detected"
            };
            let details: Vec<String> = v.details.iter().take(50).cloned().collect();
            let details_val = json!(details);
            db_dw::insert_semantic_recovery_case_tx(
                tx,
                &case_id,
                &header.org_id,
                &claim.run_id,
                wf_id_opt,
                &header.workflow_version_id,
                &v.detector_id,
                &v.source_node_id,
                &v.kind,
                &v.action,
                &v.message,
                &details_val,
                state,
            )
            .await
            .map_err(|e| PersistError::sql("insert semantic case", &e))?;

            if v.action == "quarantine" {
                let trans_id = stable_semantic_id("sct", &[&case_id, "contained"]);
                let evidence = json!([
                    { "kind": "run_node", "id": format!("{}:{}", claim.run_id, claim.node_id) },
                    { "kind": "semantic_detector", "id": v.detector_id },
                ]);
                db_dw::insert_semantic_containment_transition_tx(
                    tx,
                    &trans_id,
                    &header.org_id,
                    &case_id,
                    &evidence,
                    finished_at,
                )
                .await
                .map_err(|e| PersistError::sql("insert containment transition", &e))?;
            }

            let payload = safe_persist_value(
                &json!({
                    "caseId": case_id,
                    "detectorId": v.detector_id,
                    "sourceNodeId": v.source_node_id,
                    "kind": v.kind,
                    "action": v.action,
                    "message": v.message,
                    "details": details,
                }),
                EVENT_PAYLOAD_MAX_BYTES,
            );
            events.push(NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: header.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "recovery.semantic_violation".to_owned(),
                payload,
                created_at: finished_at,
                actor: ENGINE_ACTOR_ID.to_owned(),
            });
        }

        let counts = db_dw::count_run_semantic_cases_tx(tx, &header.org_id, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("count semantic cases", &e))?;
        let quarantined = counts.open_quarantines > 0;
        let outcome_status = if quarantined {
            "semantic_quarantined"
        } else {
            "semantic_violation"
        };
        db_dw::set_run_semantic_outcome_tx(
            tx,
            &claim.run_id,
            quarantined,
            outcome_status,
            counts.total as i32,
        )
        .await
        .map_err(|e| PersistError::sql("set run semantic outcome", &e))?;
        Ok(quarantined)
    }

    async fn retry_or_fail(
        &self,
        claim: &ClaimedNodeRow,
        node: &Node,
        wf: &Workflow,
        exec_err: &ExecError,
    ) -> Result<(), PersistError> {
        let serr = exec_err.to_serialized_map();
        let policy = parse_retry_policy(&node.config);
        let max_attempts = policy.as_ref().map(|p| p.max_attempts.max(1)).unwrap_or(1);
        if claim.attempt >= max_attempts || !should_retry(&serr, policy.as_ref()) {
            return self.fail_node(claim, Some(wf), exec_err).await;
        }
        let policy = policy.unwrap();
        let next_attempt = claim.attempt + 1;
        let rand_unit: f64 = rand::thread_rng().r#gen();
        let delay_ms = retry_delay_ms(&serr, next_attempt, &policy, rand_unit);
        let wake_at = Utc::now() + ChronoDuration::milliseconds(delay_ms.round() as i64);
        let retried_at = event_now();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| PersistError::sql("begin retry tx", &e))?;
        db_rl::acquire_run_completion_lock_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("acquire lock", &e))?;
        let Some(header) = db_dw::get_run_header_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("read header", &e))?
        else {
            return Ok(());
        };
        if header.status == "cancelled" {
            return self.cancel_running_node_in_tx(tx, claim, retried_at).await;
        }
        let requeued = db_dw::requeue_run_node_for_retry_tx(
            &mut tx,
            &claim.run_id,
            &claim.node_id,
            claim.queue_publication_generation,
            next_attempt,
            wake_at,
        )
        .await
        .map_err(|e| PersistError::sql("requeue retry", &e))?;
        if requeued == 0 {
            return Ok(());
        }
        db_dw::retire_tool_approvals_tx(&mut tx, &claim.run_id, &claim.node_id)
            .await
            .map_err(|e| PersistError::sql("retire approvals", &e))?;
        if header.replay_mode.as_deref().unwrap_or("").is_empty() && !claim.org_id.is_empty() {
            let _ = db_dw::record_routing_outcome_tx(
                &mut tx,
                &Uuid::new_v4().to_string(),
                &claim.org_id,
                &claim.node_id,
                -1.0,
                0,
                1,
                retried_at,
            )
            .await;
        }
        db_dw::upsert_wakeup_tx(&mut tx, &claim.id, wake_at, "retry")
            .await
            .map_err(|e| PersistError::sql("upsert retry wakeup", &e))?;
        let events = vec![NewRunEventRow {
            id: new_uuid_v7(),
            run_id: claim.run_id.clone(),
            org_id: claim.org_id.clone(),
            node_id: Some(claim.node_id.clone()),
            event_type: "node.retry".to_owned(),
            payload: json!({
                "attempt": next_attempt,
                "delayMs": delay_ms,
                "error": Value::Object(serr),
            }),
            created_at: retried_at,
            actor: ENGINE_ACTOR_ID.to_owned(),
        }];
        db_rl::insert_run_events_tx(&mut tx, &events)
            .await
            .map_err(|e| PersistError::sql("insert retry event", &e))?;
        db_rl::notify_run_events_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("notify run events", &e))?;
        commit_with_events(tx, &events)
            .await
            .map_err(|e| PersistError::sql("commit retry tx", &e))?;
        Ok(())
    }

    pub(crate) async fn fail_node(
        &self,
        claim: &ClaimedNodeRow,
        wf_opt: Option<&Workflow>,
        exec_err: &ExecError,
    ) -> Result<(), PersistError> {
        let serr = exec_err.to_serialized_map();
        let serr_val = Value::Object(serr.clone());
        let error_json = safe_persist_value(&serr_val, DEAD_LETTER_ERROR_MAX_BYTES);
        let failed_at = event_now();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| PersistError::sql("begin fail tx", &e))?;
        db_rl::acquire_run_completion_lock_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("acquire lock", &e))?;
        let Some(run) = db_dw::get_run_execution_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("read run", &e))?
        else {
            return Ok(());
        };
        if run.status == "cancelled" {
            return self.cancel_running_node_in_tx(tx, claim, failed_at).await;
        }
        if run.status != "running" && run.status != "failed" {
            return Ok(());
        }
        let failed = db_dw::fail_run_node_tx(
            &mut tx,
            &claim.run_id,
            &claim.node_id,
            claim.queue_publication_generation,
            &error_json,
            failed_at,
        )
        .await
        .map_err(|e| PersistError::sql("fail run node", &e))?;
        if failed == 0 {
            return Ok(());
        }
        if run.replay_mode.as_deref().unwrap_or("").is_empty() && !run.org_id.is_empty() {
            let _ = db_dw::record_routing_outcome_tx(
                &mut tx,
                &Uuid::new_v4().to_string(),
                &run.org_id,
                &claim.node_id,
                -1.0,
                0,
                1,
                failed_at,
            )
            .await;
        }
        db_dw::delete_wakeup_tx(&mut tx, &claim.id)
            .await
            .map_err(|e| PersistError::sql("delete wakeup", &e))?;

        let parsed_fallback = if wf_opt.is_none() {
            run.input_json
                .as_ref()
                .and_then(|j| workflow_from_run_input(j.0.get()).ok())
        } else {
            None
        };
        let wf_ref = wf_opt.or_else(|| parsed_fallback.as_ref().map(|(w, _)| w));
        let run_input_val = run
            .input_json
            .as_ref()
            .and_then(|j| serde_json::from_str::<Value>(j.0.get()).ok())
            .and_then(|v| v.get("input").cloned())
            .unwrap_or_else(|| json!({}));

        let mut events = Vec::new();
        let mut post_commit_alert: Option<(String, String, String, String)> = None;
        if let Some(wf) = wf_ref
            && run.status == "running"
            && node_failure_handled(wf, &claim.node_id)
        {
            events.push(NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: run.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "node.failed".to_owned(),
                payload: json!({
                    "error": serr_val,
                    "attempt": claim.attempt,
                    "handled": true,
                }),
                created_at: failed_at,
                actor: ENGINE_ACTOR_ID.to_owned(),
            });
            self.schedule_downstream_tx(
                &mut tx,
                &mut events,
                &run.org_id,
                &claim.run_id,
                wf,
                &run_input_val,
                failed_at,
            )
            .await?;
        } else {
            // Unhandled terminal failure -> insert dead_letter + auto-create recovery_item.
            let dl_id = Uuid::new_v4().to_string();
            let raw_env: Value = run
                .input_json
                .as_ref()
                .and_then(|j| serde_json::from_str(j.0.get()).ok())
                .unwrap_or_else(|| json!({}));
            let wf_json = safe_persist_value(raw_env.get("workflow").unwrap_or(&json!({})), 0);
            let node_json = wf_ref
                .and_then(|w| w.nodes.iter().find(|n| n.id == claim.node_id))
                .and_then(|n| serde_json::to_value(n).ok())
                .map(|v| safe_persist_value(&v, 0))
                .unwrap_or_else(|| json!({}));
            db_dw::insert_dead_letter_tx(
                &mut tx,
                &dl_id,
                &run.org_id,
                &claim.run_id,
                &claim.node_id,
                claim.attempt,
                &wf_json,
                &node_json,
                &error_json,
                run.replay_mode.as_deref(),
            )
            .await
            .map_err(|e| PersistError::sql("insert dead letter", &e))?;

            if run.replay_mode.as_deref().unwrap_or("").is_empty() {
                let wf_id_opt = wf_json
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let node_type = node_json.get("type").and_then(Value::as_str).unwrap_or("");
                let tool_name = node_json
                    .get("config")
                    .and_then(Value::as_object)
                    .and_then(|c| c.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let sig = normalize_error_value(
                    &serr_val,
                    janusly_core::signature::SignatureContext {
                        node_type,
                        node_id: &claim.node_id,
                        tool_name,
                    },
                )
                .signature;
                auto_create_recovery_item(
                    &mut tx,
                    &NewIncident {
                        org_id: &run.org_id,
                        dead_letter_id: &dl_id,
                        workflow_id: wf_id_opt.unwrap_or(""),
                        error_signature: &sig,
                    },
                )
                .await
                .map_err(|e| PersistError::sql("open recovery item", &e))?;
                post_commit_alert = Some((
                    run.org_id.clone(),
                    wf_id_opt.unwrap_or("").to_owned(),
                    dl_id,
                    sig,
                ));
            }

            events.push(NewRunEventRow {
                id: new_uuid_v7(),
                run_id: claim.run_id.clone(),
                org_id: run.org_id.clone(),
                node_id: Some(claim.node_id.clone()),
                event_type: "node.failed".to_owned(),
                payload: json!({ "error": serr_val, "attempt": claim.attempt }),
                created_at: failed_at,
                actor: ENGINE_ACTOR_ID.to_owned(),
            });

            if run.status == "running" {
                let status_rows = db_dw::list_run_node_statuses_tx(&mut tx, &claim.run_id)
                    .await
                    .map_err(|e| PersistError::sql("read statuses", &e))?;
                let failed_nodes = status_rows.iter().filter(|r| r.status == "failed").count();
                flip_run_terminal_tx(
                    &mut tx,
                    &mut events,
                    &run.org_id,
                    &claim.run_id,
                    "failed",
                    &json!({ "failedNodes": failed_nodes }),
                    failed_at,
                    None,
                )
                .await
                .map_err(PersistError::opaque)?;
            }
        }

        db_rl::insert_run_events_tx(&mut tx, &events)
            .await
            .map_err(|e| PersistError::sql("insert fail events", &e))?;
        db_rl::notify_run_events_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("notify run events", &e))?;
        commit_with_events(tx, &events)
            .await
            .map_err(|e| PersistError::sql("commit fail tx", &e))?;

        if let Some((org_id, wf_id, dl_id, sig)) = post_commit_alert {
            let master_keys = self.state.as_ref().and_then(|s| s.master_keys.as_ref());
            let mut dlq_payload = Map::new();
            dlq_payload.insert("deadLetterId".to_owned(), json!(dl_id));
            dlq_payload.insert("runId".to_owned(), json!(claim.run_id));
            dlq_payload.insert("nodeId".to_owned(), json!(claim.node_id));
            dlq_payload.insert("workflowId".to_owned(), json!(wf_id));
            dlq_payload.insert("errorSignature".to_owned(), json!(sig));
            dlq_payload.insert(
                "dedupeKey".to_owned(),
                json!(format!("dlq:{wf_id}:{}", claim.node_id)),
            );
            dispatch_alert(
                &self.pool,
                master_keys,
                &org_id,
                "dlq.entry_created",
                dlq_payload,
            )
            .await;

            if !wf_id.is_empty() {
                maybe_trip_circuit_breaker(&self.pool, master_keys, &org_id, &wf_id, &claim.run_id)
                    .await;
            }
        }
        Ok(())
    }

    async fn mark_node_waiting(
        &self,
        claim: &ClaimedNodeRow,
        waiting: WaitingSignal,
    ) -> Result<(), PersistError> {
        let checkpoint_at = event_now();
        let mut metadata = Map::new();
        if !waiting.reason.is_empty() {
            metadata.insert("reason".to_owned(), json!(waiting.reason));
        }
        metadata.extend(waiting.metadata);

        if metadata.get("kind").and_then(Value::as_str) == Some("human_form") {
            let ttl_secs = self.resolve_human_form_ttl(&claim.org_id).await;
            let now_unix = Utc::now().timestamp();
            let token = self
                .signing_keys
                .sign_resume_token(
                    ResumeTokenBinding {
                        org_id: &claim.org_id,
                        run_id: &claim.run_id,
                        node_id: &claim.node_id,
                        purpose: "human_form",
                    },
                    ttl_secs,
                    now_unix,
                )
                .map_err(|e| PersistError::from(format!("sign resume token: {e}")))?;
            let exp = Utc::now() + ChronoDuration::seconds(ttl_secs);
            metadata.insert("resumeToken".to_owned(), json!(token));
            metadata.insert(
                "resumeTokenExpiresAt".to_owned(),
                json!(exp.format("%Y-%m-%dT%H:%M:%SZ").to_string()),
            );
        }

        materialize_approval_waiting_metadata(&mut metadata, checkpoint_at);
        metadata.insert(
            "waitingSince".to_owned(),
            json!(format_millis_z(checkpoint_at)),
        );

        let mut wake_at = waiting.wake_at;
        let mut wake_reason = "";
        match metadata.get("kind").and_then(Value::as_str) {
            Some("timer") => wake_reason = "wait_until",
            Some("approval") => {
                if let Some(d) = metadata
                    .get("deadlineAt")
                    .and_then(Value::as_str)
                    .and_then(janusly_core::runmap::parse_absolute_instant)
                {
                    wake_at = Some(d);
                    wake_reason = "approval_timeout";
                }
                if let Some(n) = metadata
                    .get("nextNudgeAt")
                    .and_then(Value::as_str)
                    .and_then(janusly_core::runmap::parse_absolute_instant)
                    && wake_at.is_none_or(|cur| n < cur)
                {
                    wake_at = Some(n);
                    wake_reason = "approval_nudge";
                }
            }
            Some("tool_approval") => wake_reason = "tool_approval_timeout",
            _ => {}
        }

        let is_tool_approval =
            metadata.get("kind").and_then(Value::as_str) == Some("tool_approval");
        let tool_alert_payload = if is_tool_approval {
            let approval_id = metadata
                .get("approvalId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let mut p = Map::new();
            p.insert(
                "dedupeKey".to_owned(),
                json!(format!("tool_approval:{approval_id}")),
            );
            p.insert("approvalId".to_owned(), json!(approval_id));
            p.insert("runId".to_owned(), json!(claim.run_id));
            p.insert("nodeId".to_owned(), json!(claim.node_id));
            if let Some(t) = metadata.get("tool") {
                p.insert("tool".to_owned(), t.clone());
            }
            if let Some(d) = metadata.get("paramsDigest") {
                p.insert("paramsDigest".to_owned(), d.clone());
            }
            if let Some(exp) = metadata.get("deadlineAt") {
                p.insert("expiresAt".to_owned(), exp.clone());
            }
            Some(p)
        } else {
            None
        };

        let state_json = safe_persist_value(
            &json!({ "waiting": Value::Object(metadata.clone()) }),
            STATE_JSON_MAX_BYTES,
        );
        let event_json = safe_persist_value(
            &json!({
                "status": "waiting",
                "reason": waiting.reason,
                "metadata": Value::Object(metadata),
            }),
            EVENT_PAYLOAD_MAX_BYTES,
        );

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| PersistError::sql("begin waiting tx", &e))?;
        db_rl::acquire_run_completion_lock_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("acquire lock", &e))?;
        let Some(header) = db_dw::get_run_header_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("read header", &e))?
        else {
            return Ok(());
        };
        if header.status == "cancelled" {
            return self
                .cancel_running_node_in_tx(tx, claim, checkpoint_at)
                .await;
        }
        let marked = db_dw::mark_run_node_waiting_tx(
            &mut tx,
            &claim.run_id,
            &claim.node_id,
            claim.queue_publication_generation,
            &state_json,
        )
        .await
        .map_err(|e| PersistError::sql("mark waiting", &e))?;
        if marked == 0 {
            return Ok(());
        }
        db_dw::delete_wakeup_tx(&mut tx, &claim.id)
            .await
            .map_err(|e| PersistError::sql("clear wakeup", &e))?;
        if let Some(at) = wake_at
            && !wake_reason.is_empty()
        {
            db_dw::upsert_wakeup_tx(&mut tx, &claim.id, at, wake_reason)
                .await
                .map_err(|e| PersistError::sql("upsert wakeup", &e))?;
        }
        let events = vec![NewRunEventRow {
            id: new_uuid_v7(),
            run_id: claim.run_id.clone(),
            org_id: claim.org_id.clone(),
            node_id: Some(claim.node_id.clone()),
            event_type: "node.waiting".to_owned(),
            payload: event_json,
            created_at: checkpoint_at,
            actor: ENGINE_ACTOR_ID.to_owned(),
        }];
        db_rl::insert_run_events_tx(&mut tx, &events)
            .await
            .map_err(|e| PersistError::sql("insert waiting event", &e))?;
        db_rl::notify_run_events_tx(&mut tx, &claim.run_id)
            .await
            .map_err(|e| PersistError::sql("notify run events", &e))?;
        commit_with_events(tx, &events)
            .await
            .map_err(|e| PersistError::sql("commit waiting tx", &e))?;

        if let Some(alert_payload) = tool_alert_payload {
            let master_keys = self.state.as_ref().and_then(|s| s.master_keys.as_ref());
            dispatch_alert(
                &self.pool,
                master_keys,
                &claim.org_id,
                "tool_approval.requested",
                alert_payload,
            )
            .await;
        }
        Ok(())
    }

    async fn resolve_human_form_ttl(&self, org_id: &str) -> i64 {
        let rows = db_meta::list_org_config_rows(&self.pool, org_id)
            .await
            .unwrap_or_default();
        let mut tenant = HashMap::with_capacity(rows.len());
        for row in rows {
            tenant.insert(row.key, row.value_json.0);
        }
        let lookup_env = |k: &str| std::env::var(k).ok();
        if let Some(def) = get_definition("runs.humanFormResumeTtlSeconds") {
            let (effective, _) = resolve_one(def, &tenant, &lookup_env);
            if let Some(n) = effective.as_i64()
                && (RESUME_TOKEN_MIN_TTL_SECONDS..=RESUME_TOKEN_DEFAULT_TTL_SECONDS).contains(&n)
            {
                return n;
            }
        }
        RESUME_TOKEN_DEFAULT_TTL_SECONDS
    }

    pub(crate) async fn cancel_claim(&self, claim: &ClaimedNodeRow) {
        let Ok(mut tx) = self.pool.begin().await else {
            return;
        };
        if db_rl::acquire_run_completion_lock_tx(&mut tx, &claim.run_id)
            .await
            .is_err()
        {
            return;
        }
        let _ = self.cancel_running_node_in_tx(tx, claim, event_now()).await;
    }

    async fn cancel_running_node_in_tx(
        &self,
        mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
        claim: &ClaimedNodeRow,
        cancelled_at: DateTime<Utc>,
    ) -> Result<(), PersistError> {
        let updated = db_dw::cancel_running_node_tx(
            &mut tx,
            &claim.run_id,
            &claim.node_id,
            claim.queue_publication_generation,
            cancelled_at,
        )
        .await
        .map_err(|e| PersistError::sql("cancel running node", &e))?;
        if updated == 0 {
            return Ok(());
        }
        let _ = db_dw::delete_wakeup_tx(&mut tx, &claim.id).await;
        let events = vec![NewRunEventRow {
            id: new_uuid_v7(),
            run_id: claim.run_id.clone(),
            org_id: claim.org_id.clone(),
            node_id: Some(claim.node_id.clone()),
            event_type: "node.cancelled".to_owned(),
            payload: json!({ "reason": "Run cancelled" }),
            created_at: cancelled_at,
            actor: ENGINE_ACTOR_ID.to_owned(),
        }];
        let _ = db_rl::insert_run_events_tx(&mut tx, &events).await;
        let _ = db_rl::notify_run_events_tx(&mut tx, &claim.run_id).await;
        commit_with_events(tx, &events)
            .await
            .map_err(|e| PersistError::sql("commit cancel node tx", &e))?;
        Ok(())
    }

    /* --------------------- Downstream Scheduling & Settle ---------------- */

    #[allow(clippy::too_many_arguments)]
    async fn schedule_downstream_tx(
        &self,
        tx: &mut PgConnection,
        events: &mut Vec<NewRunEventRow>,
        org_id: &str,
        run_id: &str,
        wf: &Workflow,
        run_input: &Value,
        completed_at: DateTime<Utc>,
    ) -> Result<bool, PersistError> {
        let Some(header) = db_dw::get_run_header_tx(tx, run_id)
            .await
            .map_err(|e| PersistError::sql("read header", &e))?
        else {
            return Ok(false);
        };
        if header.status != "running" {
            return Ok(false);
        }
        let need_full = wf.outputs.as_ref().is_some_and(|o| !o.is_empty())
            || wf.edges.iter().any(|e| !e.condition.is_empty());

        let mut statuses: HashMap<String, String> = HashMap::new();
        let mut run_context: Option<Map<String, Value>> = None;
        if need_full {
            let rows = db_dw::list_run_nodes_for_context_tx(tx, run_id)
                .await
                .map_err(|e| PersistError::sql("read node rows", &e))?;
            let mut ctx = run_context_from_rows(&rows);
            for (nid, entry) in &ctx {
                if let Some(st) = entry.get("status").and_then(Value::as_str) {
                    statuses.insert(nid.clone(), st.to_owned());
                }
            }
            if !ctx.contains_key("input") {
                ctx.insert(
                    "input".to_owned(),
                    if run_input.is_null() {
                        json!({})
                    } else {
                        run_input.clone()
                    },
                );
            }
            run_context = Some(ctx);
        } else {
            let rows = db_dw::list_run_node_statuses_tx(tx, run_id)
                .await
                .map_err(|e| PersistError::sql("read node statuses", &e))?;
            for r in rows {
                statuses.insert(r.node_id, r.status);
            }
        }

        let mut queued = 0i32;
        let mut changed = true;
        while changed {
            changed = false;
            for node in &wf.nodes {
                if statuses.get(&node.id).map(String::as_str) != Some("pending") {
                    continue;
                }
                let doomed = deps_doomed(wf, &node.id, &statuses);
                if !doomed && !deps_satisfied(wf, &node.id, &statuses) {
                    continue;
                }
                let allowed = if doomed {
                    false
                } else {
                    let ctx_val = Value::Object(run_context.clone().unwrap_or_default());
                    let mut catalog = CatalogSession::new(CatalogDb::Tx(tx), org_id);
                    match edge_allows_run(&mut catalog, wf, &node.id, &ctx_val)
                        .await
                        .map_err(|e| PersistError::opaque(&e.to_string()))?
                    {
                        Ok(a) => a,
                        Err(invalid_msg) => {
                            flip_run_terminal_tx(
                                tx,
                                events,
                                org_id,
                                run_id,
                                "failed",
                                &json!({
                                    "nodeId": node.id,
                                    "reason": "invalid_edge_condition",
                                    "error": invalid_msg,
                                }),
                                completed_at,
                                None,
                            )
                            .await
                            .map_err(PersistError::opaque)?;
                            append_status_checked(events, org_id, run_id, completed_at);
                            return Ok(true);
                        }
                    }
                };
                if !allowed {
                    let skipped_at = event_now();
                    let reason = if doomed {
                        "Branch not taken"
                    } else {
                        "Condition not met"
                    };
                    let skip_state = json!({ "skipped": { "reason": reason } });
                    let rows =
                        db_dw::skip_run_node_tx(tx, run_id, &node.id, &skip_state, skipped_at)
                            .await
                            .map_err(|e| PersistError::sql(format!("skip node {}", node.id), &e))?;
                    if rows > 0 {
                        events.push(NewRunEventRow {
                            id: new_uuid_v7(),
                            run_id: run_id.to_owned(),
                            org_id: org_id.to_owned(),
                            node_id: Some(node.id.clone()),
                            event_type: "node.skipped".to_owned(),
                            payload: json!({ "reason": reason }),
                            created_at: skipped_at,
                            actor: ENGINE_ACTOR_ID.to_owned(),
                        });
                    }
                    statuses.insert(node.id.clone(), "skipped".to_owned());
                    if let Some(ref mut ctx) = run_context {
                        ctx.insert(
                            node.id.clone(),
                            json!({
                                "status": "skipped",
                                "attempts": 0,
                                "state": { "skipped": { "reason": reason } },
                                "output": {},
                                "error": Value::Null,
                            }),
                        );
                    }
                    changed = true;
                    continue;
                }
                let rows = db_dw::queue_run_node_tx(tx, run_id, &node.id)
                    .await
                    .map_err(|e| PersistError::sql(format!("queue node {}", node.id), &e))?;
                if rows == 0 {
                    continue;
                }
                queued += 1;
                changed = true;
                statuses.insert(node.id.clone(), "queued".to_owned());
                events.push(NewRunEventRow {
                    id: new_uuid_v7(),
                    run_id: run_id.to_owned(),
                    org_id: org_id.to_owned(),
                    node_id: Some(node.id.clone()),
                    event_type: "node.queued".to_owned(),
                    payload: json!({}),
                    created_at: event_now(),
                    actor: ENGINE_ACTOR_ID.to_owned(),
                });
            }
        }

        if queued > 0 {
            db_rl::notify_wake_tx(tx, run_id, queued)
                .await
                .map_err(|e| PersistError::sql("notify wake", &e))?;
            return Ok(false);
        }

        let mut any_unhandled_failed = false;
        let mut any_open = false;
        let total = statuses.len();
        let mut failed_nodes = 0usize;
        let mut handled_failures = 0usize;
        for (nid, st) in &statuses {
            if st == "failed" {
                failed_nodes += 1;
                if node_failure_handled(wf, nid) {
                    handled_failures += 1;
                } else {
                    any_unhandled_failed = true;
                }
            }
            if is_open_node_status(st) {
                any_open = true;
            }
        }
        if any_unhandled_failed {
            flip_run_terminal_tx(
                tx,
                events,
                org_id,
                run_id,
                "failed",
                &json!({ "failedNodes": failed_nodes }),
                completed_at,
                None,
            )
            .await
            .map_err(PersistError::opaque)?;
            append_status_checked(events, org_id, run_id, completed_at);
            return Ok(true);
        }
        if total > 0 && !any_open {
            let output_json = if let Some(ref outputs_spec) = wf.outputs
                && !outputs_spec.is_empty()
            {
                let ctx_val = Value::Object(run_context.unwrap_or_default());
                let mut catalog = CatalogSession::new(CatalogDb::Tx(tx), org_id);
                Some(
                    project_declared_outputs(&mut catalog, outputs_spec, &ctx_val, run_input)
                        .await
                        .map_err(|e| PersistError::opaque(&e.to_string()))?,
                )
            } else {
                None
            };
            let mut payload = Map::new();
            payload.insert("nodes".to_owned(), json!(total));
            if handled_failures > 0 {
                payload.insert("handledFailures".to_owned(), json!(handled_failures));
            }
            flip_run_terminal_tx(
                tx,
                events,
                org_id,
                run_id,
                "succeeded",
                &Value::Object(payload),
                completed_at,
                output_json.as_ref(),
            )
            .await
            .map_err(PersistError::opaque)?;
            append_status_checked(events, org_id, run_id, completed_at);
            return Ok(true);
        }

        append_status_checked(events, org_id, run_id, completed_at);
        Ok(false)
    }

    /* --------------------- Due Waiting Wakeups --------------------------- */

    async fn process_due_waiting_wakeups(&self) -> usize {
        let Ok(due) = db_dw::list_due_waiting_wakeups(&self.pool, 50).await else {
            return 0;
        };
        let mut processed = 0usize;
        for row in due {
            match row.reason.as_str() {
                "wait_until" => {
                    if self
                        .complete_wait_until_timer(&row.run_id, &row.node_id, &row.run_node_id)
                        .await
                    {
                        processed += 1;
                        after_run_settled(&self.pool, &row.run_id).await;
                    }
                }
                "approval_nudge" => {
                    if self
                        .process_approval_nudge(&row.run_id, &row.node_id, &row.run_node_id)
                        .await
                    {
                        processed += 1;
                    }
                }
                "approval_timeout" => {
                    if self
                        .process_approval_timeout(&row.run_id, &row.node_id, &row.run_node_id)
                        .await
                    {
                        processed += 1;
                        after_run_settled(&self.pool, &row.run_id).await;
                    }
                }
                "tool_approval_timeout" => {
                    if self
                        .expire_tool_approval(&row.run_id, &row.node_id, &row.run_node_id)
                        .await
                    {
                        processed += 1;
                    }
                }
                _ => {}
            }
        }
        processed
    }

    async fn process_approval_nudge(&self, run_id: &str, node_id: &str, run_node_id: &str) -> bool {
        let Ok(mut tx) = self.pool.begin().await else {
            return false;
        };
        if db_rl::acquire_run_completion_lock_tx(&mut tx, run_id)
            .await
            .is_err()
        {
            return false;
        }
        let Ok(Some(run)) = db_dw::get_run_execution_tx(&mut tx, run_id).await else {
            return false;
        };
        if run.status != "running" {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        }
        let Ok(Some(waiting_node)) = db_rl::get_run_node_tx(&mut tx, run_id, node_id).await else {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        };
        if waiting_node.status != "waiting" {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        }
        let mut state_val: Value =
            serde_json::from_str(waiting_node.state_json.0.get()).unwrap_or_else(|_| json!({}));
        let Some(waiting_obj) = state_val.get_mut("waiting").and_then(Value::as_object_mut) else {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        };
        let deadline = waiting_obj
            .get("deadlineAt")
            .and_then(Value::as_str)
            .and_then(janusly_core::runmap::parse_absolute_instant);
        let nudged_at = event_now();
        let nudge_count = waiting_obj
            .get("nudgeCount")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            + 1;
        let max_nudges = waiting_obj
            .get("maxNudges")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
            .unwrap_or(3);
        let nudge_every_ms = waiting_obj
            .get("nudgeEveryMs")
            .and_then(Value::as_i64)
            .unwrap_or(0);

        waiting_obj.insert("nudgeCount".to_owned(), json!(nudge_count));
        waiting_obj.insert("lastNudgedAt".to_owned(), json!(format_millis_z(nudged_at)));
        waiting_obj.remove("nextNudgeAt");

        let mut next_wake: Option<(DateTime<Utc>, &str)> = None;
        if nudge_count < max_nudges && nudge_every_ms > 0 {
            let candidate = nudged_at + ChronoDuration::milliseconds(nudge_every_ms.max(60_000));
            if deadline.is_none_or(|d| candidate < d) {
                waiting_obj.insert("nextNudgeAt".to_owned(), json!(format_millis_z(candidate)));
                next_wake = Some((candidate, "approval_nudge"));
            }
        }
        if next_wake.is_none()
            && let Some(d) = deadline
        {
            next_wake = Some((d, "approval_timeout"));
        }

        let assignee = waiting_obj
            .get("assignee")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let next_nudge_str = waiting_obj
            .get("nextNudgeAt")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let title = waiting_obj
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let deadline_str = waiting_obj
            .get("deadlineAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();

        let updated = db_dw::update_waiting_node_state_tx(&mut tx, run_id, node_id, &state_val)
            .await
            .unwrap_or(0);
        if updated == 0 {
            return false;
        }
        if let Some((wake_at, reason)) = next_wake {
            let _ = db_dw::upsert_wakeup_tx(&mut tx, run_node_id, wake_at, reason).await;
        } else {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
        }

        let mut payload = json!({
            "nudgeCount": nudge_count,
            "maxNudges": max_nudges,
            "nudgedAt": format_millis_z(nudged_at),
        });
        if let Some(next_s) = next_nudge_str
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("nextNudgeAt".to_owned(), json!(next_s));
        }
        if !assignee.is_empty()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("assignee".to_owned(), json!(assignee));
        }
        let events = vec![NewRunEventRow {
            id: new_uuid_v7(),
            run_id: run_id.to_owned(),
            org_id: run.org_id.clone(),
            node_id: Some(node_id.to_owned()),
            event_type: "approval.nudged".to_owned(),
            payload,
            created_at: nudged_at,
            actor: ENGINE_ACTOR_ID.to_owned(),
        }];
        let _ = db_rl::insert_run_events_tx(&mut tx, &events).await;
        let _ = db_rl::notify_run_events_tx(&mut tx, run_id).await;
        if commit_with_events(tx, &events).await.is_err() {
            return false;
        }
        if let Some(state) = self.state.as_ref() {
            let mut alert_payload = Map::new();
            alert_payload.insert(
                "dedupeKey".to_owned(),
                json!(format!("approval_nudge:{run_id}:{node_id}:{nudge_count}")),
            );
            alert_payload.insert("runId".to_owned(), json!(run_id));
            alert_payload.insert("nodeId".to_owned(), json!(node_id));
            alert_payload.insert("nudgeCount".to_owned(), json!(nudge_count));
            alert_payload.insert("maxNudges".to_owned(), json!(max_nudges));
            alert_payload.insert("title".to_owned(), json!(title));
            alert_payload.insert("assignee".to_owned(), json!(assignee));
            alert_payload.insert("deadlineAt".to_owned(), json!(deadline_str));
            crate::alerts::dispatch_alert(
                &self.pool,
                state.master_keys.as_ref(),
                &run.org_id,
                "approval.stalled",
                alert_payload,
            )
            .await;
        }
        true
    }

    async fn expire_tool_approval(&self, run_id: &str, node_id: &str, run_node_id: &str) -> bool {
        let Ok(mut tx) = self.pool.begin().await else {
            return false;
        };
        if db_rl::acquire_run_completion_lock_tx(&mut tx, run_id)
            .await
            .is_err()
        {
            return false;
        }
        let Ok(Some(live)) = db_dw::get_live_tool_approval_tx(&mut tx, run_id, node_id).await
        else {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        };
        let expired = db_dw::expire_tool_approval_tx(&mut tx, &live.id)
            .await
            .unwrap_or(0);
        if expired == 0 {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        }
        let Ok(Some(requeued_id)) =
            db_rl::requeue_tool_approval_node_tx(&mut tx, run_id, node_id, &live.id).await
        else {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        };
        let _ = db_dw::delete_wakeup_tx(&mut tx, &requeued_id).await;
        let events = vec![NewRunEventRow {
            id: new_uuid_v7(),
            run_id: run_id.to_owned(),
            org_id: live.org_id.clone(),
            node_id: Some(node_id.to_owned()),
            event_type: "tool_approval.expired".to_owned(),
            payload: json!({
                "approvalId": live.id,
                "tool": live.tool,
            }),
            created_at: event_now(),
            actor: ENGINE_ACTOR_ID.to_owned(),
        }];
        let _ = db_rl::insert_run_events_tx(&mut tx, &events).await;
        let _ = db_rl::notify_run_events_tx(&mut tx, run_id).await;
        let _ = db_rl::notify_wake_tx(&mut tx, run_id, 1).await;
        commit_with_events(tx, &events).await.is_ok()
    }

    async fn complete_wait_until_timer(
        &self,
        run_id: &str,
        node_id: &str,
        run_node_id: &str,
    ) -> bool {
        let Ok(mut tx) = self.pool.begin().await else {
            return false;
        };
        if db_rl::acquire_run_completion_lock_tx(&mut tx, run_id)
            .await
            .is_err()
        {
            return false;
        }
        let Ok(Some(run)) = db_dw::get_run_execution_tx(&mut tx, run_id).await else {
            return false;
        };
        if run.status != "running" {
            return false;
        }
        let raw_in = run.input_json.as_ref().map(|j| j.0.get()).unwrap_or("{}");
        let Ok((wf, run_input)) = workflow_from_run_input(raw_in) else {
            return false;
        };
        let resumed_at = event_now();
        let output = json!({
            "resumed": true,
            "resumedAt": format_rfc3339_nano(resumed_at),
            "reason": "wait_until",
        });
        let state_json = safe_persist_value(&json!({ "output": &output }), STATE_JSON_MAX_BYTES);
        let Ok(done) =
            db_dw::complete_waiting_node_tx(&mut tx, run_id, node_id, &state_json, resumed_at)
                .await
        else {
            return false;
        };
        if done == 0 {
            return false;
        }
        let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
        let mut events = vec![NewRunEventRow {
            id: new_uuid_v7(),
            run_id: run_id.to_owned(),
            org_id: run.org_id.clone(),
            node_id: Some(node_id.to_owned()),
            event_type: "node.succeeded".to_owned(),
            payload: json!({ "output": output, "resumedBy": "timer" }),
            created_at: resumed_at,
            actor: ENGINE_ACTOR_ID.to_owned(),
        }];
        if self
            .schedule_downstream_tx(
                &mut tx,
                &mut events,
                &run.org_id,
                run_id,
                &wf,
                &run_input,
                resumed_at,
            )
            .await
            .is_err()
        {
            return false;
        }
        let _ = db_rl::insert_run_events_tx(&mut tx, &events).await;
        let _ = db_rl::notify_run_events_tx(&mut tx, run_id).await;
        commit_with_events(tx, &events).await.is_ok()
    }

    async fn process_approval_timeout(
        &self,
        run_id: &str,
        node_id: &str,
        run_node_id: &str,
    ) -> bool {
        let Ok(mut tx) = self.pool.begin().await else {
            return false;
        };
        if db_rl::acquire_run_completion_lock_tx(&mut tx, run_id)
            .await
            .is_err()
        {
            return false;
        }
        let Ok(Some(run)) = db_dw::get_run_execution_tx(&mut tx, run_id).await else {
            return false;
        };
        if run.status != "running" {
            return false;
        }
        let timed_out_at = event_now();
        let Ok(Some(waiting_node)) = db_rl::get_run_node_tx(&mut tx, run_id, node_id).await else {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        };
        if waiting_node.status != "waiting" {
            let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
            let _ = tx.commit().await;
            return false;
        }

        let mut state_val: Value =
            serde_json::from_str(waiting_node.state_json.0.get()).unwrap_or_else(|_| json!({}));
        let on_timeout = state_val
            .get("waiting")
            .and_then(|w| w.get("onTimeout"))
            .and_then(Value::as_str)
            .unwrap_or("fail")
            .to_owned();

        if on_timeout == "escalate" {
            let escalate_to = state_val
                .get("waiting")
                .and_then(|w| w.get("escalateTo"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let already_escalated = state_val
                .get("waiting")
                .and_then(|w| w.get("timeoutState"))
                .and_then(Value::as_str)
                == Some("escalated");
            if !escalate_to.is_empty() && !already_escalated {
                let escalated_from = state_val
                    .get("waiting")
                    .and_then(|w| w.get("assignee"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_owned();
                if let Some(waiting_obj) =
                    state_val.get_mut("waiting").and_then(Value::as_object_mut)
                {
                    waiting_obj.insert("assignee".to_owned(), json!(escalate_to));
                    if !escalated_from.is_empty() {
                        waiting_obj.insert("escalatedFrom".to_owned(), json!(escalated_from));
                    }
                    waiting_obj.insert("timeoutState".to_owned(), json!("escalated"));
                    waiting_obj.insert(
                        "escalatedAt".to_owned(),
                        json!(format_millis_z(timed_out_at)),
                    );
                }
                let updated =
                    db_dw::update_waiting_node_state_tx(&mut tx, run_id, node_id, &state_val)
                        .await
                        .unwrap_or(0);
                if updated == 0 {
                    return false;
                }
                let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
                let events = vec![NewRunEventRow {
                    id: new_uuid_v7(),
                    run_id: run_id.to_owned(),
                    org_id: run.org_id.clone(),
                    node_id: Some(node_id.to_owned()),
                    event_type: "approval.escalated".to_owned(),
                    payload: json!({
                        "assignee": escalate_to,
                        "escalatedFrom": escalated_from,
                        "escalatedTo": escalate_to,
                        "escalatedAt": format_millis_z(timed_out_at),
                        "waiting": state_val.get("waiting").cloned().unwrap_or(Value::Null),
                    }),
                    created_at: timed_out_at,
                    actor: ENGINE_ACTOR_ID.to_owned(),
                }];
                let _ = db_rl::insert_run_events_tx(&mut tx, &events).await;
                let _ = db_rl::notify_run_events_tx(&mut tx, run_id).await;
                return commit_with_events(tx, &events).await.is_ok();
            }
        }

        let (err_name, err_code, err_msg, policy_event) = if on_timeout == "auto_reject" {
            (
                "ApprovalAutoRejectedError",
                "approval_auto_rejected",
                "Approval auto-rejected after deadline expired",
                "approval.auto_rejected",
            )
        } else {
            (
                "ApprovalTimeoutError",
                "approval_timed_out",
                "Approval deadline expired",
                "approval.timed_out",
            )
        };
        let err_json = json!({
            "name": err_name,
            "code": err_code,
            "message": err_msg,
        });
        let Ok(failed) =
            db_dw::fail_waiting_node_tx(&mut tx, run_id, node_id, &err_json, timed_out_at).await
        else {
            return false;
        };
        if failed == 0 {
            return false;
        }
        let _ = db_dw::delete_wakeup_tx(&mut tx, run_node_id).await;
        let mut events = vec![
            NewRunEventRow {
                id: new_uuid_v7(),
                run_id: run_id.to_owned(),
                org_id: run.org_id.clone(),
                node_id: Some(node_id.to_owned()),
                event_type: policy_event.to_owned(),
                payload: json!({ "onTimeout": on_timeout, "code": err_code }),
                created_at: timed_out_at,
                actor: ENGINE_ACTOR_ID.to_owned(),
            },
            NewRunEventRow {
                id: new_uuid_v7(),
                run_id: run_id.to_owned(),
                org_id: run.org_id.clone(),
                node_id: Some(node_id.to_owned()),
                event_type: "node.failed".to_owned(),
                payload: json!({ "error": err_json }),
                created_at: timed_out_at,
                actor: ENGINE_ACTOR_ID.to_owned(),
            },
        ];
        let _ = flip_run_terminal_tx(
            &mut tx,
            &mut events,
            &run.org_id,
            run_id,
            "failed",
            &json!({ "failedNodes": 1, "reason": err_code }),
            timed_out_at,
            None,
        )
        .await;
        let _ = db_rl::insert_run_events_tx(&mut tx, &events).await;
        let _ = db_rl::notify_run_events_tx(&mut tx, run_id).await;
        commit_with_events(tx, &events).await.is_ok()
    }
}

/* --------------------- Support Helpers ----------------------------------- */

const CONDITION_PROBLEM_CHARS: usize = 300;
const LOOP_DEFAULT_CONCURRENCY: u64 = 4;
const LOOP_MAX_CONCURRENCY: u64 = 20;
const LOOP_ITEM_MAX_BYTES: usize = 64 * 1024;

/// What every item of one `for_each` execution shares.
struct LoopCall<'a> {
    tool_name: &'a str,
    execution_id: &'a str,
    write_side: bool,
    policy: &'a HashSet<String>,
    dry_run: bool,
    redacted_values: &'a [String],
    scope: &'a ExecScope,
}

enum LoopItem {
    Succeeded(Value),
    /// `unknown` when the write may have been applied all the same.
    Failed {
        error: Value,
        unknown: bool,
    },
}

enum ExecRace {
    Finished(Result<NodeOutcome, ExecError>),
    Timeout,
    Cancelled,
    ClaimLost,
}

/// Only an unsent write or a provider 4xx proves there was no effect. A 4xx
/// that answers the page a redirect led to proves nothing.
fn write_not_applied(err: &ExecError) -> bool {
    if !err.write_side {
        return true;
    }
    let detail = |key: &str| err.details.as_ref().and_then(|d| d.get(key));
    if detail("effectOutcome").and_then(Value::as_str) == Some("unknown") {
        return false;
    }
    let status = match err.status_code {
        0 => detail("statusCode").and_then(Value::as_i64).unwrap_or(0),
        code => i64::from(code),
    };
    // A status proves the request left, whatever the tool says.
    if status == 0 && detail("dispatched") == Some(&Value::Bool(false)) {
        return true;
    }
    (400..500).contains(&status)
}

fn loop_budget_exceeded(
    failed: usize,
    total: usize,
    tolerated_count: Option<u64>,
    tolerated_percentage: Option<f64>,
) -> bool {
    if tolerated_count.is_none() && tolerated_percentage.is_none() {
        return failed > 0;
    }
    tolerated_count.is_some_and(|max| failed as u64 > max)
        || tolerated_percentage.is_some_and(|max| failed as f64 / total.max(1) as f64 * 100.0 > max)
}

/// Why an outcome transaction did not commit.
#[derive(Debug)]
pub(crate) struct PersistError {
    message: String,
    transient: bool,
}

impl PersistError {
    /// Lock-wait cancellations, serialization failures, deadlocks and lost
    /// connections may pass on a replay. A statement timeout would not.
    fn sql(context: impl std::fmt::Display, err: &sqlx::Error) -> Self {
        let transient = match err {
            sqlx::Error::Database(db) => db.code().is_some_and(|code| {
                matches!(code.as_ref(), "55P03" | "40001" | "40P01") || code.starts_with("08")
            }),
            sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut => true,
            _ => false,
        };
        Self {
            message: format!("{context}: {err}"),
            transient,
        }
    }

    /// A shared helper that hides its database error: replaying costs little.
    fn opaque(message: &str) -> Self {
        Self {
            message: message.to_owned(),
            transient: true,
        }
    }
}

impl From<String> for PersistError {
    fn from(message: String) -> Self {
        Self {
            message,
            transient: false,
        }
    }
}

impl std::fmt::Display for PersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Polls `future` and turns a panic into its message, so one broken node
/// cannot take the worker slot down with it.
async fn catch_panic<F: Future>(future: F) -> Result<F::Output, String> {
    let mut future = Box::pin(future);
    std::future::poll_fn(move |cx| {
        let polled =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| future.as_mut().poll(cx)));
        match polled {
            Ok(poll) => poll.map(Ok),
            Err(payload) => std::task::Poll::Ready(Err(payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned()))),
        }
    })
    .await
}

async fn restart_on_panic<F, Fut>(name: &str, mut run: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    while catch_panic(run()).await.is_err() {
        tracing::error!(name, "engine loop panicked; restarting");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The wall-clock budget of a node type, kept strictly below the reaper
/// threshold so a hung node times out instead of being reaped mid-execution.
/// Work whose length the author decides is bound by that cap alone.
fn node_deadline(node_type: &str, reaper_threshold: Duration) -> Duration {
    let minutes = |n: u64| Duration::from_secs(n * 60);
    let desired = match node_type {
        "multi_agent" | "agent" | "loop" => Duration::MAX,
        "mcp_tool" => minutes(15),
        "http" | "tool" => minutes(11),
        "ai" => minutes(10),
        "noop" | "transform" | "condition" | "router" | "router_llm" | "parallel_fork" | "join"
        | "wait_until" | "approval" | "human_form" | "webhook" | "subworkflow" | "schedule"
        | "webhook_received" | "email_received" | "file_dropped" | "mcp_server_event"
        | "pagerduty_incident" => minutes(2),
        _ => minutes(5),
    };
    let margin = minutes(1).min(reaper_threshold / 10);
    desired.min(reaper_threshold.saturating_sub(margin))
}

enum NodeOutcome {
    Succeeded(Value),
    Waiting(WaitingSignal),
    Router(RouterPlan),
    AlreadyCheckpointed,
}

struct WakeFanout {
    wakes: Vec<mpsc::Sender<()>>,
    idle: Arc<Vec<AtomicBool>>,
    next: Mutex<usize>,
}

impl WakeFanout {
    fn wake(&self, count: usize) {
        if self.wakes.is_empty() {
            return;
        }
        let n = count.clamp(1, self.wakes.len());
        let start = {
            let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
            let s = *guard;
            *guard = (s + n) % self.wakes.len();
            s
        };
        let mut remaining = n;
        for pass in 0..2 {
            for i in 0..self.wakes.len() {
                if remaining == 0 {
                    return;
                }
                let idx = (start + i) % self.wakes.len();
                let is_idle = self.idle[idx].load(Ordering::Acquire);
                if (pass == 0 && !is_idle) || (pass == 1 && is_idle) {
                    continue;
                }
                let _ = self.wakes[idx].try_send(());
                remaining -= 1;
            }
        }
    }
}

struct InFlightGuard {
    in_flight: Arc<Mutex<HashMap<String, Vec<watch::Sender<bool>>>>>,
    run_id: String,
    tx: watch::Sender<bool>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut map = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = map.get_mut(&self.run_id) {
            list.retain(|s| !s.same_channel(&self.tx));
            if list.is_empty() {
                map.remove(&self.run_id);
            }
        }
    }
}

fn idle_poll_interval(poll: Duration, misses: u32) -> Duration {
    let shift = misses.min(IDLE_POLL_BACKOFF_STEPS);
    let factor = 1u32 << shift;
    let backed = poll.saturating_mul(factor);
    backed.min(poll.max(IDLE_POLL_BACKOFF_MAX))
}

fn wake_count_from_payload(payload: &str) -> usize {
    if let Some((_, raw)) = payload.split_once(':')
        && let Ok(n) = raw.parse::<usize>()
        && n > 0
    {
        return n;
    }
    1
}

fn event_now() -> DateTime<Utc> {
    let now = Utc::now();
    let millis = now.timestamp_millis();
    DateTime::from_timestamp_millis(millis).unwrap_or(now)
}

pub(crate) async fn insert_single_event_best_effort(
    pool: &PgPool,
    ev: &NewRunEventRow,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO run_events (id, run_id, org_id, node_id, type, payload, created_at, actor) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(&ev.id)
    .bind(&ev.run_id)
    .bind(&ev.org_id)
    .bind(ev.node_id.as_deref())
    .bind(&ev.event_type)
    .bind(sqlx::types::Json(&ev.payload))
    .bind(ev.created_at)
    .bind(&ev.actor)
    .execute(pool)
    .await
    .map(|_| ())
}

fn workflow_from_run_input(raw: &str) -> Result<(Workflow, Value), String> {
    let env: Value = serde_json::from_str(raw).map_err(|e| format!("decode run input: {e}"))?;
    let wf_val = env
        .get("workflow")
        .ok_or_else(|| "run workflow snapshot invalid".to_owned())?;
    let wf_bytes = serde_json::to_vec(wf_val).map_err(|e| format!("encode snapshot: {e}"))?;
    let wf = parse_workflow(&wf_bytes).map_err(|_| "run workflow snapshot invalid".to_owned())?;
    let input = env.get("input").cloned().unwrap_or_else(|| json!({}));
    Ok((wf, input))
}

fn draft_test_stand_in(
    replay_mode: &str,
    raw_input_json: &str,
    node_id: &str,
    node_type: &str,
) -> Option<Value> {
    if replay_mode != "validation" || !janusly_core::runstart::draft_pin_allowed(node_type) {
        return None;
    }
    let env: Value = serde_json::from_str(raw_input_json).ok()?;
    let pin = env
        .get("draftTest")
        .or_else(|| env.get("__draftTest"))?
        .get("pins")?
        .get(node_id)?;
    Some(pin.get("output").cloned().unwrap_or(Value::Null))
}

fn run_context_from_rows(rows: &[RunNodeContextRow]) -> Map<String, Value> {
    let mut ctx = Map::new();
    for row in rows {
        let state: Value = row
            .state_json
            .as_ref()
            .and_then(|j| serde_json::from_str(j.0.get()).ok())
            .unwrap_or_else(|| json!({}));
        let output = state
            .as_object()
            .and_then(|o| o.get("output"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let err_val: Value = row
            .error_json
            .as_ref()
            .and_then(|j| serde_json::from_str(j.0.get()).ok())
            .unwrap_or(Value::Null);
        ctx.insert(
            row.node_id.clone(),
            json!({
                "status": row.status,
                "attempts": row.attempts.unwrap_or(0),
                "state": state,
                "output": output,
                "error": err_val,
            }),
        );
    }
    ctx
}

/// Options for a value of the config that the first render already covered.
pub(crate) fn second_pass<'a>(
    deferred_spans: &'a HashSet<String>,
    path: &[&dyn std::fmt::Debug],
    answers: &'a CatalogAnswers,
) -> RenderOptions<'a> {
    RenderOptions {
        catalog: Some(answers),
        second_pass: Some(SecondPass {
            deferred_spans,
            path: path.iter().map(|part| format!("/{part:?}")).collect(),
        }),
        ..RenderOptions::default()
    }
}

/// Records the paths that did not resolve; the strict policy fails the node.
pub(crate) async fn report_unresolved_paths(
    pool: &PgPool,
    claim: &ClaimedNodeRow,
    wf: &Workflow,
    paths: &[String],
) -> Result<(), ExecError> {
    if paths.is_empty() {
        return Ok(());
    }
    let strict = wf.template_policy.eq_ignore_ascii_case("strict");
    let recorded = &paths[..paths.len().min(MAX_RECORDED_UNRESOLVED_PATHS)];
    let event = NewRunEventRow {
        id: new_uuid_v7(),
        run_id: claim.run_id.clone(),
        org_id: claim.org_id.clone(),
        node_id: Some(claim.node_id.clone()),
        event_type: "template.unresolved_path".to_owned(),
        payload: json!({
            "count": paths.len(),
            "paths": recorded,
            "policy": if strict { "strict" } else { "lenient" },
            "truncated": paths.len() > recorded.len(),
        }),
        created_at: event_now(),
        actor: ENGINE_ACTOR_ID.to_owned(),
    };
    let _ = insert_single_event_best_effort(pool, &event).await;
    if strict {
        return Err(ExecError::coded(
            "UNRESOLVED_TEMPLATE_PATH",
            format!("Unresolved template paths: {}", recorded.join(", ")),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn route_candidates(
    pool: &PgPool,
    claim: &ClaimedNodeRow,
    wf: &Workflow,
    node: &Node,
    config: &Map<String, Value>,
    run_context: &Value,
    stats: &HashMap<String, f64>,
    conditions: &AuthoredExpressions,
    redacted_values: &[String],
) -> Result<RouterPlan, ExecError> {
    let plan = CatalogSession::new(CatalogDb::Pool(pool), &claim.org_id)
        .run(|answers| {
            execute_router_deterministic(
                wf,
                node,
                config,
                run_context,
                stats,
                conditions,
                Some(answers),
            )
        })
        .await
        .map_err(|e| ExecError::plain(e.to_string()))??;
    report_condition_problems(pool, claim, &plan.condition_problems, redacted_values).await;
    Ok(plan)
}

/// A candidate whose condition fails is left out, and the run says why.
async fn report_condition_problems(
    pool: &PgPool,
    claim: &ClaimedNodeRow,
    problems: &[(String, String)],
    redacted_values: &[String],
) {
    if problems.is_empty() {
        return;
    }
    let candidates: Vec<Value> = problems
        .iter()
        .map(|(node_id, problem)| {
            let limit = TextLimit::Chars(CONDITION_PROBLEM_CHARS);
            let (error, _) =
                redact_then_cut(problem, redacted_values, false, scrub_secret_shapes, limit);
            json!({ "nodeId": node_id, "error": error })
        })
        .collect();
    let event = NewRunEventRow {
        id: new_uuid_v7(),
        run_id: claim.run_id.clone(),
        org_id: claim.org_id.clone(),
        node_id: Some(claim.node_id.clone()),
        event_type: "router.condition_failed".to_owned(),
        payload: json!({ "count": candidates.len(), "candidates": candidates }),
        created_at: event_now(),
        actor: ENGINE_ACTOR_ID.to_owned(),
    };
    let _ = insert_single_event_best_effort(pool, &event).await;
}

fn append_status_checked(
    events: &mut Vec<NewRunEventRow>,
    org_id: &str,
    run_id: &str,
    cause_at: DateTime<Utc>,
) {
    events.push(NewRunEventRow {
        id: new_uuid_v7(),
        run_id: run_id.to_owned(),
        org_id: org_id.to_owned(),
        node_id: None,
        event_type: "run.status_checked".to_owned(),
        payload: json!({}),
        created_at: cause_at + ChronoDuration::milliseconds(2),
        actor: ENGINE_ACTOR_ID.to_owned(),
    });
}

/// Lists where masking changed a value, so approvers know a hidden value is
/// part of the call.
fn collect_masked_paths(original: &Value, masked: &Value, path: &str, out: &mut Vec<String>) {
    if out.len() >= 50 {
        return;
    }
    match masked {
        Value::Object(map) => {
            for (key, value) in map {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                let before = original.get(key).unwrap_or(&Value::Null);
                collect_masked_paths(before, value, &child, out);
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                let before = original.get(index).unwrap_or(&Value::Null);
                collect_masked_paths(before, value, &format!("{path}[{index}]"), out);
            }
        }
        _ if original != masked => out.push(path.to_owned()),
        _ => {}
    }
}

fn is_inbound_trigger_type(t: &str) -> bool {
    matches!(
        t,
        "webhook_received"
            | "email_received"
            | "file_dropped"
            | "pagerduty_incident"
            | "mcp_server_event"
    )
}

fn safe_persist_value(value: &Value, max_bytes: usize) -> Value {
    let raw = safe_persist_payload(value, &[], Some(max_bytes));
    serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
}

fn new_uuid_v7() -> String {
    Uuid::new_v4().to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

fn collect_secret_names(value: &Value, names: &mut HashSet<String>) {
    match value {
        Value::String(s) => {
            for span in template_spans(s) {
                let inner = span.trim_start_matches("{{").trim_end_matches("}}").trim();
                if let Some(name) = inner.strip_prefix("secret.")
                    && !name.is_empty()
                {
                    names.insert(name.to_uppercase());
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_secret_names(item, names);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_secret_names(v, names);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_deadlines_follow_the_type_and_stay_below_the_reaper() {
        let hour = Duration::from_secs(3600);
        let minutes = |n: u64| Duration::from_secs(n * 60);
        for (node_type, expected) in [
            ("http", minutes(11)),
            ("tool", minutes(11)),
            ("ai", minutes(10)),
            ("mcp_tool", minutes(15)),
            ("agent", minutes(59)),
            ("loop", minutes(59)),
            ("noop", minutes(2)),
        ] {
            assert_eq!(node_deadline(node_type, hour), expected, "{node_type}");
        }
        assert_eq!(node_deadline("http", minutes(10)), minutes(9));
        assert_eq!(
            node_deadline("loop", Duration::from_millis(100)),
            Duration::from_millis(90)
        );
    }

    #[tokio::test]
    #[ignore = "needs PostgreSQL"]
    async fn a_panicking_executor_fails_its_node_and_keeps_the_worker() {
        let url = std::env::var("JANUSLY_DATABASE_URL").expect("JANUSLY_DATABASE_URL");
        let pool = janusly_db::connect_api_pool(&url, 5).await.expect("pg");
        let engine = DagEngine::new(
            pool.clone(),
            None,
            SigningKeyRing::load(|_| None).expect("dev ring"),
        );
        let (stop, stopped) = watch::channel(false);
        let workers = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run_workers(stopped, 1, Duration::from_millis(20))
                    .await;
            })
        };
        let marker = "resolved-template-value";
        // SAFETY: no other test of this binary reads the environment meanwhile.
        unsafe { std::env::set_var("GUARD_PANIC_VALUE", marker) };
        let mut runs = Vec::new();
        for (node_type, expected) in [("test_panic", "failed"), ("noop", "succeeded")] {
            let wf = janusly_core::workflow::parse_workflow(
                &serde_json::to_vec(&json!({
                    "dslVersion": "1.0", "id": Uuid::new_v4().to_string(), "name": "panic",
                    "nodes": [{ "id": "a", "type": node_type, "config": { "value": "{{env.GUARD_PANIC_VALUE}}" } }], "edges": []
                }))
                .expect("json"),
            )
            .expect("workflow");
            let run_id = crate::run_engine::start_run(
                &pool,
                crate::run_engine::RawStartInput {
                    org_id: &format!("panic-{}", Uuid::new_v4()),
                    workflow: &wf,
                    workflow_version_id: "",
                    input: Some(json!({})),
                    created_by: "t",
                    started_by: "t",
                    service_principal: "",
                    replay_mode: "",
                    trigger_event_id: "",
                    idempotency_key: "",
                    idempotency_request_hash: "",
                    idempotency_actor: "",
                    workflow_rollout_id: "",
                    workflow_rollout_variant: "",
                    source_trigger_event_id: "",
                    rerun: None,
                    draft_test: None,
                },
            )
            .await
            .expect("start");
            let mut status = String::new();
            for _ in 0..200 {
                status = sqlx::query_scalar("SELECT status FROM run_nodes WHERE run_id = $1")
                    .bind(&run_id)
                    .fetch_one(&pool)
                    .await
                    .expect("node");
                if status == expected {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert_eq!(status, expected, "{node_type}");
            runs.push(run_id);
        }
        let stored: String = sqlx::query_scalar(
            "SELECT concat((SELECT string_agg(error_json::text, '') FROM run_nodes WHERE run_id = $1), \
             (SELECT string_agg(payload::text, '') FROM run_events WHERE run_id = $1), \
             (SELECT string_agg(error_json::text, '') FROM dead_letters WHERE run_id = $1))",
        )
        .bind(&runs[0])
        .fetch_one(&pool)
        .await
        .expect("stored");
        assert!(stored.matches("executor panicked").count() >= 3, "{stored}");
        assert!(
            !stored.contains(marker) && !stored.contains("boom"),
            "{stored}"
        );
        stop.send(true).expect("stop");
        workers.await.expect("workers drain");
    }

    #[test]
    fn draft_test_stand_in_reads_draft_test_key() {
        let input = serde_json::json!({
            "workflow": {},
            "input": {},
            "draftTest": {
                "pins": {
                    "step1": { "kind": "mocked", "output": { "ok": true, "value": 42 } }
                }
            }
        })
        .to_string();
        let out = draft_test_stand_in("validation", &input, "step1", "http")
            .expect("draftTest pin must match");
        assert_eq!(out, serde_json::json!({ "ok": true, "value": 42 }));
        assert!(draft_test_stand_in("live", &input, "step1", "http").is_none());
    }
}
