use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::Utc;
use http::Method;
use janusly_core::evidence::scrub_guidance_secrets;
use janusly_core::grammar::is_sensitive_key;
use janusly_core::hookwire::{
    DiscoveredMcpTool, changed_mcp_definition_parts, lookup_env_ref, mcp_allowed_commands_set,
    mcp_tool_definition_sha256, parse_mcp_env_refs, validate_mcp_transport_url,
};
use janusly_core::orgconfig::{get_definition, resolve_one, scrub_secret_shapes};
use janusly_core::workflow::{CLIENT_WRITE_GATE, WriteGate, WriteGateResult};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row, insert_audit_log_row_tx};
use janusly_db::mcp::{self as db_mcp, McpConnectionRow, UpsertMcpToolDescriptorParams};
use janusly_db::workflow_meta as db_meta;
use serde_json::{Value, json};
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;

use crate::AppState;
use crate::exec_scope::ExecScope;
use crate::outbound_http::{FetchOptions, FetchResult, fetch_http_target};
use crate::ratelimit::RateLimitOptions;

const MAX_DISCOVERY_TOOLS: usize = 200;
const DEFAULT_RATE_LIMIT_PER_MIN: i32 = 60;
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const ERROR_TEXT_MAX_RUNES: usize = 200;
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_HTTP_DISCOVERY_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDIO_LINE_BYTES: usize = 1024 * 1024;
const DEFAULT_STDIO_LIFETIME_MS: u64 = 120_000;

#[derive(Debug, Clone)]
pub struct DiscoveryResult {
    pub ok: bool,
    pub tools: usize,
    pub review_required: usize,
    pub error: String,
}

fn truncate_error(value: &str) -> String {
    let scrubbed = scrub_secret_shapes(value);
    if scrubbed.chars().count() <= ERROR_TEXT_MAX_RUNES {
        return scrubbed;
    }
    scrubbed.chars().take(ERROR_TEXT_MAX_RUNES).collect()
}

pub fn allow_private_mcp_urls() -> bool {
    std::env::var("ALLOW_PRIVATE_HTTP_TARGETS").as_deref() == Ok("true")
}

pub async fn load_mcp_org_string(pool: &PgPool, org_id: &str, key: &str) -> String {
    let rows = db_meta::list_org_config_rows(pool, org_id)
        .await
        .unwrap_or_default();
    let mut tenant_rows = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant_rows.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    get_definition(key)
        .map(|def| resolve_one(def, &tenant_rows, &lookup_env).0)
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub async fn load_mcp_org_number(pool: &PgPool, org_id: &str, key: &str) -> u64 {
    let rows = db_meta::list_org_config_rows(pool, org_id)
        .await
        .unwrap_or_default();
    let mut tenant_rows = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant_rows.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    get_definition(key)
        .map(|def| resolve_one(def, &tenant_rows, &lookup_env).0)
        .and_then(|v| v.as_f64())
        .filter(|n| *n > 0.0)
        .map(|n| n as u64)
        .unwrap_or(0)
}

/// Decides a write from its process switch and tenant consent. Consent that
/// cannot be read is not consent.
pub async fn check_write_gate(pool: &PgPool, org_id: &str, gate: WriteGate) -> WriteGateResult {
    let lookup_env = |k: &str| std::env::var(k).ok();
    let mut consented = false;
    if lookup_env(gate.setting).as_deref() == Some("true")
        && let Some(def) = get_definition(gate.consent)
        && let Ok(rows) = db_meta::list_org_config_rows(pool, org_id).await
    {
        let tenant_rows: HashMap<String, Value> = rows
            .into_iter()
            .map(|row| (row.key, row.value_json.0))
            .collect();
        consented = resolve_one(def, &tenant_rows, &lookup_env).0 == Value::Bool(true);
    }
    gate.check(&lookup_env, &|_| consented)
}

/// Settings that are public words: log levels, booleans and deployment names.
/// Redacting them would damage ordinary output.
const PUBLIC_ENV_VALUES: [&str; 8] = [
    "debug",
    "info",
    "warn",
    "error",
    "true",
    "false",
    "production",
    "development",
];

/// Every connection value is redacted except a public word, and even that one is
/// when it comes from a credential.
fn is_public_setting(key: &str, env_name: &str, value: &str) -> bool {
    let is_credential = |name: &str| {
        name.starts_with("JANUSLY_CRED_")
            || is_sensitive_key(name)
            || name
                .match_indices(['_', '-'])
                .any(|(at, _)| is_sensitive_key(&name[at + 1..]))
    };
    PUBLIC_ENV_VALUES.contains(&value) && !is_credential(key) && !is_credential(env_name)
}

fn resolve_connection_env_refs(
    conn: &McpConnectionRow,
    scope: &ExecScope,
) -> Result<HashMap<String, String>, String> {
    let raw = conn
        .env_refs
        .as_ref()
        .and_then(|j| serde_json::to_vec(&j.0).ok())
        .unwrap_or_default();
    let refs =
        parse_mcp_env_refs(&raw).map_err(|_| "mcp credential references invalid".to_owned())?;
    let mut resolved = HashMap::with_capacity(refs.len());
    for (key, env_ref) in refs {
        let value = lookup_env_ref(&env_ref.name).map_err(|err| format!("{err} for {key}"))?;
        if !is_public_setting(&key, &env_ref.name, &value) {
            scope.register_secret(&value);
        }
        resolved.insert(key, value);
    }
    Ok(resolved)
}

async fn set_connection_status(pool: &PgPool, conn: &McpConnectionRow, status: &str, reason: &str) {
    let reason_opt = (!reason.is_empty()).then_some(reason);
    let _ = db_mcp::set_mcp_connection_status(
        pool,
        &conn.org_id,
        &conn.id,
        status,
        reason_opt,
        Utc::now(),
    )
    .await;
}

/// Runs MCP tool discovery over stdio, streamable HTTP, or SSE transport,
/// caches up to 200 descriptors transactionally, and updates connection status.
pub async fn run_discovery(pool: &PgPool, org_id: &str, alias: &str) -> DiscoveryResult {
    let Some(connection) = db_mcp::get_mcp_connection_by_alias(pool, org_id, alias)
        .await
        .ok()
        .flatten()
    else {
        return DiscoveryResult {
            ok: false,
            tools: 0,
            review_required: 0,
            error: format!("mcp connection not found: {alias}"),
        };
    };

    let scope = ExecScope::default();
    let resolved_env = match resolve_connection_env_refs(&connection, &scope) {
        Ok(env) => env,
        Err(reason) => {
            set_connection_status(pool, &connection, "failed", &reason).await;
            return DiscoveryResult {
                ok: false,
                tools: 0,
                review_required: 0,
                error: reason,
            };
        }
    };

    let timeout = Duration::from_millis(DEFAULT_TIMEOUT_MS);
    let discovered = match tokio::time::timeout(
        timeout,
        discover_tools_over_transport(pool, &connection, &resolved_env),
    )
    .await
    {
        Ok(Ok(tools)) => tools,
        Ok(Err(err)) => {
            let reason = truncate_error(&scope.redact_text(&err));
            set_connection_status(pool, &connection, "failed", &reason).await;
            return DiscoveryResult {
                ok: false,
                tools: 0,
                review_required: 0,
                error: reason,
            };
        }
        Err(_) => {
            let reason = "timeout".to_owned();
            set_connection_status(pool, &connection, "failed", &reason).await;
            return DiscoveryResult {
                ok: false,
                tools: 0,
                review_required: 0,
                error: reason,
            };
        }
    };

    let tools: Vec<DiscoveredMcpTool> = discovered.into_iter().take(MAX_DISCOVERY_TOOLS).collect();
    match store_discovered_tools(pool, &connection, &tools).await {
        Ok(Some(review_required)) => {
            set_connection_status(pool, &connection, "active", "").await;
            DiscoveryResult {
                ok: true,
                tools: tools.len(),
                review_required,
                error: String::new(),
            }
        }
        Ok(None) => DiscoveryResult {
            ok: false,
            tools: 0,
            review_required: 0,
            error: format!("mcp connection not found: {alias}"),
        },
        Err(_) => {
            let reason = "discovered tools could not be saved".to_owned();
            set_connection_status(pool, &connection, "failed", &reason).await;
            DiscoveryResult {
                ok: false,
                tools: 0,
                review_required: 0,
                error: reason,
            }
        }
    }
}

async fn discover_tools_over_transport(
    pool: &PgPool,
    conn: &McpConnectionRow,
    resolved_env: &HashMap<String, String>,
) -> Result<Vec<DiscoveredMcpTool>, String> {
    match conn.transport.as_str() {
        "stdio" => discover_stdio(pool, conn, resolved_env).await,
        "http" | "streamable_http" | "sse" => discover_http(conn, resolved_env).await,
        other => Err(format!("unsupported mcp transport: {other}")),
    }
}

fn build_mcp_http_headers(resolved_env: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = vec![
        ("Content-Type".to_owned(), "application/json".to_owned()),
        (
            "Accept".to_owned(),
            "application/json, text/event-stream".to_owned(),
        ),
    ];
    if let Some(token) = resolved_env
        .get("AUTHORIZATION")
        .or_else(|| resolved_env.get("MCP_TOKEN"))
    {
        let trimmed = token.trim();
        if !trimmed.is_empty() && !trimmed.contains(['\r', '\n']) {
            let val = if trimmed.to_ascii_lowercase().starts_with("bearer ") {
                trimmed.to_owned()
            } else {
                format!("Bearer {trimmed}")
            };
            headers.push(("Authorization".to_owned(), val));
        }
    }
    headers
}

/// One Streamable HTTP session: what the server chose at `initialize` goes
/// back with every later request.
struct McpHttpSession {
    url: String,
    headers: Vec<(String, String)>,
    has_id: bool,
}

impl McpHttpSession {
    async fn open(
        url: &str,
        resolved_env: &HashMap<String, String>,
        timeout_ms: u64,
    ) -> Result<Self, String> {
        let mut session = Self {
            url: url.to_owned(),
            headers: build_mcp_http_headers(resolved_env),
            has_id: false,
        };
        let initialize = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "janusly", "version": "0.1.0" },
            },
        });
        let answer = session.post(&initialize, timeout_ms).await?;
        if !answer.ok {
            return Err(format!(
                "mcp initialize returned HTTP {}",
                answer.status_code
            ));
        }
        let id = answer.headers.get("mcp-session-id");
        if let Some(id) = id.and_then(|value| value.to_str().ok()) {
            session
                .headers
                .push(("Mcp-Session-Id".to_owned(), id.to_owned()));
            session.has_id = true;
        }
        let version = rpc_message(answer.body.as_bytes())
            .and_then(|message| {
                message["result"]["protocolVersion"]
                    .as_str()
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| MCP_PROTOCOL_VERSION.to_owned());
        session
            .headers
            .push(("Mcp-Protocol-Version".to_owned(), version));
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let _ = session.post(&initialized, timeout_ms.min(5_000)).await;
        Ok(session)
    }

    async fn send(
        &self,
        method: Method,
        body: Option<Vec<u8>>,
        timeout_ms: u64,
    ) -> Result<FetchResult, String> {
        let options = FetchOptions {
            method,
            headers: self.headers.clone(),
            body,
            timeout_ms: Some(timeout_ms),
            max_response_bytes: Some(MAX_HTTP_DISCOVERY_BYTES),
            disable_redirects: true,
            ..Default::default()
        };
        fetch_http_target(&self.url, options)
            .await
            .map_err(|e| e.to_string())
    }

    async fn post(&self, message: &Value, timeout_ms: u64) -> Result<FetchResult, String> {
        let body = message.to_string().into_bytes();
        self.send(Method::POST, Some(body), timeout_ms).await
    }

    /// Lets the server free the session without holding up the caller.
    fn close(self) {
        if self.has_id {
            tokio::spawn(async move { self.send(Method::DELETE, None, 5_000).await });
        }
    }
}

/// The JSON-RPC answer in a plain or an event-stream body.
fn rpc_message(body: &[u8]) -> Option<Value> {
    if let Ok(message) = serde_json::from_slice(body) {
        return Some(message);
    }
    std::str::from_utf8(body)
        .ok()?
        .lines()
        .filter_map(|line| line.trim().strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|message| message.get("result").is_some() || message.get("error").is_some())
}

async fn discover_http(
    conn: &McpConnectionRow,
    resolved_env: &HashMap<String, String>,
) -> Result<Vec<DiscoveredMcpTool>, String> {
    let raw_url = conn.url.as_deref().unwrap_or("");
    let allow_private = allow_private_mcp_urls();
    validate_mcp_transport_url(raw_url, allow_private).map_err(str::to_owned)?;
    let _parsed = Url::parse(raw_url).map_err(|e| format!("invalid mcp url: {e}"))?;

    let session = McpHttpSession::open(raw_url, resolved_env, DEFAULT_TIMEOUT_MS).await?;
    let listed = list_http_tools(&session).await;
    session.close();
    listed
}

async fn list_http_tools(session: &McpHttpSession) -> Result<Vec<DiscoveredMcpTool>, String> {
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
    let list_res = session.post(&list, DEFAULT_TIMEOUT_MS).await?;
    if !list_res.ok {
        return Err(format!(
            "mcp tools/list returned HTTP {}",
            list_res.status_code
        ));
    }

    extract_tools_from_rpc_body(list_res.body.as_bytes())
}

fn extract_tools_from_rpc_body(body: &[u8]) -> Result<Vec<DiscoveredMcpTool>, String> {
    let message = rpc_message(body).ok_or_else(|| "invalid mcp tools/list response".to_owned())?;
    parse_tools_list_envelope(&message)
}

fn parse_tools_list_envelope(val: &Value) -> Result<Vec<DiscoveredMcpTool>, String> {
    if let Some(err_obj) = val.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("mcp server returned error");
        return Err(msg.to_owned());
    }
    let tools_val = val
        .get("result")
        .and_then(|r| r.get("tools"))
        .ok_or_else(|| "mcp response missing result.tools".to_owned())?;
    serde_json::from_value::<Vec<DiscoveredMcpTool>>(tools_val.clone())
        .map_err(|_| "invalid mcp tools descriptor list".to_owned())
}

const STDERR_EXCEEDED: &str = "mcp_sandbox_stderr_exceeded";
const DEFAULT_STDERR_CAP: usize = 65_536;
const STDERR_TAIL_CHARS: usize = 1024;

async fn load_stderr_cap(pool: &PgPool, org_id: &str) -> usize {
    match load_mcp_org_number(pool, org_id, "mcp.stdioMaxStderrBytes").await {
        0 => DEFAULT_STDERR_CAP,
        cap => cap as usize,
    }
}

fn stderr_problem(cap: usize) -> String {
    format!("the server wrote more than {cap} bytes to stderr")
}

#[derive(Default, Clone)]
struct CapturedStderr {
    bytes: Vec<u8>,
    exceeded: bool,
}

impl CapturedStderr {
    /// The text a person may read. A cut could split a secret and hide it from
    /// the redaction, so a full capture ends at its last whole line.
    fn text(&self) -> String {
        let text = String::from_utf8_lossy(&self.bytes);
        match text.rfind('\n') {
            Some(end) if self.exceeded => text[..end].to_owned(),
            None if self.exceeded => String::new(),
            _ => text.into_owned(),
        }
    }
}

/// Reads what a stdio server writes to stderr and kills it past the cap.
struct StderrCapture {
    captured: Arc<Mutex<CapturedStderr>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl StderrCapture {
    fn start(
        stderr: Option<std::process::ChildStderr>,
        cap: usize,
        child: Arc<Mutex<Option<Child>>>,
    ) -> Self {
        let captured = Arc::new(Mutex::new(CapturedStderr::default()));
        let shared = Arc::clone(&captured);
        let reader = stderr.map(|mut stderr| {
            std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                    let mut captured = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    let room = cap.saturating_sub(captured.bytes.len()).min(read);
                    captured.bytes.extend_from_slice(&chunk[..room]);
                    captured.exceeded = room < read;
                    if !captured.exceeded {
                        continue;
                    }
                    drop(captured);
                    if let Ok(mut child) = child.lock()
                        && let Some(child) = child.as_mut()
                    {
                        let _ = child.kill();
                    }
                    return;
                }
            })
        });
        Self { captured, reader }
    }

    /// Call it once the server is gone. A process it left behind may keep the
    /// pipe open, so this waits only a moment for the end.
    fn finish(&self) -> CapturedStderr {
        for _ in 0..20 {
            if self
                .reader
                .as_ref()
                .is_none_or(|reader| reader.is_finished())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let captured = self.captured.lock();
        captured.unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Redacts the whole text first, so the cut never leaves half a secret.
fn stderr_tail_for(text: &str, scope: &ExecScope) -> String {
    let text = scrub_guidance_secrets(&scrub_secret_shapes(&scope.redact_text(text)));
    let skip = text.chars().count().saturating_sub(STDERR_TAIL_CHARS);
    text.chars().skip(skip).collect()
}

async fn discover_stdio(
    pool: &PgPool,
    conn: &McpConnectionRow,
    resolved_env: &HashMap<String, String>,
) -> Result<Vec<DiscoveredMcpTool>, String> {
    let command = conn.command.as_deref().unwrap_or("").to_owned();
    if command.is_empty() {
        return Err("mcp stdio connection has no command".to_owned());
    }
    let allowlist_csv = load_mcp_org_string(pool, &conn.org_id, "mcp.clientCommandAllowlist").await;
    let allowed = mcp_allowed_commands_set(&allowlist_csv);
    if !allowed.get(&command).copied().unwrap_or(false) {
        return Err("mcp_sandbox_command_rejected: command not in the stdio allowlist".to_owned());
    }

    let args: Vec<String> = conn
        .args
        .as_ref()
        .and_then(|j| serde_json::from_value::<Vec<String>>(j.0.clone()).ok())
        .unwrap_or_default();
    let lifetime_ms = match load_mcp_org_number(pool, &conn.org_id, "mcp.stdioMaxLifetimeMs").await
    {
        0 => DEFAULT_STDIO_LIFETIME_MS,
        v => v,
    };
    let stderr_cap = load_stderr_cap(pool, &conn.org_id).await;
    let env_clone = resolved_env.clone();

    tokio::task::spawn_blocking(move || {
        discover_stdio_blocking(&command, &args, &env_clone, lifetime_ms, stderr_cap)
    })
    .await
    .map_err(|e| format!("stdio task failed: {e}"))?
}

fn discover_stdio_blocking(
    command: &str,
    args: &[String],
    resolved_env: &HashMap<String, String>,
    lifetime_ms: u64,
    stderr_cap: usize,
) -> Result<Vec<DiscoveredMcpTool>, String> {
    let temp_dir = std::env::temp_dir().join(format!("janusly-mcp-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).map_err(|e| format!("tempdir failed: {e}"))?;

    let mut cmd = Command::new(command);
    cmd.args(args)
        .current_dir(&temp_dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in resolved_env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return Err(format!("failed to spawn stdio server: {e}"));
        }
    };

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));
    let stderr = StderrCapture::start(stderr, stderr_cap, Arc::clone(&child_slot));
    let done = Arc::new(AtomicBool::new(false));
    let done_watchdog = Arc::clone(&done);
    let child_watchdog = Arc::clone(&child_slot);
    let watchdog = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_millis(lifetime_ms);
        while std::time::Instant::now() < deadline {
            if done_watchdog.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !done_watchdog.load(Ordering::SeqCst)
            && let Ok(mut guard) = child_watchdog.lock()
            && let Some(ref mut proc) = *guard
        {
            let _ = proc.kill();
        }
    });

    let result = (|| -> Result<Vec<DiscoveredMcpTool>, String> {
        let mut stdin = stdin.ok_or_else(|| "stdio stdin unavailable".to_owned())?;
        let stdout = stdout.ok_or_else(|| "stdio stdout unavailable".to_owned())?;
        let mut reader = BufReader::new(stdout);

        let init_line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "janusly", "version": "0.1.0" },
            },
        }))
        .unwrap_or_default();
        writeln!(stdin, "{init_line}").map_err(|e| format!("stdio write failed: {e}"))?;
        stdin
            .flush()
            .map_err(|e| format!("stdio flush failed: {e}"))?;

        let _ = read_jsonrpc_response_sync(&mut reader, 1)?;

        let notif_line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }))
        .unwrap_or_default();
        writeln!(stdin, "{notif_line}").map_err(|e| format!("stdio write failed: {e}"))?;
        let list_line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        }))
        .unwrap_or_default();
        writeln!(stdin, "{list_line}").map_err(|e| format!("stdio write failed: {e}"))?;
        stdin
            .flush()
            .map_err(|e| format!("stdio flush failed: {e}"))?;

        let list_resp = read_jsonrpc_response_sync(&mut reader, 2)?;
        parse_tools_list_envelope(&list_resp)
    })();

    done.store(true, Ordering::SeqCst);
    if let Ok(mut guard) = child_slot.lock()
        && let Some(mut proc) = guard.take()
    {
        let _ = proc.kill();
        let _ = proc.wait();
    }
    let _ = watchdog.join();
    let _ = std::fs::remove_dir_all(&temp_dir);
    if stderr.finish().exceeded {
        return Err(format!("{STDERR_EXCEEDED}: {}", stderr_problem(stderr_cap)));
    }
    result
}

fn read_jsonrpc_response_sync<R: BufRead>(
    reader: &mut R,
    expected_id: i64,
) -> Result<Value, String> {
    for _ in 0..64 {
        let mut line = String::new();
        let n = reader
            .take((MAX_STDIO_LINE_BYTES + 1) as u64)
            .read_line(&mut line)
            .map_err(|e| format!("stdio read failed: {e}"))?;
        if n == 0 {
            return Err("mcp stdio server closed before responding".to_owned());
        }
        if n > MAX_STDIO_LINE_BYTES {
            return Err("mcp stdio server response line exceeded size limit".to_owned());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && val.get("id").and_then(Value::as_i64) == Some(expected_id)
        {
            return Ok(val);
        }
    }
    Err("mcp stdio server exceeded notification limit".to_owned())
}

async fn store_discovered_tools(
    pool: &PgPool,
    connection: &McpConnectionRow,
    tools: &[DiscoveredMcpTool],
) -> Result<Option<usize>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(locked) = db_mcp::get_mcp_connection_by_alias_for_update_tx(
        &mut tx,
        &connection.org_id,
        &connection.alias,
    )
    .await?
    else {
        return Ok(None);
    };
    if locked.id != connection.id {
        return Ok(None);
    }

    let names: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
    let existing =
        db_mcp::list_mcp_tool_descriptors_by_names_for_update_tx(&mut tx, &connection.id, &names)
            .await?;
    let mut stored: HashMap<String, db_mcp::McpToolDescriptorRow> = existing
        .into_iter()
        .map(|row| (row.name.clone(), row))
        .collect();

    let mut review_required = 0usize;
    for tool in tools {
        let Ok(definition) = mcp_tool_definition_sha256(tool) else {
            return Err(sqlx::Error::Protocol("definition hash failed".to_owned()));
        };
        let description_opt = (!tool.description.is_empty()).then_some(tool.description.as_str());
        let id = Uuid::new_v4().to_string();
        db_mcp::upsert_mcp_tool_descriptor_tx(
            &mut tx,
            UpsertMcpToolDescriptorParams {
                id: &id,
                connection_id: &connection.id,
                name: &tool.name,
                description: description_opt,
                input_schema: tool.input_schema.as_ref(),
                definition_sha256: &definition,
            },
        )
        .await?;

        let Some(before) = stored.get(&tool.name).cloned() else {
            continue;
        };
        let approved = before.enabled || before.expose_to_ai || !before.write_side;
        if !approved || before.definition_sha256.as_deref() == Some(definition.as_str()) {
            continue;
        }
        stored.remove(&tool.name);
        review_required += 1;

        let changed = changed_mcp_definition_parts(
            before.description.as_deref(),
            description_opt,
            before.input_schema.as_ref().map(|j| j.0.get()),
            tool.input_schema.as_ref(),
        );
        let audit_id = Uuid::new_v4().to_string();
        let meta = json!({
            "alias": connection.alias,
            "toolName": tool.name,
            "changed": changed,
            "previousSha256": before.definition_sha256,
            "sha256": definition,
            "wasEnabled": before.enabled,
            "wasWriteSide": before.write_side,
            "wasExposedToAi": before.expose_to_ai,
        });
        insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: &audit_id,
                org_id: &connection.org_id,
                user_id: Some("mcp-discovery"),
                action: "mcp.tool.definition_changed",
                target_type: Some("mcp_tool"),
                target_id: Some(&before.id),
                metadata: &meta,
            },
        )
        .await?;
    }

    tx.commit().await?;
    Ok(Some(review_required))
}

/* ----------------------------- MCP Tool Call ------------------------------ */

#[derive(Debug, Clone)]
pub struct McpToolCall {
    pub connection_alias: String,
    pub tool_name: String,
    pub input: serde_json::Map<String, Value>,
    pub timeout_ms: u64,
    pub run_id: String,
    pub node_id: String,
    pub workflow_id: String,
}

#[derive(Debug, Clone)]
pub struct McpToolEnvelope {
    pub ok: bool,
    pub error: String,
    pub output: Value,
    pub latency_ms: i64,
    pub connection_alias: String,
    pub tool_name: String,
    pub transport: String,
    pub write_side: bool,
    pub sandbox_failure_code: String,
    pub stderr_tail: String,
}

async fn audit_refused_mcp_write(
    pool: &PgPool,
    org_id: &str,
    call: &McpToolCall,
    refused_by: Value,
) {
    let metadata = json!({
        "connectionAlias": call.connection_alias,
        "runId": call.run_id,
        "workflowId": call.workflow_id,
        "nodeId": call.node_id,
        "write": true,
        "allowed": false,
        "refusedBy": refused_by,
    });
    if let Err(err) = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &Uuid::new_v4().to_string(),
            org_id,
            user_id: Some("engine"),
            action: "mcp.client.write_refused",
            target_type: Some("mcp_tool"),
            target_id: Some(&call.tool_name),
            metadata: &metadata,
        },
    )
    .await
    {
        tracing::warn!(run_id = %call.run_id, node_id = %call.node_id, error = %err, "refused MCP write not audited");
    }
}

/// Executes one discovered & enabled MCP tool over stdio sandbox or HTTP/SSE transport.
pub async fn execute_mcp_tool(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    call: McpToolCall,
    dry_run: bool,
    scope: &ExecScope,
) -> McpToolEnvelope {
    let started = std::time::Instant::now();
    let fail = |transport: &str, write_side: bool, code: &str, err: String| McpToolEnvelope {
        ok: false,
        error: err,
        output: json!({}),
        latency_ms: started.elapsed().as_millis() as i64,
        connection_alias: call.connection_alias.clone(),
        tool_name: call.tool_name.clone(),
        transport: transport.to_owned(),
        write_side,
        sandbox_failure_code: code.to_owned(),
        stderr_tail: String::new(),
    };

    let conn = match db_mcp::get_mcp_connection_by_alias(pool, org_id, &call.connection_alias).await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            return fail(
                "",
                false,
                "",
                format!("MCP connection '{}' not found", call.connection_alias),
            );
        }
        Err(_) => return fail("", false, "", "MCP connection lookup failed".to_owned()),
    };
    if !conn.enabled {
        return fail(
            &conn.transport,
            false,
            "",
            format!("MCP connection '{}' is disabled", conn.alias),
        );
    }

    if conn.status != "active" {
        let reason = format!("mcp connection not active (status={})", conn.status);
        return fail(&conn.transport, false, "", reason);
    }

    let descriptors = db_mcp::list_mcp_tool_descriptors_by_connection(pool, &conn.id)
        .await
        .unwrap_or_default();
    let Some(desc) = descriptors.into_iter().find(|d| d.name == call.tool_name) else {
        return fail(
            &conn.transport,
            false,
            "",
            format!(
                "MCP tool '{}' not discovered on connection '{}'",
                call.tool_name, conn.alias
            ),
        );
    };
    if !desc.enabled && desc.review_required {
        let reason = "mcp tool definition changed since it was approved; an admin must review it";
        return fail(&conn.transport, desc.write_side, "", reason.to_owned());
    }
    if !desc.enabled {
        return fail(
            &conn.transport,
            desc.write_side,
            "",
            format!("MCP tool '{}' is not enabled for execution", desc.name),
        );
    }
    let schema = desc
        .input_schema
        .as_ref()
        .and_then(|schema| serde_json::from_str::<Value>(schema.0.get()).ok());
    if let Some(problem) = tool_input_problem(schema.as_ref(), &call.input) {
        return fail(&conn.transport, desc.write_side, "", problem);
    }
    if dry_run && desc.write_side {
        return McpToolEnvelope {
            ok: true,
            error: String::new(),
            output: json!({
                "skipped": true,
                "dryRun": true,
                "reason": "validation_dry_run",
                "connectionAlias": conn.alias,
                "toolName": desc.name,
            }),
            latency_ms: started.elapsed().as_millis() as i64,
            connection_alias: conn.alias,
            tool_name: desc.name,
            transport: conn.transport,
            write_side: true,
            sandbox_failure_code: String::new(),
            stderr_tail: String::new(),
        };
    }

    if desc.write_side {
        let gate = check_write_gate(pool, org_id, CLIENT_WRITE_GATE).await;
        if let Some(refused_by) = CLIENT_WRITE_GATE.refused_by(gate, "") {
            audit_refused_mcp_write(pool, org_id, &call, refused_by).await;
            let reason = if gate == WriteGateResult::BlockedByServer {
                "mcp_client_writes_disabled (process)"
            } else {
                "mcp_client_writes_disabled (tenant)"
            };
            return fail(&conn.transport, true, "", reason.to_owned());
        }
    }

    let resolved_env = match resolve_connection_env_refs(&conn, scope) {
        Ok(env) => env,
        Err(err) => return fail(&conn.transport, desc.write_side, "", truncate_error(&err)),
    };

    if let Some(limiter) = state.and_then(|s| s.limiter.as_ref()) {
        let max = match desc.rate_limit_per_min {
            Some(limit) => limit,
            None => match load_mcp_org_number(pool, org_id, "mcp.clientRateLimitPerMin").await {
                0 => DEFAULT_RATE_LIMIT_PER_MIN,
                limit => i32::try_from(limit).unwrap_or(i32::MAX),
            },
        };
        let options = RateLimitOptions {
            name: &format!("mcp_client.{}.{}", conn.alias, desc.name),
            max,
            window: Duration::from_secs(60),
        };
        if let Err(err) = limiter.enforce(org_id, options).await {
            return fail(&conn.transport, desc.write_side, "", err.to_string());
        }
    }

    let timeout_ms = if call.timeout_ms > 0 {
        call.timeout_ms.min(120_000)
    } else {
        DEFAULT_TIMEOUT_MS
    };

    let write_scope = desc.write_side.then_some(scope);
    let mut stderr = String::new();
    let call_res = match conn.transport.as_str() {
        "http" | "streamable_http" | "sse" => {
            call_tool_http(
                &conn,
                &call.tool_name,
                &call.input,
                &resolved_env,
                timeout_ms,
                write_scope,
            )
            .await
        }
        "stdio" => {
            if let Some(scope) = write_scope {
                scope.begin_write();
            }
            call_tool_stdio(
                pool,
                &conn,
                &call.tool_name,
                &call.input,
                &resolved_env,
                timeout_ms,
                &mut stderr,
            )
            .await
        }
        other => Err((String::new(), format!("unsupported MCP transport: {other}"))),
    };

    let mut envelope = match call_res {
        Ok(output) => McpToolEnvelope {
            ok: true,
            error: String::new(),
            output: scope.redact(&normalize_output(output)),
            latency_ms: started.elapsed().as_millis() as i64,
            connection_alias: conn.alias,
            tool_name: desc.name,
            transport: conn.transport,
            write_side: desc.write_side,
            sandbox_failure_code: String::new(),
            stderr_tail: String::new(),
        },
        Err((sandbox_code, err)) => fail(
            &conn.transport,
            desc.write_side,
            &sandbox_code,
            truncate_error(&scope.redact_text(&err)),
        ),
    };
    envelope.stderr_tail = stderr_tail_for(&stderr, scope);
    envelope
}

/// Checks the part of JSON Schema a discovered tool uses: required fields,
/// property types and unknown fields.
fn tool_input_problem(
    schema: Option<&Value>,
    input: &serde_json::Map<String, Value>,
) -> Option<String> {
    let schema = schema?.as_object()?;
    if schema
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind != "object")
    {
        return Some("mcp tool input schema must be an object schema".to_owned());
    }
    let required = schema.get("required").and_then(Value::as_array);
    for key in required.into_iter().flatten().filter_map(Value::as_str) {
        if !key.is_empty() && !input.contains_key(key) {
            return Some(format!("mcp tool input missing required field: {key}"));
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    for (key, property) in properties.into_iter().flatten() {
        let Some(value) = input.get(key).filter(|value| !value.is_null()) else {
            continue;
        };
        let expected = property.get("type").and_then(Value::as_str).unwrap_or("");
        let matches = match expected {
            "string" => value.is_string(),
            "number" | "integer" => value.is_number(),
            "boolean" => value.is_boolean(),
            "object" => value.is_object(),
            "array" => value.is_array(),
            _ => true,
        };
        if !matches {
            return Some(format!("mcp tool input field {key} must be {expected}"));
        }
    }
    if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
        let unknown = input
            .keys()
            .find(|key| !properties.is_some_and(|known| known.contains_key(*key)));
        return unknown.map(|key| format!("mcp tool input contains unknown field: {key}"));
    }
    None
}

fn text_of_content(result: &Value) -> Option<&str> {
    let content = result.get("content")?.as_array()?;
    let first = content.iter().find(|part| part["type"] == "text")?;
    first["text"].as_str().filter(|text| !text.is_empty())
}

fn tool_error_text(result: &Value) -> String {
    text_of_content(result)
        .unwrap_or("mcp tool returned isError=true")
        .to_owned()
}

/// The object a workflow reads: the first text, the structured content, and the
/// whole result under `raw`.
fn normalize_output(result: Value) -> Value {
    let mut output = json!({ "isError": false });
    if let Some(text) = text_of_content(&result) {
        output["text"] = json!(text);
    }
    if let Some(structured) = result.get("structuredContent").filter(|v| !v.is_null()) {
        output["structuredContent"] = structured.clone();
    }
    output["raw"] = result;
    output
}

async fn call_tool_http(
    conn: &McpConnectionRow,
    tool_name: &str,
    input: &serde_json::Map<String, Value>,
    resolved_env: &HashMap<String, String>,
    timeout_ms: u64,
    write_scope: Option<&ExecScope>,
) -> Result<Value, (String, String)> {
    let plain = |error: String| (String::new(), error);
    let raw_url = conn.url.as_deref().unwrap_or("");
    validate_mcp_transport_url(raw_url, allow_private_mcp_urls())
        .map_err(|e| plain(e.to_owned()))?;
    let session = McpHttpSession::open(raw_url, resolved_env, timeout_ms)
        .await
        .map_err(|e| plain(format!("mcp initialize failed: {e}")))?;
    let call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": tool_name, "arguments": input },
    });
    // Until here the tool itself cannot have run.
    if let Some(scope) = write_scope {
        scope.begin_write();
    }
    let answer = session.post(&call, timeout_ms).await;
    session.close();
    let answer = answer.map_err(|e| plain(format!("mcp tools/call failed: {e}")))?;
    if !answer.ok {
        return Err(plain(format!(
            "mcp server returned HTTP {}",
            answer.status_code
        )));
    }
    extract_call_result_from_rpc_body(answer.body.as_bytes()).map_err(plain)
}

fn extract_call_result_from_rpc_body(body: &[u8]) -> Result<Value, String> {
    let message = rpc_message(body).ok_or_else(|| "invalid mcp tools/call response".to_owned())?;
    if let Some(error) = message.get("error") {
        let text = error.get("message").and_then(Value::as_str);
        return Err(text.unwrap_or("mcp tool returned error").to_owned());
    }
    let result = message
        .get("result")
        .ok_or_else(|| "mcp response missing result".to_owned())?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(tool_error_text(result));
    }
    Ok(result.clone())
}

async fn call_tool_stdio(
    pool: &PgPool,
    conn: &McpConnectionRow,
    tool_name: &str,
    input: &serde_json::Map<String, Value>,
    resolved_env: &HashMap<String, String>,
    timeout_ms: u64,
    stderr_tail: &mut String,
) -> Result<Value, (String, String)> {
    let command = conn.command.as_deref().unwrap_or("").to_owned();
    if command.is_empty() {
        return Err((
            "mcp_sandbox_command_rejected".to_owned(),
            "mcp stdio connection has no command".to_owned(),
        ));
    }
    let allowlist_csv = load_mcp_org_string(pool, &conn.org_id, "mcp.clientCommandAllowlist").await;
    let allowed = mcp_allowed_commands_set(&allowlist_csv);
    if !allowed.get(&command).copied().unwrap_or(false) {
        return Err((
            "mcp_sandbox_command_rejected".to_owned(),
            "command not in the stdio allowlist".to_owned(),
        ));
    }
    let args: Vec<String> = conn
        .args
        .as_ref()
        .and_then(|j| serde_json::from_value::<Vec<String>>(j.0.clone()).ok())
        .unwrap_or_default();
    let lifetime_ms = match load_mcp_org_number(pool, &conn.org_id, "mcp.stdioMaxLifetimeMs").await
    {
        0 => DEFAULT_STDIO_LIFETIME_MS.min(timeout_ms),
        v => v.min(timeout_ms),
    };
    let tool = tool_name.to_owned();
    let input_val = Value::Object(input.clone());
    let stderr_cap = load_stderr_cap(pool, &conn.org_id).await;
    let env_clone = resolved_env.clone();

    let call = tokio::task::spawn_blocking(move || {
        let limits = (lifetime_ms, stderr_cap);
        call_tool_stdio_blocking(&command, &args, &env_clone, &tool, &input_val, limits)
    })
    .await;
    let (result, stderr) = call.map_err(|e| (String::new(), format!("stdio task failed: {e}")))?;
    *stderr_tail = stderr;
    result
}

fn call_tool_stdio_blocking(
    command: &str,
    args: &[String],
    resolved_env: &HashMap<String, String>,
    tool_name: &str,
    input: &Value,
    (lifetime_ms, stderr_cap): (u64, usize),
) -> (Result<Value, (String, String)>, String) {
    let unstarted = |error: String| (Err((String::new(), error)), String::new());
    let temp_dir = std::env::temp_dir().join(format!("janusly-mcp-call-{}", Uuid::new_v4()));
    if let Err(e) = std::fs::create_dir_all(&temp_dir) {
        return unstarted(format!("tempdir failed: {e}"));
    }

    let mut cmd = Command::new(command);
    cmd.args(args)
        .current_dir(&temp_dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in resolved_env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return unstarted(format!("failed to spawn stdio server: {e}"));
        }
    };

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));
    let stderr = StderrCapture::start(stderr, stderr_cap, Arc::clone(&child_slot));
    let done = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let done_clone = done.clone();
    let timed_out_clone = timed_out.clone();
    let child_watchdog = Arc::clone(&child_slot);
    let watchdog = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_millis(lifetime_ms);
        while std::time::Instant::now() < deadline {
            if done_clone.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !done_clone.load(Ordering::SeqCst) {
            timed_out_clone.store(true, Ordering::SeqCst);
            if let Ok(mut guard) = child_watchdog.lock()
                && let Some(ref mut proc) = *guard
            {
                let _ = proc.kill();
            }
        }
    });

    let result = (|| -> Result<Value, String> {
        let mut stdin = stdin.ok_or_else(|| "stdio stdin unavailable".to_owned())?;
        let stdout = stdout.ok_or_else(|| "stdio stdout unavailable".to_owned())?;
        let mut reader = BufReader::new(stdout);

        let init_line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "janusly", "version": "1.0" },
            }
        }))
        .unwrap_or_default();
        writeln!(stdin, "{init_line}").map_err(|e| format!("stdio write failed: {e}"))?;
        stdin
            .flush()
            .map_err(|e| format!("stdio flush failed: {e}"))?;
        let _ = read_jsonrpc_response_sync(&mut reader, 1)?;

        let call_line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": input },
        }))
        .unwrap_or_default();
        writeln!(stdin, "{call_line}").map_err(|e| format!("stdio write failed: {e}"))?;
        stdin
            .flush()
            .map_err(|e| format!("stdio flush failed: {e}"))?;
        let resp = read_jsonrpc_response_sync(&mut reader, 2)?;
        if let Some(err_obj) = resp.get("error") {
            return Err(err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("mcp tool error")
                .to_owned());
        }
        let result = resp
            .get("result")
            .cloned()
            .ok_or_else(|| "mcp response missing result".to_owned())?;
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(tool_error_text(&result));
        }
        Ok(result)
    })();

    done.store(true, Ordering::SeqCst);
    if let Ok(mut guard) = child_slot.lock()
        && let Some(mut proc) = guard.take()
    {
        let _ = proc.kill();
        let _ = proc.wait();
    }
    let _ = watchdog.join();
    let _ = std::fs::remove_dir_all(&temp_dir);

    let stderr = stderr.finish();
    let result = if stderr.exceeded {
        Err((STDERR_EXCEEDED.to_owned(), stderr_problem(stderr_cap)))
    } else {
        result.map_err(|e| {
            if timed_out.load(Ordering::SeqCst) {
                ("mcp_sandbox_lifetime_exceeded".to_owned(), e)
            } else {
                (String::new(), e)
            }
        })
    };
    (result, stderr.text())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn mcp_http_headers_allowlist_only_auth_env_keys() {
        let mut env = HashMap::new();
        env.insert("MCP_TOKEN".to_owned(), "secret-tok".to_owned());
        env.insert(
            "DATABASE_URL".to_owned(),
            "postgres://should-not-leak".to_owned(),
        );
        env.insert("X-Custom-Leak".to_owned(), "nope".to_owned());
        let headers = build_mcp_http_headers(&env);
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer secret-tok")
        );
        assert!(
            !headers
                .iter()
                .any(|(k, _)| k == "DATABASE_URL" || k == "X-Custom-Leak")
        );
    }

    #[test]
    fn stdio_reader_rejects_oversized_line() {
        let big = format!("{}\n", "a".repeat(MAX_STDIO_LINE_BYTES + 16));
        let mut cursor = Cursor::new(big.into_bytes());
        let err = read_jsonrpc_response_sync(&mut cursor, 1).unwrap_err();
        assert!(err.contains("size limit"), "unexpected error: {err}");
    }
}
