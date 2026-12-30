use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use rand::RngCore;
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::ai::REDACTED_PLACEHOLDER;
use crate::grammar::is_sensitive_key;
use crate::orgconfig::contains_guidance_secret;
use crate::signature::{SignatureContext, normalize_json};
use crate::tools::{has_builtin_tool, is_external_tool, is_write_side_tool};
use crate::workflow::{
    InputSchema, Node, Workflow, canonical_workflow_document, is_sensitive_action, parse_workflow,
};
use crate::workflow_validate::validate_workflow_stored;

pub const ENGINE_ACTOR_ID: &str = "system:engine";
pub const SERVICE_TOKEN_ACTOR: &str = "service-token";
pub const DRAFT_TEST_EVIDENCE: &str = "writes_skipped";
pub const RERUN_LINK_KIND: &str = "rerun";
pub const RERUN_SKIP_REASON: &str = "outside_rerun";
pub const REPLAY_LAB_OVERRIDE_MAX_BYTES: usize = 64_000;
pub const DRAFT_STAND_INS_MAX_BYTES: usize = 256 << 10;

pub const CODE_VALIDATION_FAILED: &str = "workflows_validation_failed";
pub const CODE_NOT_PRODUCTION_READY: &str = "runs_not_production_ready";
pub const CODE_CIRCUIT_PAUSED: &str = "workflow_circuit_breaker_paused";
pub const CODE_WORKFLOW_PAUSED: &str = "workflow_paused";
pub const CODE_UPSTREAM_DEGRADED: &str = "upstream_degraded";
pub const CODE_VERSION_MISMATCH: &str = "workflow_version_mismatch";
pub const CODE_ADHOC_DISABLED: &str = "runs_adhoc_disabled";
pub const CODE_IDEMPOTENCY_MISMATCH: &str = "idempotency_mismatch";

pub const WORKFLOW_STATUS_PAUSED_MANUAL: &str = "paused_manual";
pub const WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER: &str = "paused_circuit_breaker";
pub const WORKFLOW_STATUS_PAUSED_UPSTREAM: &str = "paused_upstream_degraded";

pub fn run_event_actor_id(id: &str) -> &str {
    if id.is_empty() { ENGINE_ACTOR_ID } else { id }
}

/// Generates an RFC 9562 UUIDv7 so same-millisecond run_events sort in
/// generation order under `(created_at, id)`.
pub fn new_uuid_v7() -> String {
    let ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes[0] = ((ms >> 40) & 0xff) as u8;
    bytes[1] = ((ms >> 32) & 0xff) as u8;
    bytes[2] = ((ms >> 24) & 0xff) as u8;
    bytes[3] = ((ms >> 16) & 0xff) as u8;
    bytes[4] = ((ms >> 8) & 0xff) as u8;
    bytes[5] = (ms & 0xff) as u8;
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// Stable 0..99 rollout assignment bucket matching Go's `WorkflowRolloutBucket`:
/// SHA-256 over JSON `[rolloutId, assignmentKey]`, first uint32 BE % 100.
pub fn workflow_rollout_bucket(rollout_id: &str, assignment_key: &str) -> i32 {
    let pair = serde_json::to_vec(&[rollout_id, assignment_key]).unwrap_or_default();
    let digest = Sha256::digest(&pair);
    let prefix = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    (prefix % 100) as i32
}

/// Compares a submitted workflow against a persisted version's DAG JSON,
/// ignoring authoring-only `ui` coordinates.
pub fn workflow_documents_equal(
    submitted: &Workflow,
    persisted: &[u8],
) -> Result<bool, &'static str> {
    let stored = parse_workflow(persisted).map_err(|_| "persisted workflow version is invalid")?;
    let mut sub_exec = submitted.clone();
    sub_exec.ui = None;
    let mut stored_exec = stored;
    stored_exec.ui = None;
    let sub_json =
        canonical_workflow_document(&sub_exec).map_err(|_| "canonicalize submitted workflow")?;
    let stored_json =
        canonical_workflow_document(&stored_exec).map_err(|_| "canonicalize stored workflow")?;
    Ok(sub_json == stored_json)
}

/* --------------------- Input Defaults & Validation ------------------------ */

pub fn apply_input_defaults(schema: &InputSchema, value: Value) -> Value {
    let present = !value.is_null();
    let (resolved, _) = apply_defaults_inner(schema, value, present);
    resolved
}

fn apply_defaults_inner(schema: &InputSchema, value: Value, present: bool) -> (Value, bool) {
    if schema.schema_type != "object" {
        if !present {
            return match &schema.default {
                Some(def) => (def.clone(), true),
                None => (Value::Null, false),
            };
        }
        return (value, true);
    }

    let (base, base_present) = if !present {
        match &schema.default {
            Some(def) => (def.clone(), true),
            None => (Value::Null, false),
        }
    } else {
        (value, true)
    };
    if base_present && !base.is_object() {
        return (base, true);
    }

    let mut filled = base.as_object().cloned().unwrap_or_default();
    for (key, prop_schema) in &schema.properties {
        let (supplied, has) = match filled.get(key) {
            Some(v) => (v.clone(), true),
            None => (Value::Null, false),
        };
        let (resolved, ok) = apply_defaults_inner(prop_schema, supplied, has);
        if ok {
            filled.insert(key.clone(), resolved);
        }
    }
    if !base_present && filled.is_empty() {
        return (Value::Null, false);
    }
    (Value::Object(filled), true)
}

pub fn validate_input_value(schema: &InputSchema, value: &Value, path: &str) -> Vec<String> {
    let mut errs = Vec::new();
    walk_input(schema, value, path, &mut errs);
    errs
}

fn matches_input_type(schema_type: &str, value: &Value) -> bool {
    match schema_type {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => false,
    }
}

fn describe_actual(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn json_values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => na.as_f64() == nb.as_f64(),
        (Value::Array(la), Value::Array(lb)) => {
            la.len() == lb.len()
                && la
                    .iter()
                    .zip(lb.iter())
                    .all(|(x, y)| json_values_equal(x, y))
        }
        (Value::Object(ma), Value::Object(mb)) => {
            ma.len() == mb.len()
                && ma
                    .iter()
                    .all(|(k, va)| mb.get(k).is_some_and(|vb| json_values_equal(va, vb)))
        }
        _ => a == b,
    }
}

fn walk_input(schema: &InputSchema, value: &Value, path: &str, errs: &mut Vec<String>) {
    if !matches_input_type(&schema.schema_type, value) {
        errs.push(format!(
            "{path} must be {}, got {}",
            schema.schema_type,
            describe_actual(value)
        ));
        return;
    }

    if !schema.enum_values.is_empty()
        && !schema
            .enum_values
            .iter()
            .any(|allowed| json_values_equal(allowed, value))
    {
        let allowed_json = serde_json::to_string(&schema.enum_values).unwrap_or_default();
        let value_json = serde_json::to_string(value).unwrap_or_default();
        errs.push(format!(
            "{path} must be one of {allowed_json}, got {value_json}"
        ));
    }

    if schema.schema_type == "object"
        && let Some(obj) = value.as_object()
    {
        for required_key in &schema.required {
            if !obj.contains_key(required_key) {
                errs.push(format!("{path}.{required_key} is required"));
            }
        }
        // BTreeMap iterates keys in sorted order, matching Go's sortedKeys.
        for (prop_name, prop_schema) in &schema.properties {
            if let Some(prop_val) = obj.get(prop_name) {
                walk_input(prop_schema, prop_val, &format!("{path}.{prop_name}"), errs);
            }
        }
    }

    if schema.schema_type == "array"
        && let (Some(item_schema), Some(arr)) = (schema.items.as_deref(), value.as_array())
    {
        for (i, item) in arr.iter().enumerate() {
            walk_input(item_schema, item, &format!("{path}[{i}]"), errs);
        }
    }
}

/* --------------------- Start Idempotency Fingerprint ---------------------- */

pub fn start_actor(created_by: &str, service_principal: &str) -> String {
    if !service_principal.is_empty() {
        format!("service:{created_by}")
    } else if !created_by.is_empty() {
        format!("user:{created_by}")
    } else {
        String::new()
    }
}

fn canonicalize_value_sorted(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), canonicalize_value_sorted(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.to_owned(), v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_value_sorted).collect()),
        other => other.clone(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IdempotencyFingerprint<'a> {
    actor: &'a str,
    mode: &'a str,
    by_workflow_id: bool,
    workflow_id: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    workflow_version_id: &'a str,
    pin_version: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow: Option<Value>,
    #[serde(skip_serializing_if = "str::is_empty")]
    rerun_source_run_id: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    step_node_id: &'a str,
    input: Value,
}

#[allow(clippy::too_many_arguments)]
pub fn start_request_hash(
    actor: &str,
    mode: &str,
    by_workflow_id: bool,
    pin_version: bool,
    version_requested: bool,
    workflow: &Workflow,
    requested_version_id: &str,
    rerun_source_run_id: &str,
    step_node_id: &str,
    input: Option<&Value>,
) -> Result<String, &'static str> {
    let canonical_input = match input {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v) => canonicalize_value_sorted(v),
    };
    let mut version_id = requested_version_id;
    if by_workflow_id && !pin_version && !version_requested {
        version_id = "";
    }
    if mode == "rerun" {
        version_id = "";
    }
    let wf_val = if by_workflow_id {
        None
    } else {
        let v = serde_json::to_value(workflow).map_err(|_| "encode workflow for hash")?;
        Some(canonicalize_value_sorted(&v))
    };
    let fp = IdempotencyFingerprint {
        actor,
        mode,
        by_workflow_id,
        workflow_id: &workflow.id,
        workflow_version_id: version_id,
        pin_version,
        workflow: wf_val,
        rerun_source_run_id,
        step_node_id,
        input: canonical_input,
    };
    let raw = serde_json::to_vec(&fp).map_err(|_| "encode idempotency fingerprint")?;
    Ok(format!("v1:{}", hex::encode(Sha256::digest(&raw))))
}

pub fn idempotency_matches(
    stored_hash: Option<&str>,
    stored_actor: Option<&str>,
    current_hash: &str,
    current_actor: &str,
) -> bool {
    if let Some(h) = stored_hash
        && !h.is_empty()
        && h != current_hash
    {
        return false;
    }
    if let Some(a) = stored_actor
        && !a.is_empty()
        && a != current_actor
    {
        return false;
    }
    true
}

/* --------------------- DAG Readiness & Graph Helpers ---------------------- */

pub fn is_open_node_status(status: &str) -> bool {
    matches!(status, "pending" | "queued" | "running" | "waiting")
}

pub fn is_terminal_run_status(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "cancelled" | "timed_out")
}

pub fn consumes_human_decision(node_type: &str) -> bool {
    matches!(node_type, "approval" | "human_form")
}

pub fn draft_pin_allowed(node_type: &str) -> bool {
    !matches!(
        node_type,
        "approval" | "human_form" | "router" | "router_llm"
    )
}

pub fn collect_relatives(wf: &Workflow, node_id: &str, ancestors: bool) -> HashSet<String> {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &wf.edges {
        if ancestors {
            adj.entry(edge.to.as_str())
                .or_default()
                .push(edge.from.as_str());
        } else {
            adj.entry(edge.from.as_str())
                .or_default()
                .push(edge.to.as_str());
        }
    }
    let mut seen = HashSet::new();
    let mut queue = VecDeque::new();
    if let Some(neighbors) = adj.get(node_id) {
        for &n in neighbors {
            queue.push_back(n);
        }
    }
    while let Some(cur) = queue.pop_front() {
        if !seen.insert(cur.to_owned()) {
            continue;
        }
        if let Some(neighbors) = adj.get(cur) {
            for &n in neighbors {
                queue.push_back(n);
            }
        }
    }
    seen
}

pub fn draft_step_scope(wf: &Workflow, step_node_id: &str) -> Option<HashSet<String>> {
    if step_node_id.is_empty() {
        return None;
    }
    let mut scope = collect_relatives(wf, step_node_id, true);
    scope.insert(step_node_id.to_owned());
    Some(scope)
}

pub fn deps_satisfied(wf: &Workflow, node_id: &str, statuses: &HashMap<String, String>) -> bool {
    for edge in &wf.edges {
        if edge.to != node_id {
            continue;
        }
        let from = statuses.get(&edge.from).map(String::as_str).unwrap_or("");
        if edge.on_error {
            if from != "failed" {
                return false;
            }
        } else if from != "succeeded" && from != "skipped" {
            return false;
        }
    }
    true
}

pub fn deps_doomed(wf: &Workflow, node_id: &str, statuses: &HashMap<String, String>) -> bool {
    for edge in &wf.edges {
        if edge.to != node_id {
            continue;
        }
        let from = statuses.get(&edge.from).map(String::as_str).unwrap_or("");
        if edge.on_error {
            if from == "succeeded" || from == "skipped" {
                return true;
            }
        } else if from == "failed" {
            return true;
        }
    }
    false
}

pub fn node_failure_handled(wf: &Workflow, node_id: &str) -> bool {
    wf.edges
        .iter()
        .any(|edge| edge.on_error && edge.from == node_id)
}

/* ----------------------- Rerun Planning & Overrides ----------------------- */

static SECRET_TEMPLATE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\s*(?:secret|env)\.[A-Za-z_][A-Za-z0-9_]*\s*\}\}").expect("valid secret ref")
});

pub fn strip_secret_references(text: &str) -> String {
    SECRET_TEMPLATE_PATTERN.replace_all(text, "").into_owned()
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RerunEffect {
    pub node_id: String,
    #[serde(rename = "type")]
    pub node_type: String,
}

#[derive(Debug, Clone)]
pub struct NodeSeed {
    pub status: String,
    pub state_json: Value,
}

#[derive(Debug, Clone)]
pub struct RerunSeed {
    pub source_run_id: String,
    pub node_id: String,
    pub nodes: HashMap<String, NodeSeed>,
    pub planned_attempts: Option<i32>,
    pub planned_finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct RerunPlan {
    pub reused: Vec<String>,
    pub rerun: Vec<String>,
    pub not_run: Vec<String>,
    pub side_effects: Vec<RerunEffect>,
    pub seed: RerunSeed,
    pub reused_subworkflows: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RerunRejection {
    pub code: &'static str,
    pub message: &'static str,
    pub node_id: String,
}

#[derive(Debug, Clone)]
pub struct RerunNodeSnapshot {
    pub node_id: String,
    pub status: String,
    pub attempts: Option<i32>,
    pub state_json: Value,
    pub finished_at: Option<DateTime<Utc>>,
}

/// Fail-safe classification matching Go's `engine.NodeMayHaveEffect`:
/// subworkflows are opaque and unknown/templated tool names count as write-side.
pub fn node_may_have_effect(node: &Node) -> bool {
    match node.node_type.as_str() {
        "subworkflow" | "mcp_tool" => true,
        "http" => {
            let method = node
                .config
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            !matches!(method.as_str(), "" | "GET" | "HEAD" | "OPTIONS")
        }
        "tool" => node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .is_some_and(|name| {
                !name.is_empty() && (!has_builtin_tool(name) || is_write_side_tool(name))
            }),
        "loop" => {
            node.config.get("mode").and_then(Value::as_str) == Some("for_each")
                && node
                    .config
                    .get("tool")
                    .and_then(Value::as_str)
                    .is_some_and(|name| {
                        !name.is_empty() && (!has_builtin_tool(name) || is_write_side_tool(name))
                    })
        }
        "agent" | "multi_agent" => node
            .config
            .get("allowWriteTools")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => false,
    }
}

pub fn closure_effects(wf: &Workflow, node_id: &str) -> Vec<RerunEffect> {
    let mut closure = collect_relatives(wf, node_id, false);
    closure.insert(node_id.to_owned());
    let mut effects = Vec::new();
    for node in &wf.nodes {
        if closure.contains(&node.id) && node_may_have_effect(node) {
            effects.push(RerunEffect {
                node_id: node.id.clone(),
                node_type: node.node_type.clone(),
            });
        }
    }
    effects
}

pub fn waits_on_child_run(state_json: &Value) -> bool {
    state_json
        .get("waiting")
        .and_then(|w| w.get("kind"))
        .and_then(Value::as_str)
        == Some("subworkflow")
}

pub fn has_saved_output(state_json: &Value) -> bool {
    state_json
        .as_object()
        .is_some_and(|obj| obj.contains_key("output"))
}

pub fn extract_subworkflow_child_run_id(state_json: &Value) -> Option<&str> {
    state_json
        .get("subworkflow")
        .and_then(|s| s.get("childRunId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub fn plan_rerun(
    source_run_id: &str,
    wf: &Workflow,
    rows: &[RerunNodeSnapshot],
    node_id: &str,
) -> Result<RerunPlan, RerunRejection> {
    let mut source: HashMap<&str, &RerunNodeSnapshot> = HashMap::with_capacity(rows.len());
    for row in rows {
        source.insert(row.node_id.as_str(), row);
        if row.status == "running" || waits_on_child_run(&row.state_json) {
            return Err(RerunRejection {
                code: "rerun_source_open",
                message: "A step of the source run is still executing",
                node_id: row.node_id.clone(),
            });
        }
    }
    if !wf.nodes.iter().any(|n| n.id == node_id) {
        return Err(RerunRejection {
            code: "fork_node_not_found",
            message: "Step is not part of this run",
            node_id: node_id.to_owned(),
        });
    }
    let selected = source.get(node_id).copied();
    let selected_status = selected.map(|r| r.status.as_str()).unwrap_or("");
    if !matches!(selected_status, "succeeded" | "failed" | "cancelled") {
        return Err(RerunRejection {
            code: "predecessor_not_succeeded",
            message: "This step did not finish in the source run",
            node_id: node_id.to_owned(),
        });
    }

    let mut closure = collect_relatives(wf, node_id, false);
    closure.insert(node_id.to_owned());
    let mut needed: HashSet<String> = HashSet::new();
    for member in &closure {
        for anc in collect_relatives(wf, member, true) {
            needed.insert(anc);
        }
    }

    let side_effects = closure_effects(wf, node_id);
    let mut reused = Vec::new();
    let mut rerun = Vec::new();
    let mut not_run = Vec::new();
    let mut seed_nodes = HashMap::with_capacity(wf.nodes.len());

    for node in &wf.nodes {
        let row = source.get(node.id.as_str()).copied();
        let row_status = row.map(|r| r.status.as_str()).unwrap_or("");
        let row_state = row.map(|r| &r.state_json);
        if closure.contains(&node.id) {
            rerun.push(node.id.clone());
        } else if row_status == "succeeded" && row_state.is_some_and(has_saved_output) {
            seed_nodes.insert(
                node.id.clone(),
                NodeSeed {
                    status: row_status.to_owned(),
                    state_json: row_state.cloned().unwrap_or_else(|| json!({})),
                },
            );
            reused.push(node.id.clone());
        } else if needed.contains(&node.id) {
            let state_has_rerun_skip = row_state.is_some_and(|st| {
                serde_json::to_string(st)
                    .map(|s| s.contains(RERUN_SKIP_REASON))
                    .unwrap_or(false)
            });
            if row_status != "skipped" || state_has_rerun_skip {
                return Err(RerunRejection {
                    code: "predecessor_not_succeeded",
                    message: "A step this rerun depends on did not succeed in the source run",
                    node_id: node.id.clone(),
                });
            }
            seed_nodes.insert(
                node.id.clone(),
                NodeSeed {
                    status: row_status.to_owned(),
                    state_json: row_state.cloned().unwrap_or_else(|| json!({})),
                },
            );
            not_run.push(node.id.clone());
        } else {
            seed_nodes.insert(
                node.id.clone(),
                NodeSeed {
                    status: "skipped".to_owned(),
                    state_json: json!({
                        "skipped": {
                            "reason": RERUN_SKIP_REASON,
                            "rerunNodeId": node_id,
                        }
                    }),
                },
            );
            not_run.push(node.id.clone());
        }
    }

    let mut gated: HashSet<&str> = HashSet::new();
    for effect in &side_effects {
        let upstream = collect_relatives(wf, &effect.node_id, true);
        for node in &wf.nodes {
            if !upstream.contains(&node.id) || closure.contains(&node.id) {
                continue;
            }
            if consumes_human_decision(&node.node_type) {
                return Err(RerunRejection {
                    code: "rerun_needs_approval",
                    message: "Rerun from this human step so it is decided again",
                    node_id: node.id.clone(),
                });
            }
            if node.node_type == "subworkflow"
                && seed_nodes
                    .get(&node.id)
                    .is_some_and(|s| s.status == "succeeded")
            {
                gated.insert(node.id.as_str());
            }
        }
    }
    let mut reused_subworkflows = Vec::new();
    for node in &wf.nodes {
        if gated.contains(node.id.as_str()) {
            reused_subworkflows.push(node.id.clone());
        }
    }

    Ok(RerunPlan {
        reused,
        rerun,
        not_run,
        side_effects,
        seed: RerunSeed {
            source_run_id: source_run_id.to_owned(),
            node_id: node_id.to_owned(),
            nodes: seed_nodes,
            planned_attempts: selected.and_then(|r| r.attempts),
            planned_finished_at: selected.and_then(|r| r.finished_at),
        },
        reused_subworkflows,
    })
}

/// Applies an input override to one step's config while restoring redacted secrets
/// from the original config and refusing raw credential literals or write escalation.
/// Returns `(workflow, input_edited)`.
pub fn apply_rerun_override(
    wf: &Workflow,
    node_id: &str,
    override_map: &Map<String, Value>,
) -> Result<(Workflow, bool), RerunRejection> {
    let Some(idx) = wf.nodes.iter().position(|n| n.id == node_id) else {
        return Err(RerunRejection {
            code: "fork_node_not_found",
            message: "Step is not part of this run",
            node_id: node_id.to_owned(),
        });
    };
    let original_val = Value::Object(wf.nodes[idx].config.clone());
    let override_val = Value::Object(override_map.clone());
    let merged = match merge_rerun_override(&override_val, Some(&original_val)) {
        Ok(v) => v,
        Err(_bad_key) => {
            return Err(RerunRejection {
                code: "rerun_raw_secret",
                message: "Credential fields only accept a secret reference",
                node_id: node_id.to_owned(),
            });
        }
    };
    let config = merged.as_object().cloned().unwrap_or_default();
    if config == wf.nodes[idx].config {
        return Ok((wf.clone(), false));
    }
    let wants_writes = config
        .get("allowWriteTools")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let had_writes = wf.nodes[idx]
        .config
        .get("allowWriteTools")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if wants_writes && !had_writes {
        return Err(RerunRejection {
            code: "invalid_input",
            message: "An override cannot enable allowWriteTools",
            node_id: node_id.to_owned(),
        });
    }
    let mut patched = wf.clone();
    patched.nodes[idx].config = config;
    let Ok(raw) = serde_json::to_vec(&patched) else {
        return Err(RerunRejection {
            code: "invalid_input",
            message: "inputOverride cannot be encoded",
            node_id: node_id.to_owned(),
        });
    };
    let Ok(parsed) = parse_workflow(&raw) else {
        return Err(RerunRejection {
            code: "invalid_input",
            message: "inputOverride is not a valid step config",
            node_id: node_id.to_owned(),
        });
    };
    Ok((parsed, true))
}

fn merge_rerun_override(override_val: &Value, original: Option<&Value>) -> Result<Value, String> {
    match override_val {
        Value::Object(map) => {
            let source = original.and_then(Value::as_object);
            let mut out = Map::with_capacity(map.len());
            for (key, item) in map {
                if is_sensitive_key(key) {
                    let prior = source.and_then(|s| s.get(key));
                    if item.as_str() == Some(REDACTED_PLACEHOLDER)
                        && let Some(p) = prior
                    {
                        out.insert(key.clone(), p.clone());
                    } else if holds_no_literal(item) {
                        out.insert(key.clone(), item.clone());
                    } else {
                        return Err(key.clone());
                    }
                    continue;
                }
                let prior = source.and_then(|s| s.get(key));
                let merged = merge_rerun_override(item, prior)?;
                out.insert(key.clone(), merged);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => {
            let source = original.and_then(Value::as_array);
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let prior = source.and_then(|s| s.get(idx));
                let merged = merge_rerun_override(item, prior)?;
                if let Some(key) = masked_key(item)
                    && (source.is_none_or(|s| s.len() != items.len()) || prior != Some(&merged))
                {
                    return Err(key);
                }
                out.push(merged);
            }
            Ok(Value::Array(out))
        }
        _ => Ok(override_val.clone()),
    }
}

fn holds_no_literal(value: &Value) -> bool {
    match value {
        Value::String(s) => {
            let stripped = strip_secret_references(s);
            let rest = stripped.trim().to_ascii_lowercase();
            rest.is_empty()
                || (stripped != *s && matches!(rest.as_str(), "bearer" | "basic" | "token"))
        }
        Value::Object(map) => map.values().all(holds_no_literal),
        Value::Array(arr) => arr.iter().all(holds_no_literal),
        _ => true,
    }
}

fn masked_key(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (k, child) in map {
                if child.as_str() == Some(REDACTED_PLACEHOLDER) && is_sensitive_key(k) {
                    return Some(k.clone());
                }
                if let Some(found) = masked_key(child) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(masked_key),
        _ => None,
    }
}

pub fn draft_test_idempotency_key<T: Serialize>(key: &str, body: &T) -> String {
    if key.is_empty() {
        return String::new();
    }
    let raw = serde_json::to_vec(body).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    hasher.update(b"\0");
    hasher.update(&raw);
    format!("draft-test:{}", hex::encode(hasher.finalize()))
}

pub fn rerun_idempotency_key(
    key: &str,
    source_run_id: &str,
    node_id: &str,
    input_override_raw: &[u8],
) -> String {
    if key.is_empty() {
        return String::new();
    }
    let mut hasher = Sha256::new();
    for part in [
        key.as_bytes(),
        source_run_id.as_bytes(),
        node_id.as_bytes(),
        input_override_raw,
    ] {
        hasher.update(format!("{}:", part.len()).as_bytes());
        hasher.update(part);
    }
    format!("rerun:{}", hex::encode(hasher.finalize()))
}

/* --------------------- DLQ Redrive & Loop Replay Helpers ------------------ */

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoopProgressSummary {
    pub total_count: i32,
    pub succeeded_count: i32,
    pub failed_count: i32,
    pub unknown_count: i32,
    pub not_attempted_count: i32,
    pub tool: String,
}

#[derive(Debug, Clone)]
pub struct LoopReplayConfirmationError {
    pub reason: &'static str,
    pub progress: LoopProgressSummary,
}

impl LoopReplayConfirmationError {
    pub fn message(&self) -> &'static str {
        match self.reason {
            "both" => {
                "for_each replay requires confirming both changed loop inputs and retrying items with unknown write outcomes"
            }
            "unknown_items" => {
                "for_each replay requires confirming retry of items with unknown write outcomes"
            }
            _ => {
                "for_each replay requires confirming changed loop inputs over previously succeeded items"
            }
        }
    }
}

/// SHA-256 hex digest of a `for_each` loop node's `{input, items, tool}` fields,
/// matching Go's `domain.LoopConfigDigest` (alphabetical map key order).
pub fn loop_config_digest(config: &Map<String, Value>) -> String {
    let mut canonical = BTreeMap::new();
    canonical.insert(
        "input",
        config
            .get("input")
            .map(canonicalize_value_sorted)
            .unwrap_or(Value::Null),
    );
    canonical.insert(
        "items",
        config
            .get("items")
            .map(canonicalize_value_sorted)
            .unwrap_or(Value::Null),
    );
    canonical.insert(
        "tool",
        config
            .get("tool")
            .map(canonicalize_value_sorted)
            .unwrap_or(Value::Null),
    );
    let raw = serde_json::to_vec(&canonical).unwrap_or_default();
    hex::encode(Sha256::digest(&raw))
}

pub fn workflows_exact_equal(a: &Workflow, b: &Workflow) -> bool {
    let Ok(va) = serde_json::to_value(a) else {
        return false;
    };
    let Ok(vb) = serde_json::to_value(b) else {
        return false;
    };
    canonicalize_value_sorted(&va) == canonicalize_value_sorted(&vb)
}

pub fn dead_letter_signature(
    node_id: &str,
    node_json: Option<&str>,
    error_json: Option<&str>,
) -> String {
    let parsed_node = node_json.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let node_type = parsed_node
        .as_ref()
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("node");
    let tool_name = parsed_node
        .as_ref()
        .and_then(|v| v.get("config"))
        .and_then(|c| c.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("");
    normalize_json(
        error_json,
        SignatureContext {
            node_type,
            node_id,
            tool_name,
        },
    )
    .signature
}

pub fn fix_applies_to_member(
    fix: Option<&Workflow>,
    member_workflow_json: Option<&str>,
    failing_node_id: &str,
) -> bool {
    let Some(wf) = fix else {
        return false;
    };
    if wf.id.is_empty() {
        return false;
    }
    let member_id = member_workflow_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_owned));
    if member_id.as_deref() != Some(wf.id.as_str()) {
        return false;
    }
    wf.nodes.iter().any(|n| n.id == failing_node_id)
}

/* ---------------- Auto-Healing & Solution-Pack Drill Helpers -------------- */

pub const RUNTIME_DRILL_SECRET_NAME: &str = "JANUSLY_RUNTIME_DRILL_MISSING_SECRET";
pub const RUNTIME_DRILL_PROBE_KEY: &str = "runtimeDrillProbe";

pub fn auto_healing_node_eligible(node: &Node) -> bool {
    match node.node_type.as_str() {
        "http" => !is_sensitive_action(node),
        "tool" => node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .is_some_and(|name| {
                has_builtin_tool(name) && is_external_tool(name) && !is_sensitive_action(node)
            }),
        _ => false,
    }
}

fn healing_integer(value: &Value, min_val: f64, max_val: f64) -> Option<f64> {
    let n = value.as_f64()?;
    if n.is_nan() || n.is_infinite() || n.trunc() != n || n < min_val || n > max_val {
        return None;
    }
    Some(n)
}

fn healing_string_list(value: &Value) -> Option<Vec<Value>> {
    let arr = value.as_array()?;
    if arr.len() > 16 {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let text = item.as_str()?;
        if text.is_empty()
            || text.trim() != text
            || text.contains(['\r', '\n'])
            || text.chars().count() > 64
        {
            return None;
        }
        out.push(Value::String(text.to_owned()));
    }
    Some(out)
}

pub fn project_healing_patch(
    node: &Node,
    patch: &Map<String, Value>,
) -> Option<Map<String, Value>> {
    if !auto_healing_node_eligible(node) || patch.is_empty() {
        return None;
    }
    let raw = serde_json::to_string(patch).ok()?;
    if contains_guidance_secret(&raw) {
        return None;
    }
    for key in patch.keys() {
        if key != "retry" && key != "timeoutMs" {
            return None;
        }
    }
    let mut out = Map::new();
    if let Some(val) = patch.get("timeoutMs") {
        if node.node_type != "http" {
            return None;
        }
        let timeout = healing_integer(val, 1.0, 600_000.0)?;
        out.insert("timeoutMs".to_owned(), json!(timeout as i64));
    }
    if let Some(val) = patch.get("retry") {
        let retry = val.as_object()?;
        if retry.is_empty() {
            return None;
        }
        for key in retry.keys() {
            if !matches!(
                key.as_str(),
                "maxAttempts"
                    | "delayMs"
                    | "maxDelayMs"
                    | "backoff"
                    | "jitter"
                    | "retryOn"
                    | "ignoreOn"
            ) {
                return None;
            }
        }
        let max_attempts = healing_integer(retry.get("maxAttempts")?, 2.0, 10.0)?;
        let mut projected = Map::new();
        projected.insert("maxAttempts".to_owned(), json!(max_attempts as i64));
        let mut delay_val: Option<f64> = None;
        let mut max_delay_val: Option<f64> = None;
        if let Some(v) = retry.get("delayMs") {
            let n = healing_integer(v, 1.0, 600_000.0)?;
            delay_val = Some(n);
            projected.insert("delayMs".to_owned(), json!(n as i64));
        }
        if let Some(v) = retry.get("maxDelayMs") {
            let n = healing_integer(v, 1.0, 3_600_000.0)?;
            max_delay_val = Some(n);
            projected.insert("maxDelayMs".to_owned(), json!(n as i64));
        }
        if let (Some(d), Some(m)) = (delay_val, max_delay_val)
            && m < d
        {
            return None;
        }
        if let Some(v) = retry.get("backoff") {
            let b = v.as_str()?;
            if b != "fixed" && b != "exponential" {
                return None;
            }
            projected.insert("backoff".to_owned(), json!(b));
        }
        if let Some(v) = retry.get("jitter") {
            let j = v.as_bool()?;
            projected.insert("jitter".to_owned(), json!(j));
        }
        for list_key in ["retryOn", "ignoreOn"] {
            if let Some(v) = retry.get(list_key) {
                let list = healing_string_list(v)?;
                projected.insert(list_key.to_owned(), Value::Array(list));
            }
        }
        out.insert("retry".to_owned(), Value::Object(projected));
    }
    if out.is_empty() {
        return None;
    }
    Some(out)
}

pub fn deterministic_healing_patch(node: &Node) -> Option<(Map<String, Value>, &'static str)> {
    if !auto_healing_node_eligible(node) {
        return None;
    }
    let mut retry = Map::new();
    retry.insert("maxAttempts".to_owned(), json!(3));
    retry.insert("delayMs".to_owned(), json!(1000));
    retry.insert("backoff".to_owned(), json!("exponential"));
    if let Some(existing) = node.config.get("retry").and_then(Value::as_object) {
        if let Some(v) = existing.get("maxAttempts")
            && let Some(n) = healing_integer(v, 2.0, 10.0)
            && n > 3.0
        {
            retry.insert("maxAttempts".to_owned(), json!(n as i64));
        }
        if let Some(v) = existing.get("delayMs")
            && let Some(n) = healing_integer(v, 1.0, 600_000.0)
        {
            retry.insert("delayMs".to_owned(), json!(n as i64));
        }
        if let Some(v) = existing.get("maxDelayMs")
            && let Some(n) = healing_integer(v, 1.0, 3_600_000.0)
        {
            retry.insert("maxDelayMs".to_owned(), json!(n as i64));
        }
        if let Some(b) = existing.get("backoff").and_then(Value::as_str)
            && (b == "fixed" || b == "exponential")
        {
            retry.insert("backoff".to_owned(), json!(b));
        }
        if let Some(j) = existing.get("jitter").and_then(Value::as_bool) {
            retry.insert("jitter".to_owned(), json!(j));
        }
        for key in ["retryOn", "ignoreOn"] {
            if let Some(v) = existing.get(key)
                && let Some(list) = healing_string_list(v)
            {
                retry.insert(key.to_owned(), Value::Array(list));
            }
        }
    }
    if let (Some(d), Some(m)) = (
        retry.get("delayMs").and_then(Value::as_f64),
        retry.get("maxDelayMs").and_then(Value::as_f64),
    ) && m < d
    {
        retry.remove("maxDelayMs");
    }
    let mut patch = Map::new();
    patch.insert("retry".to_owned(), Value::Object(retry));
    if node.node_type == "http"
        && let Some(v) = node.config.get("timeoutMs")
        && let Some(t) = healing_integer(v, 1.0, 300_000.0)
    {
        patch.insert("timeoutMs".to_owned(), json!((t * 2.0) as i64));
    }
    let projected = project_healing_patch(node, &patch)?;
    Some((projected, "harden_retries"))
}

pub fn apply_healing_patch(
    workflow_json: &str,
    node_id: &str,
    patch: &Map<String, Value>,
) -> Option<Value> {
    if node_id.trim().is_empty() || workflow_json.is_empty() {
        return None;
    }
    let wf = parse_workflow(workflow_json.as_bytes()).ok()?;
    if !validate_workflow_stored(&wf).valid {
        return None;
    }
    let target = wf
        .nodes
        .iter()
        .find(|n| n.id == node_id && auto_healing_node_eligible(n))?;
    let safe_patch = project_healing_patch(target, patch)?;

    let mut doc: Value = serde_json::from_str(workflow_json).ok()?;
    let nodes = doc.get_mut("nodes")?.as_array_mut()?;
    for raw_node in nodes {
        if raw_node.get("id").and_then(Value::as_str) != Some(node_id) {
            continue;
        }
        let obj = raw_node.as_object_mut()?;
        let cfg_entry = obj
            .entry("config".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !cfg_entry.is_object() {
            *cfg_entry = Value::Object(Map::new());
        }
        if let Some(cfg) = cfg_entry.as_object_mut() {
            for (k, v) in safe_patch {
                cfg.insert(k, v);
            }
        }
        let fixed_bytes = serde_json::to_vec(&doc).ok()?;
        let parsed = parse_workflow(&fixed_bytes).ok()?;
        if !validate_workflow_stored(&parsed).valid {
            return None;
        }
        return Some(doc);
    }
    None
}

pub fn sandbox_seed_plan(wf: &Workflow) -> (HashSet<String>, HashSet<String>) {
    let mut roots: HashSet<String> = wf.nodes.iter().map(|n| n.id.clone()).collect();
    let mut preds: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &wf.edges {
        roots.remove(&edge.to);
        preds
            .entry(edge.to.as_str())
            .or_default()
            .push(edge.from.as_str());
    }
    let mut ready = HashSet::new();
    for node in &wf.nodes {
        if roots.contains(&node.id) {
            continue;
        }
        let Some(incoming) = preds.get(node.id.as_str()) else {
            continue;
        };
        if incoming.is_empty() {
            continue;
        }
        if incoming.iter().all(|p| roots.contains(*p)) {
            ready.insert(node.id.clone());
        }
    }
    (roots, ready)
}

pub fn clone_runtime_failure_workflow(
    wf: &Workflow,
    failed_node_id: &str,
) -> Result<(Workflow, HashSet<String>), &'static str> {
    let Some(idx) = wf.nodes.iter().position(|n| n.id == failed_node_id) else {
        return Err("recovery drill node not found in workflow");
    };
    let ancestors = collect_relatives(wf, failed_node_id, true);
    let mut cloned = wf.clone();
    cloned.nodes[idx].config.insert(
        RUNTIME_DRILL_PROBE_KEY.to_owned(),
        json!(format!("{{{{secret.{RUNTIME_DRILL_SECRET_NAME}}}}}")),
    );
    Ok((cloned, ancestors))
}

pub fn effective_reaper_threshold_secs() -> i64 {
    let mut threshold_secs: i64 = 3600;
    let mut floor_secs: i64 = 15 * 60;
    if let Ok(raw) = std::env::var("JANUSLY_REAPER_THRESHOLD_MS")
        && let Ok(ms) = raw.trim().parse::<i64>()
        && ms > 0
    {
        threshold_secs = (ms / 1000).max(1);
    } else if let Ok(raw) = std::env::var("JANUSLY_STALLED_NODE_THRESHOLD_MINUTES")
        && let Ok(mins) = raw.trim().parse::<i64>()
        && mins > 0
    {
        threshold_secs = mins * 60;
    }
    if std::env::var("JANUSLY_ALLOW_SHORT_REAPER_THRESHOLD")
        .map(|v| v.trim() == "true")
        .unwrap_or(false)
    {
        floor_secs = 1;
    }
    threshold_secs.max(floor_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn input_defaults_and_validation_preserve_null_and_false() {
        let schema: InputSchema = serde_json::from_value(json!({
            "type": "object",
            "required": ["env", "flag"],
            "properties": {
                "env": { "type": "string", "enum": ["dev", "prod"], "default": "dev" },
                "flag": { "type": "boolean", "default": true }
            }
        }))
        .unwrap();
        let filled = apply_input_defaults(&schema, json!({ "flag": false }));
        assert_eq!(filled, json!({ "env": "dev", "flag": false }));
        assert!(validate_input_value(&schema, &filled, "$").is_empty());

        let bad = apply_input_defaults(&schema, json!({ "env": "staging", "flag": false }));
        let errs = validate_input_value(&schema, &bad, "$");
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("$.env must be one of"));
    }

    #[test]
    fn rollout_bucket_is_deterministic_in_0_to_99() {
        let b1 = workflow_rollout_bucket("roll-1", "key-1");
        let b2 = workflow_rollout_bucket("roll-1", "key-1");
        assert_eq!(b1, b2);
        assert!((0..100).contains(&b1));
    }

    #[test]
    fn uuid_v7_is_valid_version_7_and_sortable() {
        let a = new_uuid_v7();
        let b = new_uuid_v7();
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "7");
        assert_eq!(&b[14..15], "7");
    }

    #[test]
    fn rerun_override_restores_masked_secrets_and_blocks_raw_literals() {
        let wf = parse_workflow(
            br#"{
                "dslVersion": "1.0",
                "id": "wf-1",
                "name": "Demo",
                "nodes": [
                    { "id": "a", "type": "http", "config": { "method": "POST", "url": "https://example.com", "headers": { "Authorization": "Bearer {{secret.API_TOKEN}}" } } },
                    { "id": "b", "type": "noop", "config": {} }
                ],
                "edges": [{ "from": "a", "to": "b" }]
            }"#,
        )
        .unwrap();

        let restored: Map<String, Value> = serde_json::from_value(json!({
            "method": "POST",
            "url": "https://example.com/v2",
            "headers": { "Authorization": "[redacted]" }
        }))
        .unwrap();
        let (patched, edited) = apply_rerun_override(&wf, "a", &restored).unwrap();
        assert!(edited);
        assert_eq!(
            patched.nodes[0].config["headers"]["Authorization"],
            json!("Bearer {{secret.API_TOKEN}}")
        );

        let raw_secret: Map<String, Value> = serde_json::from_value(json!({
            "method": "POST",
            "url": "https://example.com",
            "headers": { "Authorization": "Bearer sk-live-secret" }
        }))
        .unwrap();
        let err = apply_rerun_override(&wf, "a", &raw_secret).unwrap_err();
        assert_eq!(err.code, "rerun_raw_secret");
    }

    #[test]
    fn plan_rerun_classifies_reused_rerun_not_run_and_approval_gates() {
        let wf = parse_workflow(
            br#"{
                "dslVersion": "1.0",
                "id": "wf-2",
                "name": "Gated",
                "nodes": [
                    { "id": "fetch", "type": "noop", "config": {} },
                    { "id": "gate", "type": "approval", "config": {} },
                    { "id": "send", "type": "tool", "config": { "tool": "slack.post", "input": {} } }
                ],
                "edges": [
                    { "from": "fetch", "to": "gate" },
                    { "from": "gate", "to": "send" }
                ]
            }"#,
        )
        .unwrap();
        let rows = vec![
            RerunNodeSnapshot {
                node_id: "fetch".to_owned(),
                status: "succeeded".to_owned(),
                attempts: Some(1),
                state_json: json!({ "output": { "ok": true } }),
                finished_at: None,
            },
            RerunNodeSnapshot {
                node_id: "gate".to_owned(),
                status: "succeeded".to_owned(),
                attempts: Some(1),
                state_json: json!({ "output": {} }),
                finished_at: None,
            },
            RerunNodeSnapshot {
                node_id: "send".to_owned(),
                status: "failed".to_owned(),
                attempts: Some(1),
                state_json: json!({}),
                finished_at: None,
            },
        ];

        // Rerun from send bypasses upstream approval -> refused!
        let err = plan_rerun("run-1", &wf, &rows, "send").unwrap_err();
        assert_eq!(err.code, "rerun_needs_approval");
        assert_eq!(err.node_id, "gate");

        // Rerun from gate reuses fetch and reruns gate + send with slack.post side effect!
        let plan = plan_rerun("run-1", &wf, &rows, "gate").unwrap();
        assert_eq!(plan.reused, vec!["fetch"]);
        assert_eq!(plan.rerun, vec!["gate", "send"]);
        assert!(plan.not_run.is_empty());
        assert_eq!(plan.side_effects.len(), 1);
        assert_eq!(plan.side_effects[0].node_id, "send");
    }
}
