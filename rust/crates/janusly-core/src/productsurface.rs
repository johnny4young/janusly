use std::collections::HashSet;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::orgcatalog::is_sensitive_key;
use crate::orgconfig::scrub_secret_shapes;
use crate::webhooksig::{Posture, parse_header, verify};
use crate::wire::format_millis_utc;

pub const BUILTIN_SNIPPET_PREFIX: &str = "builtin:";
pub const EXTERNAL_RUNTIME_BODY_MAX_BYTES: usize = 128_000;
pub const EXTERNAL_RUNTIME_PAYLOAD_MAX_BYTES: usize = 64_000;
pub const EXTERNAL_RUNTIME_NAME_MAX: usize = 120;
pub const EXTERNAL_RUNTIME_KEY_MAX: usize = 120;
pub const EXTERNAL_RUNTIME_CREDENTIAL_MAX: usize = 200;
pub const SIGNED_INGEST_TOLERANCE_SECONDS: i64 = 300;

static EXTERNAL_RUNTIME_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]*$").expect("valid key regex"));

static HEX_64_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").expect("valid hex64 regex"));

/* --------------------------- built-in snippets --------------------------- */

pub fn builtin_snippets() -> &'static [Value] {
    static SNIPPETS: LazyLock<Vec<Value>> = LazyLock::new(|| {
        vec![
            json!({
                "builtin": true,
                "category": "retry",
                "description": "An HTTP call wrapped with bounded exponential-backoff retries.",
                "edges": [],
                "entryNodeId": "call",
                "id": "builtin:retry-with-backoff",
                "name": "Retry with backoff",
                "nodes": [{
                    "config": {
                        "method": "GET",
                        "retry": { "backoff": "exponential", "delayMs": 500, "maxAttempts": 4 },
                        "url": "https://api.example.com/resource",
                    },
                    "id": "call",
                    "type": "http",
                }],
                "tags": ["http", "resilience"],
            }),
            json!({
                "builtin": true,
                "category": "approval",
                "description": "A human approval gate that fails closed when its one-hour decision deadline expires.",
                "edges": [],
                "entryNodeId": "approve",
                "id": "builtin:approval-with-timeout",
                "name": "Approval with timeout",
                "nodes": [{
                    "config": {
                        "decisionTimeoutMs": 3_600_000,
                        "message": "Approve before continuing?",
                        "onTimeout": "fail",
                    },
                    "id": "approve",
                    "type": "approval",
                }],
                "tags": ["approval", "human-in-the-loop"],
            }),
            json!({
                "builtin": true,
                "category": "notification",
                "description": "Post a Slack message when an upstream step fails (wire the condition edge to your failure branch).",
                "edges": [],
                "entryNodeId": "notify",
                "id": "builtin:slack-on-failure",
                "name": "Slack on failure",
                "nodes": [{
                    "config": {
                        "input": { "credential": "slack_webhook", "text": "A workflow step failed." },
                        "resultPolicy": "require_ok",
                        "tool": "slack.post",
                    },
                    "id": "notify",
                    "type": "tool",
                }],
                "tags": ["slack", "alerting"],
            }),
            json!({
                "builtin": true,
                "category": "transform",
                "description": "A condition node that splits into a true branch and a false branch.",
                "edges": [
                    { "condition": "context.input.amount > 100", "from": "check", "to": "high" },
                    { "from": "check", "to": "low" },
                ],
                "entryNodeId": "check",
                "id": "builtin:condition-then-branch",
                "name": "Condition then branch",
                "nodes": [
                    { "config": { "expression": "context.input.amount > 100" }, "id": "check", "type": "condition" },
                    { "config": {}, "id": "high", "type": "noop" },
                    { "config": {}, "id": "low", "type": "noop" },
                ],
                "tags": ["condition", "branching"],
            }),
            json!({
                "builtin": true,
                "category": "transform",
                "description": "Fork into two parallel branches and join their results.",
                "edges": [
                    { "from": "fork", "to": "branch_a" },
                    { "from": "fork", "to": "branch_b" },
                    { "from": "branch_a", "to": "join" },
                    { "from": "branch_b", "to": "join" },
                ],
                "entryNodeId": "fork",
                "id": "builtin:parallel-fan-out",
                "name": "Parallel fan-out",
                "nodes": [
                    { "config": { "branches": [{ "label": "a" }, { "label": "b" }] }, "id": "fork", "type": "parallel_fork" },
                    { "config": {}, "id": "branch_a", "type": "noop" },
                    { "config": {}, "id": "branch_b", "type": "noop" },
                    { "config": { "sources": { "a": "branch_a", "b": "branch_b" } }, "id": "join", "type": "join" },
                ],
                "tags": ["parallel", "fan-out"],
            }),
            json!({
                "builtin": true,
                "category": "transform",
                "description": "Reshape an upstream payload, then add a deterministic metadata field.",
                "edges": [{ "from": "shape", "to": "enrich" }],
                "entryNodeId": "shape",
                "id": "builtin:transform-and-enrich",
                "name": "Transform and enrich",
                "nodes": [
                    {
                        "config": {
                            "mapping": {
                                "id": "{{context.fetch.output.id}}",
                                "total": "{{context.fetch.output.amount}}",
                            }
                        },
                        "id": "shape",
                        "type": "transform",
                    },
                    {
                        "config": {
                            "input": {
                                "path": "metadata.prepared",
                                "source": "{{context.shape.output}}",
                                "value": true,
                            },
                            "tool": "json.set",
                        },
                        "id": "enrich",
                        "type": "tool",
                    },
                ],
                "tags": ["transform", "mapping"],
            }),
            json!({
                "builtin": true,
                "category": "error_handling",
                "description": "An HTTP call guarded by a condition that short-circuits when the upstream is unhealthy.",
                "edges": [
                    { "condition": "context.health.output.healthy == true", "from": "breaker", "to": "request" },
                    { "from": "breaker", "to": "short_circuit" },
                ],
                "entryNodeId": "breaker",
                "id": "builtin:http-with-circuit-breaker",
                "name": "HTTP with circuit breaker",
                "nodes": [
                    { "config": { "expression": "context.health.output.healthy == true" }, "id": "breaker", "type": "condition" },
                    { "config": { "method": "POST", "url": "https://api.example.com/action" }, "id": "request", "type": "http" },
                    { "config": { "note": "upstream unhealthy — skipped" }, "id": "short_circuit", "type": "noop" },
                ],
                "tags": ["http", "circuit-breaker", "resilience"],
            }),
            json!({
                "builtin": true,
                "category": "error_handling",
                "description": "A write action that fails closed into governed recovery without an unsafe blind retry.",
                "edges": [],
                "entryNodeId": "action",
                "id": "builtin:dlq-friendly-error-flow",
                "name": "DLQ-friendly error flow",
                "nodes": [{
                    "config": { "method": "POST", "url": "https://api.example.com/submit" },
                    "id": "action",
                    "type": "http",
                }],
                "tags": ["dlq", "error-handling", "resilience"],
            }),
            json!({
                "builtin": true,
                "category": "trigger",
                "description": "An inbound webhook trigger feeding a payload reshape — the smallest event-driven starter.",
                "edges": [{ "from": "inbox", "to": "shape" }],
                "entryNodeId": "inbox",
                "id": "builtin:webhook-to-transform",
                "name": "Webhook to transform",
                "nodes": [
                    { "config": { "endpointKey": "orders" }, "id": "inbox", "type": "webhook_received" },
                    {
                        "config": { "mapping": { "total": "{{context.inbox.output.event.payload.total}}" } },
                        "id": "shape",
                        "type": "transform",
                    },
                ],
                "tags": ["webhook", "trigger"],
            }),
        ]
    });
    &SNIPPETS
}

pub fn builtin_snippet_exists(id: &str) -> bool {
    builtin_snippets()
        .iter()
        .any(|s| s["id"].as_str() == Some(id))
}

/* ----------------------------- solution packs ---------------------------- */

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackRequiredCredential {
    pub name: String,
    pub kind: String,
    pub purpose: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackRequiredOrgConfig {
    pub key: String,
    pub purpose: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackSamplePayload {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub input: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackFailureFixture {
    pub id: String,
    pub label: String,
    pub description: String,
    pub failure_mode: String,
    pub recovery_path: String,
    #[serde(default)]
    pub failed_node_id: String,
}

#[derive(Debug, Clone)]
pub struct SolutionPack {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub version: String,
    pub required_credentials: Vec<PackRequiredCredential>,
    pub required_org_configs: Vec<PackRequiredOrgConfig>,
    pub workflow_json: Value,
    pub sample_payloads: Vec<PackSamplePayload>,
    pub failure_fixtures: Vec<PackFailureFixture>,
    pub node_count: usize,
    pub intent_contract: bool,
    pub recovery_contract_version: String,
    pub qualification_fixture_count: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPackFile {
    id: String,
    name: String,
    description: String,
    category: String,
    version: String,
    #[serde(default)]
    required_credentials: Vec<PackRequiredCredential>,
    #[serde(default)]
    required_org_configs: Vec<PackRequiredOrgConfig>,
    workflow_json: Value,
    #[serde(default)]
    sample_payloads: Vec<PackSamplePayload>,
    #[serde(default)]
    failure_fixtures: Vec<PackFailureFixture>,
}

fn load_pack(raw: &str) -> SolutionPack {
    let parsed: RawPackFile = serde_json::from_str(raw).expect("valid embedded solution pack JSON");
    let node_count = parsed
        .workflow_json
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let intent_contract = parsed
        .workflow_json
        .get("outputs")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let contract = parsed
        .workflow_json
        .get("recovery")
        .and_then(|r| r.get("contract"));
    let recovery_contract_version = contract
        .and_then(|c| c.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let qualification_fixture_count = if recovery_contract_version == "2" {
        contract
            .and_then(|c| c.get("failure"))
            .and_then(|f| f.get("semantic"))
            .and_then(|s| s.get("evaluationFixtures"))
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0)
    } else {
        0
    };
    SolutionPack {
        id: parsed.id,
        name: parsed.name,
        description: parsed.description,
        category: parsed.category,
        version: parsed.version,
        required_credentials: parsed.required_credentials,
        required_org_configs: parsed.required_org_configs,
        workflow_json: parsed.workflow_json,
        sample_payloads: parsed.sample_payloads,
        failure_fixtures: parsed.failure_fixtures,
        node_count,
        intent_contract,
        recovery_contract_version,
        qualification_fixture_count,
    }
}

pub fn solution_packs() -> &'static [SolutionPack] {
    static CATALOG: LazyLock<Vec<SolutionPack>> = LazyLock::new(|| {
        vec![
            load_pack(include_str!(
                "../../../../assets/packs/failed-payment-recovery/pack.json"
            )),
            load_pack(include_str!(
                "../../../../assets/packs/incident-triage/pack.json"
            )),
            load_pack(include_str!(
                "../../../../assets/packs/support-escalation/pack.json"
            )),
        ]
    });
    &CATALOG
}

pub fn get_solution_pack(id: &str) -> Option<&'static SolutionPack> {
    solution_packs().iter().find(|p| p.id == id)
}

/* ------------------------------ onboarding ------------------------------ */

pub const ONBOARDING_STEPS: &[(&str, &str)] = &[
    ("org_created", "/"),
    ("credential_configured", "/credentials"),
    ("pack_installed", "/solution-packs"),
    ("first_run_succeeded", "/runs"),
    ("failure_injected", "/dlq"),
    ("recovery_applied", "/recovery"),
    ("completed", "/"),
];

pub fn onboarding_step_order(step: &str) -> usize {
    ONBOARDING_STEPS
        .iter()
        .position(|(name, _)| *name == step)
        .unwrap_or(0)
}

pub fn hidden_onboarding_state() -> Value {
    let milestones: Vec<Value> = ONBOARDING_STEPS
        .iter()
        .enumerate()
        .map(|(order, (step, target))| {
            json!({ "done": false, "order": order, "step": step, "target": target })
        })
        .collect();
    json!({
        "completed": false,
        "completedAt": Value::Null,
        "currentStep": Value::Null,
        "enabled": false,
        "milestones": milestones,
        "skippedAt": Value::Null,
        "status": "active",
    })
}

pub fn compose_onboarding_state(
    status: &str,
    skipped_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    done_for: impl Fn(&str) -> bool,
    completed: bool,
) -> Value {
    let mut current: Option<&str> = None;
    let mut milestones = Vec::with_capacity(ONBOARDING_STEPS.len());
    for (order, (step, target)) in ONBOARDING_STEPS.iter().enumerate() {
        let done = done_for(step);
        if current.is_none() && !done {
            current = Some(*step);
        }
        milestones.push(json!({
            "done": done,
            "order": order,
            "step": step,
            "target": target,
        }));
    }
    json!({
        "completed": completed,
        "completedAt": completed_at.map(format_millis_utc),
        "currentStep": current,
        "enabled": true,
        "milestones": milestones,
        "skippedAt": skipped_at.map(format_millis_utc),
        "status": status,
    })
}

/* --------------------- DLQ drill provenance & loop --------------------- */

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryDrillProvenance {
    pub kind: String,
    pub pack_id: String,
    pub fixture_id: String,
    pub recovery_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopProgressSummary {
    pub total_count: i32,
    pub succeeded_count: i32,
    pub failed_count: i32,
    pub unknown_count: i32,
    pub not_attempted_count: i32,
    pub tool: String,
}

pub fn parse_recovery_drill_provenance(
    input_json: Option<&str>,
) -> Option<RecoveryDrillProvenance> {
    let raw = input_json?;
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let drill = parsed.get("drill")?.as_object()?;
    let text = |key: &str| -> String {
        drill
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty() && v.len() <= 128)
            .unwrap_or("")
            .to_owned()
    };
    let kind = text("kind");
    let pack_id = text("packId");
    let fixture_id = text("fixtureId");
    let recovery_path = text("recoveryPath");
    if kind != "solution_pack_drill"
        || pack_id.is_empty()
        || fixture_id.is_empty()
        || !matches!(
            recovery_path.as_str(),
            "direct_failure" | "runtime_failure" | "stalled_node_reaper"
        )
    {
        return None;
    }
    Some(RecoveryDrillProvenance {
        kind,
        pack_id,
        fixture_id,
        recovery_path,
    })
}

/* --------------------------- external runtimes --------------------------- */

pub fn is_valid_external_runtime_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= EXTERNAL_RUNTIME_KEY_MAX
        && EXTERNAL_RUNTIME_KEY_PATTERN.is_match(key)
}

pub fn verify_external_runtime_signature(
    signature_header: &str,
    raw_body: &str,
    secret: &str,
    now_unix_seconds: i64,
) -> bool {
    let (ts_raw, candidates) = parse_header(signature_header, "t", "v1");
    for cand in &candidates {
        if !HEX_64_PATTERN.is_match(cand) {
            return false;
        }
    }
    let compose = |t: &str, body: &str| format!("{t}.{body}");
    let posture = Posture {
        compose: &compose,
        tolerance_seconds: SIGNED_INGEST_TOLERANCE_SECONDS,
        timestamp_millis: false,
        asymmetric_skew_reasons: false,
    };
    verify(
        &ts_raw,
        &candidates,
        raw_body,
        secret,
        now_unix_seconds,
        &posture,
    )
    .is_ok()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExternalEvidencePointer {
    pub kind: String,
    pub label: String,
    pub locator: String,
}

#[derive(Debug, Clone)]
pub struct ExternalRuntimeEvent {
    pub id: String,
    pub source: String,
    pub subject: String,
    pub event_type: String,
    pub event_time: DateTime<Utc>,
    pub sequence: i64,
    pub attempt: i32,
    pub snapshot: Value,
    pub evidence: Vec<ExternalEvidencePointer>,
    pub external_workflow_id: String,
    pub external_run_id: String,
    pub external_step_id: String,
    pub name: String,
    pub version: String,
    pub status: String,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawExternalEvent {
    specversion: String,
    id: String,
    source: String,
    #[serde(default)]
    subject: String,
    time: String,
    #[serde(default)]
    datacontenttype: String,
    #[serde(rename = "type")]
    event_type: String,
    data: RawExternalData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawExternalData {
    sequence: Option<f64>,
    #[serde(default)]
    snapshot: Value,
    #[serde(default)]
    evidence: Vec<ExternalEvidencePointer>,
    #[serde(default)]
    external_workflow_id: String,
    #[serde(default)]
    external_run_id: String,
    #[serde(default)]
    external_step_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    status: String,
    attempt: Option<f64>,
    #[serde(default)]
    started_at: String,
    #[serde(default)]
    completed_at: String,
}

fn external_id_valid(value: &str, max: usize) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && trimmed == value && value.len() <= max
}

fn strict_keys_only(obj: &Map<String, Value>, allowed: &[&str]) -> bool {
    let set: HashSet<&str> = allowed.iter().copied().collect();
    obj.keys().all(|k| set.contains(k.as_str()))
}

fn is_valid_external_status(s: &str) -> bool {
    matches!(
        s,
        "queued" | "running" | "waiting" | "succeeded" | "failed" | "cancelled" | "unknown"
    )
}

pub fn parse_external_runtime_event(raw_body: &[u8]) -> Option<ExternalRuntimeEvent> {
    let raw_val: Value = serde_json::from_slice(raw_body).ok()?;
    let env_obj = raw_val.as_object()?;
    if !strict_keys_only(
        env_obj,
        &[
            "specversion",
            "id",
            "source",
            "subject",
            "time",
            "datacontenttype",
            "type",
            "data",
        ],
    ) {
        return None;
    }
    let data_obj = env_obj.get("data")?.as_object()?;
    let event: RawExternalEvent = serde_json::from_slice(raw_body).ok()?;

    let allowed_data: &[&str] = match event.event_type.as_str() {
        "io.janusly.external.workflow.observed" => &[
            "sequence",
            "snapshot",
            "evidence",
            "externalWorkflowId",
            "name",
            "version",
        ],
        "io.janusly.external.run.observed" => &[
            "sequence",
            "snapshot",
            "evidence",
            "externalWorkflowId",
            "externalRunId",
            "status",
            "startedAt",
            "completedAt",
        ],
        "io.janusly.external.step.observed" => &[
            "sequence",
            "snapshot",
            "evidence",
            "externalWorkflowId",
            "externalRunId",
            "externalStepId",
            "name",
            "status",
            "attempt",
            "startedAt",
            "completedAt",
        ],
        _ => return None,
    };
    if !strict_keys_only(data_obj, allowed_data) {
        return None;
    }

    let event_time = DateTime::parse_from_rfc3339(&event.time)
        .ok()?
        .with_timezone(&Utc);
    if event.specversion != "1.0"
        || !external_id_valid(&event.id, 256)
        || !external_id_valid(&event.source, 512)
        || (!event.subject.is_empty() && !external_id_valid(&event.subject, 512))
        || (!event.datacontenttype.is_empty() && event.datacontenttype != "application/json")
    {
        return None;
    }

    let seq_f = event.data.sequence?;
    if !seq_f.is_finite()
        || seq_f.trunc() != seq_f
        || seq_f < 0.0
        || seq_f > 9_007_199_254_740_991.0
    {
        return None;
    }
    let sequence = seq_f as i64;

    if event.data.evidence.len() > 20 {
        return None;
    }
    for ptr in &event.data.evidence {
        if !matches!(ptr.kind.as_str(), "url" | "trace" | "log" | "artifact")
            || !external_id_valid(&ptr.label, 200)
            || !external_id_valid(&ptr.locator, 2048)
        {
            return None;
        }
    }
    if !external_id_valid(&event.data.external_workflow_id, 256) {
        return None;
    }

    let started_at = if event.data.started_at.is_empty() {
        None
    } else {
        Some(
            DateTime::parse_from_rfc3339(&event.data.started_at)
                .ok()?
                .with_timezone(&Utc),
        )
    };
    let completed_at = if event.data.completed_at.is_empty() {
        None
    } else {
        Some(
            DateTime::parse_from_rfc3339(&event.data.completed_at)
                .ok()?
                .with_timezone(&Utc),
        )
    };

    match event.event_type.as_str() {
        "io.janusly.external.workflow.observed" => {
            if !external_id_valid(&event.data.name, 200)
                || (!event.data.version.is_empty() && !external_id_valid(&event.data.version, 200))
            {
                return None;
            }
        }
        "io.janusly.external.run.observed" => {
            if !external_id_valid(&event.data.external_run_id, 256)
                || !is_valid_external_status(&event.data.status)
            {
                return None;
            }
        }
        "io.janusly.external.step.observed" => {
            if !external_id_valid(&event.data.external_run_id, 256)
                || !external_id_valid(&event.data.external_step_id, 256)
                || !external_id_valid(&event.data.name, 200)
                || !is_valid_external_status(&event.data.status)
            {
                return None;
            }
        }
        _ => return None,
    }

    let attempt = if let Some(a) = event.data.attempt {
        if !a.is_finite() || a.trunc() != a || !(1.0..=10_000.0).contains(&a) {
            return None;
        }
        a as i32
    } else {
        1
    };

    Some(ExternalRuntimeEvent {
        id: event.id,
        source: event.source,
        subject: event.subject,
        event_type: event.event_type,
        event_time,
        sequence,
        attempt,
        snapshot: event.data.snapshot,
        evidence: event.data.evidence,
        external_workflow_id: event.data.external_workflow_id,
        external_run_id: event.data.external_run_id,
        external_step_id: event.data.external_step_id,
        name: event.data.name,
        version: event.data.version,
        status: event.data.status,
        started_at,
        completed_at,
    })
}

pub fn external_identity_sensitive(ev: &ExternalRuntimeEvent) -> bool {
    for val in [
        ev.id.as_str(),
        ev.source.as_str(),
        ev.external_workflow_id.as_str(),
        ev.external_run_id.as_str(),
        ev.external_step_id.as_str(),
    ] {
        if !val.is_empty() && scrub_secret_shapes(val) != val {
            return true;
        }
    }
    false
}

fn scrub_and_redact_keys(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(scrub_secret_shapes(s)),
        Value::Array(items) => Value::Array(items.iter().map(scrub_and_redact_keys).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if is_sensitive_key(k) {
                    out.insert(k.clone(), Value::String("[redacted]".to_owned()));
                } else {
                    out.insert(k.clone(), scrub_and_redact_keys(v));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn slice_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub fn safe_external_payload(value: &Value) -> Value {
    let clean = scrub_and_redact_keys(value);
    let raw = serde_json::to_string(&clean)
        .unwrap_or_else(|_| "{}".to_owned())
        .replace("\\u0000", "\\ufffd");
    if raw.len() <= EXTERNAL_RUNTIME_PAYLOAD_MAX_BYTES {
        return serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    }
    let preview = slice_utf8_bytes(&raw, EXTERNAL_RUNTIME_PAYLOAD_MAX_BYTES / 2);
    let sentinel = json!({
        "__truncated": true,
        "maxBytes": EXTERNAL_RUNTIME_PAYLOAD_MAX_BYTES,
        "originalBytes": raw.len(),
        "preview": preview,
    });
    if serde_json::to_vec(&sentinel).is_ok_and(|b| b.len() <= EXTERNAL_RUNTIME_PAYLOAD_MAX_BYTES) {
        sentinel
    } else {
        json!({ "__truncated": true })
    }
}

pub fn safe_external_evidence(evidence: &[ExternalEvidencePointer]) -> Value {
    let items: Vec<Value> = evidence
        .iter()
        .map(|p| json!({ "kind": p.kind, "label": p.label, "locator": p.locator }))
        .collect();
    safe_external_payload(&Value::Array(items))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    #[test]
    fn embedded_solution_packs_and_builtin_snippets_load() {
        assert_eq!(builtin_snippets().len(), 9);
        assert!(builtin_snippet_exists("builtin:retry-with-backoff"));
        let packs = solution_packs();
        assert_eq!(packs.len(), 3);
        let fpr = get_solution_pack("failed-payment-recovery").unwrap();
        assert_eq!(fpr.node_count, 5);
        assert!(fpr.intent_contract);
        assert_eq!(fpr.recovery_contract_version, "2");
        assert_eq!(fpr.qualification_fixture_count, 2);
    }

    #[test]
    fn external_runtime_signature_and_strict_contract() {
        let secret = "test-ext-secret";
        let body = r#"{"specversion":"1.0","id":"evt-1","source":"airflow/prod","time":"2026-06-01T10:00:00Z","type":"io.janusly.external.run.observed","data":{"sequence":1,"externalWorkflowId":"dag-1","externalRunId":"run-1","status":"failed"}}"#;
        let now = 1_780_000_000_i64;
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{now}.{body}").as_bytes());
        let hdr = format!("t={now},v1={}", hex::encode(mac.finalize().into_bytes()));
        assert!(verify_external_runtime_signature(&hdr, body, secret, now));
        assert!(!verify_external_runtime_signature(
            &hdr,
            body,
            secret,
            now + SIGNED_INGEST_TOLERANCE_SECONDS + 1
        ));

        let ev = parse_external_runtime_event(body.as_bytes()).unwrap();
        assert_eq!(ev.sequence, 1);
        assert_eq!(ev.external_run_id, "run-1");
        assert!(!external_identity_sensitive(&ev));

        // Unknown extra field is rejected strictly.
        let bad = r#"{"specversion":"1.0","id":"evt-1","source":"s","time":"2026-06-01T10:00:00Z","type":"io.janusly.external.run.observed","extra":true,"data":{"sequence":1,"externalWorkflowId":"dag-1","externalRunId":"run-1","status":"failed"}}"#;
        assert!(parse_external_runtime_event(bad.as_bytes()).is_none());
    }
}
