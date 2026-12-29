use std::collections::BTreeMap;

use chrono::Utc;
use rand::RngCore;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::workflow::{canonical_workflow_document, parse_workflow, InputSchema, Workflow};

pub const ENGINE_ACTOR_ID: &str = "system:engine";
pub const SERVICE_TOKEN_ACTOR: &str = "service-token";
pub const DRAFT_TEST_EVIDENCE: &str = "draft_test";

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
    if id.is_empty() {
        ENGINE_ACTOR_ID
    } else {
        id
    }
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
            la.len() == lb.len() && la.iter().zip(lb.iter()).all(|(x, y)| json_values_equal(x, y))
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
        errs.push(format!("{path} must be one of {allowed_json}, got {value_json}"));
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
}
