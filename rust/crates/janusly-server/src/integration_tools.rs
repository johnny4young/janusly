use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::Utc;
use hmac::{Hmac, Mac};
use http::Method;
use janusly_core::dag_exec::TextLimit;
use janusly_core::orgconfig::{
    TOOL_APPROVAL_POLICY_KEY, get_definition, parse_tool_approval_policy, resolve_one,
};
use janusly_core::tool_validation::{InputValidationOptions, validate_tool_input};
use janusly_db::ai_ops::{NewUsageEvent, insert_usage_event};
use janusly_db::org_admin as db_org;
use janusly_db::trigger_ingest as db_ti;
use janusly_db::workflow_meta as db_meta;
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;

use crate::AppState;
use crate::exec_scope::ExecScope;
use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::ratelimit::{LimitError, RateLimitOptions};
use crate::routes::credentials::resolve_credential_secret_ref;

type HmacSha256 = Hmac<Sha256>;

const WEBHOOK_SIGNATURE_HEADER: &str = "x-janusly-signature";
const USAGE_RECORD_TIMEOUT: Duration = Duration::from_secs(5);

fn local_integration_simulator_enabled() -> bool {
    std::env::var("JANUSLY_LOCAL_STACK").as_deref() == Ok("true")
        && std::env::var("JANUSLY_LOCAL_INTEGRATION_SIMULATOR").as_deref() == Ok("true")
}

fn github_api_base() -> String {
    if local_integration_simulator_enabled()
        && let Ok(base) = std::env::var("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL")
    {
        let trimmed = base.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return format!("{trimmed}/github");
        }
    }
    "https://api.github.com".to_owned()
}

fn is_slack_hook_url(raw: &str) -> bool {
    let Ok(candidate) = Url::parse(raw) else {
        return false;
    };
    if !candidate.username().is_empty() || candidate.password().is_some() {
        return false;
    }
    if candidate.scheme() == "https"
        && candidate
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("hooks.slack.com"))
    {
        return true;
    }
    if !local_integration_simulator_enabled() {
        return false;
    }
    let base_raw = std::env::var("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL").unwrap_or_default();
    let Ok(base) = Url::parse(base_raw.trim()) else {
        return false;
    };
    if base.scheme().is_empty()
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return false;
    }
    let prefix = format!("{}/slack/", base.path().trim_end_matches('/'));
    candidate.scheme() == base.scheme()
        && candidate.host_str() == base.host_str()
        && candidate.port_or_known_default() == base.port_or_known_default()
        && candidate.path().starts_with(&prefix)
}

pub fn sign_webhook_payload(secret: &str, body: &str, unix_seconds: i64) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC key");
    mac.update(format!("{unix_seconds}.{body}").as_bytes());
    format!(
        "t={unix_seconds},v1={}",
        hex::encode(mac.finalize().into_bytes())
    )
}

fn short_body(body: &str, scope: &ExecScope) -> String {
    let (mut text, cut) = scope.redact_then_cut(body, false, str::to_owned, TextLimit::Bytes(200));
    if cut {
        text.push('…');
    }
    text
}

async fn load_tool_approval_policy(
    pool: &PgPool,
    org_id: &str,
) -> Result<HashSet<String>, &'static str> {
    let raw = db_org::get_org_config_value(pool, org_id, TOOL_APPROVAL_POLICY_KEY)
        .await
        .map_err(|_| "db_error")?;
    let Some(raw) = raw else {
        return Ok(HashSet::new());
    };
    let text: String = serde_json::from_str(raw.0.get()).map_err(|_| "bad_policy")?;
    parse_tool_approval_policy(&text).map_err(|_| "bad_policy")
}

pub(crate) async fn resolve_family_rate_limit(
    pool: &PgPool,
    org_id: &str,
    family: &str,
    fallback: i32,
) -> i32 {
    let key = format!("{family}.rateLimitPerMin");
    if let Some(def) = get_definition(&key) {
        let rows = db_meta::list_org_config_rows(pool, org_id)
            .await
            .unwrap_or_default();
        let mut tenant = HashMap::with_capacity(rows.len());
        for row in rows {
            tenant.insert(row.key, row.value_json.0);
        }
        let lookup_env = |k: &str| std::env::var(k).ok();
        if let Some(n) = resolve_one(def, &tenant, &lookup_env).0.as_i64()
            && n >= 1
        {
            return n as i32;
        }
    }
    let env_name = format!("JANUSLY_{}_RATE_LIMIT_PER_MIN", family.to_ascii_uppercase());
    std::env::var(&env_name)
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(fallback)
}

/// Counts one call against `bucket`, one minute wide, with the family's limit.
pub(crate) async fn enforce_family_limit(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    bucket: &str,
    family: &str,
    fallback: i32,
) -> Result<(), LimitError> {
    let Some(limiter) = state.and_then(|s| s.limiter.as_ref()) else {
        return Ok(());
    };
    let options = RateLimitOptions {
        name: bucket,
        max: resolve_family_rate_limit(pool, org_id, family, fallback).await,
        window: Duration::from_secs(60),
    };
    limiter.enforce(org_id, options).await
}

#[allow(clippy::too_many_arguments)]
async fn gate_integration_credential(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    tool: &str,
    credential_kind: &str,
    credential_name: &str,
    rate_limit_per_min: i32,
    scope: &ExecScope,
) -> Result<String, String> {
    let cred = match db_ti::get_webhook_credential_by_name_and_kind(
        pool,
        org_id,
        credential_kind,
        credential_name,
    )
    .await
    {
        Ok(Some(row)) => row,
        _ => return Err(format!("credential not found: {credential_name}")),
    };
    if let Some(problem) =
        scope.credential_problem(credential_name, &cred.id, cred.updated_at, cred.expires_at)
    {
        return Err(problem);
    }
    let Some(secret) =
        resolve_credential_secret_ref(pool, state.master_keys.as_ref(), org_id, &cred.secret_ref)
            .await
    else {
        return Err(format!("credential secret missing for {credential_name}"));
    };
    scope.register_secret(&secret);
    if let Some(limiter) = state.limiter.as_ref() {
        let bucket = format!("tool.{tool}.{credential_name}");
        if let Err(err) = limiter
            .enforce(
                org_id,
                RateLimitOptions {
                    name: &bucket,
                    max: rate_limit_per_min,
                    window: Duration::from_secs(60),
                },
            )
            .await
        {
            return Err(err.to_string());
        }
    }
    Ok(secret)
}

#[allow(clippy::too_many_arguments)]
async fn record_tool_usage(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    tool: &str,
    credential_name: &str,
    ok: bool,
    status_code: u16,
    err_msg: &str,
    latency_ms: i64,
) {
    let mut meta = Map::new();
    meta.insert("credentialName".to_owned(), json!(credential_name));
    meta.insert("ok".to_owned(), json!(ok));
    meta.insert("latencyMs".to_owned(), json!(latency_ms));
    meta.insert("nodeId".to_owned(), json!(node_id));
    if status_code > 0 {
        meta.insert("statusCode".to_owned(), json!(status_code));
    }
    if !err_msg.is_empty() {
        meta.insert("error".to_owned(), json!(err_msg));
    }
    let metric = format!("tool.{tool}");
    let id = Uuid::new_v4().to_string();
    let run_opt = (!run_id.is_empty()).then_some(run_id);
    let _ = tokio::time::timeout(
        USAGE_RECORD_TIMEOUT,
        insert_usage_event(
            pool,
            NewUsageEvent {
                id: &id,
                org_id,
                user_id: None,
                run_id: run_opt,
                metric: &metric,
                quantity: 1,
                metadata: &Value::Object(meta),
            },
        ),
    )
    .await;
}

fn envelope_error(message: &str, latency_ms: i64) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("ok".to_owned(), json!(false));
    m.insert("error".to_owned(), json!(message));
    m.insert("latencyMs".to_owned(), json!(latency_ms));
    m
}

fn envelope_pre_dispatch_error(message: &str, latency_ms: i64) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("ok".to_owned(), json!(false));
    m.insert("dispatched".to_owned(), json!(false));
    m.insert("error".to_owned(), json!(message));
    m.insert("latencyMs".to_owned(), json!(latency_ms));
    m
}

/// Refuses a listed tool for callers that cannot pause for a person.
pub(crate) async fn approval_refusal(
    pool: &PgPool,
    org_id: &str,
    name: &str,
) -> Option<Map<String, Value>> {
    let policy = match load_tool_approval_policy(pool, org_id).await {
        Ok(p) => p,
        Err(_) => {
            let mut m = Map::new();
            m.insert("ok".to_owned(), json!(false));
            m.insert("code".to_owned(), json!("TOOL_APPROVAL_POLICY_UNAVAILABLE"));
            m.insert("retryable".to_owned(), json!(true));
            m.insert(
                "error".to_owned(),
                json!("The tool approval policy could not be read; try again"),
            );
            return Some(m);
        }
    };
    if policy.contains(name) {
        let mut m = Map::new();
        m.insert("ok".to_owned(), json!(false));
        m.insert("code".to_owned(), json!("TOOL_APPROVAL_REQUIRED"));
        m.insert(
            "error".to_owned(),
            json!(format!(
                "{name} needs a person's approval and cannot be sent from here"
            )),
        );
        return Some(m);
    }
    None
}

/// Executes an API-level integration tool through the fail-closed approval
/// policy check, credential/rate-limit gate, guarded outbound HTTP transport
/// (no redirects), and best-effort usage recording. `gated_by_engine` says the
/// workflow engine already applied the tool approval policy to this call.
#[allow(clippy::too_many_arguments)]
pub async fn execute_integration_tool(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    name: &str,
    input: &Map<String, Value>,
    gated_by_engine: bool,
    scope: &ExecScope,
) -> Map<String, Value> {
    if !gated_by_engine && let Some(refusal) = approval_refusal(pool, org_id, name).await {
        return refusal;
    }

    let start = Instant::now();
    let latency = || start.elapsed().as_millis() as i64;
    if let Err(err_msg) = validate_tool_input(
        name,
        input,
        InputValidationOptions {
            require_all: true,
            allow_whole_templates: false,
        },
    ) {
        let cred = input
            .get("credential")
            .and_then(Value::as_str)
            .filter(|s| *s == s.trim() && s.chars().count() <= 200)
            .unwrap_or("");
        let ms = latency();
        record_tool_usage(
            pool, org_id, run_id, node_id, name, cred, false, 0, &err_msg, ms,
        )
        .await;
        return envelope_pre_dispatch_error(&err_msg, ms);
    }

    match name {
        "slack.post" => {
            execute_slack_post(state, pool, org_id, run_id, node_id, input, start, scope).await
        }
        "github.create_issue" => {
            execute_github_create_issue(state, pool, org_id, run_id, node_id, input, start, scope)
                .await
        }
        "webhook.send" => {
            execute_webhook_send(state, pool, org_id, run_id, node_id, input, start, scope).await
        }
        _ => envelope_pre_dispatch_error(&format!("Unknown integration tool: {name}"), latency()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_slack_post(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    input: &Map<String, Value>,
    start: Instant,
    scope: &ExecScope,
) -> Map<String, Value> {
    let latency = || start.elapsed().as_millis() as i64;
    let credential = input
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("");
    let text = input.get("text").and_then(Value::as_str).unwrap_or("");
    let blocks = input.get("blocks").and_then(Value::as_array);
    if credential.trim().is_empty()
        || (text.trim().is_empty() && blocks.is_none_or(|b| b.is_empty()))
    {
        return envelope_pre_dispatch_error(
            "slack.post requires `text` or non-empty `blocks`.",
            latency(),
        );
    }
    let rate_limit = resolve_family_rate_limit(pool, org_id, "slack", 60).await;
    let hook_url = match gate_integration_credential(
        state,
        pool,
        org_id,
        "slack.post",
        "slack_webhook",
        credential,
        rate_limit,
        scope,
    )
    .await
    {
        Ok(u) => u,
        Err(msg) => {
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "slack.post",
                credential,
                false,
                0,
                &msg,
                ms,
            )
            .await;
            return envelope_pre_dispatch_error(&msg, ms);
        }
    };
    if !is_slack_hook_url(&hook_url) {
        let msg = "slack webhook URL must point at hooks.slack.com or the enabled local simulator";
        let ms = latency();
        record_tool_usage(
            pool,
            org_id,
            run_id,
            node_id,
            "slack.post",
            credential,
            false,
            0,
            msg,
            ms,
        )
        .await;
        return envelope_pre_dispatch_error(msg, ms);
    }
    let mut payload = Map::new();
    if !text.trim().is_empty() {
        payload.insert("text".to_owned(), json!(text));
    }
    if let Some(b) = blocks {
        payload.insert("blocks".to_owned(), Value::Array(b.clone()));
    }
    let Ok(serialized) = serde_json::to_vec(&payload) else {
        let ms = latency();
        record_tool_usage(
            pool,
            org_id,
            run_id,
            node_id,
            "slack.post",
            credential,
            false,
            0,
            "payload serialization failed",
            ms,
        )
        .await;
        return envelope_pre_dispatch_error("payload serialization failed", ms);
    };

    scope.begin_write().await;
    match fetch_http_target(
        &hook_url,
        FetchOptions {
            method: Method::POST,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: Some(serialized),
            disable_redirects: true,
            ..Default::default()
        },
    )
    .await
    {
        Err(_) => {
            let msg = "network error calling slack webhook";
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "slack.post",
                credential,
                false,
                0,
                msg,
                ms,
            )
            .await;
            envelope_error(msg, ms)
        }
        Ok(res) if res.status_code < 200 || res.status_code >= 300 => {
            let msg = format!(
                "slack responded {}: {}",
                res.status_code,
                short_body(&res.body, scope)
            );
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "slack.post",
                credential,
                false,
                res.status_code,
                &msg,
                ms,
            )
            .await;
            let mut m = Map::new();
            m.insert("ok".to_owned(), json!(false));
            m.insert("statusCode".to_owned(), json!(res.status_code));
            m.insert("error".to_owned(), json!(msg));
            m.insert("latencyMs".to_owned(), json!(ms));
            m
        }
        Ok(res) => {
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "slack.post",
                credential,
                true,
                res.status_code,
                "",
                ms,
            )
            .await;
            let mut m = Map::new();
            m.insert("ok".to_owned(), json!(true));
            m.insert("statusCode".to_owned(), json!(res.status_code));
            m.insert("latencyMs".to_owned(), json!(ms));
            m
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_github_create_issue(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    input: &Map<String, Value>,
    start: Instant,
    scope: &ExecScope,
) -> Map<String, Value> {
    let latency = || start.elapsed().as_millis() as i64;
    let credential = input
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("");
    let owner = input.get("owner").and_then(Value::as_str).unwrap_or("");
    let repo = input.get("repo").and_then(Value::as_str).unwrap_or("");
    let title = input.get("title").and_then(Value::as_str).unwrap_or("");
    if credential.trim().is_empty()
        || owner.trim().is_empty()
        || repo.trim().is_empty()
        || title.trim().is_empty()
    {
        return envelope_pre_dispatch_error(
            "github.create_issue requires valid credential, owner, repo, title, body, labels, and assignees",
            latency(),
        );
    }
    let rate_limit = resolve_family_rate_limit(pool, org_id, "github", 60).await;
    let secret = match gate_integration_credential(
        state,
        pool,
        org_id,
        "github.create_issue",
        "github_token",
        credential,
        rate_limit,
        scope,
    )
    .await
    {
        Ok(s) => s,
        Err(msg) => {
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "github.create_issue",
                credential,
                false,
                0,
                &msg,
                ms,
            )
            .await;
            return envelope_pre_dispatch_error(&msg, ms);
        }
    };

    let mut payload = Map::new();
    payload.insert("title".to_owned(), json!(title));
    if let Some(body) = input.get("body").and_then(Value::as_str)
        && !body.is_empty()
    {
        payload.insert("body".to_owned(), json!(body));
    }
    if let Some(labels) = input.get("labels") {
        payload.insert("labels".to_owned(), labels.clone());
    }
    if let Some(assignees) = input.get("assignees") {
        payload.insert("assignees".to_owned(), assignees.clone());
    }
    let Ok(serialized) = serde_json::to_vec(&payload) else {
        let ms = latency();
        record_tool_usage(
            pool,
            org_id,
            run_id,
            node_id,
            "github.create_issue",
            credential,
            false,
            0,
            "payload serialization failed",
            ms,
        )
        .await;
        return envelope_pre_dispatch_error("payload serialization failed", ms);
    };

    let esc_owner: String = url::form_urlencoded::byte_serialize(owner.as_bytes()).collect();
    let esc_repo: String = url::form_urlencoded::byte_serialize(repo.as_bytes()).collect();
    let target_url = format!("{}/repos/{esc_owner}/{esc_repo}/issues", github_api_base());
    let headers = vec![
        (
            "accept".to_owned(),
            "application/vnd.github+json".to_owned(),
        ),
        ("authorization".to_owned(), format!("Bearer {secret}")),
        ("user-agent".to_owned(), "janusly".to_owned()),
        ("x-github-api-version".to_owned(), "2022-11-28".to_owned()),
        ("content-type".to_owned(), "application/json".to_owned()),
    ];

    scope.begin_write().await;
    match fetch_http_target(
        &target_url,
        FetchOptions {
            method: Method::POST,
            headers,
            body: Some(serialized),
            disable_redirects: true,
            ..Default::default()
        },
    )
    .await
    {
        Err(err) => {
            let msg = err.to_string();
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "github.create_issue",
                credential,
                false,
                0,
                &msg,
                ms,
            )
            .await;
            envelope_error(&msg, ms)
        }
        Ok(res) => {
            let parsed = serde_json::from_str::<Value>(&res.body).ok();
            let ms = latency();
            if res.status_code == 201 {
                let mut m = Map::new();
                m.insert("ok".to_owned(), json!(true));
                m.insert("statusCode".to_owned(), json!(res.status_code));
                m.insert("latencyMs".to_owned(), json!(ms));
                if let Some(num) = parsed
                    .as_ref()
                    .and_then(|v| v.get("number"))
                    .and_then(Value::as_f64)
                {
                    m.insert("issueNumber".to_owned(), json!(num));
                }
                if let Some(html_url) = parsed
                    .as_ref()
                    .and_then(|v| v.get("html_url"))
                    .and_then(Value::as_str)
                {
                    m.insert("url".to_owned(), json!(html_url));
                }
                record_tool_usage(
                    pool,
                    org_id,
                    run_id,
                    node_id,
                    "github.create_issue",
                    credential,
                    true,
                    res.status_code,
                    "",
                    ms,
                )
                .await;
                return m;
            }
            let message = parsed
                .as_ref()
                .and_then(|v| v.get("message"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("github responded {}", res.status_code));
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "github.create_issue",
                credential,
                false,
                res.status_code,
                &message,
                ms,
            )
            .await;
            let mut m = Map::new();
            m.insert("ok".to_owned(), json!(false));
            m.insert("statusCode".to_owned(), json!(res.status_code));
            m.insert("error".to_owned(), json!(message));
            m.insert("latencyMs".to_owned(), json!(ms));
            m
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_webhook_send(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    input: &Map<String, Value>,
    start: Instant,
    scope: &ExecScope,
) -> Map<String, Value> {
    let latency = || start.elapsed().as_millis() as i64;
    let credential = input
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_url = input.get("url").and_then(Value::as_str).unwrap_or("");
    let Some(payload) = input.get("payload").and_then(Value::as_object) else {
        return envelope_pre_dispatch_error(
            "webhook.send requires credential, url, and payload",
            latency(),
        );
    };
    if credential.is_empty() || raw_url.is_empty() {
        return envelope_pre_dispatch_error(
            "webhook.send requires credential, url, and payload",
            latency(),
        );
    }

    let rate_limit = resolve_family_rate_limit(pool, org_id, "webhook", 120).await;
    let secret = match gate_integration_credential(
        state,
        pool,
        org_id,
        "webhook.send",
        "webhook_secret",
        credential,
        rate_limit,
        scope,
    )
    .await
    {
        Ok(s) => s,
        Err(msg) => {
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "webhook.send",
                credential,
                false,
                0,
                &msg,
                ms,
            )
            .await;
            return envelope_pre_dispatch_error(&msg, ms);
        }
    };

    let Ok(serialized) = serde_json::to_vec(payload) else {
        let ms = latency();
        record_tool_usage(
            pool,
            org_id,
            run_id,
            node_id,
            "webhook.send",
            credential,
            false,
            0,
            "payload serialization failed",
            ms,
        )
        .await;
        return envelope_pre_dispatch_error("payload serialization failed", ms);
    };
    let sig_header = input
        .get("signatureHeader")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| WEBHOOK_SIGNATURE_HEADER.to_owned());
    let body_str = String::from_utf8_lossy(&serialized);
    let signature = sign_webhook_payload(&secret, &body_str, Utc::now().timestamp());

    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    if let Some(extra) = input.get("headers").and_then(Value::as_object) {
        for (k, v) in extra {
            let lower = k.to_ascii_lowercase();
            if lower == "content-type" || lower == "authorization" || lower == sig_header {
                continue;
            }
            if let Some(val) = v.as_str() {
                headers.push((lower, val.to_owned()));
            }
        }
    }
    headers.push((sig_header, signature));

    scope.begin_write().await;
    match fetch_http_target(
        raw_url,
        FetchOptions {
            method: Method::POST,
            headers,
            body: Some(serialized),
            disable_redirects: true,
            ..Default::default()
        },
    )
    .await
    {
        Err(err) => {
            let msg = err.to_string();
            let ms = latency();
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "webhook.send",
                credential,
                false,
                0,
                &msg,
                ms,
            )
            .await;
            envelope_error(&msg, ms)
        }
        Ok(res) => {
            let ms = latency();
            let ok = (200..300).contains(&res.status_code);
            if !ok {
                let msg = format!(
                    "webhook responded {}: {}",
                    res.status_code,
                    short_body(&res.body, scope)
                );
                record_tool_usage(
                    pool,
                    org_id,
                    run_id,
                    node_id,
                    "webhook.send",
                    credential,
                    false,
                    res.status_code,
                    &msg,
                    ms,
                )
                .await;
                let mut m = Map::new();
                m.insert("ok".to_owned(), json!(false));
                m.insert("statusCode".to_owned(), json!(res.status_code));
                m.insert("error".to_owned(), json!(msg));
                m.insert("latencyMs".to_owned(), json!(ms));
                return m;
            }
            record_tool_usage(
                pool,
                org_id,
                run_id,
                node_id,
                "webhook.send",
                credential,
                true,
                res.status_code,
                "",
                ms,
            )
            .await;
            let mut m = Map::new();
            m.insert("ok".to_owned(), json!(true));
            m.insert("statusCode".to_owned(), json!(res.status_code));
            m.insert("latencyMs".to_owned(), json!(ms));
            m
        }
    }
}
