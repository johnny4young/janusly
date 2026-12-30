use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::LazyLock;

use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, Mac};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::orgconfig::scrub_secret_shapes;
use crate::webhooksig::{Posture, parse_header, verify};

type HmacSha256 = Hmac<Sha256>;

/* -------------------------- Hookwire Constants ---------------------------- */

pub const SIGNATURE_HEADER: &str = "x-janusly-signature";
pub const MAX_HOOK_BODY_BYTES: usize = 32_000;
pub const TOLERANCE_SECONDS: i64 = 300;
const SIGNING_INFO: &[u8] = b"janusly/hook-sign/v1";
const MAX_ID_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 120;
const MAX_DURATION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_AGE_DAYS: i64 = 14;
const SOURCE_PREFIX: &str = "janusly-hook/1/";

pub const TYPE_SESSION_STARTED: &str = "io.janusly.agent.session.started";
pub const TYPE_PROMPT_SUBMITTED: &str = "io.janusly.agent.prompt.submitted";
pub const TYPE_TOOL_REQUESTED: &str = "io.janusly.agent.tool.requested";
pub const TYPE_TOOL_COMPLETED: &str = "io.janusly.agent.tool.completed";
pub const TYPE_SUBAGENT_STARTED: &str = "io.janusly.agent.subagent.started";
pub const TYPE_SUBAGENT_STOPPED: &str = "io.janusly.agent.subagent.stopped";
pub const TYPE_TURN_STOPPED: &str = "io.janusly.agent.turn.stopped";
pub const TYPE_SESSION_ENDED: &str = "io.janusly.agent.session.ended";

pub const MAX_GATE_BODY_BYTES: usize = 64_000;
pub const MAX_GATE_WAIT_SECONDS: i64 = 25;
pub const GATE_WAIT_SLACK_SECS: i64 = 15;
pub const GATE_CLOSE_MARGIN_SECS: i64 = 3;
pub const DEFAULT_GATE_WAIT_SECS: i64 = 120;
pub const MIN_GATE_TTL_SECS: i64 = 1;
pub const MAX_GATE_TTL_SECS: i64 = 600;
pub const GATE_APPROVAL_WINDOW_SECS: i64 = 120;
pub const MAX_OPEN_GATES_PER_CLIENT: i32 = 20;
pub const MAX_GATE_CONTENT_BYTES: usize = 8000;

pub const DECISION_PENDING: &str = "pending";
pub const DECISION_ALLOW: &str = "allow";
pub const DECISION_DENY: &str = "deny";
pub const DECISION_ASK: &str = "ask";

static HEX_SIG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").expect("valid hex sig regex"));
static REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:-]{1,128}$").expect("valid ref regex"));

/* ---------------------- HKDF-SHA256 & Signatures -------------------------- */

// RFC 5869 HKDF-SHA256 with empty salt (32 zero bytes) and 32-byte output,
// matching Go's crypto/hkdf.Key(sha256.New, digest, nil, "janusly/hook-sign/v1", 32).
pub fn signing_key_from_digest(digest: &[u8]) -> String {
    let salt = [0u8; 32];
    let mut extract = HmacSha256::new_from_slice(&salt).expect("HMAC key");
    extract.update(digest);
    let prk = extract.finalize().into_bytes();

    let mut expand = HmacSha256::new_from_slice(&prk).expect("HMAC key");
    expand.update(SIGNING_INFO);
    expand.update(&[1u8]);
    let okm = expand.finalize().into_bytes();
    hex::encode(okm)
}

pub fn signing_key_from_token(token: &str) -> String {
    let sum = Sha256::digest(token.as_bytes());
    signing_key_from_digest(&sum)
}

pub fn sign_hook_body(key: &str, unix_seconds: i64, body: &[u8]) -> String {
    let t = unix_seconds.to_string();
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC key");
    mac.update(format!("{t}.").as_bytes());
    mac.update(body);
    format!("t={t},v1={}", hex::encode(mac.finalize().into_bytes()))
}

pub fn verify_hook_signature(header: &str, key: &str, body: &str, now_unix_seconds: i64) -> bool {
    let (timestamp_raw, candidates) = parse_header(header, "t", "v1");
    if candidates.iter().any(|c| !HEX_SIG_RE.is_match(c)) {
        return false;
    }
    let posture = Posture {
        compose: &|t, b| format!("{t}.{b}"),
        tolerance_seconds: TOLERANCE_SECONDS,
        timestamp_millis: false,
        asymmetric_skew_reasons: false,
    };
    verify(
        &timestamp_raw,
        &candidates,
        body,
        key,
        now_unix_seconds,
        &posture,
    )
    .is_ok()
}

/* --------------------- CloudEvents 1.0 Strict Parser ---------------------- */

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookRefs {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workflow_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub draft_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
}

impl HookRefs {
    pub fn is_empty(&self) -> bool {
        self.workflow_id.is_empty() && self.draft_id.is_empty() && self.run_id.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookEventData {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub parent_agent_id: String,
    #[serde(default)]
    pub agent_type: String,
    #[serde(default)]
    pub tool_use_id: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub tool_kind: String,
    #[serde(default)]
    pub mcp_server: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub runtime_version: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub janusly_refs: Option<HookRefs>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HookEvent {
    #[serde(default)]
    pub specversion: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub source: String,
    #[serde(rename = "type", default)]
    pub event_type: String,
    pub time: DateTime<Utc>,
    #[serde(default)]
    pub datacontenttype: String,
    pub data: HookEventData,
}

impl HookEvent {
    pub fn runtime(&self) -> &str {
        self.source
            .strip_prefix(SOURCE_PREFIX)
            .unwrap_or(&self.source)
    }
}

pub fn is_closing_event(event_type: &str) -> bool {
    matches!(
        event_type,
        TYPE_SESSION_ENDED | TYPE_TURN_STOPPED | TYPE_SUBAGENT_STOPPED
    )
}

fn allowed_data_fields(event_type: &str) -> Option<&'static [&'static str]> {
    match event_type {
        TYPE_SESSION_STARTED => {
            Some(&["sessionId", "agentId", "project", "runtimeVersion", "model"])
        }
        TYPE_PROMPT_SUBMITTED => Some(&["sessionId", "agentId"]),
        TYPE_TOOL_REQUESTED => Some(&[
            "sessionId",
            "agentId",
            "toolUseId",
            "tool",
            "toolKind",
            "mcpServer",
        ]),
        TYPE_TOOL_COMPLETED => Some(&[
            "sessionId",
            "agentId",
            "toolUseId",
            "tool",
            "toolKind",
            "mcpServer",
            "status",
            "durationMs",
            "januslyRefs",
        ]),
        TYPE_SUBAGENT_STARTED => Some(&["sessionId", "agentId", "parentAgentId", "agentType"]),
        TYPE_SUBAGENT_STOPPED => Some(&["sessionId", "agentId", "status"]),
        TYPE_TURN_STOPPED => Some(&["sessionId", "agentId"]),
        TYPE_SESSION_ENDED => Some(&["sessionId", "agentId", "status"]),
        _ => None,
    }
}

fn allowed_statuses(event_type: &str) -> Option<&'static [&'static str]> {
    match event_type {
        TYPE_TOOL_COMPLETED => Some(&["ok", "error", "denied"]),
        TYPE_SUBAGENT_STOPPED => Some(&["ok", "error"]),
        TYPE_SESSION_ENDED => Some(&["ok", "error", "interrupted"]),
        _ => None,
    }
}

fn is_invisible(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    // Unicode Format (Cf) codepoints: bidi overrides, zero-width joiners, BOM, soft hyphen.
    matches!(
        c as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

fn valid_text(value: &str, max_chars: usize, required: bool) -> bool {
    if value.is_empty() {
        return !required;
    }
    value.chars().count() <= max_chars && value.trim() == value && !value.chars().any(is_invisible)
}

fn identity_sensitive(values: &[&str]) -> bool {
    values
        .iter()
        .any(|v| !v.is_empty() && scrub_secret_shapes(v) != *v)
}

fn check_strict_object_keys<'a>(
    val: &'a Value,
    allowed: &[&str],
) -> Option<&'a Map<String, Value>> {
    let map = val.as_object()?;
    for k in map.keys() {
        if !allowed.contains(&k.as_str()) {
            return None;
        }
    }
    Some(map)
}

pub fn parse_hook_event(raw: &[u8], now: DateTime<Utc>) -> Result<HookEvent, &'static str> {
    const INVALID: &str = "invalid agent session event";
    const SENSITIVE: &str = "agent session event identity contains sensitive material";
    const ENVELOPE_FIELDS: &[&str] = &[
        "specversion",
        "id",
        "source",
        "type",
        "time",
        "datacontenttype",
        "data",
    ];
    let val: Value = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    let env_map = check_strict_object_keys(&val, ENVELOPE_FIELDS).ok_or(INVALID)?;
    let event: HookEvent = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    let allowed = allowed_data_fields(&event.event_type).ok_or(INVALID)?;
    let data_val = env_map.get("data").ok_or(INVALID)?;
    let data_map = check_strict_object_keys(data_val, allowed).ok_or(INVALID)?;
    if let Some(refs_val) = data_map.get("januslyRefs") {
        check_strict_object_keys(refs_val, &["workflowId", "draftId", "runId"]).ok_or(INVALID)?;
    }

    let d = &event.data;
    if event.specversion != "1.0"
        || !HEX_SIG_RE.is_match(&event.id)
        || !event.source.starts_with(SOURCE_PREFIX)
        || !matches!(event.runtime(), "claude-code" | "codex" | "cursor")
        || (!event.datacontenttype.is_empty() && event.datacontenttype != "application/json")
        || event.time > now + Duration::seconds(TOLERANCE_SECONDS)
        || event.time < now - Duration::days(MAX_AGE_DAYS)
    {
        return Err(INVALID);
    }
    if !valid_text(&d.session_id, MAX_ID_CHARS, true) {
        return Err(INVALID);
    }
    for id in [&d.agent_id, &d.parent_agent_id, &d.tool_use_id] {
        if !valid_text(id, MAX_ID_CHARS, false) {
            return Err(INVALID);
        }
    }
    for name in [&d.agent_type, &d.mcp_server, &d.model] {
        if !valid_text(name, MAX_NAME_CHARS, false) {
            return Err(INVALID);
        }
    }
    if !valid_text(&d.project, MAX_NAME_CHARS, false)
        || d.project.contains('/')
        || d.project.contains('\\')
        || !valid_text(&d.runtime_version, 40, false)
    {
        return Err(INVALID);
    }
    match event.event_type.as_str() {
        TYPE_TOOL_REQUESTED | TYPE_TOOL_COMPLETED => {
            if !valid_text(&d.tool, MAX_ID_CHARS, true)
                || !matches!(d.tool_kind.as_str(), "builtin" | "mcp" | "agent")
                || (d.tool_kind != "mcp" && !d.mcp_server.is_empty())
            {
                return Err(INVALID);
            }
        }
        TYPE_SUBAGENT_STARTED | TYPE_SUBAGENT_STOPPED if d.agent_id.is_empty() => {
            return Err(INVALID);
        }
        _ => {}
    }
    if let Some(statuses) = allowed_statuses(&event.event_type)
        && !statuses.contains(&d.status.as_str())
    {
        return Err(INVALID);
    }
    if let Some(dur) = d.duration_ms
        && !(0..=MAX_DURATION_MS).contains(&dur)
    {
        return Err(INVALID);
    }
    if let Some(ref refs) = d.janusly_refs {
        for r in [&refs.workflow_id, &refs.draft_id, &refs.run_id] {
            if !r.is_empty() && !REF_RE.is_match(r) {
                return Err(INVALID);
            }
        }
    }
    if d.project == "." || d.project == ".." {
        return Err(INVALID);
    }
    let mut identity: Vec<&str> = vec![
        &d.session_id,
        &d.agent_id,
        &d.parent_agent_id,
        &d.agent_type,
        &d.tool_use_id,
        &d.tool,
        &d.mcp_server,
        &d.project,
        &d.model,
        &d.runtime_version,
    ];
    if let Some(ref refs) = d.janusly_refs {
        identity.push(&refs.workflow_id);
        identity.push(&refs.draft_id);
        identity.push(&refs.run_id);
    }
    if identity_sensitive(&identity) {
        return Err(SENSITIVE);
    }
    Ok(event)
}

/* --------------------- Secretstore Env-Ref Policy ------------------------- */

const TENANT_CREDENTIAL_PREFIX: &str = "JANUSLY_CRED_";
const ALLOWLIST_ENV: &str = "JANUSLY_CREDENTIAL_ENV_ALLOWLIST";

const RESERVED_ENV_PREFIXES: &[&str] = &[
    "JANUSLY_",
    "SUPABASE_",
    "WORKOS_",
    "AWS_",
    "OTEL_",
    "ALLOW_",
    "PG",
    "POSTGRES_",
    "RAILWAY_",
    "RENDER_",
    "FLY_",
    "HEROKU_",
    "NIXPACKS_",
];

const RESERVED_ENV_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "NODE_ENV",
    "DATABASE_URL",
    "REDIS_URL",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "RESEND_API_KEY",
    "SENDGRID_API_KEY",
    "OLLAMA_BASE_URL",
    "API_ALLOWED_ORIGINS",
    "PORT",
    "DYNO",
];

fn is_reserved_env_name(name: &str) -> bool {
    if name.starts_with(TENANT_CREDENTIAL_PREFIX) {
        return false;
    }
    if RESERVED_ENV_NAMES.contains(&name) {
        return true;
    }
    RESERVED_ENV_PREFIXES.iter().any(|p| name.starts_with(p))
}

pub fn env_ref_allowed(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || is_reserved_env_name(trimmed) {
        return false;
    }
    let allowlist_raw = std::env::var(ALLOWLIST_ENV).unwrap_or_default();
    let entries: Vec<&str> = allowlist_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if entries.is_empty() {
        return true;
    }
    for entry in entries {
        if let Some(prefix) = entry.strip_suffix('*') {
            if trimmed.starts_with(prefix) {
                return true;
            }
        } else if entry == trimmed {
            return true;
        }
    }
    false
}

pub fn lookup_env_ref(name: &str) -> Result<String, &'static str> {
    if !env_ref_allowed(name) {
        return Err("credential secret missing");
    }
    let val = std::env::var(name).unwrap_or_default();
    if val.is_empty() {
        return Err("credential secret missing");
    }
    if val.contains('\r') || val.contains('\n') {
        return Err("credential value invalid");
    }
    Ok(val)
}

/* --------------------- MCP Client EnvRefs & Transport --------------------- */

pub const MAX_MCP_ENV_REFS: usize = 64;
pub const MAX_MCP_ENV_REFS_BYTES: usize = 64 * 1024;

static ENV_REF_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$").expect("env key re"));
static ENV_REF_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$").expect("env name re"));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpEnvRef {
    pub kind: String,
    pub name: String,
}

pub fn parse_mcp_env_refs(raw: &[u8]) -> Result<BTreeMap<String, McpEnvRef>, &'static str> {
    const ERR: &str = "mcp_env_refs_invalid";
    let trimmed = raw.trim_ascii();
    if trimmed.is_empty() || trimmed == b"null" {
        return Ok(BTreeMap::new());
    }
    if trimmed.len() > MAX_MCP_ENV_REFS_BYTES {
        return Err(ERR);
    }
    let val: Value = serde_json::from_slice(trimmed).map_err(|_| ERR)?;
    let obj = val.as_object().ok_or(ERR)?;
    if obj.len() > MAX_MCP_ENV_REFS {
        return Err(ERR);
    }
    let mut out = BTreeMap::new();
    for (key, entry) in obj {
        if !ENV_REF_KEY_RE.is_match(key) {
            return Err(ERR);
        }
        let fields = entry.as_object().ok_or(ERR)?;
        if fields.len() != 2 {
            return Err(ERR);
        }
        let kind = fields.get("kind").and_then(Value::as_str).ok_or(ERR)?;
        if kind != "env" {
            return Err(ERR);
        }
        let name = fields
            .get("name")
            .and_then(Value::as_str)
            .ok_or(ERR)?
            .trim();
        if !ENV_REF_NAME_RE.is_match(name) {
            return Err(ERR);
        }
        out.insert(
            key.clone(),
            McpEnvRef {
                kind: "env".to_owned(),
                name: name.to_owned(),
            },
        );
    }
    Ok(out)
}

pub fn validate_mcp_transport_url(raw_url: &str, allow_private: bool) -> Result<(), &'static str> {
    let parsed = Url::parse(raw_url).map_err(|_| "url must be a valid http(s) URL")?;
    if (parsed.scheme() != "http" && parsed.scheme() != "https") || parsed.host_str().is_none() {
        return Err("url must be a valid http(s) URL");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("url must not embed credentials");
    }
    if parsed.scheme() == "http" && !allow_private {
        let host = parsed.host_str().unwrap_or("");
        let unbracketed = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        let ip: IpAddr = unbracketed
            .parse()
            .map_err(|_| "url must use https unless it is a loopback IP address")?;
        if !ip.is_loopback() {
            return Err("url must use https unless it is a loopback IP address");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredMcpTool {
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub annotations: Option<Value>,
}

fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), canonicalize_json(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.to_owned(), v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

pub fn mcp_tool_definition_sha256(tool: &DiscoveredMcpTool) -> Result<String, &'static str> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        title: &'a str,
        description: &'a str,
        input_schema: Value,
        output_schema: Value,
        annotations: Value,
    }
    let payload = Payload {
        title: &tool.title,
        description: &tool.description,
        input_schema: tool
            .input_schema
            .as_ref()
            .map(canonicalize_json)
            .unwrap_or(Value::Null),
        output_schema: tool
            .output_schema
            .as_ref()
            .map(canonicalize_json)
            .unwrap_or(Value::Null),
        annotations: tool
            .annotations
            .as_ref()
            .map(canonicalize_json)
            .unwrap_or(Value::Null),
    };
    let raw = serde_json::to_vec(&payload).map_err(|_| "encode mcp tool definition")?;
    Ok(hex::encode(Sha256::digest(&raw)))
}

pub fn changed_mcp_definition_parts(
    before_description: Option<&str>,
    after_description: Option<&str>,
    before_schema_raw: Option<&str>,
    after_schema: Option<&Value>,
) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if before_description != after_description {
        changed.push("description");
    }
    let same_schema = match (before_schema_raw, after_schema) {
        (None, None) => true,
        (Some(raw), Some(after)) => serde_json::from_str::<Value>(raw)
            .map(|before| before == *after)
            .unwrap_or(false),
        _ => false,
    };
    if !same_schema {
        changed.push("inputSchema");
    }
    if changed.is_empty() {
        changed.push("metadata");
    }
    changed
}

/* --------------------- Publish Gate Fixture Judge ------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishFixtureRun {
    pub fixture: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishFixtureExpectation {
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishFixture {
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stubs: Option<Map<String, Value>>,
    #[serde(default)]
    pub expect: PublishFixtureExpectation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishCheck {
    pub code: String,
    #[serde(default = "default_failed_status")]
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fix: String,
}

fn default_failed_status() -> String {
    "failed".to_owned()
}

impl PublishCheck {
    pub fn passed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            status: "passed".to_owned(),
            path: String::new(),
            message: message.into(),
            fix: String::new(),
        }
    }

    pub fn failed(
        code: impl Into<String>,
        path: impl Into<String>,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            status: "failed".to_owned(),
            path: path.into(),
            message: message.into(),
            fix: fix.into(),
        }
    }

    pub fn is_passed(&self) -> bool {
        self.status == "passed"
    }
}

pub fn expected_output_diff_path(
    actual: &Map<String, Value>,
    expected: &Map<String, Value>,
    path: &str,
) -> Option<String> {
    let mut keys: Vec<&str> = expected.keys().map(String::as_str).collect();
    keys.sort_unstable();
    for key in keys {
        let want = &expected[key];
        let got = actual.get(key);
        if let (Some(want_map), Some(Value::Object(got_map))) = (want.as_object(), got) {
            if let Some(diff) =
                expected_output_diff_path(got_map, want_map, &format!("{path}/{key}"))
            {
                return Some(diff);
            }
            continue;
        }
        if got != Some(want) {
            return Some(format!("{path}/{key}"));
        }
    }
    None
}

pub fn judge_publish_fixture_run(
    expect: &PublishFixtureExpectation,
    outcome_status: Option<&str>,
    outcome_waiting: bool,
    outcome_output: Option<&Value>,
) -> Option<(&'static str, String)> {
    let Some(status) = outcome_status else {
        return Some(("failed", "the fixture run is missing".to_owned()));
    };
    if !matches!(status, "succeeded" | "failed" | "cancelled") {
        if outcome_waiting && expect.status == "waiting" {
            return Some(("passed", String::new()));
        }
        return None;
    }
    if status != expect.status {
        return Some((
            "failed",
            format!("ended {status}, expected {}", expect.status),
        ));
    }
    if let Some(ref expected_out) = expect.output
        && !expected_out.is_empty()
    {
        let empty = Map::new();
        let actual_map = outcome_output.and_then(Value::as_object).unwrap_or(&empty);
        if let Some(diff) = expected_output_diff_path(actual_map, expected_out, "/output") {
            return Some(("failed", format!("output differs at {diff}")));
        }
    }
    Some(("passed", String::new()))
}

pub fn short_org_hash(value: &str, n: usize) -> String {
    let hex_str = hex::encode(Sha256::digest(value.as_bytes()));
    hex_str.chars().take(n).collect()
}

pub fn unique_string_set(items: impl IntoIterator<Item = String>) -> HashSet<String> {
    items.into_iter().collect()
}

pub fn mcp_allowed_commands_set(csv: &str) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    for entry in csv.split(',') {
        let trimmed = entry.trim();
        if !trimmed.is_empty() {
            out.insert(trimmed.to_owned(), true);
        }
    }
    out
}

/* -------------------------- Agent Session Gates --------------------------- */

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateContent {
    pub input: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateRequest {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub tool_use_id: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub mcp_server: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub content: Option<GateContent>,
    #[serde(default)]
    pub wait_seconds: i32,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GateReply {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gate_id: String,
    pub decision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

pub fn parse_gate_request(raw: &[u8]) -> Result<GateRequest, &'static str> {
    const INVALID: &str = "invalid agent session event";
    const SENSITIVE: &str = "agent session event identity contains sensitive material";
    const GATE_FIELDS: &[&str] = &[
        "sessionId",
        "toolUseId",
        "tool",
        "mcpServer",
        "agentId",
        "content",
        "waitSeconds",
    ];
    let val: Value = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    let top = check_strict_object_keys(&val, GATE_FIELDS).ok_or(INVALID)?;
    if let Some(content_val) = top.get("content") {
        check_strict_object_keys(content_val, &["input"]).ok_or(INVALID)?;
    }
    let req: GateRequest = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    if !valid_text(&req.session_id, MAX_ID_CHARS, true)
        || !valid_text(&req.tool_use_id, MAX_ID_CHARS, true)
        || !valid_text(&req.tool, MAX_ID_CHARS, true)
        || !valid_text(&req.mcp_server, MAX_NAME_CHARS, false)
        || !valid_text(&req.agent_id, MAX_ID_CHARS, false)
        || req.wait_seconds < 0
        || req.wait_seconds > 3600
    {
        return Err(INVALID);
    }
    if identity_sensitive(&[
        &req.session_id,
        &req.tool_use_id,
        &req.tool,
        &req.mcp_server,
        &req.agent_id,
    ]) {
        return Err(SENSITIVE);
    }
    Ok(req)
}

pub fn gate_decision(status: &str) -> &'static str {
    match status {
        "approved" => DECISION_ALLOW,
        "denied" => DECISION_DENY,
        "pending" => DECISION_PENDING,
        _ => DECISION_ASK,
    }
}

pub fn live_gate_decision(
    status: &str,
    expires_at: DateTime<Utc>,
    decided_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> &'static str {
    if status == "pending" && now >= expires_at {
        return DECISION_ASK;
    }
    if status == "approved" {
        let Some(at) = decided_at else {
            return DECISION_ASK;
        };
        if (now - at).num_seconds() > GATE_APPROVAL_WINDOW_SECS {
            return DECISION_ASK;
        }
    }
    gate_decision(status)
}

fn bridge_wait_secs(wait_seconds: i32) -> i64 {
    if wait_seconds <= 0 {
        DEFAULT_GATE_WAIT_SECS
    } else {
        i64::from(wait_seconds) - GATE_WAIT_SLACK_SECS
    }
}

pub fn gate_ttl_secs(wait_seconds: i32) -> i64 {
    (bridge_wait_secs(wait_seconds) - GATE_CLOSE_MARGIN_SECS)
        .clamp(MIN_GATE_TTL_SECS, MAX_GATE_TTL_SECS)
}

pub fn escalation_delay_secs(after_secs: i64, wait_seconds: i32) -> i64 {
    after_secs.min(bridge_wait_secs(wait_seconds) / 2).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hkdf_signing_key_and_signature_roundtrip() {
        let key = signing_key_from_token("jly_agent_test_token");
        assert_eq!(key.len(), 64);
        let now = 1_700_000_000_i64;
        let body = r#"{"ok":true}"#;
        let sig = sign_hook_body(&key, now, body.as_bytes());
        assert!(verify_hook_signature(&sig, &key, body, now + 10));
        assert!(!verify_hook_signature(&sig, &key, body, now + 301));
        assert!(!verify_hook_signature(&sig, &key, r#"{"ok":false}"#, now));
    }

    #[test]
    fn parse_hook_event_enforces_strict_cloudevents_contract() {
        let now = Utc::now();
        let good = serde_json::json!({
            "specversion": "1.0",
            "id": "a".repeat(64),
            "source": "janusly-hook/1/claude-code",
            "type": TYPE_TOOL_REQUESTED,
            "time": now.to_rfc3339(),
            "datacontenttype": "application/json",
            "data": {
                "sessionId": "sess-1",
                "toolUseId": "tu-1",
                "tool": "Bash",
                "toolKind": "builtin"
            }
        });
        let parsed = parse_hook_event(good.to_string().as_bytes(), now).unwrap();
        assert_eq!(parsed.runtime(), "claude-code");
        assert_eq!(parsed.data.tool, "Bash");

        let bad_extra = serde_json::json!({
            "specversion": "1.0",
            "id": "b".repeat(64),
            "source": "janusly-hook/1/claude-code",
            "type": TYPE_TURN_STOPPED,
            "time": now.to_rfc3339(),
            "data": { "sessionId": "sess-1", "extra": 1 }
        });
        assert!(parse_hook_event(bad_extra.to_string().as_bytes(), now).is_err());
    }

    #[test]
    fn env_ref_policy_blocks_reserved_and_allows_tenant_carveout() {
        assert!(!env_ref_allowed("DATABASE_URL"));
        assert!(!env_ref_allowed("JANUSLY_API_SERVICE_TOKEN"));
        assert!(!env_ref_allowed("PGPASSWORD"));
        assert!(env_ref_allowed("JANUSLY_CRED_STRIPE"));
        assert!(env_ref_allowed("ACME_API_KEY"));
    }

    #[test]
    fn mcp_transport_url_validation_rules() {
        assert!(validate_mcp_transport_url("https://mcp.example.com/sse", false).is_ok());
        assert!(validate_mcp_transport_url("http://127.0.0.1:8080/mcp", false).is_ok());
        assert!(validate_mcp_transport_url("http://mcp.example.com/mcp", false).is_err());
        assert!(validate_mcp_transport_url("https://user:pass@mcp.example.com", false).is_err());
    }

    #[test]
    fn parse_gate_request_and_ttl_rules() {
        let raw = serde_json::json!({
            "sessionId": "sess-1",
            "toolUseId": "tu-1",
            "tool": "Bash",
            "waitSeconds": 120
        })
        .to_string();
        let req = parse_gate_request(raw.as_bytes()).expect("valid gate request");
        assert_eq!(req.tool, "Bash");
        assert_eq!(gate_ttl_secs(120), 102);
        assert_eq!(escalation_delay_secs(30, 120), 30);

        let extra = serde_json::json!({
            "sessionId": "sess-1",
            "toolUseId": "tu-1",
            "tool": "Bash",
            "unknownField": true
        })
        .to_string();
        assert!(parse_gate_request(extra.as_bytes()).is_err());
    }
}
