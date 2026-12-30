use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use url::Url;

use crate::agentclient::TOKEN_PREFIX;
use crate::agentsession::OBSERVED_PLACEHOLDER_PREFIX;
use crate::authoring::{Binding, BindingReport, BriefCompilation, IntentBrief, bind_workflow_json};
use crate::hookwire::{PublishCheck, PublishFixture};
use crate::orgconfig::scrub_secret_shapes;
use crate::runstart::draft_pin_allowed;
use crate::tools::AuthoringCatalog;
use crate::workflow::{
    CODE_INVALID_CONTRACT, DomainIssue, Node, ReadinessIssue, ReadinessOptions, ReadinessResult,
    Workflow, check_workflow_readiness, node_may_have_effect,
};
use crate::workflow_validate::{
    CODE_NODE_TYPE_NOT_EXECUTABLE, evaluate_semantic_outcome_fixtures, validate_workflow,
    validate_workflow_draft,
};

pub const MAX_MCP_REQUEST_BYTES: usize = 256_000;
pub const MAX_MCP_RESPONSE_BYTES: usize = 256_000;
pub const MAX_MCP_WORKFLOW_DOCUMENT_BYTES: usize = 128_000;
pub const MAX_MCP_OUTPUT_VALUE_BYTES: usize = 32_000;
pub const MAX_MCP_ERROR_SUMMARY_RUNES: usize = 300;
pub const MAX_MCP_IDENTIFIER_RUNES: usize = 256;
pub const MAX_MCP_CURSOR_RUNES: usize = 1024;
pub const MAX_MCP_VERSIONS_LISTED: i64 = 20;
pub const MAX_MCP_PROPOSAL_NODES: usize = 100;
pub const MAX_MCP_PROPOSAL_ISSUES: usize = 50;
pub const MAX_ASSURANCE_ISSUE_CODES: usize = 50;
pub const MAX_QUALIFICATIONS_PER_HOUR: i32 = 30;
pub const MAX_DRAFT_RUNS_PER_HOUR: i32 = 120;
pub const MAX_FIXTURES: usize = 20;
pub const MAX_FIXTURE_STUB_BYTES: usize = 64 << 10;
pub const MAX_FIXTURES_BYTES: usize = 256 << 10;

pub const MCP_WRITES_SETTING: &str = "JANUSLY_MCP_WRITES_ENABLED";
pub const MCP_WRITES_CONSENT: &str = "mcp.writeConsent";
pub const CEILING_CAPABILITIES: &str = "capabilities";

pub const WORKFLOW_DOCUMENT_SHAPE: &str = r#"{"id":"optional-stable-id","name":"Name","dslVersion":"1.0","nodes":[{"id":"step","type":"noop","config":{}}],"edges":[{"from":"step","to":"next"}],"outputs":{"key":"{{context.step.output.field}}"}}"#;

pub const TEMPLATE_GUIDE: &str = "Use {{context.input.x}} for run input and {{context.<nodeId>.output...}} for earlier steps. Unresolved paths render empty unless templatePolicy is strict.";

const TOKEN_QUERY_PARAMS: &[&str] = &[
    "access_token",
    "token",
    "api_key",
    "key",
    "auth",
    "authorization",
];

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    "2026-07-28",
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

static CREDENTIAL_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_.-]{0,127}$").expect("valid cred regex"));

pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested {
        for &supported in SUPPORTED_PROTOCOL_VERSIONS {
            if req == supported {
                return supported;
            }
        }
    }
    "2025-06-18"
}

pub fn token_in_query(raw_query: Option<&str>) -> Option<String> {
    let raw = raw_query?;
    if raw.is_empty() {
        return None;
    }
    let decoded = percent_decode_query(raw);
    if decoded.contains(TOKEN_PREFIX) || raw.contains(TOKEN_PREFIX) {
        return Some("(agent token)".to_owned());
    }
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        if v.contains(TOKEN_PREFIX) {
            return Some("(agent token)".to_owned());
        }
        if TOKEN_QUERY_PARAMS
            .iter()
            .any(|refused| k.eq_ignore_ascii_case(refused))
        {
            return Some(k.into_owned());
        }
    }
    None
}

fn percent_decode_query(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn forwarded_plain_http<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    for value in values {
        for proto in value.split(',') {
            if proto.trim().eq_ignore_ascii_case("http") {
                return true;
            }
        }
    }
    false
}

pub fn host_allowed(hostport: &str, allowed: &HashSet<String>) -> bool {
    let host = extract_host(hostport);
    if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    allowed.contains(&host)
}

fn extract_host(hostport: &str) -> String {
    let trimmed = hostport.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        return rest[..end].to_ascii_lowercase();
    }
    if let Some((host, port)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return host.to_ascii_lowercase();
    }
    trimmed
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase()
}

pub fn mcp_http_allowed_hosts_from_env() -> HashSet<String> {
    let mut allowed = HashSet::new();
    if let Ok(base) = std::env::var("JANUSLY_WEB_BASE_URL") {
        let trimmed = base.trim();
        if let Ok(parsed) = Url::parse(trimmed)
            && let Some(host) = parsed.host_str()
        {
            allowed.insert(
                host.trim_matches(|c| c == '[' || c == ']')
                    .to_ascii_lowercase(),
            );
        }
    }
    if let Ok(raw) = std::env::var("JANUSLY_MCP_ALLOWED_HOSTS") {
        for part in raw.split(|c: char| c == ',' || c.is_whitespace()) {
            let trimmed = part.trim();
            if !trimmed.is_empty() && !trimmed.contains(['/', ':', '@']) {
                allowed.insert(trimmed.to_ascii_lowercase());
            }
        }
    }
    allowed
}

pub fn mcp_http_refuse_forwarded_http_from_env() -> bool {
    let production = std::env::var("JANUSLY_ENV")
        .map(|v| v.trim().eq_ignore_ascii_case("production"))
        .unwrap_or(false);
    let trusted_proxy = std::env::var("JANUSLY_TRUSTED_PROXY").as_deref() == Ok("true");
    production && trusted_proxy
}

pub fn www_authenticate_header(resource_metadata_url: Option<&str>, invalid_token: bool) -> String {
    let mut header = r#"Bearer realm="janusly""#.to_owned();
    if let Some(url) = resource_metadata_url
        && !url.is_empty()
    {
        header.push_str(r#", resource_metadata=""#);
        header.push_str(url);
        header.push('"');
    }
    if invalid_token {
        header.push_str(r#", error="invalid_token""#);
    }
    header
}

pub fn is_json_batch(body: &[u8]) -> bool {
    let trimmed = body
        .iter()
        .copied()
        .skip_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
    matches!(trimmed.take(1).next(), Some(b'['))
}

pub fn write_gate_refused_by(result: &str, key: &str) -> Value {
    json!({ "result": result, "key": key })
}

pub fn valid_mcp_identifier(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && trimmed.chars().count() <= MAX_MCP_IDENTIFIER_RUNES
}

pub fn valid_optional_mcp_identifier(value: &str) -> bool {
    value.trim().is_empty() || valid_mcp_identifier(value)
}

pub fn valid_optional_mcp_cursor(value: &str) -> bool {
    value.chars().count() <= MAX_MCP_CURSOR_RUNES
}

pub fn is_valid_credential_name(value: &str) -> bool {
    CREDENTIAL_NAME_PATTERN.is_match(value)
}

pub fn bounded_mcp_text(value: &str, max_runes: usize) -> String {
    let scrubbed = scrub_secret_shapes(value.trim());
    let cleaned: String = scrubbed
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let runes: Vec<char> = collapsed.chars().collect();
    if runes.len() > max_runes {
        let mut out: String = runes[..max_runes.saturating_sub(1)].iter().collect();
        out.push('…');
        out
    } else {
        collapsed
    }
}

pub fn audit_tool_name(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return "unknown".to_owned();
    }
    if trimmed.chars().count() > MAX_MCP_IDENTIFIER_RUNES {
        return "oversized".to_owned();
    }
    bounded_mcp_text(trimmed, MAX_MCP_IDENTIFIER_RUNES)
}

pub fn safe_error_projection(raw: Option<&str>) -> Value {
    let mut view = Map::new();
    let bytes = raw.unwrap_or("");
    view.insert("present".to_owned(), Value::Bool(!bytes.is_empty()));
    if bytes.is_empty() {
        return Value::Object(view);
    }
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(bytes) else {
        return Value::Object(view);
    };
    for key in ["code", "name", "class", "type"] {
        if let Some(val) = obj.get(key).and_then(scalar_string)
            && !val.is_empty()
        {
            view.insert(key.to_owned(), Value::String(bounded_mcp_text(&val, 80)));
        }
    }
    for key in ["message", "error", "reason"] {
        if let Some(val) = obj.get(key).and_then(scalar_string)
            && !val.is_empty()
        {
            view.insert(
                "summary".to_owned(),
                Value::String(bounded_mcp_text(&val, MAX_MCP_ERROR_SUMMARY_RUNES)),
            );
            break;
        }
    }
    Value::Object(view)
}

pub fn scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub fn scrub_secret_shapes_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(scrub_secret_shapes(s)),
        Value::Array(items) => Value::Array(items.iter().map(scrub_secret_shapes_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), scrub_secret_shapes_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub fn bounded_output_value(raw: &str) -> Value {
    if raw.len() > MAX_MCP_OUTPUT_VALUE_BYTES {
        return json!({ "omitted": "exceeds 32000 bytes", "bytes": raw.len() });
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(val) => scrub_secret_shapes_value(&val),
        Err(_) => json!({ "omitted": "unreadable" }),
    }
}

pub fn call_subject(arguments: Option<&Map<String, Value>>) -> Option<BTreeMap<String, String>> {
    let args = arguments?;
    let mut subject = BTreeMap::new();
    for key in ["workflowId", "runId", "caseId", "draftId", "deadLetterId"] {
        if let Some(Value::String(id)) = args.get(key)
            && is_subject_id(id)
        {
            subject.insert(key.to_owned(), id.clone());
        }
    }
    if subject.is_empty() {
        None
    } else {
        Some(subject)
    }
}

fn is_subject_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|r| r.is_ascii_alphanumeric() || matches!(r, '-' | '_' | '.' | ':'))
}

#[derive(Debug, Clone)]
pub struct PageWindow {
    pub limit: i64,
    pub before: DateTime<Utc>,
    pub before_id: String,
}

pub fn parse_page_bounds(limit: i64, cursor: &str) -> Result<PageWindow, &'static str> {
    if !(0..=100).contains(&limit) {
        return Err("limit must be between 1 and 100; omit it for 20");
    }
    let resolved_limit = if limit == 0 { 20 } else { limit };
    let mut page = PageWindow {
        limit: resolved_limit,
        before: Utc::now() + Duration::hours(24),
        before_id: "\u{FFFD}".to_owned(),
    };
    if cursor.is_empty() {
        return Ok(page);
    }
    let Some((at, id)) = cursor.split_once('|') else {
        return Err("cursor is malformed; pass nextCursor from the previous page unchanged");
    };
    if id.is_empty() {
        return Err("cursor is malformed; pass nextCursor from the previous page unchanged");
    }
    let parsed = DateTime::parse_from_rfc3339(at)
        .map_err(|_| "cursor is malformed; pass nextCursor from the previous page unchanged")?;
    page.before = parsed.with_timezone(&Utc);
    page.before_id = id.to_owned();
    Ok(page)
}

/* --------------------- PublishGate Checks -------------------------------- */

const LOGIC_TYPES: &[&str] = &[
    "transform",
    "condition",
    "noop",
    "router",
    "parallel_fork",
    "join",
    "wait_until",
];
const PERSON_TYPES: &[&str] = &["approval", "human_form"];
const TRIGGER_TYPES: &[&str] = &[
    "schedule",
    "webhook",
    "webhook_received",
    "email_received",
    "file_dropped",
    "pagerduty_incident",
    "mcp_server_event",
];
const PURE_TOOLS: &[&str] = &[
    "text.uppercase",
    "json.parse",
    "json.pick",
    "json.set",
    "json.merge",
    "csv.parse",
    "csv.filter",
    "csv.stringify",
    "time.now",
    "time.window",
];

fn mentions_sensitive(value: &Value) -> bool {
    let raw = serde_json::to_string(value)
        .unwrap_or_default()
        .to_ascii_lowercase();
    raw.contains("secret") || raw.contains("env.")
}

fn mentions_catalog(value: &Value) -> bool {
    let raw = serde_json::to_string(value).unwrap_or_default();
    raw.contains("catalog(")
}

fn pure_step(node: &Node) -> bool {
    let cfg = Value::Object(node.config.clone());
    if mentions_sensitive(&cfg) || mentions_catalog(&cfg) {
        return false;
    }
    if node.node_type == "tool" {
        let name = node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("");
        return PURE_TOOLS.contains(&name);
    }
    LOGIC_TYPES.contains(&node.node_type.as_str())
        || PERSON_TYPES.contains(&node.node_type.as_str())
}

pub fn effect_nodes(wf: &Workflow) -> Vec<String> {
    wf.nodes
        .iter()
        .filter(|n| node_may_have_effect(n))
        .map(|n| n.id.clone())
        .collect()
}

pub fn stub_required(wf: &Workflow) -> Vec<String> {
    wf.nodes
        .iter()
        .filter(|n| {
            let cfg = Value::Object(n.config.clone());
            !pure_step(n)
                && (!TRIGGER_TYPES.contains(&n.node_type.as_str())
                    || mentions_sensitive(&cfg)
                    || mentions_catalog(&cfg))
        })
        .map(|n| n.id.clone())
        .collect()
}

pub fn catalog_read_checks(wf: &Workflow) -> Vec<PublishCheck> {
    let mut checks = Vec::new();
    let refuse = |path: String| {
        PublishCheck::failed(
            "catalog_unstubbable",
            path,
            "this reads the organization catalog, and no fixture can stub it here",
            "Read the value in a catalog.lookup step, stub that step, and use its output.",
        )
    };
    for (index, edge) in wf.edges.iter().enumerate() {
        if !edge.condition.is_empty() && mentions_catalog(&Value::String(edge.condition.clone())) {
            checks.push(refuse(format!("/edges/{index}/condition")));
        }
    }
    if let Ok(val) = serde_json::to_value(&wf.outputs)
        && mentions_catalog(&val)
    {
        checks.push(refuse("/outputs".to_owned()));
    }
    checks
}

pub fn parse_publish_fixtures(
    raw: &[u8],
    wf: &Workflow,
) -> (Vec<PublishFixture>, Vec<PublishCheck>) {
    if raw.is_empty() || raw == b"null" {
        return (Vec::new(), Vec::new());
    }
    if raw.len() > MAX_FIXTURES_BYTES {
        return (
            Vec::new(),
            vec![PublishCheck::failed(
                "fixtures_too_large",
                "/fixtures",
                "fixtures exceed 256 KiB",
                "Keep fixture inputs and stubs small.",
            )],
        );
    }
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(raw) else {
        return (
            Vec::new(),
            vec![PublishCheck::failed(
                "fixtures_invalid",
                "/fixtures",
                "fixtures must be an array of {name, input, stubs, expect}",
                "Match the fixture shape in drafts.save's inputSchema.",
            )],
        );
    };
    // Reject unknown top-level fixture keys like Go's DisallowUnknownFields().
    let mut fixtures = Vec::with_capacity(items.len());
    for item in &items {
        let Some(obj) = item.as_object() else {
            return (
                Vec::new(),
                vec![PublishCheck::failed(
                    "fixtures_invalid",
                    "/fixtures",
                    "fixtures must be an array of {name, input, stubs, expect}",
                    "Match the fixture shape in drafts.save's inputSchema.",
                )],
            );
        };
        for key in obj.keys() {
            if !matches!(key.as_str(), "name" | "input" | "stubs" | "expect") {
                return (
                    Vec::new(),
                    vec![PublishCheck::failed(
                        "fixtures_invalid",
                        "/fixtures",
                        "fixtures must be an array of {name, input, stubs, expect}",
                        "Match the fixture shape in drafts.save's inputSchema.",
                    )],
                );
            }
        }
        if let Some(Value::Object(exp_obj)) = obj.get("expect") {
            for key in exp_obj.keys() {
                if !matches!(key.as_str(), "status" | "output") {
                    return (
                        Vec::new(),
                        vec![PublishCheck::failed(
                            "fixtures_invalid",
                            "/fixtures",
                            "fixtures must be an array of {name, input, stubs, expect}",
                            "Match the fixture shape in drafts.save's inputSchema.",
                        )],
                    );
                }
            }
        }
        let Ok(parsed) = serde_json::from_value::<PublishFixture>(item.clone()) else {
            return (
                Vec::new(),
                vec![PublishCheck::failed(
                    "fixtures_invalid",
                    "/fixtures",
                    "fixtures must be an array of {name, input, stubs, expect}",
                    "Match the fixture shape in drafts.save's inputSchema.",
                )],
            );
        };
        fixtures.push(parsed);
    }

    if fixtures.len() > MAX_FIXTURES {
        return (
            Vec::new(),
            vec![PublishCheck::failed(
                "fixtures_too_many",
                "/fixtures",
                "at most 20 fixtures",
                "Keep the cases that matter.",
            )],
        );
    }

    let node_types: HashMap<&str, &str> = wf
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.node_type.as_str()))
        .collect();
    let mut checks = Vec::new();
    let mut names = HashSet::new();
    for (index, fixture) in fixtures.iter().enumerate() {
        let path = format!("/fixtures/{index}");
        let name = fixture.name.trim();
        if name.is_empty() || name.len() > 80 || names.contains(name) {
            checks.push(PublishCheck::failed(
                "fixture_name_invalid",
                format!("{path}/name"),
                "each fixture needs a unique name of at most 80 characters",
                "Name the case it covers.",
            ));
        }
        names.insert(name.to_owned());
        if !matches!(
            fixture.expect.status.as_str(),
            "succeeded" | "failed" | "waiting"
        ) {
            checks.push(PublishCheck::failed(
                "fixture_expectation_invalid",
                format!("{path}/expect/status"),
                "expect.status must be succeeded, failed or waiting",
                "Say how the run must end.",
            ));
        }
        let mut scan_obj = Map::new();
        if let Some(input) = &fixture.input {
            scan_obj.insert("input".to_owned(), Value::Object(input.clone()));
        }
        if let Some(stubs) = &fixture.stubs {
            scan_obj.insert("stubs".to_owned(), Value::Object(stubs.clone()));
        }
        for secret_path in secret_literal_paths(&Value::Object(scan_obj), &path) {
            checks.push(PublishCheck::failed(
                "secret_literal",
                secret_path,
                "a fixture value looks like a secret written in clear",
                "Use a made-up value; fixtures are stored with the draft.",
            ));
        }
        if let Some(stubs) = &fixture.stubs {
            let mut keys: Vec<&str> = stubs.keys().map(String::as_str).collect();
            keys.sort_unstable();
            for node_id in keys {
                let stub_path = format!("{path}/stubs/{node_id}");
                match node_types.get(node_id) {
                    None => checks.push(PublishCheck::failed(
                        "fixture_stub_unknown_step",
                        stub_path.clone(),
                        "the stub names a step the workflow does not have",
                        "Stub an existing step id.",
                    )),
                    Some(kind) if !draft_pin_allowed(kind) => checks.push(PublishCheck::failed(
                        "fixture_stub_not_allowed",
                        stub_path.clone(),
                        "approvals, forms and routers cannot be stubbed",
                        "Expect status waiting instead of stubbing a person's step.",
                    )),
                    _ => {}
                }
                let size_bad = serde_json::to_vec(&stubs[node_id])
                    .map(|b| b.len() > MAX_FIXTURE_STUB_BYTES)
                    .unwrap_or(true);
                if size_bad {
                    checks.push(PublishCheck::failed(
                        "fixture_stub_too_large",
                        stub_path,
                        "a stub is at most 64 KiB",
                        "Stub only the fields later steps read.",
                    ));
                }
            }
        }
    }
    (fixtures, checks)
}

pub fn static_publish_checks(
    wf: &Workflow,
    document: &Value,
    fixtures: &[PublishFixture],
    catalog: &AuthoringCatalog,
    readiness_opts: &ReadinessOptions,
) -> Vec<PublishCheck> {
    let mut checks = Vec::new();
    for issue in validate_workflow(wf).issues {
        if issue.code == CODE_NODE_TYPE_NOT_EXECUTABLE {
            continue;
        }
        checks.push(PublishCheck::failed(
            format!("invalid_{}", issue.code),
            node_path(issue.node_id.as_deref().unwrap_or("")),
            issue.message,
            "Fix the step; catalog.describe section=nodes shows a valid example.",
        ));
    }
    let readiness = check_workflow_readiness(wf, readiness_opts);
    for issue in readiness.issues {
        if issue.severity == "error" {
            checks.push(PublishCheck::failed(
                format!("not_ready_{}", issue.code),
                node_path(issue.node_id.as_deref().unwrap_or("")),
                issue.message,
                issue.suggestion.unwrap_or_default(),
            ));
        }
    }
    if wf.outputs.as_ref().is_none_or(BTreeMap::is_empty) {
        checks.push(PublishCheck::failed(
            "intent_missing",
            "/outputs",
            "the workflow declares no outputs, so nothing says what it promises",
            "Declare outputs: the fields a successful run returns.",
        ));
    }
    let effects = effect_nodes(wf);
    if !effects.is_empty() {
        checks.extend(recovery_publish_checks(wf));
    }
    for node in &wf.nodes {
        if effects.contains(&node.id)
            && node.config.get("resultPolicy").and_then(Value::as_str) == Some("envelope")
        {
            checks.push(PublishCheck::failed(
                "result_unchecked",
                format!("{}/config/resultPolicy", node_path(&node.id)),
                "a write step opts out of checking its result, so a failed send would read as success",
                "Remove resultPolicy or set it to require_ok.",
            ));
        }
    }
    let required = stub_required(wf);
    for (index, fixture) in fixtures.iter().enumerate() {
        for node_id in &required {
            let stubbed = fixture
                .stubs
                .as_ref()
                .is_some_and(|s| s.contains_key(node_id));
            if !stubbed {
                checks.push(PublishCheck::failed(
                    "stub_required",
                    format!("/fixtures/{index}/stubs/{node_id}"),
                    "this step reaches outside Janusly, or reads a secret or the organization catalog, so a fixture may not run it before a person approves the workflow",
                    "Stub its output in this fixture.",
                ));
            }
        }
    }
    checks.extend(catalog_read_checks(wf));
    if let Ok(outputs_val) = serde_json::to_value(&wf.outputs)
        && mentions_sensitive(&outputs_val)
    {
        checks.push(PublishCheck::failed(
            "secret_in_outputs",
            "/outputs",
            "a declared output references a secret or the environment, which would put it in the run's output",
            "Remove the reference from outputs.",
        ));
    }
    if fixtures.is_empty() {
        checks.push(PublishCheck::failed(
            "fixtures_missing",
            "/fixtures",
            "the draft has no behaviour fixtures",
            "Add at least one fixture with an input and the output it must produce.",
        ));
    }
    for path in placeholder_paths(document, "") {
        checks.push(PublishCheck::failed(
            "observed_placeholder",
            path,
            "this value was left open when the draft was made from an observed session",
            "Replace it with the real value; a session shows what ran, not what it was for.",
        ));
    }
    for path in secret_literal_paths(document, "") {
        checks.push(PublishCheck::failed(
            "secret_literal",
            path,
            "a value looks like a secret written in clear",
            "Reference a credential instead; credentials.request returns a link for a person.",
        ));
    }
    let (bindings, _, _) = bind_workflow_json(catalog, document);
    for missing in bindings.missing {
        let (code, mut fix) = if missing.kind == "credential" {
            (
                "credential_missing",
                "Ask a person to create the credential; credentials.request returns the link."
                    .to_owned(),
            )
        } else {
            (
                "capability_missing",
                "Use a name catalog.describe lists.".to_owned(),
            )
        };
        let message = if missing.requested.is_empty() {
            format!("{} is incomplete: {}", missing.field, missing.reason)
        } else {
            format!(
                "{} {:?} is not available in this organization",
                missing.kind, missing.requested
            )
        };
        if !missing.alternatives.is_empty() {
            fix.push_str(" Closest: ");
            fix.push_str(&missing.alternatives.join(", "));
            fix.push('.');
        }
        checks.push(PublishCheck::failed(
            code,
            format!(
                "{}/{}",
                node_path(&missing.node_id),
                missing.field.replace('.', "/")
            ),
            message,
            fix,
        ));
    }
    if checks.is_empty() {
        checks.push(PublishCheck::passed(
            "static",
            "structure, readiness, contracts, credentials and literals passed",
        ));
    }
    checks
}

fn recovery_publish_checks(wf: &Workflow) -> Vec<PublishCheck> {
    let Some(contract) = wf.recovery.as_ref().and_then(|r| r.contract.as_ref()) else {
        return vec![PublishCheck::failed(
            "recovery_contract_missing",
            "/recovery/contract",
            "the workflow writes but has no Recovery Contract v2",
            "Declare a recovery contract with detectors and evaluation fixtures.",
        )];
    };
    if contract.version != "2" {
        return vec![PublishCheck::failed(
            "recovery_contract_missing",
            "/recovery/contract",
            "the workflow writes but has no Recovery Contract v2",
            "Declare a recovery contract with detectors and evaluation fixtures.",
        )];
    }
    let outcomes = evaluate_semantic_outcome_fixtures(contract);
    if outcomes.is_empty() {
        return vec![PublishCheck::failed(
            "recovery_fixtures_missing",
            "/recovery/contract/failure/semantic/evaluationFixtures",
            "the recovery contract has no evaluation fixtures",
            "Add a pass and a violation fixture for each detector.",
        )];
    }
    outcomes
        .into_iter()
        .filter(|o| !o.passed)
        .map(|o| {
            PublishCheck::failed(
                "recovery_fixture_failed",
                "/recovery/contract/failure/semantic/evaluationFixtures",
                format!("recovery fixture {} expected {}", o.id, o.expected),
                "Fix the detector or the fixture.",
            )
        })
        .collect()
}

fn node_path(node_id: &str) -> String {
    if node_id.is_empty() {
        String::new()
    } else {
        format!("/nodes/{node_id}")
    }
}

fn placeholder_paths(value: &Value, path: &str) -> Vec<String> {
    match value {
        Value::String(s) => {
            if s.to_ascii_lowercase().contains(OBSERVED_PLACEHOLDER_PREFIX) {
                vec![path.to_owned()]
            } else {
                Vec::new()
            }
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let segment = if path == "/nodes"
                    && let Some(id) = item
                        .as_object()
                        .and_then(|o| o.get("id"))
                        .and_then(Value::as_str)
                    && !id.is_empty()
                {
                    id.to_owned()
                } else {
                    index.to_string()
                };
                out.extend(placeholder_paths(item, &format!("{path}/{segment}")));
            }
            out
        }
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let mut out = Vec::new();
            for key in keys {
                out.extend(placeholder_paths(&map[key], &format!("{path}/{key}")));
            }
            out
        }
        _ => Vec::new(),
    }
}

fn secret_literal_paths(value: &Value, path: &str) -> Vec<String> {
    match value {
        Value::String(s) => {
            if scrub_secret_shapes(s) != *s {
                vec![path.to_owned()]
            } else {
                Vec::new()
            }
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            for (index, item) in items.iter().enumerate() {
                out.extend(secret_literal_paths(item, &format!("{path}/{index}")));
            }
            out
        }
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let mut out = Vec::new();
            for key in keys {
                out.extend(secret_literal_paths(&map[key], &format!("{path}/{key}")));
            }
            out
        }
        _ => Vec::new(),
    }
}

pub fn publish_wait_message(reasons: &[String]) -> String {
    let parts: Vec<&str> = reasons
        .iter()
        .map(|r| match r.as_str() {
            "first_publish" => "the workflow was never published",
            "writes" => "a step may change something outside Janusly",
            "outbound" => "a step or trigger reaches outside Janusly",
            "callers" => "other workflows call this one",
            "triggers_changed" => "it removes, adds or changes triggers of the live version",
            "steps_removed" => "it removes steps of the live version",
            "outputs_removed" => "it removes outputs of the live version",
            other => other,
        })
        .collect();
    format!(
        "A person must approve this publication because {}. The live version keeps running unchanged until then.",
        parts.join("; ")
    )
}

/* --------------------- Assurance & Proposal Projections ------------------ */

pub fn validation_issue_views(issues: &[DomainIssue]) -> Vec<Value> {
    let mut views = Vec::new();
    let mut seen = HashSet::new();
    for issue in issues {
        if issue.code.is_empty() || !seen.insert(issue.code.as_str()) {
            continue;
        }
        views.push(json!({ "code": issue.code }));
        if views.len() == MAX_ASSURANCE_ISSUE_CODES {
            break;
        }
    }
    views
}

pub fn readiness_issue_views(issues: &[ReadinessIssue]) -> Vec<Value> {
    let mut views = Vec::new();
    let mut seen = HashSet::new();
    for issue in issues {
        if issue.code.is_empty() {
            continue;
        }
        let key = format!("{}\0{}", issue.code, issue.severity);
        if !seen.insert(key) {
            continue;
        }
        let mut obj = Map::new();
        obj.insert("code".to_owned(), Value::String(issue.code.clone()));
        if !issue.severity.is_empty() {
            obj.insert("severity".to_owned(), Value::String(issue.severity.clone()));
        }
        views.push(Value::Object(obj));
        if views.len() == MAX_ASSURANCE_ISSUE_CODES {
            break;
        }
    }
    views
}

pub fn assurance_projection(
    wf: &Workflow,
    readiness_opts: &ReadinessOptions,
) -> Map<String, Value> {
    let validation = validate_workflow(wf);
    let readiness = check_workflow_readiness(wf, readiness_opts);
    let mut input_fields: Vec<String> = wf
        .inputs
        .as_ref()
        .map(|i| i.properties.keys().cloned().collect())
        .unwrap_or_default();
    input_fields.sort();
    let mut output_fields: Vec<String> = wf
        .outputs
        .as_ref()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    output_fields.sort();

    let intent = json!({
        "declared": !output_fields.is_empty(),
        "inputFields": input_fields,
        "outputFields": output_fields,
    });
    let mut recovery_view = json!({ "declared": false });
    let mut qualification = json!({
        "declared": false,
        "status": "not_declared",
        "fixtureCount": 0,
        "fixturesReplayPassed": false,
    });
    let mut assurance_status = if output_fields.is_empty() {
        "uncontracted"
    } else {
        "intent_only"
    };

    if let Some(contract) = wf.recovery.as_ref().and_then(|r| r.contract.as_ref()) {
        let mut effect_kinds: Vec<String> = contract
            .effects
            .iter()
            .map(|e| e.kind.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        effect_kinds.sort();
        recovery_view = json!({
            "declared": true,
            "version": contract.version,
            "autonomyLevel": contract.autonomy_level,
            "minimumEvidenceLevel": contract.validation.minimum_evidence_level,
            "semanticMode": contract.failure.semantic.mode,
            "detectorCount": contract.failure.semantic.detectors.len(),
            "fixtureCount": contract.failure.semantic.evaluation_fixtures.len(),
            "effectCount": contract.effects.len(),
            "effectKinds": effect_kinds,
            "productionApprovalRequired": contract.approval.production_mutation == "required",
            "permission": contract.approval.permission,
        });
        assurance_status = "contracted";
        if contract.version == "2" {
            let outcomes = evaluate_semantic_outcome_fixtures(contract);
            let mut passed = !outcomes.is_empty();
            let mut pass_fixtures = 0usize;
            let mut violation_fixtures = 0usize;
            for o in &outcomes {
                passed = passed && o.passed;
                match o.expected.as_str() {
                    "pass" => pass_fixtures += 1,
                    "violation" => violation_fixtures += 1,
                    _ => {}
                }
            }
            let status = if passed && validation.valid {
                assurance_status = "qualified";
                "qualified"
            } else {
                "failed"
            };
            qualification = json!({
                "declared": true,
                "status": status,
                "detectorCount": contract.failure.semantic.detectors.len(),
                "fixtureCount": outcomes.len(),
                "passFixtureCount": pass_fixtures,
                "violationFixtureCount": violation_fixtures,
                "fixturesReplayPassed": passed,
            });
        }
    }
    if !validation.valid {
        assurance_status = "invalid";
    }

    let mut out = Map::new();
    out.insert("status".to_owned(), json!(assurance_status));
    out.insert(
        "validation".to_owned(),
        json!({ "valid": validation.valid, "issues": validation_issue_views(&validation.issues) }),
    );
    out.insert(
        "readiness".to_owned(),
        json!({ "status": readiness.status, "issues": readiness_issue_views(&readiness.issues) }),
    );
    out.insert("intent".to_owned(), intent);
    out.insert("recovery".to_owned(), recovery_view);
    out.insert("qualification".to_owned(), qualification);
    out
}

pub fn issue_suggestion(code: &str) -> &'static str {
    match code {
        CODE_INVALID_CONTRACT => "Match documentShape from catalog.describe section=nodes.",
        "empty_workflow" => "Add at least one step.",
        "unsupported_node_type" => "Use a type from catalog.describe section=nodes.",
        "http_missing_url" => "Set config.url.",
        "tool_missing_name" => "Set config.tool to a name from catalog.describe section=tools.",
        "tool_invalid_input" => "Match the tool's inputFields in catalog.describe section=tools.",
        "transform_missing_mapping" => "Set config.mapping to an object of output fields.",
        "condition_missing_expression" => "Set config.expression.",
        "edge_invalid_from" => "Point edge.from at an existing step id.",
        "edge_invalid_to" => "Point edge.to at an existing step id.",
        "schedule_invalid_cron" => "Use a five-field UTC cron such as 0 9 * * *.",
        "cycle_detected" => "Remove the edge that closes the cycle; workflows are acyclic.",
        "missing_start_node" => "Leave at least one step without incoming edges.",
        "duplicate_node_id" => "Give every step a unique id.",
        "node_id_reserved" => "Rename the step; input is reserved for the run input.",
        "retry_invalid_config" => "Set config.retry.maxAttempts to a positive integer.",
        _ => "Compare the step with its example in catalog.describe section=nodes.",
    }
}

pub fn actionable_issues(issues: &[DomainIssue]) -> Vec<Value> {
    issues
        .iter()
        .take(MAX_MCP_PROPOSAL_ISSUES)
        .map(|issue| {
            json!({
                "code": issue.code,
                "message": bounded_mcp_text(&issue.message, MAX_MCP_ERROR_SUMMARY_RUNES),
                "nodeId": bounded_mcp_text(issue.node_id.as_deref().unwrap_or(""), 160),
                "edgeId": bounded_mcp_text(issue.edge_id.as_deref().unwrap_or(""), 160),
                "suggestion": issue_suggestion(&issue.code),
            })
        })
        .collect()
}

pub fn mcp_binding_report_view(report: &BindingReport) -> Value {
    let convert = |bindings: &[Binding]| -> Vec<Value> {
        bindings
            .iter()
            .take(MAX_MCP_PROPOSAL_ISSUES)
            .map(|b| {
                json!({
                    "kind": bounded_mcp_text(&b.kind, 80),
                    "nodeId": bounded_mcp_text(&b.node_id, 160),
                    "field": bounded_mcp_text(&b.field, 160),
                    "requested": bounded_mcp_text(&b.requested, 240),
                    "resolvedId": bounded_mcp_text(&b.resolved_id, 240),
                    "alternatives": string_slice_view(&b.alternatives, 8, 240),
                    "reason": bounded_mcp_text(&b.reason, 160),
                })
            })
            .collect()
    };
    json!({
        "catalogVersion": report.catalog_version,
        "complete": report.complete,
        "resolved": convert(&report.resolved),
        "missing": convert(&report.missing),
        "omittedResolved": report.resolved.len().saturating_sub(MAX_MCP_PROPOSAL_ISSUES),
        "omittedMissing": report.missing.len().saturating_sub(MAX_MCP_PROPOSAL_ISSUES),
    })
}

pub fn mcp_workflow_proposal_view(
    compiled: &BriefCompilation,
    catalog: &AuthoringCatalog,
    bindings: &BindingReport,
    workflow: Option<&Workflow>,
    parse_issues: &[DomainIssue],
    mode: &str,
    readiness_opts: &ReadinessOptions,
) -> Map<String, Value> {
    let mut view = Map::new();
    view.insert("mode".to_owned(), json!(mode));
    view.insert("catalogVersion".to_owned(), json!(catalog.version));
    view.insert(
        "catalogWarnings".to_owned(),
        json!(string_slice_view(&catalog.warnings, 20, 120)),
    );
    view.insert("brief".to_owned(), mcp_brief_view(&compiled.brief));
    view.insert(
        "clarifyingQuestions".to_owned(),
        json!(string_slice_view(&compiled.clarifying_questions, 3, 300)),
    );
    view.insert("bindings".to_owned(), mcp_binding_report_view(bindings));
    view.insert(
        "applicable".to_owned(),
        json!(compiled.complete && bindings.complete && workflow.is_some()),
    );
    let Some(wf) = workflow else {
        view.insert(
            "workflow".to_owned(),
            json!({ "parseable": false, "nodeCount": 0, "edgeCount": 0, "nodes": [] }),
        );
        view.insert(
            "assurance".to_owned(),
            json!({
                "validation": { "valid": false, "issues": mcp_domain_issue_views(parse_issues) },
                "readiness": { "status": "fail", "issues": [] },
            }),
        );
        return view;
    };

    let nodes: Vec<Value> = wf
        .nodes
        .iter()
        .take(MAX_MCP_PROPOSAL_NODES)
        .map(|n| {
            json!({
                "id": bounded_mcp_text(&n.id, 160),
                "type": bounded_mcp_text(&n.node_type, 80),
            })
        })
        .collect();
    let mut node_types: Vec<String> = wf
        .nodes
        .iter()
        .take(MAX_MCP_PROPOSAL_NODES)
        .map(|n| n.node_type.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    node_types.sort();
    let validation = validate_workflow_draft(wf);
    let readiness = check_workflow_readiness(wf, readiness_opts);
    view.insert(
        "workflow".to_owned(),
        json!({
            "parseable": true,
            "id": bounded_mcp_text(&wf.id, 160),
            "name": bounded_mcp_text(&wf.name, 240),
            "nodeCount": wf.nodes.len(),
            "edgeCount": wf.edges.len(),
            "nodeTypes": node_types,
            "nodes": nodes,
            "truncatedNodes": wf.nodes.len().saturating_sub(nodes.len()),
        }),
    );
    view.insert(
        "assurance".to_owned(),
        mcp_proposal_assurance_view(wf, &validation.issues, validation.valid, &readiness),
    );
    view
}

fn mcp_brief_view(brief: &IntentBrief) -> Value {
    json!({
        "version": brief.version,
        "language": brief.language,
        "objective": bounded_mcp_text(&brief.objective, 1200),
        "trigger": bounded_mcp_text(&brief.trigger, 300),
        "inputs": string_slice_view(&brief.inputs, 12, 300),
        "expectedOutcome": bounded_mcp_text(&brief.expected_outcome, 1200),
        "externalEffects": string_slice_view(&brief.external_effects, 12, 300),
        "approvals": string_slice_view(&brief.approvals, 12, 300),
        "failurePolicy": bounded_mcp_text(&brief.failure_policy, 1200),
        "examples": string_slice_view(&brief.examples, 12, 300),
    })
}

fn mcp_proposal_assurance_view(
    wf: &Workflow,
    validation_issues: &[DomainIssue],
    valid: bool,
    readiness: &ReadinessResult,
) -> Value {
    let mut output_fields: Vec<String> = wf
        .outputs
        .as_ref()
        .map(|o| o.keys().map(|k| bounded_mcp_text(k, 160)).collect())
        .unwrap_or_default();
    output_fields.sort();
    let mut recovery_view = json!({ "declared": false });
    let mut qualification = json!({ "declared": false, "detectorCount": 0, "fixtureCount": 0 });
    if let Some(contract) = wf.recovery.as_ref().and_then(|r| r.contract.as_ref()) {
        recovery_view = json!({
            "declared": true,
            "version": contract.version,
            "autonomyLevel": contract.autonomy_level,
            "semanticMode": contract.failure.semantic.mode,
            "productionApprovalRequired": contract.approval.production_mutation == "required",
            "permission": contract.approval.permission,
        });
        qualification = json!({
            "declared": contract.version == "2",
            "detectorCount": contract.failure.semantic.detectors.len(),
            "fixtureCount": contract.failure.semantic.evaluation_fixtures.len(),
        });
    }
    let readiness_issues: Vec<Value> = readiness
        .issues
        .iter()
        .take(MAX_MCP_PROPOSAL_ISSUES)
        .map(|i| {
            json!({
                "code": i.code,
                "severity": i.severity,
                "nodeId": bounded_mcp_text(i.node_id.as_deref().unwrap_or(""), 160),
                "edgeId": bounded_mcp_text(i.edge_id.as_deref().unwrap_or(""), 160),
            })
        })
        .collect();
    json!({
        "intent": { "declared": !output_fields.is_empty(), "outputFields": output_fields },
        "recovery": recovery_view,
        "qualification": qualification,
        "validation": { "valid": valid, "issues": mcp_domain_issue_views(validation_issues) },
        "readiness": { "status": readiness.status, "issues": readiness_issues },
    })
}

fn mcp_domain_issue_views(issues: &[DomainIssue]) -> Vec<Value> {
    issues
        .iter()
        .take(MAX_MCP_PROPOSAL_ISSUES)
        .map(|i| {
            json!({
                "code": i.code,
                "nodeId": bounded_mcp_text(i.node_id.as_deref().unwrap_or(""), 160),
                "edgeId": bounded_mcp_text(i.edge_id.as_deref().unwrap_or(""), 160),
            })
        })
        .collect()
}

pub fn string_slice_view(values: &[String], limit: usize, max_runes: usize) -> Vec<String> {
    values
        .iter()
        .take(limit)
        .map(|v| bounded_mcp_text(v, max_runes))
        .collect()
}

pub fn node_guides_json() -> Vec<Value> {
    vec![
        json!({"type":"noop","required":[],"example":{}}),
        json!({"type":"transform","required":["mapping"],"example":{"mapping":{"total":"{{context.fetch.output.json.total}}"}}}),
        json!({"type":"condition","required":["expression"],"example":{"expression":"context.fetch.output.statusCode === 200"}}),
        json!({"type":"http","required":["url"],"optional":["method","headers","body","timeoutMs","retry"],"example":{"url":"https://example.com/orders/{{context.input.id}}","method":"GET","timeoutMs":3000,"retry":{"maxAttempts":3}},"notes":"Output has statusCode, ok, body (text) and json (parsed). A non-2xx response fails the step."}),
        json!({"type":"tool","required":["tool"],"optional":["input","resultPolicy","retry"],"example":{"tool":"text.uppercase","input":{"value":"{{context.input.name}}"}},"notes":"Built-in tools and their inputs are in section=tools. Integration tools take a credential name in input.credential."}),
        json!({"type":"loop","required":["items"],"optional":["mode","tool","input","concurrency"],"example":{"items":"{{context.input.items}}","mode":"map"}}),
        json!({"type":"schedule","required":["cronExpression"],"optional":["enabled"],"example":{"cronExpression":"0 9 * * *"},"notes":"Five-field UTC cron; connect it to the first step."}),
        json!({"type":"wait_until","required":["duration|until"],"example":{"duration":"PT5M"},"notes":"ISO-8601 duration or a timezone-qualified instant."}),
        json!({"type":"approval","required":[],"example":{"message":"Approve to continue."},"notes":"Pauses until an authorized person resumes the run."}),
        json!({"type":"human_form","required":["schema"],"example":{"schema":{"type":"object","properties":{"approved":{"type":"boolean"}}}}}),
        json!({"type":"webhook","required":[],"example":{},"notes":"Root step that receives the trigger payload."}),
        json!({"type":"subworkflow","required":["workflowId"],"optional":["version"],"example":{"workflowId":"child-workflow"},"notes":"Exact saved workflow id from section=subworkflows."}),
        json!({"type":"ai","required":["prompt|promptRef"],"example":{"prompt":"Summarize {{context.input.text}}"}}),
        json!({"type":"agent","required":["goal"],"optional":["planner","maxSteps","timeoutMs"],"example":{"goal":"Triage the incident"}}),
        json!({"type":"multi_agent","required":["agents"],"example":{"agents":[{"name":"research","goal":"Research"},{"name":"review","goal":"Review"}]}}),
        json!({"type":"mcp_tool","required":["connectionAlias","toolName"],"optional":["input","timeoutMs"],"example":{"connectionAlias":"crm","toolName":"lookup","input":{}},"notes":"Exposed external tools are listed in section=credentials."}),
        json!({"type":"router","required":["candidates"],"example":{"candidates":[{"nodeId":"next"}]},"notes":"Every candidate must be a direct successor."}),
        json!({"type":"router_llm","required":["candidates"],"example":{"candidates":[{"nodeId":"next"},{"nodeId":"other"}]},"notes":"At least two direct-successor candidates."}),
        json!({"type":"parallel_fork","required":["branches"],"example":{"branches":[{"label":"a"},{"label":"b"}]},"notes":"Pair with a join that maps each branch label to its last step."}),
        json!({"type":"join","required":["sources"],"example":{"sources":{"a":"next","b":"other"}},"notes":"Maps each fork branch label to its predecessor."}),
    ]
}

/* --------------------- MCP Tool Catalog (38 tools) ----------------------- */

fn tool_def(
    name: &str,
    title: &str,
    description: &str,
    read_only: bool,
    destructive: bool,
    input_schema: Value,
    output_schema: Value,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "annotations": {
            "title": title,
            "readOnlyHint": read_only,
            "idempotentHint": read_only,
            "destructiveHint": if read_only { false } else { destructive },
            "openWorldHint": false,
        },
        "inputSchema": input_schema,
        "outputSchema": output_schema,
    })
}

fn obj_schema(props: Value, required: &[&str]) -> Value {
    let mut map = Map::new();
    map.insert("type".to_owned(), json!("object"));
    map.insert("properties".to_owned(), props);
    if !required.is_empty() {
        let mut req: Vec<&str> = required.to_vec();
        req.sort_unstable();
        map.insert("required".to_owned(), json!(req));
    }
    Value::Object(map)
}

fn page_output(rows_key: &str) -> Value {
    let mut props = Map::new();
    props.insert(rows_key.to_owned(), json!({ "type": "array" }));
    props.insert("hasMore".to_owned(), json!({ "type": "boolean" }));
    props.insert("nextCursor".to_owned(), json!({ "type": "string" }));
    obj_schema(Value::Object(props), &[rows_key, "hasMore"])
}

fn qualification_output() -> Value {
    obj_schema(
        json!({
            "qualificationId": { "type": "string" },
            "draftId": { "type": "string" },
            "digest": { "type": "string" },
            "status": { "type": "string" },
            "checks": { "type": "array" },
            "fixtureRuns": { "type": "array" },
            "createdAt": { "type": "string" },
            "next": { "type": "string" },
        }),
        &[
            "qualificationId",
            "draftId",
            "digest",
            "status",
            "checks",
            "fixtureRuns",
        ],
    )
}

fn active_output() -> Value {
    obj_schema(
        json!({
            "workflowId": { "type": "string" },
            "active": { "type": "boolean" },
        }),
        &["workflowId", "active"],
    )
}

pub fn mcp_tool_catalog() -> &'static [Value] {
    static CATALOG: LazyLock<Vec<Value>> = LazyLock::new(|| {
        let page_input = obj_schema(
            json!({
                "limit": { "type": "integer", "description": "maximum rows to return (default 20, max 100)" },
                "cursor": { "type": "string", "description": "keyset cursor from a previous page's nextCursor" },
            }),
            &[],
        );
        let run_id_input = obj_schema(
            json!({ "runId": { "type": "string", "description": "the run to read" } }),
            &["runId"],
        );
        let wf_id_input = obj_schema(
            json!({ "workflowId": { "type": "string", "description": "workflow id" } }),
            &["workflowId"],
        );
        let empty_input = obj_schema(json!({}), &[]);

        vec![
            tool_def(
                "workflows.save",
                "Save workflow",
                "Validate a workflow document and save it as a new immutable version.",
                false,
                false,
                obj_schema(
                    json!({"workflow":{"type":"object","description":"the full workflow document to save as a new immutable version"}}),
                    &["workflow"],
                ),
                obj_schema(
                    json!({"workflowId":{"type":"string"},"versionId":{"type":"string"},"version":{"type":"integer"}}),
                    &["workflowId", "versionId", "version"],
                ),
            ),
            tool_def(
                "runs.start",
                "Start run",
                "Start a run from a saved workflowId or a workflow document; returns the run id. Pass idempotencyKey to make retries safe.",
                false,
                false,
                obj_schema(
                    json!({
                        "workflowId": {"type":"string","description":"saved workflow to run at its latest version; pass this or workflow"},
                        "workflow": {"type":"object","description":"the workflow document to execute; pass this or workflowId"},
                        "workflowVersionId": {"type":"string","description":"optional immutable version id: with workflow it must match the document; with workflowId it must be the latest version"},
                        "input": {"type":"object","description":"optional run input payload"},
                        "idempotencyKey": {"type":"string","description":"retrying with the same key returns the first run instead of starting another"},
                    }),
                    &[],
                ),
                obj_schema(
                    json!({"runId":{"type":"string"},"replayed":{"type":"boolean"}}),
                    &["runId"],
                ),
            ),
            tool_def(
                "runs.status",
                "Run status",
                "Read a bounded run status projection: final status plus per-node status and attempts.",
                true,
                false,
                run_id_input.clone(),
                obj_schema(
                    json!({"runId":{"type":"string"},"status":{"type":"string"},"nodes":{"type":"object"},"outputAvailable":{"type":"boolean"}}),
                    &["runId", "status", "nodes", "outputAvailable"],
                ),
            ),
            tool_def(
                "runs.inspect",
                "Inspect run",
                "Read a bounded run projection with node status, redacted error summaries, and recent event types; never returns the workflow DAG or raw payloads.",
                true,
                false,
                run_id_input,
                obj_schema(
                    json!({"runId":{"type":"string"},"status":{"type":"string"},"inputAvailable":{"type":"boolean"},"outputAvailable":{"type":"boolean"},"nodes":{"type":"array"},"recentEvents":{"type":"array"}}),
                    &[
                        "runId",
                        "status",
                        "inputAvailable",
                        "outputAvailable",
                        "nodes",
                        "recentEvents",
                    ],
                ),
            ),
            tool_def(
                "runs.list",
                "List runs",
                "List the organization's runs newest first, keyset-paginated; optional workflowId and status filters.",
                true,
                false,
                obj_schema(
                    json!({
                        "limit": {"type":"integer","description":"maximum rows to return (default 20, max 100)"},
                        "cursor": {"type":"string","description":"keyset cursor from a previous page's nextCursor"},
                        "workflowId": {"type":"string","description":"only runs of this workflow"},
                        "status": {"type":"string","description":"only runs with this status (running, succeeded, failed, cancelled)"},
                    }),
                    &[],
                ),
                page_output("runs"),
            ),
            tool_def(
                "workflows.list",
                "List workflows",
                "List the organization's active workflows newest first, keyset-paginated.",
                true,
                false,
                page_input.clone(),
                page_output("workflows"),
            ),
            tool_def(
                "workflows.assure",
                "Assure workflow",
                "Inspect the latest workflow version's Intent, Recovery, Qualification, validation, and readiness evidence without exposing its DAG or credentials.",
                true,
                false,
                obj_schema(
                    json!({"workflowId":{"type":"string","description":"the active workflow whose latest immutable version should be inspected"}}),
                    &["workflowId"],
                ),
                obj_schema(
                    json!({
                        "workflowId":{"type":"string"},"name":{"type":"string"},"versionId":{"type":"string"},
                        "version":{"type":"integer"},"status":{"type":"string"},"validation":{"type":"object"},
                        "readiness":{"type":"object"},"intent":{"type":"object"},"recovery":{"type":"object"},
                        "qualification":{"type":"object"},
                    }),
                    &[
                        "workflowId",
                        "name",
                        "versionId",
                        "version",
                        "status",
                        "validation",
                    ],
                ),
            ),
            tool_def(
                "dlq.list",
                "List dead letters",
                "List bounded dead-letter summaries for the organization newest first, keyset-paginated.",
                true,
                false,
                page_input,
                page_output("deadLetters"),
            ),
            tool_def(
                "dlq.redrive",
                "Redrive dead letter",
                "Claim one dead letter and revive its run: the failed node requeues and workers take over.",
                false,
                true,
                obj_schema(
                    json!({"deadLetterId":{"type":"string","description":"the dead letter whose run should be revived"}}),
                    &["deadLetterId"],
                ),
                obj_schema(
                    json!({"redriven":{"type":"boolean"},"deadLetterId":{"type":"string"},"runId":{"type":"string"},"runVersion":{"type":"integer"},"latestVersion":{"type":"integer"},"staleVersion":{"type":"boolean"},"hint":{"type":"string"}}),
                    &["redriven", "deadLetterId"],
                ),
            ),
            tool_def(
                "agent.info",
                "Agent client",
                "Describe the calling agent client: its capabilities, the tools they reach, its effective permissions, scope, expiry and rate limit.",
                true,
                false,
                empty_input.clone(),
                obj_schema(
                    json!({
                        "kind":{"type":"string"},"organizationId":{"type":"string"},"capabilities":{"type":"array"},
                        "tools":{"type":"array"},"permissions":{"type":"array"},"scope":{"type":"object"},
                        "clientId":{"type":"string"},"name":{"type":"string"},"missingPermissions":{"type":"array"},
                        "expiresAt":{"type":"string"},"rateLimitPerMinute":{"type":"integer"},
                    }),
                    &[
                        "kind",
                        "organizationId",
                        "capabilities",
                        "tools",
                        "permissions",
                        "scope",
                    ],
                ),
            ),
            tool_def(
                "drafts.save",
                "Save draft",
                "Store a draft of a new or existing workflow with its behaviour fixtures. A draft never runs in production; workflows.qualify then workflows.publish.",
                false,
                false,
                obj_schema(
                    json!({
                        "workflowId": {"type":"string","description":"an existing workflow to change; omit to propose a new workflow, whose id the server assigns"},
                        "workflow": {"type":"object","description":"the full workflow document"},
                        "fixtures": {"type":"array","description":"behaviour fixtures, each run with writes suppressed; at most 20"},
                    }),
                    &["workflow"],
                ),
                obj_schema(
                    json!({
                        "draftId":{"type":"string"},"workflowId":{"type":"string"},"digest":{"type":"string"},
                        "unchanged":{"type":"boolean"},"newWorkflow":{"type":"boolean"},"fixtures":{"type":"integer"},
                        "validation":{"type":"object"},"next":{"type":"string"},
                    }),
                    &[
                        "draftId",
                        "workflowId",
                        "digest",
                        "unchanged",
                        "newWorkflow",
                        "fixtures",
                        "validation",
                    ],
                ),
            ),
            tool_def(
                "sessions.to_draft",
                "Draft from session",
                "Turn an agent session this client reported through hooks into a draft of a new workflow. Only MCP tool calls convert; each agent's goal and the outputs are left as observed_placeholder values that workflows.qualify refuses until replaced. A starting point, not a replay.",
                false,
                false,
                obj_schema(
                    json!({"sessionId":{"type":"string","description":"an observed agent session id reported by this agent client's hooks"}}),
                    &["sessionId"],
                ),
                obj_schema(
                    json!({
                        "draftId":{"type":"string"},"workflowId":{"type":"string"},"digest":{"type":"string"},
                        "document":{"type":"object"},"conversion":{"type":"object"},"agents":{"type":"array"},
                        "mcpServers":{"type":"array"},"placeholders":{"type":"array"},"next":{"type":"string"},
                    }),
                    &[
                        "draftId",
                        "workflowId",
                        "digest",
                        "document",
                        "conversion",
                        "agents",
                        "mcpServers",
                        "placeholders",
                    ],
                ),
            ),
            tool_def(
                "drafts.get",
                "Get draft",
                "Read one draft: its document, fixtures, digest and the version it was drafted from.",
                true,
                false,
                obj_schema(
                    json!({"draftId":{"type":"string","description":"a draft id from drafts.save"}}),
                    &["draftId"],
                ),
                obj_schema(
                    json!({
                        "draftId":{"type":"string"},"workflowId":{"type":"string"},"digest":{"type":"string"},
                        "baseVersionId":{"type":"string"},"createdBy":{"type":"string"},"createdAt":{"type":"string"},
                        "document":{"type":"object"},"fixtures":{"type":"array"},
                    }),
                    &["draftId", "workflowId", "digest", "document", "fixtures"],
                ),
            ),
            tool_def(
                "drafts.list",
                "List drafts",
                "List the organization's drafts newest first, keyset-paginated; optional workflowId filter.",
                true,
                false,
                obj_schema(
                    json!({
                        "workflowId": {"type":"string","description":"only drafts of this workflow"},
                        "limit": {"type":"integer","description":"maximum rows to return (default 20, max 100)"},
                        "cursor": {"type":"string","description":"keyset cursor from a previous page's nextCursor"},
                    }),
                    &[],
                ),
                page_output("drafts"),
            ),
            tool_def(
                "workflows.test",
                "Test draft",
                "Run a draft as a validation run: every write is suppressed and stubs replace the steps they name. Returns a run id for runs.status and runs.output.",
                false,
                false,
                obj_schema(
                    json!({
                        "draftId": {"type":"string","description":"the draft to run with writes suppressed"},
                        "input": {"type":"object","description":"run input"},
                        "stubs": {"type":"object","description":"stand-in outputs by step id; approvals, forms and routers cannot take one"},
                    }),
                    &["draftId"],
                ),
                obj_schema(
                    json!({"runId":{"type":"string"},"writesSuppressed":{"type":"boolean"},"next":{"type":"string"}}),
                    &["runId", "writesSuppressed"],
                ),
            ),
            tool_def(
                "workflows.qualify",
                "Qualify draft",
                "Run the publish gate on a draft: structure, readiness, contracts, credentials, secret literals and every behaviour fixture. Returns a qualification to poll with qualifications.get.",
                false,
                false,
                obj_schema(
                    json!({"draftId":{"type":"string","description":"a draft id from drafts.save"}}),
                    &["draftId"],
                ),
                qualification_output(),
            ),
            tool_def(
                "qualifications.get",
                "Get qualification",
                "Read a qualification: running, passed or failed, with every check's code, path and fix.",
                true,
                false,
                obj_schema(
                    json!({"qualificationId":{"type":"string","description":"a qualification id from workflows.qualify"}}),
                    &["qualificationId"],
                ),
                qualification_output(),
            ),
            tool_def(
                "workflows.publish",
                "Publish draft",
                "Publish a qualified draft. An additive read-only change to a published workflow is published at once; a workflow that writes or was never published, or a change that removes or changes triggers, or removes steps or outputs, waits for a person's approval.",
                false,
                false,
                obj_schema(
                    json!({
                        "draftId": {"type":"string","description":"the qualified draft"},
                        "qualificationId": {"type":"string","description":"its passed qualification"},
                    }),
                    &["draftId", "qualificationId"],
                ),
                obj_schema(
                    json!({
                        "status":{"type":"string"},"workflowId":{"type":"string"},"versionId":{"type":"string"},
                        "version":{"type":"integer"},"publishRequestId":{"type":"string"},"reasons":{"type":"array"},
                        "message":{"type":"string"},"changes":{"type":"object"},"expiresAt":{"type":"string"},
                        "next":{"type":"string"},
                    }),
                    &["status", "workflowId"],
                ),
            ),
            tool_def(
                "publish.status",
                "Publish status",
                "Read a publish request: pending, published, rejected, expired or superseded, and the published version.",
                true,
                false,
                obj_schema(
                    json!({"publishRequestId":{"type":"string","description":"a publish request id from workflows.publish"}}),
                    &["publishRequestId"],
                ),
                obj_schema(
                    json!({
                        "publishRequestId":{"type":"string"},"workflowId":{"type":"string"},"draftId":{"type":"string"},
                        "status":{"type":"string"},"reasons":{"type":"array"},"expiresAt":{"type":"string"},
                        "versionId":{"type":"string"},"decidedAt":{"type":"string"},"reason":{"type":"string"},
                    }),
                    &[
                        "publishRequestId",
                        "workflowId",
                        "draftId",
                        "status",
                        "reasons",
                        "expiresAt",
                    ],
                ),
            ),
            tool_def(
                "credentials.request",
                "Request credential",
                "Get the link where a person creates a credential the workflow needs. No tool accepts a secret value.",
                true,
                false,
                obj_schema(
                    json!({
                        "name": {"type":"string","description":"the credential name the workflow references"},
                        "kind": {"type":"string","description":"optional credential kind, such as http_bearer"},
                    }),
                    &["name"],
                ),
                obj_schema(
                    json!({"name":{"type":"string"},"kind":{"type":"string"},"setupUrl":{"type":"string"},"message":{"type":"string"}}),
                    &["name", "setupUrl", "message"],
                ),
            ),
            tool_def(
                "operations.brief",
                "Operator brief",
                "Return Janusly's deterministic top-three tenant priorities. This is the exact read model used by Home; AI cannot rerank it.",
                true,
                false,
                empty_input.clone(),
                obj_schema(
                    json!({"version":{"type":"string"},"generatedAt":{"type":"string"},"actions":{"type":["array","null"]},"warnings":{"type":["array","null"]}}),
                    &["version", "generatedAt", "actions", "warnings"],
                ),
            ),
            tool_def(
                "workflows.propose",
                "Propose workflow",
                "Compile an intent brief and bind a provider-free or caller-supplied workflow draft to exact tenant capabilities. Returns a bounded summary, plus the draft document when includeDocument is true.",
                true,
                false,
                obj_schema(
                    json!({
                        "prompt": {"type":"string","description":"natural-language business intent; maximum 4000 characters"},
                        "brief": {"type":"object","description":"optional structured intent brief fields"},
                        "workflow": {"type":"object","description":"optional caller-authored Janusly workflow draft to bind; omitted uses the deterministic provider-free template"},
                        "catalogVersion": {"type":"string","description":"optional catalog version previously inspected by the caller"},
                        "includeDocument": {"type":"boolean","description":"also return the bound draft document so it can be validated and saved; default false"},
                    }),
                    &[],
                ),
                obj_schema(
                    json!({
                        "mode":{"type":"string"},"catalogVersion":{"type":"string"},"catalogWarnings":{"type":"array"},
                        "brief":{"type":"object"},"clarifyingQuestions":{"type":"array"},"bindings":{"type":"object"},
                        "applicable":{"type":"boolean"},"workflow":{"type":"object"},"assurance":{"type":"object"},
                        "document":{"type":"object"},
                    }),
                    &[
                        "mode",
                        "catalogVersion",
                        "catalogWarnings",
                        "brief",
                        "clarifyingQuestions",
                        "bindings",
                        "applicable",
                        "workflow",
                        "assurance",
                    ],
                ),
            ),
            tool_def(
                "recovery.cases.inspect",
                "Inspect recovery case",
                "Inspect bounded recovery state, transition and artifact metadata without raw evidence, outputs, workflow DAGs, or approval grants.",
                true,
                false,
                obj_schema(
                    json!({"caseId":{"type":"string","description":"the tenant-scoped recovery case to inspect"}}),
                    &["caseId"],
                ),
                obj_schema(
                    json!({"case":{"type":"object"},"transitions":{"type":"array"},"artifacts":{"type":"array"},"autonomy":{},"approvalRequiredOutsideMcp":{"type":"boolean"}}),
                    &[
                        "case",
                        "transitions",
                        "artifacts",
                        "autonomy",
                        "approvalRequiredOutsideMcp",
                    ],
                ),
            ),
            tool_def(
                "recovery.cases.diagnose",
                "Diagnose recovery case",
                "Persist a deterministic or bounded AI-enriched diagnosis and one to three engine-owned immutable typed recovery candidates. Provider absence never blocks this operation.",
                false,
                false,
                obj_schema(
                    json!({
                        "caseId": {"type":"string","description":"the tenant-scoped recovery case"},
                        "expectedRevision": {"type":"integer","description":"exact current case revision"},
                        "manualReplacement": {"type":"object","description":"optional typed replacement candidate"},
                        "acceptLossReason": {"type":"string","description":"optional rationale for the explicit-loss candidate"},
                    }),
                    &["caseId", "expectedRevision"],
                ),
                obj_schema(
                    json!({"case":{"type":"object"},"mode":{"type":"string"},"candidates":{"type":"array"},"approvalCreated":{"type":"boolean"},"diagnosis":{"type":"object"}}),
                    &["case", "mode", "candidates", "approvalCreated"],
                ),
            ),
            tool_def(
                "recovery.cases.validate",
                "Validate recovery candidate",
                "Validate one immutable candidate against the exact workflow snapshot and persist a content-bound validation artifact.",
                false,
                false,
                obj_schema(
                    json!({
                        "caseId": {"type":"string","description":"the tenant-scoped recovery case"},
                        "expectedRevision": {"type":"integer","description":"exact current case revision"},
                        "candidateArtifactId": {"type":"string","description":"immutable candidate artifact id"},
                    }),
                    &["caseId", "expectedRevision", "candidateArtifactId"],
                ),
                obj_schema(
                    json!({"case":{"type":"object"},"validation":{"type":"object"},"passed":{"type":"boolean"},"approvalCreated":{"type":"boolean"}}),
                    &["case", "validation", "passed", "approvalCreated"],
                ),
            ),
            tool_def(
                "recovery.cases.apply",
                "Apply recovery candidate",
                "Apply an immutable validated candidate only after an independent active human approval. MCP never creates approvals.",
                false,
                true,
                obj_schema(
                    json!({
                        "caseId": {"type":"string","description":"the tenant-scoped recovery case"},
                        "expectedRevision": {"type":"integer","description":"exact current case revision"},
                        "candidateArtifactId": {"type":"string","description":"immutable candidate artifact id"},
                        "validationArtifactId": {"type":"string","description":"passing validation artifact bound to the candidate"},
                    }),
                    &[
                        "caseId",
                        "expectedRevision",
                        "candidateArtifactId",
                        "validationArtifactId",
                    ],
                ),
                obj_schema(
                    json!({"runId":{"type":"string"},"sourceNodeId":{"type":"string"},"decision":{"type":"string"},"resumed":{"type":"boolean"},"resolvedCaseIds":{"type":["array","null"]}}),
                    &[
                        "runId",
                        "sourceNodeId",
                        "decision",
                        "resumed",
                        "resolvedCaseIds",
                    ],
                ),
            ),
            tool_def(
                "catalog.describe",
                "Describe capabilities",
                "Describe what a workflow can use: document shape, step types with examples, built-in tools, triggers, saved subworkflows, and credential names with status. Never returns secret values.",
                true,
                false,
                obj_schema(
                    json!({
                        "section": {"type":"string","description":"nodes, tools, credentials, triggers or subworkflows; omit for an index"},
                        "tool": {"type":"string","description":"with section=tools, return this tool's full input fields and example"},
                    }),
                    &[],
                ),
                obj_schema(
                    json!({
                        "catalogVersion":{"type":"string"},"sections":{"type":"array"},"nodeTypes":{"type":"array"},
                        "toolCount":{"type":"integer"},"credentialCount":{"type":"integer"},"documentShape":{"type":"string"},
                        "templates":{"type":"string"},"tools":{"type":"array"},"tool":{"type":"object"},
                        "credentials":{"type":"array"},"mcpTools":{"type":"array"},"warnings":{"type":"array"},
                        "triggers":{"type":"array"},"subworkflows":{"type":"array"},
                    }),
                    &["catalogVersion"],
                ),
            ),
            tool_def(
                "workflows.validate",
                "Validate workflow",
                "Check a workflow document against the gate workflows.save applies, plus readiness and tenant bindings. Returns every issue with a suggestion and saves nothing.",
                true,
                false,
                obj_schema(
                    json!({"workflow":{"type":"object","description":"the workflow document to check; nothing is saved"}}),
                    &["workflow"],
                ),
                obj_schema(
                    json!({"valid":{"type":"boolean"},"issues":{"type":"array"},"readiness":{"type":"object"},"bindings":{"type":"object"},"bindingsWithheld":{"type":"string"}}),
                    &["valid", "issues"],
                ),
            ),
            tool_def(
                "catalog.list_types",
                "List catalog types",
                "List the organization's context catalog types and their entry counts. Non-secret operational metadata only.",
                true,
                false,
                empty_input,
                obj_schema(json!({"types":{"type":"array"}}), &["types"]),
            ),
            tool_def(
                "catalog.lookup",
                "Lookup catalog context",
                "Resolve an organization context catalog entry by type and key, optionally following up to 2 relation hops and reading an attribute. Never returns secrets.",
                true,
                false,
                obj_schema(
                    json!({
                        "type": {"type":"string","description":"catalog type slug (e.g. service, team)"},
                        "key": {"type":"string","description":"external key of the catalog entry to resolve"},
                        "fallbackKey": {"type":"string","description":"optional fallback external key tried if key is not found"},
                        "path": {"type":"string","description":"optional dot path with up to 2 relation hops and an attribute (e.g. owned_by.slack_channel)"},
                    }),
                    &["type", "key"],
                ),
                obj_schema(
                    json!({
                        "found":{"type":"boolean"},"type":{"type":"string"},"key":{"type":"string"},
                        "resolvedKey":{"type":["string","null"]},"path":{"type":"string"},"hops":{"type":"integer"},
                        "cycleDetected":{"type":"boolean"},"entry":{"type":["object","null"]},"value":{},
                    }),
                    &[
                        "found",
                        "type",
                        "key",
                        "resolvedKey",
                        "path",
                        "hops",
                        "cycleDetected",
                        "entry",
                        "value",
                    ],
                ),
            ),
            tool_def(
                "workflows.get",
                "Get workflow",
                "Read one active workflow: its document with secret-shaped literals removed, recent versions, and schedules with their next fire time.",
                true,
                false,
                obj_schema(
                    json!({
                        "workflowId": {"type":"string","description":"active workflow id"},
                        "version": {"type":"integer","description":"exact version number; omit for the latest"},
                        "includeDocument": {"type":"boolean","description":"default true; false returns only versions and schedules"},
                    }),
                    &["workflowId"],
                ),
                obj_schema(
                    json!({
                        "workflowId":{"type":"string"},"name":{"type":"string"},"status":{"type":"string"},
                        "versions":{"type":"array"},"schedules":{"type":"array"},"version":{"type":"integer"},
                        "versionId":{"type":"string"},"document":{"type":"object"},
                    }),
                    &["workflowId", "name", "status", "versions", "schedules"],
                ),
            ),
            tool_def(
                "workflows.rollback",
                "Roll back workflow",
                "Append an older version as the new latest immutable version and reconcile its schedules.",
                false,
                false,
                obj_schema(
                    json!({
                        "workflowId": {"type":"string","description":"active workflow id"},
                        "sourceVersionId": {"type":"string","description":"version id to restore as a new immutable version"},
                    }),
                    &["workflowId", "sourceVersionId"],
                ),
                obj_schema(
                    json!({"workflowId":{"type":"string"},"versionId":{"type":"string"},"version":{"type":"integer"},"sourceVersion":{"type":"integer"}}),
                    &["workflowId", "versionId", "version", "sourceVersion"],
                ),
            ),
            tool_def(
                "workflows.deactivate",
                "Deactivate workflow",
                "Move a workflow to the trash: its schedules stop, its active rollout is cancelled and new runs are refused. workflows.reactivate undoes it until retention purges it.",
                false,
                true,
                wf_id_input.clone(),
                active_output(),
            ),
            tool_def(
                "workflows.reactivate",
                "Reactivate workflow",
                "Restore a deactivated workflow and rebuild its schedules from the latest version.",
                false,
                false,
                wf_id_input.clone(),
                active_output(),
            ),
            tool_def(
                "workflows.pause",
                "Pause workflow",
                "Stop new runs of a workflow. Its versions, schedules and any active rollout stay as they are: schedule ticks are skipped, trigger events are held until workflows.resume, and runs in progress continue.",
                false,
                false,
                obj_schema(
                    json!({
                        "workflowId": {"type":"string","description":"workflow id"},
                        "reason": {"type":"string","description":"short reason shown to operators, at most 500 characters"},
                    }),
                    &["workflowId"],
                ),
                obj_schema(
                    json!({"workflowId":{"type":"string"},"status":{"type":"string"},"changed":{"type":"boolean"}}),
                    &["workflowId", "status", "changed"],
                ),
            ),
            tool_def(
                "workflows.resume",
                "Resume workflow",
                "Lift a manual pause and start the trigger events held while it was paused, oldest first. Only a person can lift a circuit-breaker pause.",
                false,
                false,
                wf_id_input,
                obj_schema(
                    json!({
                        "workflowId":{"type":"string"},"status":{"type":"string"},"changed":{"type":"boolean"},
                        "backfilled":{"type":"integer"},"failed":{"type":"integer"},"discarded":{"type":"integer"},
                        "remaining":{"type":"integer"},
                    }),
                    &[
                        "workflowId",
                        "status",
                        "changed",
                        "backfilled",
                        "failed",
                        "discarded",
                        "remaining",
                    ],
                ),
            ),
            tool_def(
                "runs.output",
                "Read run output",
                "Read a run's declared output and its steps' outputs, with secret-shaped literals removed and each value bounded to 32000 bytes.",
                true,
                false,
                obj_schema(
                    json!({
                        "runId": {"type":"string","description":"the run to read"},
                        "nodeId": {"type":"string","description":"only this step's output"},
                    }),
                    &["runId"],
                ),
                obj_schema(
                    json!({"runId":{"type":"string"},"status":{"type":"string"},"workflowVersionId":{"type":"string"},"output":{},"steps":{"type":"object"}}),
                    &["runId", "status", "workflowVersionId", "steps"],
                ),
            ),
            tool_def(
                "runs.cancel",
                "Cancel run",
                "Cancel a run that has not finished. Effects already applied are not undone.",
                false,
                true,
                obj_schema(
                    json!({
                        "runId": {"type":"string","description":"the run to cancel"},
                        "reason": {"type":"string","description":"bounded operator reason"},
                    }),
                    &["runId"],
                ),
                obj_schema(
                    json!({"runId":{"type":"string"},"status":{"type":"string"},"cancelledChildren":{"type":"integer"}}),
                    &["runId", "status", "cancelledChildren"],
                ),
            ),
        ]
    });
    CATALOG.as_slice()
}

pub fn known_mcp_tool(name: &str) -> bool {
    mcp_tool_catalog()
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_in_query_detects_named_and_embedded_agent_tokens() {
        assert!(token_in_query(Some("access_token=x")).is_some());
        assert!(token_in_query(Some("jly_agent_abc")).is_some());
        assert!(token_in_query(Some("h=Bearer%20jly_agent_abc")).is_some());
        assert!(token_in_query(Some("a=1;b=jly_agent_abc")).is_some());
        assert!(token_in_query(Some("x=jly%5Fagent%5Fabc")).is_some());
        assert!(token_in_query(Some("cursor=abc&limit=10")).is_none());
    }

    #[test]
    fn forwarded_plain_http_and_host_allowlist() {
        assert!(!forwarded_plain_http(["https"]));
        assert!(forwarded_plain_http(["http"]));
        assert!(forwarded_plain_http(["HTTP"]));
        assert!(forwarded_plain_http(["https, http"]));
        assert!(forwarded_plain_http(["https", "http"]));
        assert!(!forwarded_plain_http(["https,https"]));

        let allowed = HashSet::from(["janusly.example.com".to_owned()]);
        assert!(host_allowed("localhost:3001", &allowed));
        assert!(host_allowed("127.0.0.1:3001", &allowed));
        assert!(host_allowed("[::1]:3001", &allowed));
        assert!(host_allowed("janusly.example.com", &allowed));
        assert!(!host_allowed("attacker.example", &allowed));
    }

    #[test]
    fn www_authenticate_matches_bearer_and_oauth_metadata() {
        assert_eq!(
            www_authenticate_header(None, false),
            r#"Bearer realm="janusly""#
        );
        assert_eq!(
            www_authenticate_header(None, true),
            r#"Bearer realm="janusly", error="invalid_token""#
        );
        assert_eq!(
            www_authenticate_header(
                Some("https://x.test/.well-known/oauth-protected-resource/mcp"),
                true
            ),
            r#"Bearer realm="janusly", resource_metadata="https://x.test/.well-known/oauth-protected-resource/mcp", error="invalid_token""#
        );
    }

    #[test]
    fn mcp_catalog_has_all_38_tools_with_schemas() {
        let catalog = mcp_tool_catalog();
        assert_eq!(catalog.len(), 38);
        let mut names = HashSet::new();
        for tool in catalog {
            let name = tool["name"].as_str().unwrap();
            assert!(names.insert(name), "duplicate tool {name}");
            assert!(tool["inputSchema"].is_object());
            assert!(tool["outputSchema"].is_object());
            assert!(tool["annotations"].is_object());
        }
        assert!(known_mcp_tool("agent.info"));
        assert!(known_mcp_tool("workflows.publish"));
        assert!(!known_mcp_tool("unknown.tool"));
    }

    #[test]
    fn page_bounds_and_subject_rules() {
        assert!(parse_page_bounds(-1, "").is_err());
        assert!(parse_page_bounds(101, "").is_err());
        assert_eq!(parse_page_bounds(0, "").unwrap().limit, 20);
        assert!(parse_page_bounds(10, "not-a-cursor").is_err());
        let ok = parse_page_bounds(10, "2026-01-01T00:00:00Z|id-1").unwrap();
        assert_eq!(ok.before_id, "id-1");

        let args: Map<String, Value> = serde_json::from_value(
            json!({"workflowId": "wf-1", "runId": "bad id!", "draftId": "d_1"}),
        )
        .unwrap();
        let subj = call_subject(Some(&args)).unwrap();
        assert_eq!(subj.get("workflowId").map(String::as_str), Some("wf-1"));
        assert_eq!(subj.get("draftId").map(String::as_str), Some("d_1"));
        assert!(!subj.contains_key("runId"));
    }
}
