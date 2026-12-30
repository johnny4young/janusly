use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::agentclient::Capability;
use crate::cron;
use crate::orgcatalog::is_sensitive_key;
use crate::orgconfig::json_number;
use crate::rbac::is_permission;
use crate::tools::{has_builtin_tool, is_external_tool, is_write_side_tool};

pub const DSL_VERSION: &str = "1.0";
pub const CODE_INVALID_CONTRACT: &str = "invalid_contract";
pub const INPUT_SCHEMA_NODE_MAX: usize = 512;
pub const RESULT_POLICY_REQUIRE_OK: &str = "require_ok";
pub const RESULT_POLICY_ENVELOPE: &str = "envelope";

pub const RECOVERY_AUTONOMY_MIN: i64 = 0;
pub const RECOVERY_AUTONOMY_MAX: i64 = 4;
pub const RECOVERY_CIRCUIT_BREAKER_MIN: i64 = 2;
pub const RECOVERY_CIRCUIT_BREAKER_MAX: i64 = 100;

/* ----------------------------- Domain AST --------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DomainIssue {
    pub code: String,
    pub message: String,
    #[serde(rename = "nodeId", skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(rename = "edgeId", skip_serializing_if = "Option::is_none")]
    pub edge_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub config: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub condition: String,
    #[serde(rename = "onError", default, skip_serializing_if = "is_false")]
    pub on_error: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowJsonMetadata {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowPosition {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowUi {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub positions: BTreeMap<String, WorkflowPosition>,
}

fn deserialize_explicit_some<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputSchema {
    #[serde(rename = "type")]
    pub schema_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, InputSchema>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<InputSchema>>,
    #[serde(rename = "enum", default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_explicit_some"
    )]
    pub default: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEffect {
    pub node_id: String,
    pub kind: String,
    pub idempotency: String,
    pub receipt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryTechnicalFailure {
    #[serde(default)]
    pub terminal_node_failure: bool,
    #[serde(default)]
    pub stalled_node: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub autonomy: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySemanticDetector {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub source_node_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pass_when: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<InputSchema>,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_level: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySemanticFixture {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub source_node_id: String,
    #[serde(default)]
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Map<String, Value>>,
    #[serde(default)]
    pub expected: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySemanticFailure {
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detectors: Vec<RecoverySemanticDetector>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evaluation_fixtures: Vec<RecoverySemanticFixture>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryNarrowAutonomy {
    #[serde(default)]
    pub allowed_repair_classes: Vec<String>,
    #[serde(default)]
    pub minimum_prior_verified_recoveries: i64,
    #[serde(default)]
    pub max_affected_executions: i64,
    #[serde(default)]
    pub rollback_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryFailureSection {
    #[serde(default)]
    pub technical: RecoveryTechnicalFailure,
    #[serde(default)]
    pub semantic: RecoverySemanticFailure,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecoveryEvidenceSection {
    #[serde(default)]
    pub required: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecoveryRepairsSection {
    #[serde(default)]
    pub allowed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryValidationSection {
    #[serde(default)]
    pub minimum_evidence_level: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryApprovalSection {
    #[serde(default)]
    pub production_mutation: String,
    #[serde(default)]
    pub permission: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecoveryVerificationSection {
    #[serde(default)]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryRecurrenceSection {
    #[serde(default)]
    pub window_days: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryContract {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub failure: RecoveryFailureSection,
    #[serde(default)]
    pub evidence: RecoveryEvidenceSection,
    #[serde(default)]
    pub effects: Vec<RecoveryEffect>,
    #[serde(default)]
    pub repairs: RecoveryRepairsSection,
    #[serde(default)]
    pub validation: RecoveryValidationSection,
    #[serde(default)]
    pub approval: RecoveryApprovalSection,
    #[serde(default)]
    pub autonomy_level: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrow_autonomy: Option<RecoveryNarrowAutonomy>,
    #[serde(default)]
    pub verification: RecoveryVerificationSection,
    #[serde(default)]
    pub recurrence: RecoveryRecurrenceSection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRecovery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_breaker: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<RecoveryContract>,
}

fn is_none_or_empty_outputs(v: &Option<BTreeMap<String, String>>) -> bool {
    v.as_ref().is_none_or(BTreeMap::is_empty)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    pub dsl_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub metadata: WorkflowJsonMetadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<InputSchema>,
    #[serde(skip_serializing_if = "is_none_or_empty_outputs")]
    pub outputs: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub template_policy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<WorkflowRecovery>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<WorkflowUi>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

/* ----------------------------- domain.Parse ------------------------------- */

struct FieldProblem {
    path: String,
    message: String,
}

pub fn parse_workflow(raw: &[u8]) -> Result<Workflow, Vec<DomainIssue>> {
    let value: Value = match serde_json::from_slice(raw) {
        Ok(v) => v,
        Err(err) => {
            return Err(vec![DomainIssue {
                code: CODE_INVALID_CONTRACT.to_owned(),
                message: format!("workflow: {err}"),
                node_id: None,
                edge_id: None,
            }]);
        }
    };
    let Some(doc) = value.as_object() else {
        return Err(vec![DomainIssue {
            code: CODE_INVALID_CONTRACT.to_owned(),
            message: "workflow: expected an object".to_owned(),
            node_id: None,
            edge_id: None,
        }]);
    };

    let mut issues: Vec<DomainIssue> = Vec::new();
    let mut contract = |path: &str, message: &str| {
        issues.push(DomainIssue {
            code: CODE_INVALID_CONTRACT.to_owned(),
            message: format!("{path}: {message}"),
            node_id: None,
            edge_id: None,
        });
    };

    for field in [
        "dslVersion",
        "id",
        "name",
        "metadata",
        "inputs",
        "outputs",
        "templatePolicy",
        "recovery",
        "ui",
    ] {
        if let Some(v) = doc.get(field)
            && v.is_null()
        {
            contract(field, "expected a non-null value");
        }
    }

    let mut metadata = WorkflowJsonMetadata {
        description: String::new(),
        tags: Vec::new(),
    };
    if let Some(meta_val) = doc.get("metadata")
        && !meta_val.is_null()
    {
        match parse_workflow_metadata(meta_val) {
            Ok(m) => metadata = m,
            Err(problems) => {
                for p in problems {
                    contract(&format!("metadata{}", p.path), &p.message);
                }
            }
        }
    }

    let mut inputs: Option<InputSchema> = None;
    if let Some(inputs_val) = doc.get("inputs")
        && !inputs_val.is_null()
    {
        if !valid_input_schema_wire(inputs_val) {
            contract(
                "inputs",
                &format!(
                    "expected a supported recursive schema with at most {INPUT_SCHEMA_NODE_MAX} nodes"
                ),
            );
        } else {
            match serde_json::from_value::<InputSchema>(inputs_val.clone()) {
                Ok(parsed) if valid_input_schema_shape(&parsed) => inputs = Some(parsed),
                _ => contract(
                    "inputs",
                    &format!(
                        "expected a supported recursive schema with at most {INPUT_SCHEMA_NODE_MAX} nodes"
                    ),
                ),
            }
        }
    }

    let mut outputs: Option<BTreeMap<String, String>> = None;
    if let Some(out_val) = doc.get("outputs")
        && !out_val.is_null()
    {
        match parse_workflow_outputs(out_val) {
            Some(map) => outputs = Some(map),
            None => contract("outputs", "expected an object of string templates"),
        }
    }

    if let Some(ver_val) = doc.get("dslVersion")
        && !ver_val.is_null()
    {
        match ver_val.as_str() {
            Some(s) if s.trim() == DSL_VERSION => {}
            _ => contract("dslVersion", &format!("expected \"{DSL_VERSION}\"")),
        }
    }

    let mut id = String::new();
    if let Some(id_val) = doc.get("id")
        && !id_val.is_null()
    {
        match id_val.as_str() {
            Some(s) if !s.trim().is_empty() => id = s.trim().to_owned(),
            _ => contract("id", "expected a non-empty string"),
        }
    }

    let mut name = String::new();
    if let Some(name_val) = doc.get("name")
        && !name_val.is_null()
    {
        match name_val.as_str() {
            Some(s) if !s.trim().is_empty() => name = s.trim().to_owned(),
            _ => contract("name", "expected a non-empty string"),
        }
    }

    let mut template_policy = String::new();
    if let Some(tp_val) = doc.get("templatePolicy")
        && !tp_val.is_null()
    {
        match tp_val.as_str() {
            Some(s) if s == "lenient" || s == "strict" => template_policy = s.to_owned(),
            _ => contract("templatePolicy", r#"expected "lenient" or "strict""#),
        }
    }

    let mut recovery: Option<WorkflowRecovery> = None;
    if let Some(rec_val) = doc.get("recovery")
        && !rec_val.is_null()
    {
        for p in validate_workflow_recovery_wire(rec_val) {
            contract(&format!("recovery{}", p.path), &p.message);
        }
        match serde_json::from_value::<WorkflowRecovery>(rec_val.clone()) {
            Ok(mut parsed) => {
                if let Some(ref mut c) = parsed.contract {
                    normalize_recovery_contract(c);
                    for p in validate_recovery_contract(c) {
                        contract("recovery.contract", &p);
                    }
                }
                if let Some(ref cb) = parsed.circuit_breaker
                    && !cb.is_null()
                    && let Err(problem) = parse_circuit_breaker_threshold(cb)
                {
                    contract("recovery", &problem);
                }
                recovery = Some(parsed);
            }
            Err(err) => {
                contract("recovery", &err.to_string());
            }
        }
    }

    let nodes = parse_nodes(doc.get("nodes"), &mut contract);
    let edges = parse_edges(doc.get("edges"), &mut contract);

    let mut ui: Option<WorkflowUi> = None;
    if let Some(ui_val) = doc.get("ui")
        && !ui_val.is_null()
    {
        let node_ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        match parse_workflow_ui(ui_val, &node_ids) {
            Ok(parsed) => ui = Some(parsed),
            Err(problems) => {
                for p in problems {
                    contract(&format!("ui{}", p.path), &p.message);
                }
            }
        }
    }

    if !issues.is_empty() {
        return Err(issues);
    }

    Ok(Workflow {
        dsl_version: DSL_VERSION.to_owned(),
        id,
        name,
        metadata,
        inputs,
        outputs,
        template_policy,
        recovery,
        ui,
        nodes,
        edges,
    })
}

fn parse_nodes<F: FnMut(&str, &str)>(raw: Option<&Value>, contract: &mut F) -> Vec<Node> {
    let Some(val) = raw else {
        contract("nodes", "Invalid input: expected array, received undefined");
        return Vec::new();
    };
    let Some(arr) = val.as_array() else {
        contract("nodes", "expected an array");
        return Vec::new();
    };
    let mut nodes = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let path = format!("nodes.{i}");
        let Some(obj) = item.as_object() else {
            contract(&path, "expected an object");
            continue;
        };
        for field in ["label", "config"] {
            if let Some(v) = obj.get(field)
                && v.is_null()
            {
                contract(&format!("{path}.{field}"), "expected a non-null value");
            }
        }
        let config = match obj.get("config") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => {
                contract(&format!("{path}.config"), "expected an object");
                Map::new()
            }
        };
        let id = match obj.get("id").and_then(Value::as_str).map(str::trim) {
            Some(s) if !s.is_empty() => s.to_owned(),
            _ => {
                contract(&format!("{path}.id"), "Node id is required");
                String::new()
            }
        };
        let node_type = match obj.get("type").and_then(Value::as_str).map(str::trim) {
            Some(s) if !s.is_empty() => s.to_owned(),
            _ => {
                contract(&format!("{path}.type"), "Node type is required");
                String::new()
            }
        };
        let mut label = String::new();
        if let Some(lv) = obj.get("label")
            && !lv.is_null()
        {
            match lv.as_str().map(str::trim) {
                Some(s) if !s.is_empty() && s.len() <= 80 => label = s.to_owned(),
                _ => contract(&format!("{path}.label"), "expected 1..80 characters"),
            }
        }
        nodes.push(Node {
            id,
            node_type,
            label,
            config,
        });
    }
    nodes
}

fn parse_edges<F: FnMut(&str, &str)>(raw: Option<&Value>, contract: &mut F) -> Vec<Edge> {
    let Some(val) = raw else {
        contract("edges", "Invalid input: expected array, received undefined");
        return Vec::new();
    };
    let Some(arr) = val.as_array() else {
        contract("edges", "expected an array");
        return Vec::new();
    };
    let mut edges = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let path = format!("edges.{i}");
        let Some(obj) = item.as_object() else {
            contract(&path, "expected an object");
            continue;
        };
        for field in ["id", "condition", "onError"] {
            if let Some(v) = obj.get(field)
                && v.is_null()
            {
                contract(&format!("{path}.{field}"), "expected a non-null value");
            }
        }
        let mut id = String::new();
        if let Some(v) = obj.get("id")
            && !v.is_null()
        {
            match v.as_str().map(str::trim) {
                Some(s) if !s.is_empty() => id = s.to_owned(),
                _ => contract(&format!("{path}.id"), "expected a non-empty string"),
            }
        }
        let from = match obj.get("from").and_then(Value::as_str).map(str::trim) {
            Some(s) if !s.is_empty() => s.to_owned(),
            _ => {
                contract(&format!("{path}.from"), "Edge source is required");
                String::new()
            }
        };
        let to = match obj.get("to").and_then(Value::as_str).map(str::trim) {
            Some(s) if !s.is_empty() => s.to_owned(),
            _ => {
                contract(&format!("{path}.to"), "Edge target is required");
                String::new()
            }
        };
        let mut condition = String::new();
        if let Some(v) = obj.get("condition")
            && !v.is_null()
        {
            match v.as_str().map(str::trim) {
                Some(s) if !s.is_empty() => condition = s.to_owned(),
                _ => contract(&format!("{path}.condition"), "expected a non-empty string"),
            }
        }
        let mut on_error = false;
        if let Some(v) = obj.get("onError")
            && !v.is_null()
        {
            match v.as_bool() {
                Some(b) => on_error = b,
                None => contract(&format!("{path}.onError"), "expected a boolean"),
            }
        }
        edges.push(Edge {
            id,
            from,
            to,
            condition,
            on_error,
        });
    }
    edges
}

fn parse_workflow_metadata(val: &Value) -> Result<WorkflowJsonMetadata, Vec<FieldProblem>> {
    let Some(obj) = val.as_object() else {
        return Err(vec![FieldProblem {
            path: String::new(),
            message: "expected an object".to_owned(),
        }]);
    };
    let mut metadata = WorkflowJsonMetadata {
        description: String::new(),
        tags: Vec::new(),
    };
    let mut problems = Vec::new();
    if let Some(desc) = obj.get("description") {
        match desc.as_str() {
            Some(s) => metadata.description = s.trim().to_owned(),
            None => problems.push(FieldProblem {
                path: ".description".to_owned(),
                message: "expected a string".to_owned(),
            }),
        }
    }
    if let Some(tags) = obj.get("tags") {
        match tags.as_array() {
            Some(arr) => {
                let mut ok_strings = true;
                let mut parsed = Vec::with_capacity(arr.len());
                for item in arr {
                    match item.as_str() {
                        Some(s) => parsed.push(s.trim().to_owned()),
                        None => {
                            ok_strings = false;
                            break;
                        }
                    }
                }
                if !ok_strings {
                    problems.push(FieldProblem {
                        path: ".tags".to_owned(),
                        message: "expected an array of strings".to_owned(),
                    });
                } else {
                    for (idx, tag) in parsed.iter().enumerate() {
                        if tag.is_empty() {
                            problems.push(FieldProblem {
                                path: format!(".tags.{idx}"),
                                message: "expected a non-empty string".to_owned(),
                            });
                        }
                    }
                    metadata.tags = parsed;
                }
            }
            None => problems.push(FieldProblem {
                path: ".tags".to_owned(),
                message: "expected an array of strings".to_owned(),
            }),
        }
    }
    if problems.is_empty() {
        Ok(metadata)
    } else {
        Err(problems)
    }
}

fn parse_workflow_outputs(val: &Value) -> Option<BTreeMap<String, String>> {
    let obj = val.as_object()?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let s = v.as_str()?;
        out.insert(k.clone(), s.to_owned());
    }
    Some(out)
}

fn parse_workflow_ui(
    val: &Value,
    node_ids: &HashSet<&str>,
) -> Result<WorkflowUi, Vec<FieldProblem>> {
    let Some(obj) = val.as_object() else {
        return Err(vec![FieldProblem {
            path: String::new(),
            message: "expected an object".to_owned(),
        }]);
    };
    let Some(pos_val) = obj.get("positions") else {
        return Ok(WorkflowUi {
            positions: BTreeMap::new(),
        });
    };
    let Some(pos_obj) = pos_val.as_object() else {
        return Err(vec![FieldProblem {
            path: ".positions".to_owned(),
            message: "expected an object".to_owned(),
        }]);
    };
    let mut positions = BTreeMap::new();
    let mut problems = Vec::new();
    let mut raw_ids: Vec<&String> = pos_obj.keys().collect();
    raw_ids.sort();
    for raw_id in raw_ids {
        let id = raw_id.trim();
        let path = format!(".positions.{raw_id}");
        if id.is_empty() {
            problems.push(FieldProblem {
                path,
                message: "expected a non-empty node id".to_owned(),
            });
            continue;
        }
        if positions.contains_key(id) {
            problems.push(FieldProblem {
                path,
                message: "duplicate node id after trimming".to_owned(),
            });
            continue;
        }
        if !node_ids.contains(id) {
            problems.push(FieldProblem {
                path,
                message: "position must reference an existing node".to_owned(),
            });
            continue;
        }
        let Some(coord) = pos_obj.get(raw_id).and_then(Value::as_object) else {
            problems.push(FieldProblem {
                path,
                message: "expected an object".to_owned(),
            });
            continue;
        };
        let mut valid = true;
        let x = match coord.get("x").and_then(Value::as_f64) {
            Some(v) if v.is_finite() => v,
            _ => {
                problems.push(FieldProblem {
                    path: format!("{path}.x"),
                    message: "expected a finite number".to_owned(),
                });
                valid = false;
                0.0
            }
        };
        let y = match coord.get("y").and_then(Value::as_f64) {
            Some(v) if v.is_finite() => v,
            _ => {
                problems.push(FieldProblem {
                    path: format!("{path}.y"),
                    message: "expected a finite number".to_owned(),
                });
                valid = false;
                0.0
            }
        };
        if valid {
            positions.insert(id.to_owned(), WorkflowPosition { x, y });
        }
    }
    if problems.is_empty() {
        Ok(WorkflowUi { positions })
    } else {
        Err(problems)
    }
}

pub fn valid_input_schema_wire(raw: &Value) -> bool {
    if raw.is_null() {
        return false;
    }
    let mut pending = vec![raw];
    let mut visited = 0usize;
    while let Some(current) = pending.pop() {
        visited += 1;
        if visited > INPUT_SCHEMA_NODE_MAX {
            return false;
        }
        let Some(obj) = current.as_object() else {
            return false;
        };
        if obj.get("type").and_then(Value::as_str).is_none() {
            return false;
        }
        if let Some(v) = obj.get("description")
            && v.as_str().is_none()
        {
            return false;
        }
        if let Some(v) = obj.get("properties") {
            let Some(props) = v.as_object() else {
                return false;
            };
            for child in props.values() {
                if child.is_null() {
                    return false;
                }
                pending.push(child);
            }
        }
        if let Some(v) = obj.get("required") {
            let Some(arr) = v.as_array() else {
                return false;
            };
            if arr.iter().any(|item| item.as_str().is_none()) {
                return false;
            }
        }
        if let Some(v) = obj.get("items") {
            if v.is_null() {
                return false;
            }
            pending.push(v);
        }
        if let Some(v) = obj.get("enum")
            && !v.is_array()
        {
            return false;
        }
    }
    true
}

pub fn valid_input_schema_shape(schema: &InputSchema) -> bool {
    let mut pending = vec![schema];
    let mut visited = 0usize;
    while let Some(current) = pending.pop() {
        visited += 1;
        if visited > INPUT_SCHEMA_NODE_MAX {
            return false;
        }
        match current.schema_type.as_str() {
            "string" | "number" | "boolean" => {}
            "object" => {
                for child in current.properties.values() {
                    pending.push(child);
                }
            }
            "array" => {
                if let Some(items) = current.items.as_deref() {
                    pending.push(items);
                }
            }
            _ => return false,
        }
    }
    true
}

/* --------------------- Recovery contract validation ----------------------- */

struct RecoveryWireValidator {
    problems: Vec<FieldProblem>,
}

impl RecoveryWireValidator {
    fn problem(&mut self, path: String, message: &str) {
        self.problems.push(FieldProblem {
            path,
            message: message.to_owned(),
        });
    }

    fn object<'a>(
        &mut self,
        raw: &'a Value,
        path: &str,
        required: &[&str],
        optional: &[&str],
    ) -> Option<&'a Map<String, Value>> {
        let Some(obj) = raw.as_object() else {
            self.problem(path.to_owned(), "expected an object");
            return None;
        };
        let mut keys: Vec<&String> = obj.keys().collect();
        keys.sort();
        for key in keys {
            if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
                self.problem(wire_path(path, key), "unknown field");
            }
        }
        for &key in required {
            match obj.get(key) {
                Some(v) if !v.is_null() => {}
                _ => self.problem(wire_path(path, key), "expected a non-null value"),
            }
        }
        for &key in optional {
            if let Some(v) = obj.get(key)
                && v.is_null()
            {
                self.problem(wire_path(path, key), "expected a non-null value");
            }
        }
        Some(obj)
    }

    fn array<'a>(&mut self, raw: &'a Value, path: &str) -> Option<&'a [Value]> {
        match raw.as_array() {
            Some(arr) => Some(arr.as_slice()),
            None => {
                self.problem(path.to_owned(), "expected an array");
                None
            }
        }
    }

    fn require_array(&mut self, obj: Option<&Map<String, Value>>, key: &str, path: &str) {
        if let Some(v) = non_null_field(obj, key) {
            let _ = self.array(v, path);
        }
    }

    fn contract(&mut self, raw: &Value) {
        let obj = self.object(
            raw,
            ".contract",
            &[
                "version",
                "failure",
                "evidence",
                "effects",
                "repairs",
                "validation",
                "approval",
                "autonomyLevel",
                "verification",
                "recurrence",
            ],
            &["narrowAutonomy"],
        );
        let Some(contract) = obj else {
            return;
        };
        let version = contract
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(v) = non_null_field(Some(contract), "failure") {
            self.failure(v, version);
        }
        if let Some(v) = non_null_field(Some(contract), "evidence") {
            let ev = self.object(v, ".contract.evidence", &["required"], &[]);
            self.require_array(ev, "required", ".contract.evidence.required");
        }
        if let Some(v) = non_null_field(Some(contract), "effects")
            && let Some(arr) = self.array(v, ".contract.effects")
        {
            for (idx, effect) in arr.iter().enumerate() {
                let _ = self.object(
                    effect,
                    &format!(".contract.effects.{idx}"),
                    &["nodeId", "kind", "idempotency", "receipt"],
                    &[],
                );
            }
        }
        if let Some(v) = non_null_field(Some(contract), "repairs") {
            let rep = self.object(v, ".contract.repairs", &["allowed"], &[]);
            self.require_array(rep, "allowed", ".contract.repairs.allowed");
        }
        if let Some(v) = non_null_field(Some(contract), "validation") {
            let _ = self.object(v, ".contract.validation", &["minimumEvidenceLevel"], &[]);
        }
        if let Some(v) = non_null_field(Some(contract), "approval") {
            let _ = self.object(
                v,
                ".contract.approval",
                &["productionMutation", "permission"],
                &[],
            );
        }
        if let Some(v) = non_null_field(Some(contract), "narrowAutonomy") {
            let narrow = self.object(
                v,
                ".contract.narrowAutonomy",
                &[
                    "allowedRepairClasses",
                    "minimumPriorVerifiedRecoveries",
                    "maxAffectedExecutions",
                    "rollbackRequired",
                ],
                &[],
            );
            self.require_array(
                narrow,
                "allowedRepairClasses",
                ".contract.narrowAutonomy.allowedRepairClasses",
            );
        }
        if let Some(v) = non_null_field(Some(contract), "verification") {
            let _ = self.object(v, ".contract.verification", &["kind"], &[]);
        }
        if let Some(v) = non_null_field(Some(contract), "recurrence") {
            let _ = self.object(v, ".contract.recurrence", &["windowDays"], &[]);
        }
    }

    fn failure(&mut self, raw: &Value, version: &str) {
        let failure = self.object(raw, ".contract.failure", &["technical", "semantic"], &[]);
        if let Some(v) = non_null_field(failure, "technical") {
            let tech = self.object(
                v,
                ".contract.failure.technical",
                &["terminalNodeFailure", "stalledNode"],
                &["autonomy"],
            );
            if let Some(auto) = non_null_field(tech, "autonomy") {
                let _ = self.object(
                    auto,
                    ".contract.failure.technical.autonomy",
                    &[],
                    &["terminalNodeFailure", "stalledNode"],
                );
            }
        }
        if let Some(v) = non_null_field(failure, "semantic") {
            self.semantic(v, version);
        }
    }

    fn semantic(&mut self, raw: &Value, version: &str) {
        if version == "1" {
            let _ = self.object(raw, ".contract.failure.semantic", &["mode"], &[]);
            return;
        }
        let sem = self.object(
            raw,
            ".contract.failure.semantic",
            &["mode", "detectors", "evaluationFixtures"],
            &[],
        );
        if let Some(v) = non_null_field(sem, "detectors")
            && let Some(arr) = self.array(v, ".contract.failure.semantic.detectors")
        {
            for (idx, det) in arr.iter().enumerate() {
                self.detector(det, idx);
            }
        }
        if let Some(v) = non_null_field(sem, "evaluationFixtures")
            && let Some(arr) = self.array(v, ".contract.failure.semantic.evaluationFixtures")
        {
            for (idx, fix) in arr.iter().enumerate() {
                let path = format!(".contract.failure.semantic.evaluationFixtures.{idx}");
                let obj = self.object(
                    fix,
                    &path,
                    &["id", "sourceNodeId", "output", "expected"],
                    &["context"],
                );
                if let Some(ctx) = non_null_field(obj, "context")
                    && !ctx.is_object()
                {
                    self.problem(format!("{path}.context"), "expected an object");
                }
            }
        }
    }

    fn detector(&mut self, raw: &Value, idx: usize) {
        let path = format!(".contract.failure.semantic.detectors.{idx}");
        let kind = raw
            .as_object()
            .and_then(|o| o.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut required = vec!["id", "sourceNodeId", "kind", "action", "message"];
        let mut optional = vec!["autonomyLevel"];
        match kind {
            "expression" => required.push("passWhen"),
            "schema" => required.push("schema"),
            _ => {
                optional.push("passWhen");
                optional.push("schema");
            }
        }
        let obj = self.object(raw, &path, &required, &optional);
        if kind == "schema"
            && let Some(schema) = non_null_field(obj, "schema")
            && !valid_input_schema_wire(schema)
        {
            self.problem(
                format!("{path}.schema"),
                &format!(
                    "expected a supported recursive schema with at most {INPUT_SCHEMA_NODE_MAX} nodes"
                ),
            );
        }
    }
}

fn non_null_field<'a>(obj: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    obj.and_then(|o| o.get(key)).filter(|v| !v.is_null())
}

fn wire_path(parent: &str, key: &str) -> String {
    format!("{}.{}", parent.trim_end_matches('.'), key)
}

fn validate_workflow_recovery_wire(raw: &Value) -> Vec<FieldProblem> {
    let mut v = RecoveryWireValidator {
        problems: Vec::new(),
    };
    let rec = v.object(raw, "", &[], &["circuitBreaker", "contract"]);
    if let Some(c) = non_null_field(rec, "contract") {
        v.contract(c);
    }
    v.problems
}

fn normalize_recovery_contract(c: &mut RecoveryContract) {
    for effect in &mut c.effects {
        effect.node_id = effect.node_id.trim().to_owned();
    }
    for det in &mut c.failure.semantic.detectors {
        det.id = det.id.trim().to_owned();
        det.source_node_id = det.source_node_id.trim().to_owned();
        det.pass_when = det.pass_when.trim().to_owned();
        det.message = det.message.trim().to_owned();
    }
    for fix in &mut c.failure.semantic.evaluation_fixtures {
        fix.id = fix.id.trim().to_owned();
        fix.source_node_id = fix.source_node_id.trim().to_owned();
    }
}

pub fn parse_circuit_breaker_threshold(raw: &Value) -> Result<(i64, bool), String> {
    if raw.is_null() {
        return Err("circuitBreaker: null is not a valid threshold".to_owned());
    }
    if let Some(b) = raw.as_bool() {
        return if b {
            Err("circuitBreaker: true is not a valid threshold".to_owned())
        } else {
            Ok((0, false))
        };
    }
    if let Some(f) = raw.as_f64() {
        return validate_breaker_number(f);
    }
    if let Some(obj) = raw.as_object()
        && obj.len() == 1
        && let Some(cf) = obj.get("consecutiveFailures")
    {
        if cf.is_null() {
            return Err(
                "circuitBreaker.consecutiveFailures: must be false or an integer 2..100".to_owned(),
            );
        }
        if let Some(b) = cf.as_bool() {
            return if b {
                Err("circuitBreaker.consecutiveFailures: true is not a valid threshold".to_owned())
            } else {
                Ok((0, false))
            };
        }
        if let Some(f) = cf.as_f64() {
            return validate_breaker_number(f);
        }
    }
    Err("circuitBreaker: must be false, an integer 2..100, or {consecutiveFailures}".to_owned())
}

fn validate_breaker_number(value: f64) -> Result<(i64, bool), String> {
    if !value.is_finite()
        || value.trunc() != value
        || value < RECOVERY_CIRCUIT_BREAKER_MIN as f64
        || value > RECOVERY_CIRCUIT_BREAKER_MAX as f64
    {
        return Err(format!(
            "circuitBreaker: threshold must be an integer {RECOVERY_CIRCUIT_BREAKER_MIN}..{RECOVERY_CIRCUIT_BREAKER_MAX}"
        ));
    }
    Ok((value as i64, true))
}

fn is_autonomy_level(level: i64) -> bool {
    (RECOVERY_AUTONOMY_MIN..=RECOVERY_AUTONOMY_MAX).contains(&level)
}

fn supports_autonomous_recovery(level: &str) -> bool {
    matches!(level, "provider_simulated" | "live_canary")
}

fn has_duplicates(values: &[String]) -> bool {
    let mut seen = HashSet::with_capacity(values.len());
    values.iter().any(|v| !seen.insert(v.as_str()))
}

pub fn validate_recovery_contract(c: &RecoveryContract) -> Vec<String> {
    if c.version != "1" && c.version != "2" {
        return vec![r#"version: recovery contract version must be "1" or "2""#.to_owned()];
    }
    let mut problems = Vec::new();
    // Failure section
    if !c.failure.technical.terminal_node_failure {
        problems.push("failure.technical.terminalNodeFailure: must be true".to_owned());
    }
    for (class, &level) in &c.failure.technical.autonomy {
        if class != "terminalNodeFailure" && class != "stalledNode" {
            problems.push(format!(
                "failure.technical.autonomy.{class}: unknown failure class"
            ));
            continue;
        }
        if !is_autonomy_level(level) {
            problems.push(format!(
                "failure.technical.autonomy.{class}: level must be 0..4"
            ));
        } else if level > c.autonomy_level {
            problems.push(format!(
                "failure.technical.autonomy.{class}: A failure-specific autonomy level cannot exceed the workflow recovery level"
            ));
        }
    }
    if c.version == "1" {
        if c.failure.semantic.mode != "disabled" {
            problems.push(
                r#"failure.semantic.mode: contract v1 requires semantic mode "disabled""#
                    .to_owned(),
            );
        }
        if !c.failure.semantic.detectors.is_empty()
            || !c.failure.semantic.evaluation_fixtures.is_empty()
        {
            problems.push(
                "failure.semantic: contract v1 cannot declare detectors or fixtures".to_owned(),
            );
        }
    } else {
        if c.failure.semantic.mode != "deterministic" {
            problems.push(
                r#"failure.semantic.mode: contract v2 requires semantic mode "deterministic""#
                    .to_owned(),
            );
        }
        validate_semantic_v2(&c.failure.semantic, c.autonomy_level, &mut problems);
    }

    // Evidence
    const EVIDENCE_KINDS: &[&str] = &[
        "failure_snapshot",
        "run_timeline",
        "audit_trail",
        "validation_receipt",
        "effect_receipt",
        "terminal_outcome",
    ];
    if c.evidence.required.is_empty() || c.evidence.required.len() > EVIDENCE_KINDS.len() {
        problems.push(format!(
            "evidence.required: must declare 1..{} evidence kinds",
            EVIDENCE_KINDS.len()
        ));
    }
    if has_duplicates(&c.evidence.required) {
        problems.push("evidence.required: Recovery evidence kinds must be unique".to_owned());
    }
    let mut required_set = HashSet::new();
    for kind in &c.evidence.required {
        if !EVIDENCE_KINDS.contains(&kind.as_str()) {
            problems.push(format!("evidence.required: unknown evidence kind {kind:?}"));
        }
        required_set.insert(kind.as_str());
    }
    for base in ["failure_snapshot", "audit_trail", "terminal_outcome"] {
        if !required_set.contains(base) {
            problems.push(format!(
                "evidence.required: Recovery contract must retain {base}"
            ));
        }
    }

    // Effects
    if c.effects.len() > 100 {
        problems.push("effects: at most 100 declared effects".to_owned());
    }
    let mut effect_nodes = Vec::with_capacity(c.effects.len());
    for (i, eff) in c.effects.iter().enumerate() {
        effect_nodes.push(eff.node_id.clone());
        if eff.node_id.is_empty() || eff.node_id.len() > 200 {
            problems.push(format!("effects.{i}.nodeId: must be 1..200 chars"));
        }
        if !matches!(
            eff.kind.as_str(),
            "external_write" | "financial_mutation" | "notification" | "human_action"
        ) {
            problems.push(format!(
                "effects.{i}.kind: unknown effect kind {:?}",
                eff.kind
            ));
        }
        if !matches!(
            eff.idempotency.as_str(),
            "required" | "provider_guaranteed" | "unavailable"
        ) {
            problems.push(format!(
                "effects.{i}.idempotency: unknown idempotency {:?}",
                eff.idempotency
            ));
        }
        if !matches!(eff.receipt.as_str(), "runtime" | "provider" | "manual") {
            problems.push(format!(
                "effects.{i}.receipt: unknown receipt {:?}",
                eff.receipt
            ));
        }
    }
    if has_duplicates(&effect_nodes) {
        problems.push("effects: A workflow node may define only one recovery effect".to_owned());
    }

    // Repairs
    if c.repairs.allowed.is_empty() {
        problems.push("repairs.allowed: must declare at least one repair class".to_owned());
    }
    if has_duplicates(&c.repairs.allowed) {
        problems.push("repairs.allowed: Recovery repair classes must be unique".to_owned());
    }
    let mut allowed_repairs = HashSet::new();
    for repair in &c.repairs.allowed {
        if !matches!(
            repair.as_str(),
            "retry"
                | "config_patch"
                | "structural_patch"
                | "rollback"
                | "credential_rotation"
                | "upstream_wait"
        ) {
            problems.push(format!("repairs.allowed: unknown repair class {repair:?}"));
        }
        allowed_repairs.insert(repair.as_str());
    }

    // Validation level
    let level = c.validation.minimum_evidence_level.as_str();
    if !matches!(
        level,
        "static" | "writes_skipped" | "provider_simulated" | "live_canary"
    ) {
        problems.push(format!(
            "validation.minimumEvidenceLevel: unknown evidence level {level:?}"
        ));
    }
    if level != "static" && !required_set.contains("validation_receipt") {
        problems.push(
            "evidence.required: Validation evidence above static requires validation_receipt retention"
                .to_owned(),
        );
    }
    if supports_autonomous_recovery(level) && !required_set.contains("effect_receipt") {
        problems.push(
            "evidence.required: Provider-simulated or live-canary validation requires effect_receipt retention"
                .to_owned(),
        );
    }

    // Approval
    if c.approval.permission != "recovery.write" {
        problems.push("approval.permission: must be recovery.write".to_owned());
    }
    if c.approval.production_mutation != "required"
        && c.approval.production_mutation != "autonomous_level_4"
    {
        problems
            .push("approval.productionMutation: must be required or autonomous_level_4".to_owned());
    }

    // Autonomy
    if !is_autonomy_level(c.autonomy_level) {
        problems.push("autonomyLevel: must be 0..4".to_owned());
    }
    if c.autonomy_level == 4 {
        if !supports_autonomous_recovery(level) {
            problems.push(
                "validation.minimumEvidenceLevel: Level 4 autonomy requires provider_simulated or live_canary evidence"
                    .to_owned(),
            );
        }
        if c.approval.production_mutation != "autonomous_level_4" {
            problems.push(
                "approval.productionMutation: Level 4 autonomy requires an explicit autonomous_level_4 mutation policy"
                    .to_owned(),
            );
        }
        match &c.narrow_autonomy {
            None => problems.push(
                "narrowAutonomy: Level 4 autonomy requires prior-evidence, blast-radius, and rollback bounds"
                    .to_owned(),
            ),
            Some(narrow) => {
                if has_duplicates(&narrow.allowed_repair_classes) {
                    problems.push(
                        "narrowAutonomy.allowedRepairClasses: Narrow-autonomy repair classes must be unique"
                            .to_owned(),
                    );
                }
                if narrow.allowed_repair_classes.is_empty() {
                    problems.push(
                        "narrowAutonomy.allowedRepairClasses: must declare at least one repair class"
                            .to_owned(),
                    );
                }
                for (i, repair) in narrow.allowed_repair_classes.iter().enumerate() {
                    if !allowed_repairs.contains(repair.as_str()) {
                        problems.push(format!(
                            "narrowAutonomy.allowedRepairClasses.{i}: Narrow-autonomy repair classes must be allowed by the recovery contract"
                        ));
                    }
                }
                if !(1..=1000).contains(&narrow.minimum_prior_verified_recoveries) {
                    problems.push(
                        "narrowAutonomy.minimumPriorVerifiedRecoveries: must be 1..1000".to_owned(),
                    );
                }
                if !(1..=100).contains(&narrow.max_affected_executions) {
                    problems.push("narrowAutonomy.maxAffectedExecutions: must be 1..100".to_owned());
                }
                if !narrow.rollback_required {
                    problems.push("narrowAutonomy.rollbackRequired: must be true".to_owned());
                }
            }
        }
        for (i, eff) in c.effects.iter().enumerate() {
            if eff.idempotency == "unavailable" {
                problems.push(format!(
                    "effects.{i}.idempotency: Level 4 autonomy cannot include an effect without idempotency"
                ));
            }
            if eff.receipt == "manual" {
                problems.push(format!(
                    "effects.{i}.receipt: Level 4 autonomy cannot depend on a manual effect receipt"
                ));
            }
        }
    } else {
        if c.approval.production_mutation != "required" {
            problems.push(
                "approval.productionMutation: Autonomous production mutation is valid only at autonomy level 4"
                    .to_owned(),
            );
        }
        if c.narrow_autonomy.is_some() {
            problems.push(
                "narrowAutonomy: Narrow-autonomy bounds are valid only at autonomy level 4"
                    .to_owned(),
            );
        }
    }

    // Verification & Recurrence
    if c.verification.kind != "generation_bound_terminal_success" {
        problems.push("verification.kind: must be generation_bound_terminal_success".to_owned());
    }
    if !(1..=30).contains(&c.recurrence.window_days) {
        problems.push("recurrence.windowDays: must be 1..30".to_owned());
    }

    problems
}

fn validate_semantic_v2(sem: &RecoverySemanticFailure, ceiling: i64, problems: &mut Vec<String>) {
    if sem.detectors.is_empty() || sem.detectors.len() > 50 {
        problems.push("failure.semantic.detectors: must declare 1..50 detectors".to_owned());
    }
    let mut det_ids = Vec::with_capacity(sem.detectors.len());
    for (i, det) in sem.detectors.iter().enumerate() {
        det_ids.push(det.id.clone());
        if det.id.is_empty() || det.id.len() > 200 {
            problems.push(format!(
                "failure.semantic.detectors.{i}.id: must be 1..200 chars"
            ));
        }
        if det.source_node_id.is_empty() || det.source_node_id.len() > 200 {
            problems.push(format!(
                "failure.semantic.detectors.{i}.sourceNodeId: must be 1..200 chars"
            ));
        }
        match det.kind.as_str() {
            "expression" => {
                if det.pass_when.is_empty() || det.pass_when.len() > 2000 {
                    problems.push(format!(
                        "failure.semantic.detectors.{i}.passWhen: must be 1..2000 chars"
                    ));
                }
            }
            "schema" => match &det.schema {
                None => problems.push(format!(
                    "failure.semantic.detectors.{i}.schema: schema detectors require a schema"
                )),
                Some(s) if !valid_input_schema_shape(s) => problems.push(format!(
                    "failure.semantic.detectors.{i}.schema: must be a supported recursive schema with at most {INPUT_SCHEMA_NODE_MAX} nodes"
                )),
                _ => {}
            },
            _ => problems.push(format!(
                "failure.semantic.detectors.{i}.kind: must be expression or schema"
            )),
        }
        if det.action != "observe" && det.action != "quarantine" {
            problems.push(format!(
                "failure.semantic.detectors.{i}.action: must be observe or quarantine"
            ));
        }
        if det.message.is_empty() || det.message.len() > 500 {
            problems.push(format!(
                "failure.semantic.detectors.{i}.message: must be 1..500 chars"
            ));
        }
        if let Some(level) = det.autonomy_level {
            if !is_autonomy_level(level) {
                problems.push(format!(
                    "failure.semantic.detectors.{i}.autonomyLevel: must be 0..4"
                ));
            } else if level > ceiling {
                problems.push(format!(
                    "failure.semantic.detectors.{i}.autonomyLevel: A failure-specific autonomy level cannot exceed the workflow recovery level"
                ));
            }
        }
    }
    if has_duplicates(&det_ids) {
        problems
            .push("failure.semantic.detectors: Semantic detector ids must be unique".to_owned());
    }
    if sem.evaluation_fixtures.len() < 2 || sem.evaluation_fixtures.len() > 50 {
        problems
            .push("failure.semantic.evaluationFixtures: must declare 2..50 fixtures".to_owned());
    }
    let mut fix_ids = Vec::with_capacity(sem.evaluation_fixtures.len());
    for (i, fix) in sem.evaluation_fixtures.iter().enumerate() {
        fix_ids.push(fix.id.clone());
        if fix.id.is_empty() || fix.id.len() > 200 {
            problems.push(format!(
                "failure.semantic.evaluationFixtures.{i}.id: must be 1..200 chars"
            ));
        }
        if fix.source_node_id.is_empty() || fix.source_node_id.len() > 200 {
            problems.push(format!(
                "failure.semantic.evaluationFixtures.{i}.sourceNodeId: must be 1..200 chars"
            ));
        }
        if fix.expected != "pass" && fix.expected != "violation" {
            problems.push(format!(
                "failure.semantic.evaluationFixtures.{i}.expected: must be pass or violation"
            ));
        }
    }
    if has_duplicates(&fix_ids) {
        problems.push(
            "failure.semantic.evaluationFixtures: Semantic evaluation fixture ids must be unique"
                .to_owned(),
        );
    }
}

/* --------------------- Deterministic Readiness Checks --------------------- */

static SECRET_TEMPLATE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\s*(secret|env)\.[A-Za-z0-9_-]+\s*\}\}").expect("valid secret template regex")
});

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessIssue {
    pub code: String,
    pub severity: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadinessResult {
    pub status: String,
    pub issues: Vec<ReadinessIssue>,
}

#[derive(Debug, Clone, Default)]
pub struct ReadinessOptions {
    pub require_eval_coverage: bool,
}

pub fn check_workflow_readiness(wf: &Workflow, opts: &ReadinessOptions) -> ReadinessResult {
    let mut issues = Vec::new();
    let mut approval_cache = HashMap::new();
    for node in &wf.nodes {
        check_http_bounds(node, &mut issues);
        check_external_retry(node, &mut issues);
        check_tool_result_policy(node, &mut issues);
        check_raw_secrets_in_config(node, &mut issues);
        check_sensitive_approval(node, wf, &mut approval_cache, &mut issues);
    }
    check_fork_join_readiness(wf, &mut issues);
    if wf.outputs.as_ref().is_none_or(BTreeMap::is_empty) {
        issues.push(ReadinessIssue {
            code: "workflow_missing_outputs".to_owned(),
            severity: "warn".to_owned(),
            message: "Workflow declares no `outputs` projection — terminal state will be opaque to downstream consumers.".to_owned(),
            node_id: None,
            edge_id: None,
            suggestion: Some("Add an `outputs` map to the workflow root, e.g. { result: '{{context.<lastStep>.output.<field>}}' }.".to_owned()),
        });
    }
    if opts.require_eval_coverage {
        issues.push(ReadinessIssue {
            code: "workflow_missing_evals".to_owned(),
            severity: "warn".to_owned(),
            message: "Eval coverage tracking is not yet enabled. Once eval cases exist, this warn flips off automatically.".to_owned(),
            node_id: None,
            edge_id: None,
            suggestion: Some("Add eval cases via the evals harness when available; meanwhile, this warn is informational and not blocking.".to_owned()),
        });
    }
    let status = rollup_readiness(&issues).to_owned();
    ReadinessResult { status, issues }
}

pub fn merge_readiness_issues(
    base: ReadinessResult,
    extra: Vec<ReadinessIssue>,
) -> ReadinessResult {
    let mut issues = base.issues;
    let mut status = base.status;
    for issue in extra {
        if issue.severity == "fail" {
            status = "fail".to_owned();
        } else if issue.severity == "warn" && status == "pass" {
            status = "warn".to_owned();
        }
        issues.push(issue);
    }
    ReadinessResult { status, issues }
}

fn rollup_readiness(issues: &[ReadinessIssue]) -> &'static str {
    let mut status = "pass";
    for issue in issues {
        if issue.severity == "fail" {
            return "fail";
        }
        status = "warn";
    }
    status
}

fn check_http_bounds(node: &Node, issues: &mut Vec<ReadinessIssue>) {
    if node.node_type != "http" {
        return;
    }
    for field in ["timeoutMs", "maxResponseBytes", "maxRedirects"] {
        if node.config.get(field).and_then(Value::as_f64).is_some() {
            return;
        }
    }
    issues.push(ReadinessIssue {
        code: "http_missing_bounds".to_owned(),
        severity: "warn".to_owned(),
        message: format!(
            "HTTP node {:?} relies on the platform defaults (30s timeout / 1 MB body cap / 5 redirect hops).",
            node.id
        ),
        node_id: Some(node.id.clone()),
        edge_id: None,
        suggestion: Some("Set at least one of `timeoutMs`, `maxResponseBytes`, or `maxRedirects` to record the operator's intent. Defaults still apply if unset.".to_owned()),
    });
}

fn check_external_retry(node: &Node, issues: &mut Vec<ReadinessIssue>) {
    let retry_safe = match node.node_type.as_str() {
        "http" => !is_sensitive_action(node),
        "tool" => {
            let tool_name = node
                .config
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !is_external_tool(tool_name) {
                return;
            }
            !is_write_side_tool(tool_name)
        }
        _ => return,
    };
    if !retry_safe {
        return;
    }
    let max_attempts = node
        .config
        .get("retry")
        .and_then(Value::as_object)
        .and_then(|r| r.get("maxAttempts"))
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    if max_attempts >= 2.0 {
        return;
    }
    issues.push(ReadinessIssue {
        code: "external_node_missing_retry".to_owned(),
        severity: "fail".to_owned(),
        message: format!(
            "Read-side node {:?} makes an external call but has no retry policy. Transient failures will mark the run failed instead of being retried.",
            node.id
        ),
        node_id: Some(node.id.clone()),
        edge_id: None,
        suggestion: Some("Set `config.retry.maxAttempts` to at least 2; production-grade is typically 3–5 with exponential backoff.".to_owned()),
    });
}

fn check_tool_result_policy(node: &Node, issues: &mut Vec<ReadinessIssue>) {
    if node.node_type != "tool" {
        return;
    }
    let tool_name = node
        .config
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !is_write_side_tool(tool_name) {
        return;
    }
    let policy = node
        .config
        .get("resultPolicy")
        .and_then(Value::as_str)
        .unwrap_or("");
    if policy != RESULT_POLICY_ENVELOPE {
        return;
    }
    issues.push(ReadinessIssue {
        code: "tool_result_policy_missing".to_owned(),
        severity: "fail".to_owned(),
        message: format!(
            "Write-side tool node {:?} sets resultPolicy envelope, so a failed result envelope does not fail the run.",
            node.id
        ),
        node_id: Some(node.id.clone()),
        edge_id: None,
        suggestion: Some("Remove `config.resultPolicy` or set it to `require_ok` so failed provider envelopes enter DLQ and recovery without unsafe blind retries.".to_owned()),
    });
}

fn check_raw_secrets_in_config(node: &Node, issues: &mut Vec<ReadinessIssue>) {
    walk_config_map(&node.config, &mut |key, val| {
        if !is_sensitive_key(key) {
            return;
        }
        let Some(text) = val.as_str() else {
            return;
        };
        if text.trim().is_empty() || SECRET_TEMPLATE_PATTERN.is_match(text) {
            return;
        }
        let upper = key.to_ascii_uppercase();
        issues.push(ReadinessIssue {
            code: "raw_secret_in_config".to_owned(),
            severity: "fail".to_owned(),
            message: format!(
                "Node {:?} hardcodes what looks like a secret in field `{key}`. The persistence chokepoint will scrub it at write time, but the saved workflow JSON still carries the literal value.",
                node.id
            ),
            node_id: Some(node.id.clone()),
            edge_id: None,
            suggestion: Some(format!(
                "Replace the value with a supported template reference such as `{{{{secret.{upper}}}}}` / `{{{{env.{upper}}}}}`, or move the call to an integration tool that references an operator-managed credential by name."
            )),
        });
    });
}

fn walk_config_map<F: FnMut(&str, &Value)>(map: &Map<String, Value>, visit: &mut F) {
    for (k, v) in map {
        visit(k, v);
        walk_config_value(v, visit);
    }
}

fn walk_config_value<F: FnMut(&str, &Value)>(val: &Value, visit: &mut F) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                walk_config_value(item, visit);
            }
        }
        Value::Object(map) => walk_config_map(map, visit),
        _ => {}
    }
}

pub fn is_sensitive_action(node: &Node) -> bool {
    match node.node_type.as_str() {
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
            .is_some_and(is_write_side_tool),
        "loop" => {
            node.config.get("mode").and_then(Value::as_str) == Some("for_each")
                && node
                    .config
                    .get("tool")
                    .and_then(Value::as_str)
                    .is_some_and(is_write_side_tool)
        }
        "mcp_tool" => true,
        "agent" | "multi_agent" => node
            .config
            .get("allowWriteTools")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => false,
    }
}

fn check_sensitive_approval(
    node: &Node,
    wf: &Workflow,
    cache: &mut HashMap<String, bool>,
    issues: &mut Vec<ReadinessIssue>,
) {
    if !is_sensitive_action(node) {
        return;
    }
    if has_approval_ancestor(wf, &node.id, cache) {
        return;
    }
    issues.push(ReadinessIssue {
        code: "sensitive_action_missing_approval".to_owned(),
        severity: "warn".to_owned(),
        message: format!(
            "Node {:?} performs a write-side action without a human-approval gate upstream. Verify this is intentional for production.",
            node.id
        ),
        node_id: Some(node.id.clone()),
        edge_id: None,
        suggestion: Some("Add an `approval` node upstream so a human can review before the write fires. Or document why this workflow runs unattended.".to_owned()),
    });
}

pub fn has_approval_ancestor(
    wf: &Workflow,
    node_id: &str,
    cache: &mut HashMap<String, bool>,
) -> bool {
    let mut types_by_id: HashMap<&str, &str> = HashMap::with_capacity(wf.nodes.len());
    let mut predecessors: HashMap<&str, Vec<&str>> = HashMap::new();
    for node in &wf.nodes {
        types_by_id.insert(node.id.as_str(), node.node_type.as_str());
    }
    for edge in &wf.edges {
        predecessors
            .entry(edge.to.as_str())
            .or_default()
            .push(edge.from.as_str());
    }
    let mut visiting = HashSet::new();
    guarded_by_approval(node_id, &types_by_id, &predecessors, &mut visiting, cache)
}

fn guarded_by_approval<'a>(
    current: &'a str,
    types_by_id: &HashMap<&'a str, &'a str>,
    predecessors: &HashMap<&'a str, Vec<&'a str>>,
    visiting: &mut HashSet<&'a str>,
    cache: &mut HashMap<String, bool>,
) -> bool {
    if let Some(&cached) = cache.get(current) {
        return cached;
    }
    if !visiting.insert(current) {
        cache.insert(current.to_owned(), false);
        return false;
    }
    let result = match predecessors.get(current) {
        None => false,
        Some(incoming) if incoming.is_empty() => false,
        Some(incoming) => {
            let mut all_guarded = true;
            for &pred in incoming {
                if types_by_id.get(pred).copied() == Some("approval") {
                    continue;
                }
                if !guarded_by_approval(pred, types_by_id, predecessors, visiting, cache) {
                    all_guarded = false;
                    break;
                }
            }
            all_guarded
        }
    };
    visiting.remove(current);
    cache.insert(current.to_owned(), result);
    result
}

fn check_fork_join_readiness(wf: &Workflow, issues: &mut Vec<ReadinessIssue>) {
    for node in &wf.nodes {
        match node.node_type.as_str() {
            "parallel_fork" => {
                let joins = downstream_joins(wf, &node.id);
                if joins.is_empty() {
                    issues.push(ReadinessIssue {
                        code: "fork_without_join_pair".to_owned(),
                        severity: "warn".to_owned(),
                        message: format!(
                            "Parallel-fork node \"{}\" has no `join` node downstream. The workflow can run, but branch outputs won't be merged into a single labelled record.",
                            node.id
                        ),
                        node_id: Some(node.id.clone()),
                        edge_id: None,
                        suggestion: Some("Add a `join` node downstream of every branch so the merged outputs are addressable as `{{context.<join>.output.branches.<label>}}`.".to_owned()),
                    });
                    continue;
                }
                let labels = fork_labels(&node.config);
                if labels.is_empty() {
                    continue;
                }
                let covered = joins
                    .iter()
                    .any(|join| join_covers_labels(&join.config, &labels));
                if !covered {
                    issues.push(ReadinessIssue {
                        code: "fork_join_missing_branch_sources".to_owned(),
                        severity: "fail".to_owned(),
                        message: format!(
                            "Parallel-fork node \"{}\" declares branch labels no downstream join maps completely in `config.sources`.",
                            node.id
                        ),
                        node_id: Some(node.id.clone()),
                        edge_id: None,
                        suggestion: Some("Update the paired `join.config.sources` so it includes every declared fork branch label, e.g. `{ a: '<a_terminal_node>', b: '<b_terminal_node>' }`.".to_owned()),
                    });
                }
            }
            "join" => {
                let Some(sources) = node.config.get("sources").and_then(Value::as_object) else {
                    continue;
                };
                let ancestors = collect_ancestors(wf, &node.id);
                for (label, raw) in sources {
                    let Some(pred_id) = raw.as_str().filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    if !ancestors.contains(pred_id) {
                        issues.push(ReadinessIssue {
                            code: "join_sources_unreachable".to_owned(),
                            severity: "fail".to_owned(),
                            message: format!(
                                "Join node \"{}\" references predecessor \"{pred_id}\" for branch \"{label}\", but that node is not reachable as an upstream of this join.",
                                node.id
                            ),
                            node_id: Some(node.id.clone()),
                            edge_id: None,
                            suggestion: Some(format!(
                                "Add an edge from \"{pred_id}\" to \"{}\" (or update the source to a node that is actually a predecessor).",
                                node.id
                            )),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

fn fork_labels(config: &Map<String, Value>) -> Vec<&str> {
    let Some(arr) = config.get("branches").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|entry| entry.as_object()?.get("label")?.as_str())
        .filter(|s| !s.is_empty())
        .collect()
}

fn join_covers_labels(config: &Map<String, Value>, labels: &[&str]) -> bool {
    let Some(sources) = config.get("sources").and_then(Value::as_object) else {
        return false;
    };
    labels.iter().all(|label| {
        sources
            .get(*label)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    })
}

fn downstream_joins<'a>(wf: &'a Workflow, node_id: &str) -> Vec<&'a Node> {
    let by_id: HashMap<&str, &Node> = wf.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut visited = HashSet::new();
    let mut stack: Vec<&str> = wf
        .edges
        .iter()
        .filter(|e| e.from == node_id)
        .map(|e| e.to.as_str())
        .collect();
    let mut joins = Vec::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        if let Some(&node) = by_id.get(id)
            && node.node_type == "join"
        {
            joins.push(node);
        }
        for edge in &wf.edges {
            if edge.from == id {
                stack.push(edge.to.as_str());
            }
        }
    }
    joins
}

fn collect_ancestors<'a>(wf: &'a Workflow, node_id: &str) -> HashSet<&'a str> {
    let mut ancestors = HashSet::new();
    let mut stack: Vec<&str> = wf
        .edges
        .iter()
        .filter(|e| e.to == node_id)
        .map(|e| e.from.as_str())
        .collect();
    while let Some(id) = stack.pop() {
        if !ancestors.insert(id) {
            continue;
        }
        for edge in &wf.edges {
            if edge.to == id {
                stack.push(edge.from.as_str());
            }
        }
    }
    ancestors
}

/* --------------------- Workflow Health Score & SLO ------------------------ */

pub const HEALTH_NEUTRAL_DEFAULT: i64 = 80;
pub const HEALTH_HEALTHY_FLOOR: i64 = 80;
pub const HEALTH_WARN_FLOOR: i64 = 60;
pub const MIN_RUNS_FOR_DELTA: i64 = 5;
pub const SLO_MIN_SAMPLE_SIZE: i64 = 5;

#[derive(Debug, Clone, Default)]
pub struct HealthSignals {
    pub total_runs: i64,
    pub success_count: i64,
    pub failure_count: i64,
    pub retry_count: i64,
    pub dlq_open_count: i64,
    pub p95_latency_ms: Option<f64>,
    pub total_cost_usd: f64,
    pub total_tokens: f64,
    pub version_count: i64,
}

#[derive(Debug, Clone, Default)]
pub struct WorkflowFacts {
    pub ai_node_count: i64,
    pub has_approval_node: bool,
}

pub fn workflow_health_facts(wf: &Workflow) -> WorkflowFacts {
    let mut facts = WorkflowFacts::default();
    for node in &wf.nodes {
        match node.node_type.as_str() {
            "ai" | "agent" | "multi_agent" => facts.ai_node_count += 1,
            "approval" => facts.has_approval_node = true,
            _ => {}
        }
    }
    facts
}

#[derive(Debug, Clone)]
pub struct WorkflowSlo {
    pub success_rate_percent: Option<f64>,
    pub p95_duration_ms: Option<f64>,
    pub mttr_seconds: Option<f64>,
    pub budget_blocks_per_window: Option<f64>,
    pub stuck_waiting_nodes_max: Option<f64>,
    pub window_days: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct SloBreaches {
    pub success_rate: bool,
    pub p95: bool,
    pub any_breach: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedSloBody {
    #[serde(rename = "successRatePercent")]
    success_rate_percent: Option<f64>,
    #[serde(rename = "mttrSeconds")]
    mttr_seconds: Option<i64>,
    #[serde(rename = "p95DurationMs")]
    p95_duration_ms: Option<i64>,
    #[serde(rename = "budgetBlocksPerWindow")]
    budget_blocks_per_window: Option<i64>,
    #[serde(rename = "stuckWaitingNodesMax")]
    stuck_waiting_nodes_max: Option<i64>,
    #[serde(rename = "windowDays")]
    window_days: i64,
}

pub fn parse_persisted_workflow_slo(
    raw: Option<&str>,
) -> Result<Option<WorkflowSlo>, &'static str> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(trimmed).map_err(|_| "malformed workflow SLO")?;
    let Some(obj) = value.as_object() else {
        return Err("malformed workflow SLO");
    };
    if obj.len() != 6 {
        return Err("malformed workflow SLO");
    }
    for field in [
        "successRatePercent",
        "mttrSeconds",
        "p95DurationMs",
        "budgetBlocksPerWindow",
        "stuckWaitingNodesMax",
        "windowDays",
    ] {
        if !obj.contains_key(field) {
            return Err("incomplete workflow SLO");
        }
    }
    let body: PersistedSloBody =
        serde_json::from_value(value).map_err(|_| "invalid workflow SLO")?;
    if !matches!(body.window_days, 7 | 14 | 30) {
        return Err("invalid workflow SLO");
    }
    if let Some(sr) = body.success_rate_percent
        && (!sr.is_finite() || !(0.0..=100.0).contains(&sr))
    {
        return Err("invalid workflow SLO");
    }
    for v in [
        body.mttr_seconds,
        body.p95_duration_ms,
        body.budget_blocks_per_window,
        body.stuck_waiting_nodes_max,
    ] {
        if let Some(n) = v
            && n < 0
        {
            return Err("invalid workflow SLO");
        }
    }
    Ok(Some(WorkflowSlo {
        success_rate_percent: body.success_rate_percent,
        mttr_seconds: body.mttr_seconds.map(|n| n as f64),
        p95_duration_ms: body.p95_duration_ms.map(|n| n as f64),
        budget_blocks_per_window: body.budget_blocks_per_window.map(|n| n as f64),
        stuck_waiting_nodes_max: body.stuck_waiting_nodes_max.map(|n| n as f64),
        window_days: Some(body.window_days),
    }))
}

pub fn evaluate_slo(slo: Option<&WorkflowSlo>, signals: &HealthSignals) -> SloBreaches {
    let Some(slo) = slo else {
        return SloBreaches::default();
    };
    let has_samples = signals.total_runs >= SLO_MIN_SAMPLE_SIZE;
    let mut breaches = SloBreaches::default();
    if let Some(target) = slo.success_rate_percent
        && has_samples
    {
        let rate = (signals.success_count as f64) / (signals.total_runs.max(1) as f64) * 100.0;
        breaches.success_rate = rate < target;
    }
    if let (Some(target), Some(p95)) = (slo.p95_duration_ms, signals.p95_latency_ms)
        && has_samples
    {
        breaches.p95 = p95 > target;
    }
    breaches.any_breach = breaches.success_rate || breaches.p95;
    breaches
}

pub fn compute_health_score_value(
    facts: &WorkflowFacts,
    issues: &[ReadinessIssue],
    signals: &HealthSignals,
    slo: Option<&WorkflowSlo>,
) -> (i64, Value) {
    let (rel_score, rel_val) = compute_reliability(signals);
    let (saf_score, saf_val) = compute_safety(issues);
    let (lat_score, lat_val) = compute_latency(signals);
    let (cost_score, cost_val) = compute_cost(signals);
    let (mnt_score, mnt_val) = compute_maintainability(facts, issues, signals);
    let (ai_score, ai_val) = compute_ai_risk(facts, issues, signals);

    let overall = (rel_score as f64) * 0.30
        + (saf_score as f64) * 0.25
        + (lat_score as f64) * 0.15
        + (cost_score as f64) * 0.10
        + (mnt_score as f64) * 0.10
        + (ai_score as f64) * 0.10;
    let score = overall.round() as i64;
    let status = if score >= HEALTH_HEALTHY_FLOOR {
        "healthy"
    } else if score >= HEALTH_WARN_FLOOR {
        "warn"
    } else {
        "unhealthy"
    };

    let slo_val = match slo {
        Some(s) => {
            let breaches = evaluate_slo(Some(s), signals);
            json!({
                "slo": {
                    "successRatePercent": s.success_rate_percent.map(json_number),
                    "p95DurationMs": s.p95_duration_ms.map(json_number),
                    "mttrSeconds": s.mttr_seconds.map(json_number),
                    "budgetBlocksPerWindow": s.budget_blocks_per_window.map(json_number),
                    "stuckWaitingNodesMax": s.stuck_waiting_nodes_max.map(json_number),
                    "windowDays": s.window_days,
                },
                "breaches": {
                    "successRate": breaches.success_rate,
                    "p95": breaches.p95,
                    "anyBreach": breaches.any_breach,
                }
            })
        }
        None => Value::Null,
    };

    let payload = json!({
        "score": score,
        "status": status,
        "breakdown": {
            "aiRisk": ai_val,
            "cost": cost_val,
            "latency": lat_val,
            "maintainability": mnt_val,
            "reliability": rel_val,
            "safety": saf_val,
        },
        "signals": {
            "totalRuns": signals.total_runs,
            "successCount": signals.success_count,
            "failureCount": signals.failure_count,
            "retryCount": signals.retry_count,
            "dlqOpenCount": signals.dlq_open_count,
            "p95LatencyMs": signals.p95_latency_ms.map(json_number),
            "totalCostUsd": json_number(signals.total_cost_usd),
            "totalTokens": json_number(signals.total_tokens),
            "versionCount": signals.version_count,
        },
        "slo": slo_val,
    });
    (score, payload)
}

fn entry_json(score: i64, rationale: String, code: &str, meta: Option<Value>) -> (i64, Value) {
    let mut map = Map::new();
    map.insert("score".to_owned(), json!(score));
    map.insert("rationale".to_owned(), json!(rationale));
    map.insert("rationaleCode".to_owned(), json!(code));
    if let Some(m) = meta {
        map.insert("rationaleMeta".to_owned(), m);
    }
    (score, Value::Object(map))
}

fn compute_reliability(signals: &HealthSignals) -> (i64, Value) {
    if signals.total_runs == 0 {
        return entry_json(
            HEALTH_NEUTRAL_DEFAULT,
            "No runs yet — neutral score until execution data accrues.".to_owned(),
            "reliability.no_runs",
            None,
        );
    }
    let success_score = (signals.success_count as f64) / (signals.total_runs as f64) * 100.0;
    let dlq_penalty = ((signals.dlq_open_count * 5) as f64).min(30.0);
    let retry_penalty =
        ((signals.retry_count as f64) / (signals.total_runs as f64) * 20.0).min(20.0);
    let score = (success_score - dlq_penalty - retry_penalty)
        .round()
        .max(0.0) as i64;
    entry_json(
        score,
        format!(
            "{}/{} runs succeeded; {} open dead letters; {} retry events.",
            signals.success_count, signals.total_runs, signals.dlq_open_count, signals.retry_count
        ),
        "reliability.summary",
        Some(json!({
            "successCount": signals.success_count,
            "totalRuns": signals.total_runs,
            "dlqOpenCount": signals.dlq_open_count,
            "retryCount": signals.retry_count,
        })),
    )
}

fn compute_safety(issues: &[ReadinessIssue]) -> (i64, Value) {
    let mut fail_count = 0i64;
    let mut warn_count = 0i64;
    for issue in issues {
        match issue.severity.as_str() {
            "fail" => fail_count += 1,
            "warn" => warn_count += 1,
            _ => {}
        }
    }
    if fail_count == 0 && warn_count == 0 {
        return entry_json(
            100,
            "Readiness checks pass — no production-posture issues.".to_owned(),
            "safety.clean",
            None,
        );
    }
    let score = (100 - fail_count * 20 - warn_count * 5).max(0);
    entry_json(
        score,
        format!(
            "{fail_count} blocking + {warn_count} warning readiness findings (retries, bounds, secrets, approvals, outputs)."
        ),
        "safety.summary",
        Some(json!({
            "failCount": fail_count,
            "warnCount": warn_count,
        })),
    )
}

fn compute_latency(signals: &HealthSignals) -> (i64, Value) {
    let Some(p95) = signals.p95_latency_ms else {
        return entry_json(
            HEALTH_NEUTRAL_DEFAULT,
            "Insufficient runs to compute p95 latency — neutral score.".to_owned(),
            "latency.insufficient",
            None,
        );
    };
    let score = band_score(p95, 5_000.0, 60_000.0);
    let secs = format!("{:.1}", p95 / 1000.0);
    entry_json(
        score,
        format!(
            "p95 run duration {secs}s across {} runs.",
            signals.total_runs
        ),
        "latency.summary",
        Some(json!({
            "seconds": secs,
            "totalRuns": signals.total_runs,
        })),
    )
}

fn compute_cost(signals: &HealthSignals) -> (i64, Value) {
    if signals.total_runs == 0 || signals.total_cost_usd == 0.0 {
        return entry_json(
            HEALTH_NEUTRAL_DEFAULT,
            "No usage cost recorded yet — neutral score.".to_owned(),
            "cost.none",
            None,
        );
    }
    let cost_per_run = signals.total_cost_usd / (signals.total_runs as f64);
    let score = band_score(cost_per_run, 0.01, 1.0);
    let cpr = format!("{cost_per_run:.4}");
    let total = format!("{:.2}", signals.total_cost_usd);
    entry_json(
        score,
        format!(
            "${cpr} per run ({total} total across {} runs).",
            signals.total_runs
        ),
        "cost.summary",
        Some(json!({
            "costPerRun": cpr,
            "totalCostUsd": total,
            "totalRuns": signals.total_runs,
        })),
    )
}

fn compute_maintainability(
    facts: &WorkflowFacts,
    issues: &[ReadinessIssue],
    signals: &HealthSignals,
) -> (i64, Value) {
    let has_outputs = !issues.iter().any(|i| i.code == "workflow_missing_outputs");
    let has_multiple_versions = signals.version_count >= 2;
    let score = (if has_outputs { 50 } else { 30 }
        + if has_multiple_versions { 30 } else { 10 }
        + if facts.has_approval_node { 20 } else { 10 })
    .min(100);
    let outputs_txt = if has_outputs {
        "outputs declared"
    } else {
        "no outputs"
    };
    let ver_txt = if has_multiple_versions {
        format!("{} versions", signals.version_count)
    } else {
        "single version (no rollback target)".to_owned()
    };
    let app_txt = if facts.has_approval_node {
        "approval node present"
    } else {
        "no human gate"
    };
    entry_json(
        score,
        format!("{outputs_txt}; {ver_txt}; {app_txt}."),
        "maintainability.summary",
        Some(json!({
            "hasOutputs": has_outputs,
            "hasMultipleVersions": has_multiple_versions,
            "versionCount": signals.version_count,
            "hasApprovalNode": facts.has_approval_node,
        })),
    )
}

fn compute_ai_risk(
    facts: &WorkflowFacts,
    issues: &[ReadinessIssue],
    signals: &HealthSignals,
) -> (i64, Value) {
    if facts.ai_node_count == 0 {
        return entry_json(
            100,
            "No AI / agent nodes — no AI risk surface.".to_owned(),
            "ai_risk.no_ai",
            None,
        );
    }
    let raw_secret_count = issues
        .iter()
        .filter(|i| i.code == "raw_secret_in_config")
        .count() as i64;
    let score = (100.0
        - (facts.ai_node_count * 5) as f64
        - (signals.total_tokens / 100_000.0)
        - (raw_secret_count * 30) as f64)
        .round()
        .max(0.0) as i64;
    entry_json(
        score,
        format!(
            "{} AI/agent nodes; {:.0} tokens consumed; {} hardcoded-secret findings.",
            facts.ai_node_count, signals.total_tokens, raw_secret_count
        ),
        "ai_risk.summary",
        Some(json!({
            "aiNodeCount": facts.ai_node_count,
            "totalTokens": json_number(signals.total_tokens),
            "rawSecretCount": raw_secret_count,
        })),
    )
}

fn band_score(value: f64, low_input: f64, high_input: f64) -> i64 {
    if value <= low_input {
        return 100;
    }
    if value >= high_input {
        return 30;
    }
    let t = (value - low_input) / (high_input - low_input);
    (100.0 + t * (30.0 - 100.0)).round() as i64
}

pub fn parse_integer_number(raw: &str) -> Option<i32> {
    let val = raw.parse::<f64>().ok()?;
    if !val.is_finite() || val.trunc() != val || val < (i32::MIN as f64) || val > (i32::MAX as f64)
    {
        return None;
    }
    Some(val as i32)
}

/* --------------------- Canonicalization & Schedules ----------------------- */

pub fn canonical_workflow_document(wf: &Workflow) -> Result<Vec<u8>, serde_json::Error> {
    let mut doc = Map::new();
    doc.insert("dslVersion".to_owned(), json!(wf.dsl_version));
    doc.insert("edges".to_owned(), serde_json::to_value(&wf.edges)?);
    if !wf.id.is_empty() {
        doc.insert("id".to_owned(), json!(wf.id));
    }
    if let Some(ref inputs) = wf.inputs {
        doc.insert("inputs".to_owned(), serde_json::to_value(inputs)?);
    }
    doc.insert("metadata".to_owned(), serde_json::to_value(&wf.metadata)?);
    if !wf.name.is_empty() {
        doc.insert("name".to_owned(), json!(wf.name));
    }
    doc.insert("nodes".to_owned(), serde_json::to_value(&wf.nodes)?);
    if let Some(ref outputs) = wf.outputs {
        doc.insert("outputs".to_owned(), serde_json::to_value(outputs)?);
    }
    if let Some(ref recovery) = wf.recovery {
        doc.insert("recovery".to_owned(), serde_json::to_value(recovery)?);
    }
    if !wf.template_policy.is_empty() {
        doc.insert("templatePolicy".to_owned(), json!(wf.template_policy));
    }
    if let Some(ref ui) = wf.ui {
        doc.insert("ui".to_owned(), serde_json::to_value(ui)?);
    }
    serde_json::to_vec(&Value::Object(doc))
}

#[derive(Debug, Clone)]
pub struct ScheduleConfig {
    pub cron_expression: String,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct ScheduledNodeEntry {
    pub node_id: String,
    pub cron_expression: String,
    pub next_fire_at: DateTime<Utc>,
}

pub fn resolve_schedule_config(config: &Map<String, Value>) -> Result<ScheduleConfig, String> {
    let Some(raw_expr) = config.get("cronExpression") else {
        return Err(r#"schedule.cronExpression is required (e.g. "0 9 * * *")"#.to_owned());
    };
    let Some(expr) = raw_expr.as_str() else {
        return Err(r#"schedule.cronExpression is required (e.g. "0 9 * * *")"#.to_owned());
    };
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err(r#"schedule.cronExpression is required (e.g. "0 9 * * *")"#.to_owned());
    }
    if trimmed.split_whitespace().count() != 5 {
        return Err(format!(
            "schedule.cronExpression must be a 5-field cron expression, got: {expr}"
        ));
    }
    if let Err(err) = cron::validate(trimmed) {
        return Err(format!(
            "schedule.cronExpression must be a valid cron expression, got: {expr} ({err})"
        ));
    }
    let mut enabled = true;
    if let Some(raw_enabled) = config.get("enabled") {
        match raw_enabled.as_bool() {
            Some(b) => enabled = b,
            None => {
                let kind = match raw_enabled {
                    Value::String(_) => "string",
                    Value::Number(_) => "number",
                    Value::Bool(_) => "boolean",
                    _ => "object",
                };
                return Err(format!(
                    "schedule.enabled must be a boolean when set, got: {kind}"
                ));
            }
        }
    }
    Ok(ScheduleConfig {
        cron_expression: trimmed.to_owned(),
        enabled,
    })
}

pub fn extract_workflow_schedules(
    wf: &Workflow,
    now: DateTime<Utc>,
) -> Result<Vec<ScheduledNodeEntry>, String> {
    let mut out = Vec::new();
    for node in &wf.nodes {
        if node.node_type != "schedule" {
            continue;
        }
        let cfg = resolve_schedule_config(&node.config)
            .map_err(|e| format!("resolve schedule node {:?}: {e}", node.id))?;
        if !cfg.enabled {
            continue;
        }
        let sched = cron::parse(&cfg.cron_expression)
            .map_err(|e| format!("parse schedule node {:?}: {e}", node.id))?;
        let next = sched
            .next(now)
            .map_err(|e| format!("advance schedule node {:?}: {e}", node.id))?;
        out.push(ScheduledNodeEntry {
            node_id: node.id.clone(),
            cron_expression: cfg.cron_expression,
            next_fire_at: next,
        });
    }
    Ok(out)
}

/* --------------------- Publish Gate & Authority Helpers ------------------- */

static SECRET_REF_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\s*secret\.([A-Za-z0-9_.-]+)\s*\}\}").expect("valid secret ref regex")
});

pub fn credential_names_from_value(value: &Value) -> Vec<String> {
    let mut names = BTreeSet::new();
    if let Some(obj) = value.as_object() {
        if let Some(name) = obj.get("credential").and_then(Value::as_str)
            && !name.is_empty()
        {
            names.insert(name.to_owned());
        }
        if let Some(name) = obj
            .get("input")
            .and_then(Value::as_object)
            .and_then(|inp| inp.get("credential"))
            .and_then(Value::as_str)
            && !name.is_empty()
        {
            names.insert(name.to_owned());
        }
    }
    if let Ok(raw) = serde_json::to_string(value) {
        for cap in SECRET_REF_PATTERN.captures_iter(&raw) {
            if let Some(m) = cap.get(1) {
                names.insert(m.as_str().to_owned());
            }
        }
    }
    names.into_iter().collect()
}

pub fn step_target(config: &Map<String, Value>) -> String {
    if let Some(raw) = config.get("url").and_then(Value::as_str)
        && !raw.contains("{{")
        && let Ok(parsed) = Url::parse(raw.trim())
        && let Some(host) = parsed.host_str()
        && !host.is_empty()
    {
        return match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
    }
    config
        .get("connectionAlias")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned()
}

pub fn node_may_have_effect(node: &Node) -> bool {
    if node.node_type == "subworkflow" {
        return true;
    }
    if node.node_type == "tool" {
        return node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .is_some_and(|name| !has_builtin_tool(name) || is_write_side_tool(name));
    }
    if node.node_type == "loop"
        && node.config.get("mode").and_then(Value::as_str) == Some("for_each")
    {
        return node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .is_some_and(|name| !has_builtin_tool(name) || is_write_side_tool(name));
    }
    is_sensitive_action(node)
}

fn is_logic_node_type(t: &str) -> bool {
    matches!(
        t,
        "transform" | "condition" | "noop" | "router" | "parallel_fork" | "join" | "wait_until"
    )
}

fn is_person_node_type(t: &str) -> bool {
    matches!(t, "approval" | "human_form")
}

fn is_trigger_node_type(t: &str) -> bool {
    matches!(
        t,
        "schedule"
            | "webhook"
            | "webhook_received"
            | "email_received"
            | "file_dropped"
            | "pagerduty_incident"
            | "mcp_server_event"
    )
}

fn is_pure_tool(name: &str) -> bool {
    matches!(
        name,
        "text.uppercase"
            | "json.parse"
            | "json.pick"
            | "json.set"
            | "json.merge"
            | "csv.parse"
            | "csv.filter"
            | "csv.stringify"
            | "time.now"
            | "time.window"
    )
}

fn mentions_sensitive_value(value: &Value) -> bool {
    let raw = serde_json::to_string(value).unwrap_or_default();
    let lower = raw.to_ascii_lowercase();
    lower.contains("secret") || lower.contains("env.")
}

fn mentions_catalog_value(value: &Value) -> bool {
    let raw = serde_json::to_string(value).unwrap_or_default();
    raw.contains("catalog(")
}

fn pure_step(node: &Node) -> bool {
    let cfg = Value::Object(node.config.clone());
    if mentions_sensitive_value(&cfg) || mentions_catalog_value(&cfg) {
        return false;
    }
    if node.node_type == "tool" {
        let name = node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("");
        return is_pure_tool(name);
    }
    is_logic_node_type(&node.node_type) || is_person_node_type(&node.node_type)
}

pub fn outputs_reach_out(wf: &Workflow) -> bool {
    let Some(ref outputs) = wf.outputs else {
        return false;
    };
    let val = serde_json::to_value(outputs).unwrap_or(Value::Null);
    mentions_sensitive_value(&val) || mentions_catalog_value(&val)
}

pub fn reaches_out(wf: &Workflow) -> Vec<String> {
    let mut branches: HashSet<&str> = HashSet::new();
    for edge in &wf.edges {
        if mentions_catalog_value(&Value::String(edge.condition.clone())) {
            branches.insert(edge.from.as_str());
        }
    }
    let mut ids = Vec::new();
    for node in &wf.nodes {
        if !pure_step(node) || branches.contains(node.id.as_str()) {
            ids.push(node.id.clone());
        }
    }
    if outputs_reach_out(wf) {
        ids.push("/outputs".to_owned());
    }
    ids
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishShrink {
    pub triggers_changed: Vec<String>,
    pub steps_removed: Vec<String>,
    pub outputs_removed: Vec<String>,
}

pub fn compute_shrinks(live: &Workflow, draft: &Workflow) -> PublishShrink {
    let drafted: HashMap<&str, &Node> = draft.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut shrink = PublishShrink::default();
    let mut live_triggers: HashSet<&str> = HashSet::new();
    for node in &live.nodes {
        let next = drafted.get(node.id.as_str()).copied();
        if is_trigger_node_type(&node.node_type) {
            live_triggers.insert(node.id.as_str());
            let unchanged =
                next.is_some_and(|n| n.node_type == node.node_type && n.config == node.config);
            if !unchanged {
                shrink.triggers_changed.push(node.id.clone());
            }
            continue;
        }
        fn tool_of(n: &Node) -> &str {
            n.config.get("tool").and_then(Value::as_str).unwrap_or("")
        }
        let unchanged =
            next.is_some_and(|n| n.node_type == node.node_type && tool_of(n) == tool_of(node));
        if !unchanged {
            shrink.steps_removed.push(node.id.clone());
        }
    }
    for node in &draft.nodes {
        if is_trigger_node_type(&node.node_type) && !live_triggers.contains(node.id.as_str()) {
            shrink.triggers_changed.push(node.id.clone());
        }
    }
    if let Some(ref live_outputs) = live.outputs {
        for key in live_outputs.keys() {
            let kept = draft.outputs.as_ref().is_some_and(|d| d.contains_key(key));
            if !kept {
                shrink.outputs_removed.push(key.clone());
            }
        }
    }
    shrink.triggers_changed.sort();
    shrink.steps_removed.sort();
    shrink
}

/* ------------------------------ Write Gate -------------------------------- */

#[derive(Debug, Clone, Copy)]
pub struct WriteGate {
    pub setting: &'static str,
    pub consent: &'static str,
}

pub const MCP_WRITE_GATE: WriteGate = WriteGate {
    setting: "JANUSLY_MCP_WRITES_ENABLED",
    consent: "mcp.writeConsent",
};
pub const AGENT_WRITE_GATE: WriteGate = WriteGate {
    setting: "JANUSLY_AGENT_WRITES_ENABLED",
    consent: "ai.agentWriteConsent",
};
pub const CLIENT_WRITE_GATE: WriteGate = WriteGate {
    setting: "JANUSLY_MCP_CLIENT_WRITES_ENABLED",
    consent: "mcp.clientWriteConsent",
};
pub const MCP_CEILING_SETTING: &str = "JANUSLY_MCP_PERMISSIONS";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteGateResult {
    Allowed,
    BlockedByServer,
    BlockedByConsent,
    BlockedByCeiling,
}

impl WriteGateResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::BlockedByServer => "blocked_by_server",
            Self::BlockedByConsent => "blocked_by_consent",
            Self::BlockedByCeiling => "blocked_by_ceiling",
        }
    }

    pub fn with_ceiling(self, in_ceiling: bool) -> Self {
        if self == Self::Allowed && !in_ceiling {
            Self::BlockedByCeiling
        } else {
            self
        }
    }
}

impl WriteGate {
    pub fn check<F: Fn(&str) -> Option<String>, C: Fn(&str) -> bool>(
        self,
        lookup_env: &F,
        consented: &C,
    ) -> WriteGateResult {
        if lookup_env(self.setting).as_deref() != Some("true") {
            return WriteGateResult::BlockedByServer;
        }
        if !consented(self.consent) {
            return WriteGateResult::BlockedByConsent;
        }
        WriteGateResult::Allowed
    }

    /// Names the key behind a closed result for the refused write's audit row.
    /// `ceiling` is the actor's own key.
    pub fn refused_by(self, result: WriteGateResult, ceiling: &str) -> Option<Value> {
        let key = match result {
            WriteGateResult::Allowed => return None,
            WriteGateResult::BlockedByServer => self.setting,
            WriteGateResult::BlockedByConsent => self.consent,
            WriteGateResult::BlockedByCeiling => ceiling,
        };
        Some(json!({ "result": result.as_str(), "key": key }))
    }
}

pub const CEILING_STEP_OPT_IN: &str = "allowWriteTools";
pub const CEILING_APPROVAL: &str = "approvalOnEveryPath";

/// The agent step's own key that keeps it from writing, or `None` when it may
/// write once both gate keys are on.
pub fn agent_step_ceiling(wf: &Workflow, node: &Node) -> Option<&'static str> {
    if !agent_step_opted_in(node) {
        Some(CEILING_STEP_OPT_IN)
    } else if !agent_step_writes(wf, node) {
        Some(CEILING_APPROVAL)
    } else {
        None
    }
}

/// Reads the authored config: a rendered template must never mint the opt-in.
pub fn agent_step_opted_in(node: &Node) -> bool {
    node.config
        .get("allowWriteTools")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && matches!(node.node_type.as_str(), "agent" | "multi_agent")
}

pub fn agent_step_writes(wf: &Workflow, node: &Node) -> bool {
    agent_step_opted_in(node) && has_approval_ancestor(wf, &node.id, &mut HashMap::new())
}

const MCP_WRITE_TOOLS: &[(&str, &str)] = &[
    ("dlq.redrive", "dlq.replay"),
    ("recovery.cases.apply", "recovery.write"),
    ("recovery.cases.diagnose", "recovery.write"),
    ("recovery.cases.validate", "recovery.write"),
    ("runs.cancel", "runs.cancel"),
    ("runs.start", "runs.start"),
    ("workflows.deactivate", "workflows.write"),
    ("workflows.pause", "workflows.write"),
    ("workflows.publish", "workflows.write"),
    ("workflows.reactivate", "workflows.write"),
    ("workflows.resume", "workflows.write"),
    ("workflows.rollback", "workflows.write"),
    ("workflows.save", "workflows.write"),
];

pub fn mcp_write_tools(
    permissions: &HashSet<String>,
    allowed_tools: Option<&HashSet<&str>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for &(tool, perm) in MCP_WRITE_TOOLS {
        if permissions.contains(perm) && allowed_tools.is_none_or(|set| set.contains(tool)) {
            out.push(tool.to_owned());
        }
    }
    out
}

pub fn ceiling_permissions(capabilities: &[Capability]) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    for cap in capabilities {
        let perms: &[&str] = match cap {
            Capability::Read => &[
                "workflows.read",
                "runs.read",
                "dlq.read",
                "recovery.read",
                "credentials.read",
            ],
            Capability::Propose | Capability::Publish => &["workflows.write"],
            Capability::Test => &["runs.start"],
            Capability::Operate => &[
                "runs.start",
                "runs.cancel",
                "dlq.replay",
                "workflows.write",
                "recovery.write",
            ],
            Capability::Report => &[],
        };
        for &p in perms {
            out.insert(p);
        }
    }
    out
}

pub fn ceiling_tools(capabilities: &[Capability]) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    for cap in capabilities {
        let tools: &[&str] = match cap {
            Capability::Read => &[
                "agent.info",
                "catalog.describe",
                "catalog.list_types",
                "catalog.lookup",
                "workflows.list",
                "workflows.get",
                "workflows.assure",
                "workflows.validate",
                "runs.list",
                "runs.status",
                "runs.inspect",
                "runs.output",
                "dlq.list",
                "operations.brief",
                "recovery.cases.inspect",
                "drafts.get",
                "drafts.list",
                "qualifications.get",
                "publish.status",
            ],
            Capability::Propose => &["drafts.save", "credentials.request", "sessions.to_draft"],
            Capability::Test => &["workflows.test", "workflows.qualify"],
            Capability::Publish => &["workflows.publish"],
            Capability::Operate => &[
                "runs.start",
                "runs.cancel",
                "dlq.redrive",
                "workflows.rollback",
                "workflows.deactivate",
                "workflows.reactivate",
                "workflows.pause",
                "workflows.resume",
                "recovery.cases.diagnose",
                "recovery.cases.validate",
                "recovery.cases.apply",
            ],
            Capability::Report => &[],
        };
        for &t in tools {
            out.insert(t);
        }
    }
    out
}

pub fn stdio_org<F: Fn(&str) -> Option<String>>(lookup_env: &F) -> String {
    lookup_env("JANUSLY_ORG")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_owned())
}

pub fn parse_permission_ceiling(raw: &str) -> Result<HashSet<String>, String> {
    let defaults = ["workflows.read", "runs.read", "dlq.read", "recovery.read"];
    let values: Vec<&str> = if raw.trim().is_empty() {
        defaults.to_vec()
    } else {
        raw.split([',', ' ', '\n', '\t'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    };
    let mut permissions = HashSet::with_capacity(values.len());
    for value in values {
        if !is_permission(value) {
            return Err(format!(
                "invalid configuration: {MCP_CEILING_SETTING} contains an unknown permission"
            ));
        }
        permissions.insert(value.to_owned());
    }
    Ok(permissions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_workflow_accepts_valid_and_rejects_nulls() {
        let valid = br#"{"nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]}"#;
        let wf = parse_workflow(valid).expect("valid workflow");
        assert_eq!(wf.dsl_version, "1.0");
        assert_eq!(wf.nodes.len(), 1);
        assert_eq!(wf.edges.len(), 0);

        let with_null =
            br#"{"nodes":[{"id":"a","type":"noop","label":null,"config":{}}],"edges":[]}"#;
        let issues = parse_workflow(with_null).unwrap_err();
        assert_eq!(issues[0].code, CODE_INVALID_CONTRACT);
        assert!(issues[0].message.contains("nodes.0.label"));
    }

    #[test]
    fn readiness_checks_retry_secrets_and_approval_dominator() {
        let wf = parse_workflow(
            br#"{
                "nodes":[
                    {"id":"start","type":"noop","config":{}},
                    {"id":"gate","type":"approval","config":{}},
                    {"id":"fetch","type":"http","config":{"url":"https://example.com","method":"GET","apiKey":"literal-val"}},
                    {"id":"post","type":"tool","config":{"tool":"slack.post","resultPolicy":"envelope"}}
                ],
                "edges":[
                    {"from":"start","to":"gate"},
                    {"from":"gate","to":"post"},
                    {"from":"start","to":"post"}
                ]
            }"#,
        )
        .unwrap();
        let res = check_workflow_readiness(&wf, &ReadinessOptions::default());
        assert_eq!(res.status, "fail");
        let codes: Vec<&str> = res.issues.iter().map(|i| i.code.as_str()).collect();
        assert!(codes.contains(&"http_missing_bounds"));
        assert!(codes.contains(&"external_node_missing_retry"));
        assert!(codes.contains(&"raw_secret_in_config"));
        assert!(codes.contains(&"tool_result_policy_missing"));
        // Bypass edge start->post means gate does not dominate post.
        assert!(codes.contains(&"sensitive_action_missing_approval"));
        assert!(codes.contains(&"workflow_missing_outputs"));
    }

    #[test]
    fn health_score_neutral_defaults_and_slo_breaches() {
        let facts = WorkflowFacts::default();
        let signals = HealthSignals {
            version_count: 1,
            ..Default::default()
        };
        let (score, val) = compute_health_score_value(&facts, &[], &signals, None);
        assert_eq!(score, 86);
        assert_eq!(val["status"], "healthy");

        let slo = WorkflowSlo {
            success_rate_percent: Some(95.0),
            p95_duration_ms: Some(1000.0),
            mttr_seconds: None,
            budget_blocks_per_window: None,
            stuck_waiting_nodes_max: None,
            window_days: Some(7),
        };
        let bad_signals = HealthSignals {
            total_runs: 10,
            success_count: 8,
            failure_count: 2,
            p95_latency_ms: Some(2500.0),
            ..Default::default()
        };
        let breaches = evaluate_slo(Some(&slo), &bad_signals);
        assert!(breaches.success_rate);
        assert!(breaches.p95);
        assert!(breaches.any_breach);
    }

    #[test]
    fn publishgate_reaches_out_shrinks_and_writegate() {
        let live = parse_workflow(
            br#"{
                "nodes":[
                    {"id":"t1","type":"schedule","config":{"cronExpression":"0 9 * * *"}},
                    {"id":"step1","type":"http","config":{"method":"POST","url":"https://api.example.com/v1","credential":"crm"}},
                    {"id":"pure","type":"tool","config":{"tool":"text.uppercase","input":{"value":"hi"}}}
                ],
                "edges":[{"from":"t1","to":"step1"},{"from":"step1","to":"pure"}],
                "outputs":{"a":"{{context.pure.output.value}}","b":"ok"}
            }"#,
        )
        .unwrap();
        let draft = parse_workflow(
            br#"{
                "nodes":[
                    {"id":"t1","type":"schedule","config":{"cronExpression":"0 10 * * *"}},
                    {"id":"step1","type":"http","config":{"method":"POST","url":"https://api.example.com/v1","credential":"crm"}}
                ],
                "edges":[{"from":"t1","to":"step1"}],
                "outputs":{"a":"{{context.step1.output.body}}"}
            }"#,
        )
        .unwrap();

        assert_eq!(reaches_out(&live), vec!["t1", "step1"]);
        assert_eq!(step_target(&live.nodes[1].config), "api.example.com");
        assert!(node_may_have_effect(&live.nodes[1]));
        assert!(!node_may_have_effect(&live.nodes[2]));
        assert_eq!(
            credential_names_from_value(&Value::Object(live.nodes[1].config.clone())),
            vec!["crm"]
        );

        let shrink = compute_shrinks(&live, &draft);
        assert_eq!(shrink.triggers_changed, vec!["t1"]);
        assert_eq!(shrink.steps_removed, vec!["pure"]);
        assert_eq!(shrink.outputs_removed, vec!["b"]);

        let env_off = |_: &str| None;
        let env_on = |_: &str| Some("true".to_owned());
        assert_eq!(
            MCP_WRITE_GATE.check(&env_off, &|_| true),
            WriteGateResult::BlockedByServer
        );
        assert_eq!(
            MCP_WRITE_GATE.check(&env_on, &|_| false),
            WriteGateResult::BlockedByConsent
        );
        assert_eq!(
            MCP_WRITE_GATE.check(&env_on, &|_| true).with_ceiling(false),
            WriteGateResult::BlockedByCeiling
        );
        let perms = parse_permission_ceiling("runs.start,runs.cancel,runs.read").unwrap();
        assert_eq!(
            mcp_write_tools(&perms, None),
            vec!["runs.cancel", "runs.start"]
        );
        assert!(parse_permission_ceiling("runs.read,made.up").is_err());
    }
}
