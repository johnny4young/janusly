use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::LazyLock;

use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::grammar::{
    Scope, domain_validator, evaluate_expression, is_sensitive_key, stored_domain_validator,
    validate_stored_expression, validate_template_calls,
};
use crate::tool_validation::{
    HttpConfigErrorKind, bounded_whole_number, resolve_http_node_config,
    validate_tool_input_partial, validate_tool_input_strict,
};
use crate::workflow::{
    DomainIssue, Edge, InputSchema, Node, RESULT_POLICY_ENVELOPE, RESULT_POLICY_REQUIRE_OK,
    ReadinessOptions, RecoveryContract, Workflow, check_workflow_readiness, is_sensitive_action,
    parse_workflow, resolve_schedule_config, valid_input_schema_shape,
};

pub const MAX_WORKFLOW_NODES: usize = 500;
pub const MAX_WORKFLOW_EDGES: usize = 1_000;
pub const CODE_NODE_TYPE_NOT_EXECUTABLE: &str = "node_type_not_executable";

pub const VERSION_SOURCE_EDITOR: &str = "editor";
pub const VERSION_SOURCE_MCP: &str = "mcp";
pub const VERSION_SOURCE_AI_APPLY: &str = "ai_apply";
pub const VERSION_SOURCE_ROLLBACK: &str = "rollback";
pub const VERSION_SOURCE_RECOVERY: &str = "recovery";

pub fn is_valid_version_save_source(source: &str) -> bool {
    matches!(
        source,
        VERSION_SOURCE_EDITOR | VERSION_SOURCE_AI_APPLY | VERSION_SOURCE_RECOVERY
    )
}

pub fn is_platform_node_type(t: &str) -> bool {
    matches!(
        t,
        "http"
            | "condition"
            | "tool"
            | "agent"
            | "multi_agent"
            | "agent_reflection"
            | "loop"
            | "router"
            | "router_llm"
            | "transform"
            | "ai"
            | "webhook"
            | "approval"
            | "human_form"
            | "noop"
            | "subworkflow"
            | "wait_until"
            | "parallel_fork"
            | "join"
            | "schedule"
            | "mcp_tool"
            | "webhook_received"
            | "email_received"
            | "file_dropped"
            | "mcp_server_event"
            | "pagerduty_incident"
    )
}

pub fn is_executable_node_type(t: &str) -> bool {
    matches!(
        t,
        "noop"
            | "transform"
            | "condition"
            | "http"
            | "wait_until"
            | "webhook"
            | "approval"
            | "human_form"
            | "tool"
            | "parallel_fork"
            | "join"
            | "loop"
            | "webhook_received"
            | "router"
            | "router_llm"
            | "ai"
            | "agent"
            | "multi_agent"
            | "mcp_tool"
            | "pagerduty_incident"
            | "email_received"
            | "file_dropped"
            | "mcp_server_event"
            | "subworkflow"
            | "schedule"
    )
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidationResult {
    pub valid: bool,
    pub issues: Vec<DomainIssue>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ValidationOptions {
    pub allow_incomplete_tool_inputs: bool,
    pub stored_workflow: bool,
}

static QUOTED_LITERAL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'[^']*'|"[^"]*""#).expect("valid quoted pattern"));
static INPUTS_SCOPE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\binputs(\.|\[)").expect("valid inputs scope"));
static GRAMMAR_CALL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:catalog|coalesce)\(").expect("valid grammar call"));
static TEMPLATE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{[^}]*\}\}").expect("valid template pattern"));
static CATALOG_CALL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bcatalog\(").expect("valid catalog call"));
static PROMPT_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$").expect("valid prompt name"));
static WEBHOOK_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+$").expect("valid webhook key"));
static EMAIL_ALIAS_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._+-]+$").expect("valid email alias"));
static DEDUPE_SEG_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_-]+$").expect("valid dedupe seg"));
static APPROVAL_INSTANT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?(Z|([+-])(\d{2}):(\d{2}))$")
        .expect("valid instant regex")
});
static WAIT_ISO_DURATION_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^P(?:(\d+(?:\.\d+)?)Y)?(?:(\d+(?:\.\d+)?)M)?(?:(\d+(?:\.\d+)?)D)?(?:T(?:(\d+(?:\.\d+)?)H)?(?:(\d+(?:\.\d+)?)M)?(?:(\d+(?:\.\d+)?)S)?)?$")
        .expect("valid duration regex")
});

fn issue(code: &str, message: impl Into<String>) -> DomainIssue {
    DomainIssue {
        code: code.to_owned(),
        message: message.into(),
        node_id: None,
        edge_id: None,
    }
}

fn node_issue(code: &str, message: impl Into<String>, node_id: &str) -> DomainIssue {
    DomainIssue {
        code: code.to_owned(),
        message: message.into(),
        node_id: Some(node_id.to_owned()),
        edge_id: None,
    }
}

fn edge_issue(code: &str, message: impl Into<String>, edge_id: &str) -> DomainIssue {
    DomainIssue {
        code: code.to_owned(),
        message: message.into(),
        node_id: None,
        edge_id: Some(edge_id.to_owned()),
    }
}

/* --------------------- Top-Level Entry Points ----------------------------- */

pub fn validate_workflow(wf: &Workflow) -> ValidationResult {
    validate_with_options(wf, ValidationOptions::default())
}

pub fn validate_workflow_stored(wf: &Workflow) -> ValidationResult {
    validate_with_options(
        wf,
        ValidationOptions {
            allow_incomplete_tool_inputs: false,
            stored_workflow: true,
        },
    )
}

pub fn validate_workflow_draft(wf: &Workflow) -> ValidationResult {
    validate_with_options(
        wf,
        ValidationOptions {
            allow_incomplete_tool_inputs: true,
            stored_workflow: false,
        },
    )
}

fn validate_with_options(wf: &Workflow, options: ValidationOptions) -> ValidationResult {
    if wf.nodes.len() > MAX_WORKFLOW_NODES || wf.edges.len() > MAX_WORKFLOW_EDGES {
        return ValidationResult {
            valid: false,
            issues: vec![issue(
                "workflow_too_large",
                format!(
                    "Workflow has {} nodes and {} edges; the limit is {MAX_WORKFLOW_NODES} nodes and {MAX_WORKFLOW_EDGES} edges.",
                    wf.nodes.len(),
                    wf.edges.len()
                ),
            )],
        };
    }

    let valid_expr: fn(&str) -> (bool, String) = if options.stored_workflow {
        stored_domain_validator
    } else {
        domain_validator
    };

    let mut issues: Vec<DomainIssue> = Vec::new();
    validate_semantic_contract_dag(wf, valid_expr, &mut issues);

    if wf.nodes.is_empty() {
        issues.push(issue(
            "empty_workflow",
            "Workflow must include at least one node",
        ));
    }

    let all_node_ids: HashSet<&str> = wf.nodes.iter().map(|n| n.id.as_str()).collect();
    let mut outgoing: HashMap<&str, HashSet<&str>> = HashMap::new();
    for e in &wf.edges {
        outgoing
            .entry(e.from.as_str())
            .or_default()
            .insert(e.to.as_str());
    }

    let mut seen_node_ids: HashSet<&str> = HashSet::with_capacity(wf.nodes.len());
    for node in &wf.nodes {
        if !seen_node_ids.insert(node.id.as_str()) {
            issues.push(node_issue(
                "duplicate_node_id",
                format!("Duplicate node id: {}", node.id),
                &node.id,
            ));
        }
        if node.id == "input" {
            issues.push(node_issue(
                "node_id_reserved",
                r#"Node id "input" is reserved for the run input (context.input)"#,
                &node.id,
            ));
        }
        if !is_platform_node_type(&node.node_type) {
            issues.push(node_issue(
                "unsupported_node_type",
                format!("Unsupported node type: {}", node.node_type),
                &node.id,
            ));
        } else if !is_executable_node_type(&node.node_type) {
            issues.push(node_issue(
                CODE_NODE_TYPE_NOT_EXECUTABLE,
                format!(
                    "Node type {:?} is not executable by this backend yet",
                    node.node_type
                ),
                &node.id,
            ));
        }
        if let Some(retry) = node.config.get("retry")
            && let Err(msg) = validate_retry_policy(retry)
        {
            issues.push(node_issue("retry_invalid_config", msg, &node.id));
        }

        validate_node_by_type(
            wf,
            node,
            options,
            valid_expr,
            &all_node_ids,
            &outgoing,
            &mut issues,
        );
    }

    for (idx, edge) in wf.edges.iter().enumerate() {
        let eid = if edge.id.is_empty() {
            format!("edge_{idx}")
        } else {
            edge.id.clone()
        };
        if !seen_node_ids.contains(edge.from.as_str()) {
            issues.push(edge_issue(
                "edge_invalid_from",
                format!("Edge source does not exist: {}", edge.from),
                &eid,
            ));
        }
        if !seen_node_ids.contains(edge.to.as_str()) {
            issues.push(edge_issue(
                "edge_invalid_to",
                format!("Edge target does not exist: {}", edge.to),
                &eid,
            ));
        }
        if edge.on_error && !edge.condition.is_empty() {
            issues.push(edge_issue(
                "edge_on_error_condition",
                "An on-error edge cannot also carry a condition — it already fires only when the source node fails",
                &eid,
            ));
        }
        if !edge.condition.is_empty() {
            let (ok, msg) = valid_expr(&edge.condition);
            if !ok {
                let message = if msg.is_empty() {
                    "Invalid edge condition".to_owned()
                } else {
                    msg
                };
                issues.push(edge_issue("edge_invalid_condition", message, &eid));
            }
            let stripped = QUOTED_LITERAL_PATTERN.replace_all(&edge.condition, "");
            if INPUTS_SCOPE_PATTERN.is_match(&stripped) {
                issues.push(edge_issue(
                    "edge_condition_inputs_scope",
                    "Edge conditions cannot reference inputs.* (node config does not exist on an edge) — use context.input.* for the run input or context.<nodeId>.output.* for a step's output",
                    &eid,
                ));
            }
        }
    }

    if let Some(ref inputs) = wf.inputs {
        for (path, problem) in invalid_input_defaults(inputs, "$") {
            issues.push(issue(
                "input_default_type_mismatch",
                format!("Declared default for {path} {problem}"),
            ));
        }
    }

    if has_cycle(&wf.nodes, &wf.edges) {
        issues.push(issue("cycle_detected", "Workflow graph contains a cycle"));
    }

    let incoming: HashSet<&str> = wf.edges.iter().map(|e| e.to.as_str()).collect();
    let has_start = wf.nodes.iter().any(|n| !incoming.contains(n.id.as_str()));
    if !wf.nodes.is_empty() && !has_start {
        issues.push(issue(
            "missing_start_node",
            "Workflow must have at least one start node",
        ));
    }

    if !options.stored_workflow {
        for node in &wf.nodes {
            if let Err(err) = validate_template_calls(&Value::Object(node.config.clone())) {
                issues.push(node_issue(
                    "template_call_invalid",
                    format!("Node {}: {err}", node.id),
                    &node.id,
                ));
            }
        }
        if let Some(ref outputs) = wf.outputs {
            for (key, val) in outputs {
                if let Err(err) = validate_template_calls(&Value::String(val.clone())) {
                    issues.push(issue(
                        "template_call_invalid",
                        format!("Output {key}: {err}"),
                    ));
                }
            }
        }
    }

    ValidationResult {
        valid: issues.is_empty(),
        issues,
    }
}

/* --------------------- Per-Type Node Validators --------------------------- */

#[allow(clippy::too_many_arguments)]
fn validate_node_by_type(
    wf: &Workflow,
    node: &Node,
    options: ValidationOptions,
    valid_expr: fn(&str) -> (bool, String),
    all_node_ids: &HashSet<&str>,
    outgoing: &HashMap<&str, HashSet<&str>>,
    issues: &mut Vec<DomainIssue>,
) {
    match node.node_type.as_str() {
        "http" => {
            if let Err(err) = resolve_http_node_config(&node.config, true) {
                let code = if err.kind == HttpConfigErrorKind::MissingUrl {
                    "http_missing_url"
                } else {
                    "http_invalid_config"
                };
                issues.push(node_issue(code, err.message, &node.id));
            }
        }
        "tool" => validate_tool_node(node, options, issues),
        "subworkflow" => validate_subworkflow_node(wf, node, issues),
        "router" | "router_llm" => validate_router_node(node, all_node_ids, outgoing, issues),
        "condition" => validate_condition_node(node, valid_expr, issues),
        "transform" => {
            let ok = node
                .config
                .get("mapping")
                .and_then(Value::as_object)
                .is_some_and(|m| !m.is_empty());
            if !ok {
                issues.push(node_issue(
                    "transform_missing_mapping",
                    "Transform node requires a non-empty config.mapping object",
                    &node.id,
                ));
            }
        }
        "schedule" => {
            if let Err(msg) = resolve_schedule_config(&node.config) {
                issues.push(node_issue("schedule_invalid_cron", msg, &node.id));
            }
        }
        "human_form" => validate_human_form_node(node, issues),
        "ai" => validate_ai_node(node, issues),
        "agent" => validate_agent_node(node, options, issues),
        "multi_agent" => validate_multi_agent_node(node, options, issues),
        "loop" => validate_loop_node(node, issues),
        "parallel_fork" => {
            if let Err(msg) = validate_parallel_fork_branches(&node.config) {
                issues.push(node_issue("parallel_fork_invalid_branches", msg, &node.id));
            }
        }
        "join" => {
            if let Err(msg) = validate_join_sources(&node.config) {
                issues.push(node_issue("join_invalid_sources", msg, &node.id));
            }
        }
        "webhook_received" | "email_received" | "file_dropped" | "mcp_server_event"
        | "pagerduty_incident" => {
            if let Err(msg) = validate_trigger_config(&node.node_type, &node.config) {
                issues.push(node_issue("trigger_invalid_config", msg, &node.id));
            }
        }
        "approval" => {
            let mut err = validate_approval_waiting_config(&node.config, Utc::now());
            if err.is_ok() && !options.stored_workflow {
                err = approval_nudge_floor_error(&node.config);
            }
            if let Err((code, msg)) = err {
                issues.push(node_issue(code, msg, &node.id));
            }
        }
        "wait_until" => {
            if let Err((code, msg)) = validate_wait_until_config(&node.config) {
                issues.push(node_issue(code, msg, &node.id));
            }
        }
        _ => {}
    }
}

fn call_tool_validator(
    tool_name: &str,
    input: &Map<String, Value>,
    strict: bool,
) -> Result<(), String> {
    if strict {
        validate_tool_input_strict(tool_name, input)
    } else {
        validate_tool_input_partial(tool_name, input)
    }
}

fn validate_tool_node(node: &Node, options: ValidationOptions, issues: &mut Vec<DomainIssue>) {
    let tool_name = node
        .config
        .get("tool")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if let Some(policy) = node.config.get("resultPolicy")
        && policy.as_str() != Some(RESULT_POLICY_REQUIRE_OK)
        && policy.as_str() != Some(RESULT_POLICY_ENVELOPE)
    {
        issues.push(node_issue(
            "tool_invalid_input",
            "Tool node config.resultPolicy must be require_ok or envelope",
            &node.id,
        ));
    }
    if tool_name.is_empty() {
        issues.push(node_issue(
            "tool_missing_name",
            "Tool node requires config.tool",
            &node.id,
        ));
        return;
    }
    let empty_map = Map::new();
    let input = match node.config.get("input") {
        None => Some(&empty_map),
        Some(Value::Object(map)) => Some(map),
        Some(_) => {
            issues.push(node_issue(
                "tool_invalid_input",
                "Tool node config.input must be an object",
                &node.id,
            ));
            None
        }
    };
    if let Some(inp) = input
        && let Err(msg) = call_tool_validator(tool_name, inp, !options.allow_incomplete_tool_inputs)
    {
        issues.push(node_issue("tool_invalid_input", msg, &node.id));
    }
}

fn validate_subworkflow_node(wf: &Workflow, node: &Node, issues: &mut Vec<DomainIssue>) {
    let wf_id = node
        .config
        .get("workflowId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if wf_id.is_empty() {
        issues.push(node_issue(
            "subworkflow_missing_workflow",
            "Subworkflow node requires config.workflowId",
            &node.id,
        ));
    } else if !wf.id.is_empty() && wf_id == wf.id {
        issues.push(node_issue(
            "subworkflow_self_reference",
            "A workflow cannot call itself directly",
            &node.id,
        ));
    }
    if let Some(ver) = node.config.get("version")
        && bounded_whole_number(ver, 1, 2_147_483_647).is_none()
    {
        issues.push(node_issue(
            "subworkflow_invalid_version",
            "Subworkflow config.version must be an integer between 1 and 2147483647",
            &node.id,
        ));
    }
}

fn validate_router_node(
    node: &Node,
    all_node_ids: &HashSet<&str>,
    outgoing: &HashMap<&str, HashSet<&str>>,
    issues: &mut Vec<DomainIssue>,
) {
    let candidates = node.config.get("candidates").and_then(Value::as_array);
    if let Some(entries) = candidates {
        let out_set = outgoing.get(node.id.as_str());
        for cand in entries {
            let Some(entry) = cand.as_object() else {
                continue;
            };
            let cid = entry
                .get("nodeId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    entry
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("");
            if cid.is_empty() {
                continue;
            }
            if !all_node_ids.contains(cid) {
                issues.push(node_issue(
                    "router_candidate_unknown",
                    format!("Router candidate does not exist: {cid}"),
                    &node.id,
                ));
            } else if !out_set.is_some_and(|s| s.contains(cid)) {
                issues.push(node_issue(
                    "router_candidate_not_successor",
                    format!(
                        "Router candidate {cid:?} must be a direct successor (add an edge {} → {cid}) or the decision cannot route",
                        node.id
                    ),
                    &node.id,
                ));
            }
        }
    }

    match candidates {
        None => {
            issues.push(node_issue(
                "router_missing_candidates",
                format!(
                    "{} node requires a non-empty config.candidates array",
                    node.node_type
                ),
                &node.id,
            ));
        }
        Some(entries) if entries.is_empty() => {
            issues.push(node_issue(
                "router_missing_candidates",
                format!(
                    "{} node requires a non-empty config.candidates array",
                    node.node_type
                ),
                &node.id,
            ));
        }
        Some(entries) => {
            for (idx, cand) in entries.iter().enumerate() {
                let Some(entry) = cand.as_object() else {
                    issues.push(node_issue(
                        "router_invalid_candidate",
                        format!(
                            "{} candidate at index {idx} must be an object",
                            node.node_type
                        ),
                        &node.id,
                    ));
                    continue;
                };
                let cid = entry
                    .get("nodeId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        entry
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("");
                if cid.is_empty() {
                    issues.push(node_issue(
                        "router_candidate_missing_node_id",
                        format!(
                            "{} candidate at index {idx} must have a non-empty nodeId (legacy \"id\" also accepted)",
                            node.node_type
                        ),
                        &node.id,
                    ));
                    continue;
                }
                if !all_node_ids.contains(cid) {
                    issues.push(node_issue(
                        "router_candidate_unknown_node_id",
                        format!(
                            "{} candidate at index {idx} references an unknown node: {cid}",
                            node.node_type
                        ),
                        &node.id,
                    ));
                }
            }
        }
    }
}

fn is_js_falsy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Bool(b)) => !b,
        Some(Value::Number(n)) => n.as_f64().is_none_or(|f| f == 0.0),
        _ => false,
    }
}

fn js_coerce_string(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Null) | None => "<nil>".to_owned(),
        Some(other) => other.to_string(),
    }
}

fn templated_catalog_call(expression: &str) -> bool {
    let templates: Vec<&str> = TEMPLATE_PATTERN
        .find_iter(expression)
        .map(|m| m.as_str())
        .collect();
    if templates.is_empty() {
        return false;
    }
    let without_tpl = TEMPLATE_PATTERN.replace_all(expression, "");
    let rest = QUOTED_LITERAL_PATTERN.replace_all(&without_tpl, "");
    CATALOG_CALL_PATTERN.is_match(&rest)
        || templates.iter().any(|t| CATALOG_CALL_PATTERN.is_match(t))
}

fn validate_condition_node(
    node: &Node,
    valid_expr: fn(&str) -> (bool, String),
    issues: &mut Vec<DomainIssue>,
) {
    let raw = node.config.get("expression");
    if is_js_falsy(raw) {
        issues.push(node_issue(
            "condition_missing_expression",
            "Condition node requires config.expression",
            &node.id,
        ));
    } else {
        let expr = js_coerce_string(raw);
        let (ok, msg) = valid_expr(&expr);
        if !ok {
            let message = if msg.is_empty() {
                "Invalid condition expression".to_owned()
            } else {
                msg
            };
            issues.push(node_issue(
                "condition_invalid_expression",
                message,
                &node.id,
            ));
        }
    }
    if templated_catalog_call(&js_coerce_string(raw)) {
        issues.push(node_issue(
            "condition_invalid_expression",
            r#"A condition cannot mix {{...}} with catalog(). Pass the path directly, for example catalog("service", context.input.s)"#,
            &node.id,
        ));
    }
}

pub fn parse_input_schema_value(val: Option<&Value>) -> Option<InputSchema> {
    let v = val?;
    let schema: InputSchema = serde_json::from_value(v.clone()).ok()?;
    if !valid_input_schema_shape(&schema) {
        return None;
    }
    Some(schema)
}

fn validate_human_form_node(node: &Node, issues: &mut Vec<DomainIssue>) {
    let Some(schema) = parse_input_schema_value(node.config.get("schema")) else {
        issues.push(node_issue(
            "human_form_invalid_schema",
            "Human form node requires a valid config.schema",
            &node.id,
        ));
        return;
    };
    if schema.schema_type == "object" && schema.properties.is_empty() {
        issues.push(node_issue(
            "human_form_empty_schema",
            "Human form node requires at least one field in config.schema.properties",
            &node.id,
        ));
        return;
    }
    if let Some(init) = node.config.get("initialValues") {
        let errs = validate_input_value(&schema, init, "$");
        if !errs.is_empty() {
            issues.push(node_issue(
                "human_form_invalid_initial_values",
                format!(
                    "Human form config.initialValues does not satisfy config.schema: {}",
                    errs.join("; ")
                ),
                &node.id,
            ));
        }
    }
}

fn validate_prompt_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.chars().count() > 128 || !PROMPT_NAME_PATTERN.is_match(name) {
        return Err("prompt name must be 1..128 characters, start with a letter or number, and contain only letters, numbers, dot, underscore, or hyphen".to_owned());
    }
    Ok(())
}

fn resolve_prompt_reference(
    config: &Map<String, Value>,
    field: &str,
) -> (bool, Result<(), String>) {
    let Some(raw) = config.get(field) else {
        return (false, Ok(()));
    };
    let Some(ref_obj) = raw.as_object() else {
        return (
            true,
            Err(format!("{field} must be an object with a non-empty name")),
        );
    };
    let name = ref_obj.get("name").and_then(Value::as_str).unwrap_or("");
    if name.trim().is_empty() {
        return (
            true,
            Err(format!("{field}.name must be a non-empty string")),
        );
    }
    if let Err(err) = validate_prompt_name(name) {
        return (true, Err(format!("{field}.name: {err}")));
    }
    if let Some(raw_ver) = ref_obj.get("version")
        && bounded_whole_number(raw_ver, 1, 2_147_483_647).is_none()
    {
        return (
            true,
            Err(format!(
                "{field}.version must be an integer between 1 and 2147483647"
            )),
        );
    }
    (true, Ok(()))
}

fn resolve_prompt_variables(config: &Map<String, Value>) -> Result<(), String> {
    let Some(raw) = config.get("variables") else {
        return Ok(());
    };
    let Some(values) = raw.as_object() else {
        return Err("variables must be an object with string values".to_owned());
    };
    for (k, v) in values {
        if !v.is_string() {
            return Err(format!("variables[{k:?}] must be a string"));
        }
    }
    Ok(())
}

fn validate_ai_node(node: &Node, issues: &mut Vec<DomainIssue>) {
    let prompt = node
        .config
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (ref_present, ref_res) = resolve_prompt_reference(&node.config, "promptRef");
    if let Err(msg) = ref_res {
        issues.push(node_issue("ai_invalid_prompt_ref", msg, &node.id));
    }
    if let Err(msg) = resolve_prompt_variables(&node.config) {
        issues.push(node_issue("ai_invalid_prompt_variables", msg, &node.id));
    }
    if prompt.trim().is_empty() && !ref_present {
        issues.push(node_issue(
            "ai_missing_prompt",
            "AI node requires config.prompt or config.promptRef",
            &node.id,
        ));
    }
    if let Some(schema) = node.config.get("outputSchema")
        && parse_input_schema_value(Some(schema)).is_none()
    {
        issues.push(node_issue(
            "ai_invalid_output_schema",
            "AI node config.outputSchema must use the supported JSON Schema subset",
            &node.id,
        ));
    }
}

/* --------------------- Agent & Multi-Agent Config ------------------------- */

fn validate_agent_runtime_config(
    config: &Map<String, Value>,
) -> Result<(), (&'static str, String)> {
    if let Some(raw) = config.get("planner") {
        match raw.as_str() {
            Some("" | "rules" | "ai") => {}
            _ => {
                return Err((
                    "agent_invalid_planner",
                    "agent planner must be rules or ai".to_owned(),
                ));
            }
        }
    }
    if let Some(raw) = config.get("maxSteps")
        && bounded_whole_number(raw, 1, 50).is_none()
    {
        return Err((
            "agent_invalid_max_steps",
            "agent maxSteps must be an integer between 1 and 50".to_owned(),
        ));
    }
    if let Some(raw) = config.get("timeoutMs")
        && bounded_whole_number(raw, 1, 600_000).is_none()
    {
        return Err((
            "agent_invalid_timeout",
            "agent timeoutMs must be an integer between 1 and 600000".to_owned(),
        ));
    }
    for field in ["reflection", "allowWriteTools"] {
        if let Some(raw) = config.get(field)
            && !raw.is_boolean()
        {
            return Err((
                "agent_invalid_boolean",
                format!("agent {field} must be a boolean"),
            ));
        }
    }
    for field in [
        "name", "role", "persona", "tool", "value", "text", "path", "url", "method", "model",
    ] {
        if let Some(raw) = config.get(field)
            && !raw.is_null()
            && !raw.is_string()
        {
            return Err((
                "agent_invalid_config",
                format!("agent {field} must be a string"),
            ));
        }
    }
    let (_, ref_res) = resolve_prompt_reference(config, "systemPromptRef");
    if let Err(msg) = ref_res {
        return Err(("agent_invalid_config", format!("agent {msg}")));
    }
    if let Err(msg) = resolve_prompt_variables(config) {
        return Err(("agent_invalid_config", format!("agent {msg}")));
    }
    Ok(())
}

fn validate_agent_configured_tool(
    config: &Map<String, Value>,
    node_id: &str,
    issue_code: &str,
    options: ValidationOptions,
    issues: &mut Vec<DomainIssue>,
) {
    let Some(raw_tool) = config.get("tool") else {
        return;
    };
    if raw_tool.is_null() {
        return;
    }
    let Some(tool_raw) = raw_tool.as_str() else {
        issues.push(node_issue(
            issue_code,
            "agent tool must be a string",
            node_id,
        ));
        return;
    };
    let tool = tool_raw.trim();
    if tool.is_empty() {
        return;
    }
    let empty_map = Map::new();
    let input = match config.get("input") {
        None | Some(Value::Null) => &empty_map,
        Some(Value::Object(m)) => m,
        Some(_) => {
            issues.push(node_issue(
                issue_code,
                "agent input must be an object",
                node_id,
            ));
            return;
        }
    };
    if let Err(msg) = call_tool_validator(tool, input, !options.allow_incomplete_tool_inputs) {
        issues.push(node_issue(issue_code, msg, node_id));
    }
}

fn validate_agent_node(node: &Node, options: ValidationOptions, issues: &mut Vec<DomainIssue>) {
    let goal = node
        .config
        .get("goal")
        .and_then(Value::as_str)
        .unwrap_or("");
    if goal.trim().is_empty() {
        issues.push(node_issue(
            "agent_missing_goal",
            "Agent node requires config.goal",
            &node.id,
        ));
    }
    if let Err((code, msg)) = validate_agent_runtime_config(&node.config) {
        issues.push(node_issue(code, msg, &node.id));
    } else {
        validate_agent_configured_tool(
            &node.config,
            &node.id,
            "agent_invalid_tool",
            options,
            issues,
        );
    }
}

fn validate_multi_agent_node(
    node: &Node,
    options: ValidationOptions,
    issues: &mut Vec<DomainIssue>,
) {
    let Some(agents) = node.config.get("agents").and_then(Value::as_array) else {
        issues.push(node_issue(
            "multi_agent_missing_agents",
            "multi_agent requires at least one agent",
            &node.id,
        ));
        return;
    };
    if agents.is_empty() {
        issues.push(node_issue(
            "multi_agent_missing_agents",
            "multi_agent requires at least one agent",
            &node.id,
        ));
        return;
    }
    if agents.len() > 16 {
        issues.push(node_issue(
            "multi_agent_invalid_agents",
            "multi_agent supports at most 16 agents",
            &node.id,
        ));
        return;
    }
    if let Some(raw) = node.config.get("mode")
        && !matches!(raw.as_str(), Some("" | "sequential" | "parallel"))
    {
        issues.push(node_issue(
            "multi_agent_invalid_mode",
            "multi_agent mode must be sequential or parallel",
            &node.id,
        ));
        return;
    }
    if let Some(raw) = node.config.get("aggregation")
        && !matches!(
            raw.as_str(),
            Some("" | "last" | "first" | "all" | "best-effort")
        )
    {
        issues.push(node_issue(
            "multi_agent_invalid_aggregation",
            "multi_agent aggregation must be last, first, all, or best-effort",
            &node.id,
        ));
        return;
    }
    if let Some(raw) = node.config.get("continueOnError")
        && !raw.is_boolean()
    {
        issues.push(node_issue(
            "multi_agent_invalid_boolean",
            "multi_agent continueOnError must be a boolean",
            &node.id,
        ));
        return;
    }
    if let Err((_, msg)) = validate_agent_runtime_config(&node.config) {
        issues.push(node_issue("multi_agent_invalid_config", msg, &node.id));
        return;
    }
    for (idx, raw) in agents.iter().enumerate() {
        let Some(member) = raw.as_object() else {
            issues.push(node_issue(
                "multi_agent_invalid_agents",
                format!("multi_agent agent at index {idx} must be an object"),
                &node.id,
            ));
            return;
        };
        if let Err((_, msg)) = validate_agent_runtime_config(member) {
            issues.push(node_issue(
                "multi_agent_invalid_agents",
                format!("multi_agent agent at index {idx} is invalid: {msg}"),
                &node.id,
            ));
            return;
        }
        let goal = member.get("goal").and_then(Value::as_str).unwrap_or("");
        if goal.trim().is_empty() {
            issues.push(node_issue(
                "multi_agent_invalid_agents",
                format!("multi_agent agent at index {idx} requires a non-empty goal"),
                &node.id,
            ));
            return;
        }
    }
    for raw in agents {
        if let Some(member) = raw.as_object() {
            validate_agent_configured_tool(
                member,
                &node.id,
                "multi_agent_invalid_config",
                options,
                issues,
            );
        }
    }
}

/* --------------------- Loop, Fork/Join, Retry ----------------------------- */

fn validate_loop_node(node: &Node, issues: &mut Vec<DomainIssue>) {
    if is_js_falsy(node.config.get("items")) {
        issues.push(node_issue(
            "loop_missing_items",
            "Loop node requires config.items",
            &node.id,
        ));
    }
    let mut mode = "map";
    if let Some(raw) = node.config.get("mode") {
        match raw.as_str() {
            Some("map") => mode = "map",
            Some("for_each") => mode = "for_each",
            _ => {
                issues.push(node_issue(
                    "loop_invalid_mode",
                    "Loop mode must be map or for_each",
                    &node.id,
                ));
                mode = "";
            }
        }
    }
    if mode == "for_each" {
        let tool = node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if tool.is_empty() {
            issues.push(node_issue(
                "loop_for_each_missing_tool",
                "For-each loop requires config.tool",
                &node.id,
            ));
        } else if validate_tool_input_partial(tool, &Map::new()).is_err() {
            issues.push(node_issue(
                "loop_for_each_unknown_tool",
                format!("Unknown tool: {tool}"),
                &node.id,
            ));
        }
    }
    if let Some(raw) = node.config.get("concurrency")
        && bounded_whole_number(raw, 1, 20).is_none()
    {
        issues.push(node_issue(
            "loop_invalid_concurrency",
            "Loop concurrency must be an integer from 1 to 20",
            &node.id,
        ));
    }
    let has_count = node.config.contains_key("toleratedFailureCount");
    if let Some(raw) = node.config.get("toleratedFailureCount")
        && bounded_whole_number(raw, 0, 1_000).is_none()
    {
        issues.push(node_issue(
            "loop_invalid_failure_count",
            "Loop tolerated failure count must be an integer from 0 to 1000",
            &node.id,
        ));
    }
    let has_pct = node.config.contains_key("toleratedFailurePercentage");
    if let Some(raw) = node.config.get("toleratedFailurePercentage") {
        let ok = raw
            .as_f64()
            .is_some_and(|v| v.is_finite() && (0.0..=100.0).contains(&v));
        if !ok {
            issues.push(node_issue(
                "loop_invalid_failure_percentage",
                "Loop tolerated failure percentage must be from 0 to 100",
                &node.id,
            ));
        }
    }
    if has_count && has_pct {
        issues.push(node_issue(
            "loop_conflicting_failure_budgets",
            "Loop failure budget must use either count or percentage, not both",
            &node.id,
        ));
    }
}

fn validate_parallel_fork_branches(config: &Map<String, Value>) -> Result<(), String> {
    let Some(raw) = config.get("branches").and_then(Value::as_array) else {
        return Err(
            "parallel_fork.config.branches must be an array of { label, description? } entries"
                .to_owned(),
        );
    };
    if raw.len() < 2 {
        return Err(format!(
            "parallel_fork.config.branches must declare at least 2 branches (got {})",
            raw.len()
        ));
    }
    if raw.len() > 10 {
        return Err(format!(
            "parallel_fork.config.branches supports at most 10 branches (got {})",
            raw.len()
        ));
    }
    let mut seen = HashSet::with_capacity(raw.len());
    for (idx, entry) in raw.iter().enumerate() {
        let Some(item) = entry.as_object() else {
            return Err(format!(
                "parallel_fork.config.branches[{idx}] must be an object with a `label` field"
            ));
        };
        let Some(label) = item.get("label").and_then(Value::as_str) else {
            return Err(format!(
                "parallel_fork.config.branches[{idx}].label is required and must be a non-empty string"
            ));
        };
        if label.trim().is_empty() {
            return Err(format!(
                "parallel_fork.config.branches[{idx}].label is required and must be a non-empty string"
            ));
        }
        if label != label.trim() {
            return Err(format!(
                "parallel_fork.config.branches[{idx}].label must not have leading or trailing whitespace"
            ));
        }
        let len = label.chars().count();
        if len > 64 {
            return Err(format!(
                "parallel_fork.config.branches[{idx}].label must be ≤ 64 chars (got {len})"
            ));
        }
        if !seen.insert(label) {
            return Err(format!(
                "parallel_fork.config.branches has duplicate label {label:?}"
            ));
        }
        if let Some(desc) = item.get("description") {
            let Some(text) = desc.as_str() else {
                return Err(format!(
                    "parallel_fork.config.branches[{idx}].description must be a string when provided"
                ));
            };
            if text.chars().count() > 280 {
                return Err(format!(
                    "parallel_fork.config.branches[{idx}].description must be ≤ 280 chars"
                ));
            }
        }
    }
    Ok(())
}

fn validate_join_sources(config: &Map<String, Value>) -> Result<(), String> {
    let Some(raw) = config.get("sources").and_then(Value::as_object) else {
        return Err(
            "join.config.sources must be an object mapping branch labels to predecessor node ids"
                .to_owned(),
        );
    };
    if raw.len() < 2 {
        return Err(format!(
            "join.config.sources must declare at least 2 branches (got {})",
            raw.len()
        ));
    }
    if raw.len() > 10 {
        return Err(format!(
            "join.config.sources supports at most 10 branches (got {})",
            raw.len()
        ));
    }
    let mut seen_preds = HashSet::with_capacity(raw.len());
    for (label, val) in raw {
        if label.trim().is_empty() {
            return Err("join.config.sources contains an empty branch label".to_owned());
        }
        if label != label.trim() {
            return Err(format!(
                "join.config.sources label {label:?} must not have leading or trailing whitespace"
            ));
        }
        if label.chars().count() > 64 {
            return Err(format!(
                "join.config.sources label {label:?} must be ≤ 64 chars"
            ));
        }
        let Some(pred) = val.as_str() else {
            return Err(format!(
                "join.config.sources[{label:?}] must be a non-empty predecessor node id"
            ));
        };
        if pred.trim().is_empty() {
            return Err(format!(
                "join.config.sources[{label:?}] must be a non-empty predecessor node id"
            ));
        }
        if pred != pred.trim() {
            return Err(format!(
                "join.config.sources[{label:?}] predecessor node id must not have leading or trailing whitespace"
            ));
        }
        if !seen_preds.insert(pred) {
            return Err(format!(
                "join.config.sources references predecessor {pred:?} more than once"
            ));
        }
    }
    Ok(())
}

fn validate_retry_policy(value: &Value) -> Result<(), String> {
    let Some(raw) = value.as_object() else {
        return Err("config.retry must be an object".to_owned());
    };
    if raw.is_empty() {
        return Err("config.retry.maxAttempts is required".to_owned());
    }
    for key in raw.keys() {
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
            return Err(format!("config.retry contains unsupported field {key:?}"));
        }
    }
    match raw.get("maxAttempts") {
        Some(v) if bounded_whole_number(v, 1, 10).is_some() => {}
        _ => return Err("config.retry.maxAttempts must be an integer between 1 and 10".to_owned()),
    }
    if let Some(v) = raw.get("delayMs")
        && bounded_whole_number(v, 1, 600_000).is_none()
    {
        return Err("config.retry.delayMs must be an integer between 1 and 600000".to_owned());
    }
    if let Some(v) = raw.get("maxDelayMs")
        && bounded_whole_number(v, 1, 3_600_000).is_none()
    {
        return Err("config.retry.maxDelayMs must be an integer between 1 and 3600000".to_owned());
    }
    if let Some(v) = raw.get("backoff")
        && !matches!(v.as_str(), Some("fixed" | "exponential"))
    {
        return Err("config.retry.backoff must be fixed or exponential".to_owned());
    }
    if let Some(v) = raw.get("jitter")
        && !v.is_boolean()
    {
        return Err("config.retry.jitter must be a boolean".to_owned());
    }
    for field in ["retryOn", "ignoreOn"] {
        if let Some(v) = raw.get(field)
            && !v.is_null()
        {
            let Some(arr) = v.as_array() else {
                return Err(format!("config.retry.{field} must be an array"));
            };
            if arr.len() > 20 {
                return Err(format!(
                    "config.retry.{field} must contain at most 20 entries"
                ));
            }
            let mut seen = HashSet::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err(format!("config.retry.{field} must contain only strings"));
                };
                if s.is_empty() || s != s.trim() || s.chars().count() > 64 {
                    return Err(format!(
                        "config.retry.{field} entries must be 1..64 trimmed characters"
                    ));
                }
                if !seen.insert(s) {
                    return Err(format!("config.retry.{field} entries must be unique"));
                }
            }
        }
    }
    Ok(())
}

/* --------------------- Trigger Config Validation -------------------------- */

fn is_supported_webhook_provider(name: &str) -> bool {
    matches!(name, "stripe" | "github" | "linear" | "shopify" | "twilio")
}

fn validate_trigger_config(node_type: &str, config: &Map<String, Value>) -> Result<(), String> {
    match node_type {
        "webhook_received" => validate_webhook_received_config(config),
        "email_received" => validate_email_received_config(config),
        "file_dropped" => validate_file_dropped_config(config),
        "mcp_server_event" => validate_mcp_server_event_config(config),
        "pagerduty_incident" => validate_pagerduty_incident_config(config),
        _ => Err(format!("unsupported trigger node type {node_type:?}")),
    }
}

fn validate_webhook_received_config(config: &Map<String, Value>) -> Result<(), String> {
    let provider = match config.get("provider") {
        None | Some(Value::Null) => "",
        Some(v) => {
            let Some(raw) = v.as_str() else {
                return Err("webhook_received.provider must be a string".to_owned());
            };
            if !raw.is_empty() {
                if raw.trim() != raw {
                    return Err(
                        "webhook_received.provider must not have leading or trailing whitespace"
                            .to_owned(),
                    );
                }
                if !is_supported_webhook_provider(raw) {
                    return Err(format!(
                        "webhook_received.provider {raw:?} is not supported"
                    ));
                }
            }
            raw
        }
    };

    let key = match config.get("endpointKey") {
        None | Some(Value::Null) => "",
        Some(v) => {
            let Some(raw) = v.as_str() else {
                return Err("webhook_received.endpointKey must be a string".to_owned());
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                ""
            } else {
                if trimmed != raw {
                    return Err(
                        "webhook_received.endpointKey must not have leading or trailing whitespace"
                            .to_owned(),
                    );
                }
                if trimmed.len() > 128 {
                    return Err(
                        "webhook_received.endpointKey must be at most 128 characters".to_owned(),
                    );
                }
                if !WEBHOOK_KEY_PATTERN.is_match(trimmed) {
                    return Err(
                        "webhook_received.endpointKey must use letters, numbers, dot, dash, or underscore"
                            .to_owned(),
                    );
                }
                trimmed
            }
        }
    };

    if provider.is_empty() {
        if key.is_empty() {
            return Err("webhook_received.endpointKey is required".to_owned());
        }
        if let Some(raw) = config.get("webhookCredential")
            && !raw.is_null()
            && !raw.as_str().is_some_and(|s| s.trim().is_empty())
        {
            return Err("webhook_received.webhookCredential requires a signed provider".to_owned());
        }
        if let Some(raw) = config.get("allowedEvents")
            && !raw.is_null()
            && !raw.as_array().is_some_and(Vec::is_empty)
        {
            return Err("webhook_received.allowedEvents requires a signed provider".to_owned());
        }
        return validate_trigger_common("webhook_received", config);
    }

    if !key.is_empty() {
        return Err(
            "webhook_received.endpointKey cannot be combined with a signed provider".to_owned(),
        );
    }
    let raw_cred = config
        .get("webhookCredential")
        .and_then(Value::as_str)
        .unwrap_or("");
    let cred = raw_cred.trim();
    if cred.is_empty() || cred.len() > 200 {
        return Err(format!(
            "webhook_received.webhookCredential is required for provider {provider:?}"
        ));
    }
    if cred != raw_cred {
        return Err(
            "webhook_received.webhookCredential must not have leading or trailing whitespace"
                .to_owned(),
        );
    }
    if let Some(raw) = config.get("allowedEvents")
        && !raw.is_null()
    {
        let Some(items) = raw.as_array() else {
            return Err("webhook_received.allowedEvents must be an array of strings".to_owned());
        };
        if items.len() > 50 {
            return Err("webhook_received.allowedEvents must list at most 50 entries".to_owned());
        }
        let mut seen = HashSet::with_capacity(items.len());
        for entry in items {
            let Some(s) = entry.as_str() else {
                return Err(
                    "webhook_received.allowedEvents entries must be non-empty strings".to_owned(),
                );
            };
            let trimmed = s.trim();
            if trimmed.is_empty() || s.len() > 128 {
                return Err(
                    "webhook_received.allowedEvents entries must be non-empty strings".to_owned(),
                );
            }
            if s != trimmed {
                return Err(
                    "webhook_received.allowedEvents entries must not have leading or trailing whitespace"
                        .to_owned(),
                );
            }
            if !WEBHOOK_KEY_PATTERN.is_match(s) {
                return Err(
                    "webhook_received.allowedEvents entries must use letters, numbers, dot, dash, or underscore"
                        .to_owned(),
                );
            }
            if !seen.insert(s.to_ascii_lowercase()) {
                return Err("webhook_received.allowedEvents entries must be unique".to_owned());
            }
        }
    }
    validate_trigger_common("webhook_received", config)
}

fn validate_email_received_config(config: &Map<String, Value>) -> Result<(), String> {
    let raw = config.get("aliasKey").and_then(Value::as_str).unwrap_or("");
    let alias = raw.trim();
    if alias.is_empty() || alias.len() > 128 || !EMAIL_ALIAS_PATTERN.is_match(alias) {
        return Err("email_received.aliasKey must be a valid email local-part".to_owned());
    }
    if alias != raw {
        return Err(
            "email_received.aliasKey must not have leading or trailing whitespace".to_owned(),
        );
    }
    if let Some(raw) = config.get("dkimRequired")
        && !raw.is_boolean()
    {
        return Err("email_received.dkimRequired must be a boolean".to_owned());
    }
    if let Some(raw) = config.get("fromDomains") {
        let Some(domains) = raw.as_array() else {
            return Err("email_received.fromDomains must list at most 50 domains".to_owned());
        };
        if domains.len() > 50 {
            return Err("email_received.fromDomains must list at most 50 domains".to_owned());
        }
        let mut seen = HashSet::with_capacity(domains.len());
        for d in domains {
            let Some(s) = d.as_str() else {
                return Err(
                    "email_received.fromDomains entries must be non-empty strings".to_owned(),
                );
            };
            let t = s.trim();
            if t.is_empty() {
                return Err(
                    "email_received.fromDomains entries must be non-empty strings".to_owned(),
                );
            }
            if s != t {
                return Err(
                    "email_received.fromDomains entries must not have leading or trailing whitespace"
                        .to_owned(),
                );
            }
            if !seen.insert(s.to_ascii_lowercase()) {
                return Err("email_received.fromDomains entries must be unique".to_owned());
            }
        }
    }
    validate_trigger_common("email_received", config)
}

fn validate_pagerduty_incident_config(config: &Map<String, Value>) -> Result<(), String> {
    let raw = config
        .get("webhookCredential")
        .and_then(Value::as_str)
        .unwrap_or("");
    let cred = raw.trim();
    if cred.is_empty() || cred.len() > 200 {
        return Err("pagerduty_incident.webhookCredential is required".to_owned());
    }
    if cred != raw {
        return Err(
            "pagerduty_incident.webhookCredential must not have leading or trailing whitespace"
                .to_owned(),
        );
    }
    validate_trigger_common("pagerduty_incident", config)
}

fn validate_file_dropped_config(config: &Map<String, Value>) -> Result<(), String> {
    let bucket = config.get("bucket").and_then(Value::as_str).unwrap_or("");
    if bucket.trim().is_empty() || bucket.len() > 256 {
        return Err("file_dropped.bucket is required".to_owned());
    }
    if bucket != bucket.trim() {
        return Err("file_dropped.bucket must not have leading or trailing whitespace".to_owned());
    }
    if let Some(raw) = config.get("prefix")
        && !raw.as_str().is_some_and(|p| p.len() <= 1024)
    {
        return Err("file_dropped.prefix must be a string of at most 1024 characters".to_owned());
    }
    if let Some(raw) = config.get("extensions") {
        let Some(exts) = raw.as_array() else {
            return Err("file_dropped.extensions must list at most 50 entries".to_owned());
        };
        if exts.len() > 50 {
            return Err("file_dropped.extensions must list at most 50 entries".to_owned());
        }
        let mut seen = HashSet::with_capacity(exts.len());
        for ext in exts {
            let Some(s) = ext.as_str() else {
                return Err(
                    "file_dropped.extensions entries must be short non-empty strings".to_owned(),
                );
            };
            let t = s.trim();
            if t.is_empty() || s.len() > 32 {
                return Err(
                    "file_dropped.extensions entries must be short non-empty strings".to_owned(),
                );
            }
            if s != t || s.starts_with('.') {
                return Err("file_dropped.extensions entries must be canonical suffixes without whitespace or a leading dot".to_owned());
            }
            if !seen.insert(s.to_ascii_lowercase()) {
                return Err("file_dropped.extensions entries must be unique".to_owned());
            }
        }
    }
    validate_trigger_common("file_dropped", config)
}

fn validate_mcp_server_event_config(config: &Map<String, Value>) -> Result<(), String> {
    let alias = config
        .get("connectionAlias")
        .and_then(Value::as_str)
        .unwrap_or("");
    if alias.trim().is_empty() || alias.len() > 128 {
        return Err("mcp_server_event.connectionAlias is required".to_owned());
    }
    if alias != alias.trim() {
        return Err(
            "mcp_server_event.connectionAlias must not have leading or trailing whitespace"
                .to_owned(),
        );
    }
    let uri = config
        .get("resourceUri")
        .and_then(Value::as_str)
        .unwrap_or("");
    if uri.trim().is_empty() || uri.len() > 2048 {
        return Err("mcp_server_event.resourceUri is required".to_owned());
    }
    if uri != uri.trim() {
        return Err(
            "mcp_server_event.resourceUri must not have leading or trailing whitespace".to_owned(),
        );
    }
    if let Some(raw) = config.get("eventTypes") {
        let Some(types) = raw.as_array() else {
            return Err("mcp_server_event.eventTypes must list at most 20 entries".to_owned());
        };
        if types.len() > 20 {
            return Err("mcp_server_event.eventTypes must list at most 20 entries".to_owned());
        }
        let mut seen = HashSet::with_capacity(types.len());
        for t in types {
            let Some(s) = t.as_str() else {
                return Err(
                    "mcp_server_event.eventTypes entries must be non-empty strings".to_owned(),
                );
            };
            let tr = s.trim();
            if tr.is_empty() || s.len() > 128 {
                return Err(
                    "mcp_server_event.eventTypes entries must be non-empty strings".to_owned(),
                );
            }
            if s != tr {
                return Err("mcp_server_event.eventTypes entries must not have leading or trailing whitespace".to_owned());
            }
            if !seen.insert(s) {
                return Err("mcp_server_event.eventTypes entries must be unique".to_owned());
            }
        }
    }
    validate_trigger_common("mcp_server_event", config)
}

fn validate_trigger_common(node_type: &str, config: &Map<String, Value>) -> Result<(), String> {
    if let Some(raw) = config.get("rateLimitPerMin")
        && bounded_whole_number(raw, 1, 10_000).is_none()
    {
        return Err(format!(
            "{node_type}.rateLimitPerMin must be an integer between 1 and 10000"
        ));
    }
    let mut expr = "";
    if let Some(raw_expr) = config.get("dedupeKeyExpr")
        && !raw_expr.is_null()
    {
        let Some(s) = raw_expr.as_str() else {
            return Err(format!("{node_type}.dedupeKeyExpr must be a string"));
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(format!(
                "{node_type}.dedupeKeyExpr must be a non-empty string"
            ));
        }
        if s != trimmed {
            return Err(format!(
                "{node_type}.dedupeKeyExpr must not have leading or trailing whitespace"
            ));
        }
        if s.len() > 256 {
            return Err(format!(
                "{node_type}.dedupeKeyExpr must be at most 256 characters"
            ));
        }
        validate_dedupe_key_expr(node_type, s)?;
        expr = s;
    }
    if let Some(raw_win) = config.get("dedupeWindowSeconds")
        && !raw_win.is_null()
    {
        if expr.is_empty() {
            return Err(format!(
                "{node_type}.dedupeWindowSeconds requires dedupeKeyExpr"
            ));
        }
        if bounded_whole_number(raw_win, 1, 2_592_000).is_none() {
            return Err(format!(
                "{node_type}.dedupeWindowSeconds must be an integer between 1 and 2592000"
            ));
        }
    }
    Ok(())
}

fn validate_dedupe_key_expr(node_type: &str, expr: &str) -> Result<(), String> {
    if expr.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!(
            "{node_type}.dedupeKeyExpr must not contain control characters"
        ));
    }
    if !expr.contains("{{") && !expr.contains("}}") {
        return validate_dedupe_path(node_type, expr);
    }
    let mut rest = expr;
    let mut ref_count = 0usize;
    while !rest.is_empty() {
        let open = rest.find("{{");
        let close = rest.find("}}");
        if let Some(c) = close
            && open.is_none_or(|o| c < o)
        {
            return Err(format!(
                "{node_type}.dedupeKeyExpr has unbalanced template braces"
            ));
        }
        let Some(o) = open else {
            break;
        };
        let after_open = &rest[o + 2..];
        let Some((inner, after_close)) = after_open.split_once("}}") else {
            return Err(format!(
                "{node_type}.dedupeKeyExpr has unbalanced template braces"
            ));
        };
        if inner.contains("{{") {
            return Err(format!(
                "{node_type}.dedupeKeyExpr has unbalanced template braces"
            ));
        }
        validate_dedupe_path(node_type, inner.trim())?;
        ref_count += 1;
        rest = after_close;
    }
    if ref_count == 0 {
        return Err(format!(
            "{node_type}.dedupeKeyExpr must contain a valid template or dotted path"
        ));
    }
    Ok(())
}

fn validate_dedupe_path(node_type: &str, path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err(format!(
            "{node_type}.dedupeKeyExpr contains an empty path reference"
        ));
    }
    let segments: Vec<&str> = path.split('.').collect();
    if segments.len() > 16 {
        return Err(format!(
            "{node_type}.dedupeKeyExpr path exceeds maximum depth of 16"
        ));
    }
    let root = segments[0].to_ascii_lowercase();
    if root == "secret" || root == "env" {
        return Err(format!(
            "{node_type}.dedupeKeyExpr cannot reference secret or env values"
        ));
    }
    for seg in segments {
        if seg.is_empty() || !DEDUPE_SEG_PATTERN.is_match(seg) {
            return Err(format!(
                "{node_type}.dedupeKeyExpr contains invalid path segment {seg:?}"
            ));
        }
        if matches!(
            seg.to_ascii_lowercase().as_str(),
            "__proto__" | "constructor" | "prototype"
        ) {
            return Err(format!(
                "{node_type}.dedupeKeyExpr cannot reference reserved key {seg:?}"
            ));
        }
        if is_sensitive_key(seg) {
            return Err(format!(
                "{node_type}.dedupeKeyExpr cannot reference sensitive key {seg:?}"
            ));
        }
    }
    Ok(())
}

/* --------------------- Approval & Wait-Until Validation ------------------- */

const MAX_JS_TIMESTAMP_MS: i64 = 8_640_000_000_000_000;
const MAX_JS_SAFE_INT: f64 = 9_007_199_254_740_991.0;
const MAX_WAIT_UNTIL_DURATION_MS: f64 = (i64::MAX / 1_000_000) as f64;
const MIN_APPROVAL_NUDGE_EVERY_MS: i64 = 60_000;
const MAX_APPROVAL_MAX_NUDGES: i64 = 20;

fn safe_positive_integer(v: Option<&Value>) -> Option<i64> {
    let n = v?.as_f64()?;
    if !n.is_finite() || n <= 0.0 || n.trunc() != n || n > MAX_JS_SAFE_INT {
        return None;
    }
    Some(n as i64)
}

fn parse_absolute_instant(value: &str) -> Option<DateTime<Utc>> {
    let caps = APPROVAL_INSTANT_PATTERN.captures(value.trim())?;
    let year: i32 = caps.get(1)?.as_str().parse().ok()?;
    let month: u32 = caps.get(2)?.as_str().parse().ok()?;
    let day: u32 = caps.get(3)?.as_str().parse().ok()?;
    let hour: u32 = caps.get(4)?.as_str().parse().ok()?;
    let minute: u32 = caps.get(5)?.as_str().parse().ok()?;
    let second: u32 = caps
        .get(6)
        .map(|m| m.as_str().parse().ok())
        .unwrap_or(Some(0))?;
    let millis: u32 = match caps.get(7) {
        Some(m) => {
            let s = m.as_str();
            let padded = format!("{s}{}", "0".repeat(3 - s.len()));
            padded.parse().ok()?
        }
        None => 0,
    };
    let tz_raw = caps.get(8)?.as_str();
    let offset_secs: i32 = if tz_raw == "Z" {
        0
    } else {
        let sign = caps.get(9)?.as_str();
        let oh: i32 = caps.get(10)?.as_str().parse().ok()?;
        let om: i32 = caps.get(11)?.as_str().parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        let mag = oh * 3600 + om * 60;
        if sign == "-" { -mag } else { mag }
    };
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let dt = date.and_hms_milli_opt(hour, minute, second, millis)?;
    let offset = FixedOffset::east_opt(offset_secs)?;
    offset
        .from_local_datetime(&dt)
        .single()
        .map(|d| d.with_timezone(&Utc))
}

pub fn parse_iso_duration_millis(value: &str) -> Option<f64> {
    let caps = WAIT_ISO_DURATION_PATTERN.captures(value)?;
    let units = [
        365.0 * 86_400_000.0,
        30.0 * 86_400_000.0,
        86_400_000.0,
        3_600_000.0,
        60_000.0,
        1_000.0,
    ];
    let mut empty = true;
    let mut total = 0.0_f64;
    for (idx, unit) in units.iter().enumerate() {
        if let Some(m) = caps.get(idx + 1) {
            empty = false;
            let comp: f64 = m.as_str().parse().ok()?;
            if !comp.is_finite() {
                return None;
            }
            total += comp * unit;
            if !total.is_finite() {
                return None;
            }
        }
    }
    if empty { None } else { Some(total) }
}

pub fn validate_wait_until_config(
    config: &Map<String, Value>,
) -> Result<(), (&'static str, String)> {
    let has_dur = config.contains_key("duration");
    let has_until = config.contains_key("until");
    if has_dur && has_until {
        return Err((
            "wait_until_conflicting_time",
            "wait_until accepts either config.duration or config.until, not both".to_owned(),
        ));
    }
    if !has_dur && !has_until {
        return Err((
            "wait_until_missing_duration",
            "wait_until requires config.duration or config.until".to_owned(),
        ));
    }
    if has_dur {
        let text = config.get("duration").and_then(Value::as_str).unwrap_or("");
        if text.trim().is_empty() {
            return Err((
                "wait_until_invalid_duration",
                "wait_until.duration must be a valid ISO 8601 duration".to_owned(),
            ));
        }
        let Some(delay) = parse_iso_duration_millis(text) else {
            return Err((
                "wait_until_invalid_duration",
                format!("wait_until.duration must be a valid ISO 8601 duration, got: {text}"),
            ));
        };
        if delay <= 0.0 {
            return Err((
                "wait_until_non_positive_duration",
                format!(
                    "wait_until.duration must resolve to a positive number of milliseconds, got: {delay}"
                ),
            ));
        }
        if delay * 1_000_000.0 < 1.0 || delay > MAX_WAIT_UNTIL_DURATION_MS {
            return Err((
                "wait_until_invalid_duration",
                "wait_until.duration must resolve to a supported duration".to_owned(),
            ));
        }
        return Ok(());
    }
    let until = config.get("until").and_then(Value::as_str).unwrap_or("");
    if parse_absolute_instant(until).is_none() {
        return Err((
            "wait_until_invalid_until",
            "wait_until.until must be an ISO 8601 date-time with an explicit timezone".to_owned(),
        ));
    }
    Ok(())
}

fn validate_approval_waiting_config(
    config: &Map<String, Value>,
    now: DateTime<Utc>,
) -> Result<(), (&'static str, String)> {
    let escalate_to = config
        .get("escalateTo")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let has_timeout = config.contains_key("decisionTimeoutMs");
    let has_until = config.contains_key("until");
    if has_timeout && has_until {
        return Err((
            "approval_conflicting_deadline",
            "Approval node accepts either config.decisionTimeoutMs or config.until, not both"
                .to_owned(),
        ));
    }

    let has_policy = config.contains_key("onTimeout");
    let mut policy = "";
    if let Some(raw_p) = config.get("onTimeout") {
        match raw_p.as_str() {
            Some("fail" | "auto_reject" | "escalate") => {
                policy = raw_p.as_str().unwrap_or("");
            }
            _ => {
                return Err((
                    "approval_invalid_timeout_policy",
                    "Approval node config.onTimeout must be fail, auto_reject, or escalate"
                        .to_owned(),
                ));
            }
        }
    }

    // Nudge config
    let has_every = config.contains_key("nudgeEveryMs");
    let has_max = config.contains_key("maxNudges");
    if !has_every {
        if has_max {
            return Err((
                "approval_max_nudges_without_interval",
                "Approval node config.maxNudges requires config.nudgeEveryMs".to_owned(),
            ));
        }
    } else {
        let Some(every) = safe_positive_integer(config.get("nudgeEveryMs")) else {
            return Err((
                "approval_invalid_nudge_interval",
                "Approval node config.nudgeEveryMs must be a positive safe integer".to_owned(),
            ));
        };
        let next_ms = now.timestamp_millis().saturating_add(every);
        if !(-MAX_JS_TIMESTAMP_MS..=MAX_JS_TIMESTAMP_MS).contains(&next_ms) {
            return Err((
                "approval_invalid_nudge_interval",
                "Approval node config.nudgeEveryMs must resolve to a supported date-time"
                    .to_owned(),
            ));
        }
        if has_max {
            let Some(m) = safe_positive_integer(config.get("maxNudges")) else {
                return Err((
                    "approval_invalid_max_nudges",
                    format!(
                        "Approval node config.maxNudges must be an integer between 1 and {MAX_APPROVAL_MAX_NUDGES}"
                    ),
                ));
            };
            if m > MAX_APPROVAL_MAX_NUDGES {
                return Err((
                    "approval_invalid_max_nudges",
                    format!(
                        "Approval node config.maxNudges must be an integer between 1 and {MAX_APPROVAL_MAX_NUDGES}"
                    ),
                ));
            }
        }
    }

    if !has_timeout && !has_until {
        if has_policy {
            return Err((
                "approval_timeout_policy_without_deadline",
                "Approval node config.onTimeout requires config.decisionTimeoutMs or config.until"
                    .to_owned(),
            ));
        }
        if !escalate_to.is_empty() {
            return Err((
                "approval_escalation_without_policy",
                "Approval node config.escalateTo requires onTimeout: escalate and a deadline"
                    .to_owned(),
            ));
        }
        return Ok(());
    }

    if has_timeout {
        let Some(timeout) = safe_positive_integer(config.get("decisionTimeoutMs")) else {
            return Err((
                "approval_invalid_timeout",
                "Approval node config.decisionTimeoutMs must be a positive safe integer".to_owned(),
            ));
        };
        let deadline_ms = now.timestamp_millis().saturating_add(timeout);
        if !(-MAX_JS_TIMESTAMP_MS..=MAX_JS_TIMESTAMP_MS).contains(&deadline_ms) {
            return Err((
                "approval_invalid_timeout",
                "Approval node config.decisionTimeoutMs must resolve to a supported date-time"
                    .to_owned(),
            ));
        }
    } else {
        let until = config.get("until").and_then(Value::as_str).unwrap_or("");
        if parse_absolute_instant(until).is_none() {
            return Err((
                "approval_invalid_until",
                "Approval node config.until must be an ISO 8601 date-time with an explicit timezone"
                    .to_owned(),
            ));
        }
    }

    if !has_policy {
        policy = "fail";
    }
    if policy == "escalate" && escalate_to.is_empty() {
        return Err((
            "approval_escalation_missing_assignee",
            "Approval node onTimeout: escalate requires a non-empty config.escalateTo".to_owned(),
        ));
    }
    if policy != "escalate" && !escalate_to.is_empty() {
        return Err((
            "approval_escalation_without_policy",
            "Approval node config.escalateTo requires onTimeout: escalate".to_owned(),
        ));
    }
    Ok(())
}

fn approval_nudge_floor_error(config: &Map<String, Value>) -> Result<(), (&'static str, String)> {
    if let Some(every) = safe_positive_integer(config.get("nudgeEveryMs"))
        && every < MIN_APPROVAL_NUDGE_EVERY_MS
    {
        return Err((
            "approval_nudge_interval_too_short",
            format!(
                "Approval node config.nudgeEveryMs must be at least {MIN_APPROVAL_NUDGE_EVERY_MS}"
            ),
        ));
    }
    Ok(())
}

/* --------------------- InputSchema Value Validation ----------------------- */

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
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
    }
}

fn json_deep_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => na.as_f64() == nb.as_f64(),
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len() && aa.iter().zip(ab.iter()).all(|(x, y)| json_deep_eq(x, y))
        }
        (Value::Object(oa), Value::Object(ob)) => {
            oa.len() == ob.len()
                && oa
                    .iter()
                    .all(|(k, v)| ob.get(k).is_some_and(|bv| json_deep_eq(v, bv)))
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
            .any(|allowed| json_deep_eq(allowed, value))
    {
        let allowed_json =
            serde_json::to_string(&schema.enum_values).unwrap_or_else(|_| "[]".to_owned());
        let val_json = serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned());
        errs.push(format!(
            "{path} must be one of {allowed_json}, got {val_json}"
        ));
    }

    if schema.schema_type == "object"
        && let Some(obj) = value.as_object()
    {
        for req in &schema.required {
            if !obj.contains_key(req) {
                errs.push(format!("{path}.{req} is required"));
            }
        }
        for (prop_name, prop_schema) in &schema.properties {
            if let Some(prop_val) = obj.get(prop_name) {
                walk_input(prop_schema, prop_val, &format!("{path}.{prop_name}"), errs);
            }
        }
    }

    if schema.schema_type == "array"
        && let (Some(items_schema), Some(arr)) = (&schema.items, value.as_array())
    {
        for (idx, item) in arr.iter().enumerate() {
            walk_input(items_schema, item, &format!("{path}[{idx}]"), errs);
        }
    }
}

fn invalid_input_defaults(schema: &InputSchema, path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(ref def_val) = schema.default {
        let errs = validate_input_value(schema, def_val, path);
        if !errs.is_empty() {
            out.push((path.to_owned(), format!("is invalid: {}", errs.join("; "))));
        }
    }
    for (name, prop) in &schema.properties {
        out.extend(invalid_input_defaults(prop, &format!("{path}.{name}")));
    }
    out
}

/* --------------------- Cycle Detection ------------------------------------ */

fn has_cycle(nodes: &[Node], edges: &[Edge]) -> bool {
    let mut graph: HashMap<&str, Vec<&str>> = HashMap::with_capacity(nodes.len());
    for n in nodes {
        graph.insert(n.id.as_str(), Vec::new());
    }
    for e in edges {
        if let Some(list) = graph.get_mut(e.from.as_str()) {
            list.push(e.to.as_str());
        }
    }
    let mut state: HashMap<&str, u8> = HashMap::with_capacity(nodes.len());
    for n in nodes {
        if *state.get(n.id.as_str()).unwrap_or(&0) != 0 {
            continue;
        }
        state.insert(n.id.as_str(), 1);
        let mut stack: Vec<(&str, usize)> = vec![(n.id.as_str(), 0)];
        while let Some((cur, idx)) = stack.last_mut() {
            let succs = graph.get(*cur).map(Vec::as_slice).unwrap_or(&[]);
            if *idx >= succs.len() {
                state.insert(*cur, 2);
                stack.pop();
                continue;
            }
            let next = succs[*idx];
            *idx += 1;
            match *state.get(next).unwrap_or(&0) {
                1 => return true,
                2 => continue,
                _ => {
                    state.insert(next, 1);
                    stack.push((next, 0));
                }
            }
        }
    }
    false
}

/* --------------------- Semantic Contract DAG & Fixture Replay ------------- */

fn is_deferred_completion_node_type(t: &str) -> bool {
    matches!(
        t,
        "approval" | "human_form" | "subworkflow" | "wait_until" | "webhook"
    )
}

pub struct SemanticFixtureOutcome {
    pub id: String,
    pub source_node_id: String,
    pub expected: String,
    pub actual: String,
    pub passed: bool,
    pub violation_detector_ids: Vec<String>,
}

pub fn evaluate_semantic_outcome_fixtures(
    contract: &RecoveryContract,
) -> Vec<SemanticFixtureOutcome> {
    if contract.version != "2" {
        return Vec::new();
    }
    let semantic = &contract.failure.semantic;
    let mut outcomes = Vec::with_capacity(semantic.evaluation_fixtures.len());
    for fixture in &semantic.evaluation_fixtures {
        let mut ctx_map = fixture.context.clone().unwrap_or_default();
        let mut source_entry = ctx_map
            .get(&fixture.source_node_id)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        source_entry.insert("status".to_owned(), Value::String("succeeded".to_owned()));
        source_entry.insert("output".to_owned(), fixture.output.clone());
        ctx_map.insert(fixture.source_node_id.clone(), Value::Object(source_entry));

        let scope = Scope {
            context: Value::Object(ctx_map),
            inputs: Value::Object(Map::new()),
            template_values: None,
            catalog: None,
            catalog_refused: None,
        };

        let mut violation_ids = Vec::new();
        for det in &semantic.detectors {
            if det.source_node_id != fixture.source_node_id {
                continue;
            }
            let passed = match det.kind.as_str() {
                "expression" => {
                    if validate_stored_expression(&det.pass_when).syntax_error() {
                        false
                    } else {
                        evaluate_expression(&det.pass_when, &scope).unwrap_or(false)
                    }
                }
                "schema" => match det.schema.as_ref() {
                    Some(schema) => validate_input_value(schema, &fixture.output, "$").is_empty(),
                    None => false,
                },
                _ => true,
            };
            if !passed {
                violation_ids.push(det.id.clone());
            }
        }
        let actual = if violation_ids.is_empty() {
            "pass".to_owned()
        } else {
            "violation".to_owned()
        };
        let passed = actual == fixture.expected;
        outcomes.push(SemanticFixtureOutcome {
            id: fixture.id.clone(),
            source_node_id: fixture.source_node_id.clone(),
            expected: fixture.expected.clone(),
            actual,
            passed,
            violation_detector_ids: violation_ids,
        });
    }
    outcomes
}

fn reachable_nodes_without<'a>(wf: &'a Workflow, excluded: &str) -> HashSet<&'a str> {
    let mut incoming: HashSet<&str> = HashSet::new();
    let mut outgoing: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &wf.edges {
        incoming.insert(e.to.as_str());
        if e.from != excluded && e.to != excluded {
            outgoing
                .entry(e.from.as_str())
                .or_default()
                .push(e.to.as_str());
        }
    }
    let mut queue = VecDeque::new();
    for n in &wf.nodes {
        if !incoming.contains(n.id.as_str()) && n.id != excluded {
            queue.push_back(n.id.as_str());
        }
    }
    let mut visited = HashSet::new();
    while let Some(cur) = queue.pop_front() {
        if !visited.insert(cur) {
            continue;
        }
        if let Some(nexts) = outgoing.get(cur) {
            for &nxt in nexts {
                queue.push_back(nxt);
            }
        }
    }
    visited
}

fn validate_semantic_contract_dag(
    wf: &Workflow,
    valid_expr: fn(&str) -> (bool, String),
    issues: &mut Vec<DomainIssue>,
) {
    let Some(contract) = wf.recovery.as_ref().and_then(|r| r.contract.as_ref()) else {
        return;
    };
    if contract.version != "2" {
        return;
    }
    let semantic = &contract.failure.semantic;
    let node_by_id: HashMap<&str, &Node> = wf.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let detector_sources: HashSet<&str> = semantic
        .detectors
        .iter()
        .map(|d| d.source_node_id.as_str())
        .collect();
    let declared_effects: HashSet<&str> = contract
        .effects
        .iter()
        .map(|e| e.node_id.as_str())
        .collect();

    let mut guarded_set: BTreeSet<&str> = declared_effects.iter().copied().collect();
    for node in &wf.nodes {
        if is_sensitive_action(node) {
            guarded_set.insert(node.id.as_str());
            if !declared_effects.contains(node.id.as_str()) {
                issues.push(node_issue(
                    "semantic_effect_not_declared",
                    format!(
                        "Write-side node {:?} must be declared in recovery.contract.effects before semantic quarantine can make a pre-effect guarantee",
                        node.id
                    ),
                    &node.id,
                ));
            }
        }
    }

    for det in &semantic.detectors {
        match node_by_id.get(det.source_node_id.as_str()) {
            None => {
                issues.push(node_issue(
                    "semantic_detector_unknown_source",
                    format!(
                        "Semantic detector {:?} references an unknown source node: {}",
                        det.id, det.source_node_id
                    ),
                    &det.source_node_id,
                ));
            }
            Some(src) if is_deferred_completion_node_type(&src.node_type) => {
                issues.push(node_issue(
                    "semantic_detector_deferred_source",
                    format!(
                        "Semantic detector {:?} cannot target deferred-completion node {:?}",
                        det.id, det.source_node_id
                    ),
                    &det.source_node_id,
                ));
            }
            Some(src)
                if det.action == "quarantine"
                    && (src.node_type == "router" || src.node_type == "router_llm") =>
            {
                issues.push(node_issue(
                    "semantic_quarantine_router_source",
                    format!(
                        "Quarantine detector {:?} cannot target a router because routing choices are persisted before operator replacement",
                        det.id
                    ),
                    &det.source_node_id,
                ));
            }
            _ => {}
        }
        if det.kind == "expression" {
            let (ok, msg) = valid_expr(&det.pass_when);
            if !ok {
                let message = if msg.is_empty() {
                    format!("Semantic detector {:?} has an invalid expression", det.id)
                } else {
                    msg
                };
                issues.push(node_issue(
                    "semantic_detector_invalid_expression",
                    message,
                    &det.source_node_id,
                ));
            }
            let stripped = QUOTED_LITERAL_PATTERN.replace_all(&det.pass_when, "");
            if GRAMMAR_CALL_PATTERN.is_match(&stripped) {
                issues.push(node_issue(
                    "semantic_detector_invalid_expression",
                    format!(
                        "Semantic detector {:?} cannot use catalog() or coalesce() in passWhen; read the value in an earlier step and compare its output",
                        det.id
                    ),
                    &det.source_node_id,
                ));
            }
        }
        if det.action == "quarantine" {
            let reachable = reachable_nodes_without(wf, &det.source_node_id);
            for &effect_id in &guarded_set {
                if det.source_node_id == effect_id || reachable.contains(effect_id) {
                    issues.push(node_issue(
                        "semantic_detector_does_not_guard_effect",
                        format!(
                            "Quarantine detector {:?} must run on every path before recovery effect node {:?}",
                            det.id, effect_id
                        ),
                        effect_id,
                    ));
                }
            }
        }
    }

    for fixture in &semantic.evaluation_fixtures {
        if !node_by_id.contains_key(fixture.source_node_id.as_str()) {
            issues.push(node_issue(
                "semantic_fixture_unknown_source",
                format!(
                    "Semantic evaluation fixture {:?} references an unknown source node: {}",
                    fixture.id, fixture.source_node_id
                ),
                &fixture.source_node_id,
            ));
        } else if !detector_sources.contains(fixture.source_node_id.as_str()) {
            issues.push(node_issue(
                "semantic_fixture_without_detector",
                format!(
                    "Semantic evaluation fixture {:?} has no detector on source node {:?}",
                    fixture.id, fixture.source_node_id
                ),
                &fixture.source_node_id,
            ));
        }
    }

    let outcomes = evaluate_semantic_outcome_fixtures(contract);
    for out in &outcomes {
        if !out.passed {
            issues.push(node_issue(
                "semantic_fixture_mismatch",
                format!(
                    "Semantic evaluation fixture {:?} expected {} but evaluated as {}",
                    out.id, out.expected, out.actual
                ),
                &out.source_node_id,
            ));
        }
    }
    for det in &semantic.detectors {
        let mut has_pass = false;
        let mut has_violation = false;
        for out in &outcomes {
            if out.source_node_id != det.source_node_id {
                continue;
            }
            if out.expected == "pass" && out.actual == "pass" {
                has_pass = true;
            }
            if out.expected == "violation" && out.violation_detector_ids.contains(&det.id) {
                has_violation = true;
            }
        }
        if !has_pass {
            issues.push(node_issue(
                "semantic_detector_missing_pass_fixture",
                format!(
                    "Semantic detector {:?} requires a passing evaluation fixture for source node {:?}",
                    det.id, det.source_node_id
                ),
                &det.source_node_id,
            ));
        }
        if !has_violation {
            issues.push(node_issue(
                "semantic_detector_missing_violation_fixture",
                format!(
                    "Semantic detector {:?} requires a violation fixture that exercises that detector",
                    det.id
                ),
                &det.source_node_id,
            ));
        }
    }
}

/* --------------------- Workflow Save & Snippet Helpers -------------------- */

pub fn unknown_workflow_save_field(doc: &Map<String, Value>) -> Option<String> {
    const ALLOWED: [&str; 13] = [
        "dslVersion",
        "id",
        "name",
        "metadata",
        "inputs",
        "outputs",
        "templatePolicy",
        "recovery",
        "ui",
        "nodes",
        "edges",
        "upstreamHealthSources",
        "source",
    ];
    doc.keys().find(|k| !ALLOWED.contains(&k.as_str())).cloned()
}

pub fn contract_field(issues: &[DomainIssue]) -> String {
    let Some(first) = issues.first() else {
        return String::new();
    };
    first.message.split(':').next().unwrap_or("").to_owned()
}

pub fn validate_upstream_tags(tags: Option<&[String]>) -> Result<Option<String>, &'static str> {
    let Some(tags) = tags else {
        return Ok(None);
    };
    if tags.len() > 50 {
        return Err("upstreamHealthSources allows at most 50 names");
    }
    let mut normalized = Vec::with_capacity(tags.len());
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() || trimmed.len() > 80 {
            return Err("upstreamHealthSources entries must be 1..80 characters");
        }
        normalized.push(trimmed.to_owned());
    }
    serde_json::to_string(&normalized)
        .map(Some)
        .map_err(|_| "upstreamHealthSources not serializable")
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnippetMutationBody {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub nodes: Vec<Map<String, Value>>,
    #[serde(default)]
    pub edges: Vec<Map<String, Value>>,
    #[serde(default)]
    pub entry_node_id: String,
}

pub fn validate_snippet_body(body: &mut SnippetMutationBody) -> Result<(), String> {
    body.name = body.name.trim().to_owned();
    if body.name.is_empty() || body.name.chars().count() > 120 {
        return Err("name must be 1..120 characters".to_owned());
    }
    if body.description.chars().count() > 400 {
        return Err("description must be at most 400 characters".to_owned());
    }
    if !matches!(
        body.category.as_str(),
        "retry"
            | "approval"
            | "notification"
            | "transform"
            | "error_handling"
            | "trigger"
            | "custom"
    ) {
        return Err("unknown snippet category".to_owned());
    }
    if body.tags.len() > 10 {
        return Err("at most 10 tags".to_owned());
    }
    if body.nodes.is_empty() || body.nodes.len() > 20 {
        return Err("snippets carry 1..20 nodes".to_owned());
    }
    if body.edges.len() > 40 {
        return Err("at most 40 edges".to_owned());
    }
    let mut seen_tags = HashSet::with_capacity(body.tags.len());
    for tag in &mut body.tags {
        let trimmed = tag.trim().to_owned();
        if trimmed.is_empty() || trimmed.chars().count() > 40 {
            return Err("tags must be non-empty and at most 40 characters".to_owned());
        }
        if !seen_tags.insert(trimmed.clone()) {
            return Err("tags must be unique".to_owned());
        }
        *tag = trimmed;
    }

    let raw = serde_json::to_vec(&serde_json::json!({
        "nodes": body.nodes,
        "edges": body.edges,
    }))
    .map_err(|_| "snippet nodes and edges must be valid JSON".to_owned())?;
    let wf = match parse_workflow(&raw) {
        Ok(w) => w,
        Err(issues) => {
            return Err(issues
                .first()
                .map(|i| format!("{}: {}", i.code, i.message))
                .unwrap_or_else(|| "snippet nodes and edges are invalid".to_owned()));
        }
    };
    let res = validate_workflow_draft(&wf);
    if !res.valid {
        let first = &res.issues[0];
        return Err(format!("{}: {}", first.code, first.message));
    }
    if !body.entry_node_id.is_empty() {
        body.entry_node_id = body.entry_node_id.trim().to_owned();
        if !wf.nodes.iter().any(|n| n.id == body.entry_node_id) {
            return Err("entryNodeId must reference a snippet node".to_owned());
        }
    }
    for issue in check_workflow_readiness(&wf, &ReadinessOptions::default()).issues {
        if issue.code == "raw_secret_in_config" {
            return Err(format!("{}: {}", issue.code, issue.message));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_dag_cycles_tools_and_expressions() {
        let valid_wf = parse_workflow(
            br#"{"nodes":[{"id":"a","type":"noop","config":{}},{"id":"b","type":"tool","config":{"tool":"text.uppercase","input":{"value":"hi"}}}],"edges":[{"from":"a","to":"b","condition":"context.input.ok === true"}]}"#,
        )
        .unwrap();
        let res = validate_workflow(&valid_wf);
        assert!(res.valid, "issues: {:?}", res.issues);

        let cycle_wf = parse_workflow(
            br#"{"nodes":[{"id":"a","type":"noop","config":{}},{"id":"b","type":"noop","config":{}}],"edges":[{"from":"a","to":"b"},{"from":"b","to":"a"}]}"#,
        )
        .unwrap();
        let cyc = validate_workflow(&cycle_wf);
        assert!(!cyc.valid);
        assert!(cyc.issues.iter().any(|i| i.code == "cycle_detected"));
        assert!(cyc.issues.iter().any(|i| i.code == "missing_start_node"));

        let bad_tool = parse_workflow(
            br#"{"nodes":[{"id":"a","type":"tool","config":{"tool":"text.uppercase","input":{}}}],"edges":[]}"#,
        )
        .unwrap();
        assert!(!validate_workflow(&bad_tool).valid);
        assert!(validate_workflow_draft(&bad_tool).valid);
    }

    #[test]
    fn validates_snippet_body_rejects_raw_secret_and_bad_entry() {
        let fake_key = ["sk", "ant", "abcdefghijklmnopqrstuvwx"].join("-");
        let mut body = SnippetMutationBody {
            name: "Bad".to_owned(),
            description: String::new(),
            category: "custom".to_owned(),
            tags: vec![],
            nodes: vec![
                serde_json::json!({"id":"n1","type":"http","config":{"url":"https://example.com","headers":{"Authorization":format!("Bearer {fake_key}")}}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            edges: vec![],
            entry_node_id: String::new(),
        };
        let err = validate_snippet_body(&mut body).unwrap_err();
        assert!(err.starts_with("raw_secret_in_config:"));
    }
}
