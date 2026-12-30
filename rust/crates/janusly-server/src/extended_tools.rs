//! Extended integration, document, spreadsheet, PagerDuty, GitHub, customer Postgres,
//! and org-scoped vector memory tools for workflow `tool` and `agent` nodes.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use http::Method;
use janusly_core::alerts_core::{
    PDF_EXPANDED_TEMPLATE_MAX, PDF_TEMPLATE_MAX, evaluate_pagerduty_policy, is_safe_db_identifier,
    redact_db_error, render_html_pdf, render_markdown_pdf, substitute_pdf_variables_bounded,
    validate_customer_sql, validate_pdf_filename, verify_pagerduty_outcome,
};
use janusly_core::orgconfig::{get_definition, resolve_one};
use janusly_core::ssrf::{is_private_hostname, is_private_ip, normalize_hostname};
use janusly_db::ai_ops::{NewUsageEvent, insert_usage_event};
use janusly_db::engine_extras as db_ex;
use janusly_db::trigger_ingest as db_ti;
use janusly_db::workflow_meta as db_meta;
use serde_json::{Map, Value, json};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Column, PgPool, Row, ValueRef};
use uuid::Uuid;

use crate::AppState;
use crate::ai_runtime::{
    MemoryCommitInput, MemoryRecallInput, memory_commit, memory_enabled, memory_recall,
};
use crate::exec_scope::ExecScope;
use crate::objectstore;
use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::routes::credentials::resolve_credential_secret_ref;

const SHEET_MAX_BYTES: usize = 8 << 20;
const SHEET_MAX_ROWS_PER_CALL: usize = 1000;
const DB_MAX_ROWS_DEFAULT: i64 = 100;
const DB_MAX_ROWS_LIMIT: i64 = 1000;

/// Static write-side metadata for every built-in and integration tool.
pub fn is_write_side_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "slack.post"
            | "github.create_issue"
            | "github.create_comment"
            | "github.add_labels"
            | "webhook.send"
            | "email.send"
            | "pdf.generate"
            | "sheet.append"
            | "pagerduty.incident.acknowledge"
            | "pagerduty.incident.snooze"
            | "db.query.write"
            | "vector.upsert"
    )
}

/// A safe-method allowlist: extension and unknown methods can change external state.
pub fn http_method_write_side(method: &str) -> bool {
    !matches!(
        method.trim().to_ascii_uppercase().as_str(),
        "" | "GET" | "HEAD" | "OPTIONS"
    )
}

/// Classifies one call: `http.request` by its method, any other tool by name.
pub fn tool_call_write_side(tool_name: &str, input: &Map<String, Value>) -> bool {
    if tool_name == "http.request" {
        return http_method_write_side(input.get("method").and_then(Value::as_str).unwrap_or(""));
    }
    is_write_side_tool(tool_name)
}

pub fn is_extended_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "email.send"
            | "pdf.generate"
            | "sheet.append"
            | "github.list_pull_requests"
            | "github.get_pull_request"
            | "github.list_issues"
            | "github.list_commits"
            | "github.create_comment"
            | "github.add_labels"
            | "pagerduty.incident.get"
            | "pagerduty.incident.acknowledge"
            | "pagerduty.incident.snooze"
            | "pagerduty.policy.evaluate"
            | "pagerduty.outcome.verify"
            | "db.schema.describe"
            | "db.query.read"
            | "db.query.write"
            | "vector.search"
            | "vector.upsert"
    )
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_extended_tool(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    tool_name: &str,
    input: &Map<String, Value>,
    dry_run: bool,
    scope: &ExecScope,
) -> Value {
    if dry_run && is_write_side_tool(tool_name) {
        return json!({
            "ok": true,
            "skipped": true,
            "dryRun": true,
            "tool": tool_name,
        });
    }

    match tool_name {
        "email.send" => {
            execute_email_send(state, pool, org_id, run_id, node_id, input, scope).await
        }
        "pdf.generate" => execute_pdf_generate(org_id, run_id, node_id, input).await,
        "sheet.append" => execute_sheet_append(pool, org_id, input).await,
        "github.list_pull_requests"
        | "github.get_pull_request"
        | "github.list_issues"
        | "github.list_commits"
        | "github.create_comment"
        | "github.add_labels" => {
            execute_github_extended(
                state, pool, org_id, run_id, node_id, tool_name, input, scope,
            )
            .await
        }
        "pagerduty.policy.evaluate" => match evaluate_pagerduty_policy(input) {
            Ok(val) => json!({ "ok": true, "result": val }),
            Err(err) => json!({ "ok": false, "error": err }),
        },
        "pagerduty.outcome.verify" => match verify_pagerduty_outcome(input) {
            Ok(val) => json!({ "ok": true, "result": val }),
            Err(err) => json!({ "ok": false, "error": err }),
        },
        "pagerduty.incident.get"
        | "pagerduty.incident.acknowledge"
        | "pagerduty.incident.snooze" => {
            execute_pagerduty_api(
                state, pool, org_id, run_id, node_id, tool_name, input, scope,
            )
            .await
        }
        "db.schema.describe" => execute_db_schema_describe(state, pool, org_id, input, scope).await,
        "db.query.read" => execute_db_query(state, pool, org_id, input, false, scope).await,
        "db.query.write" => execute_db_query(state, pool, org_id, input, true, scope).await,
        "vector.search" => execute_vector_search(pool, org_id, run_id, input).await,
        "vector.upsert" => execute_vector_upsert(pool, org_id, run_id, input).await,
        _ => json!({ "ok": false, "error": format!("Unsupported tool: {tool_name}") }),
    }
}

/* ------------------------------- Helpers ---------------------------------- */

pub(crate) async fn load_org_config_string(pool: &PgPool, org_id: &str, key: &str) -> String {
    let rows = db_meta::list_org_config_rows(pool, org_id)
        .await
        .unwrap_or_default();
    let mut tenant = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    get_definition(key)
        .map(|def| resolve_one(def, &tenant, &lookup_env).0)
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

async fn resolve_named_credential(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    name: &str,
    kinds: &[&str],
    scope: &ExecScope,
) -> Result<String, String> {
    let master_keys = state.and_then(|s| s.master_keys.as_ref());
    for kind in kinds {
        if let Ok(Some(row)) =
            db_ti::get_webhook_credential_by_name_and_kind(pool, org_id, kind, name).await
        {
            if row.expires_at.is_some_and(|exp| exp <= Utc::now()) {
                return Err(format!("Credential '{name}' has expired"));
            }
            let secret = resolve_credential_secret_ref(pool, master_keys, org_id, &row.secret_ref)
                .await
                .ok_or_else(|| format!("Credential secret unavailable for '{name}'"))?;
            scope.register_secret(&secret);
            return Ok(secret);
        }
    }
    Err(format!("Credential '{name}' not found"))
}

fn is_safe_url_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 300
        && segment != "."
        && segment != ".."
        && !segment.contains("..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn local_simulator_base() -> Option<String> {
    if std::env::var("JANUSLY_LOCAL_STACK").as_deref() == Ok("true")
        && std::env::var("JANUSLY_LOCAL_INTEGRATION_SIMULATOR").as_deref() == Ok("true")
    {
        std::env::var("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_tool_usage_best_effort(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    provider: &str,
    tool_name: &str,
    latency_ms: i32,
    ok: bool,
) {
    let id = Uuid::new_v4().to_string();
    let metric = format!("tool.{tool_name}");
    let meta = json!({
        "provider": provider,
        "tool": tool_name,
        "nodeId": node_id,
        "latencyMs": latency_ms,
        "ok": ok,
    });
    let _ = insert_usage_event(
        pool,
        NewUsageEvent {
            id: &id,
            org_id,
            user_id: None,
            run_id: (!run_id.is_empty()).then_some(run_id),
            metric: &metric,
            quantity: 1,
            metadata: &meta,
        },
    )
    .await;
}

/* ------------------------------- email.send ------------------------------- */

async fn execute_email_send(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    input: &Map<String, Value>,
    scope: &ExecScope,
) -> Value {
    let to = input.get("to").and_then(Value::as_str).unwrap_or("").trim();
    let subject = input
        .get("subject")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let text = input.get("text").and_then(Value::as_str).unwrap_or("");
    let html = input.get("html").and_then(Value::as_str).unwrap_or("");
    if to.is_empty() || !to.contains('@') || subject.is_empty() || subject.len() > 998 {
        return json!({
            "ok": false,
            "dispatched": false,
            "provider": "noop",
            "error": "email.send requires valid to and subject (<= 998 chars)"
        });
    }
    if text.trim().is_empty() && html.trim().is_empty() {
        return json!({
            "ok": false,
            "dispatched": false,
            "provider": "noop",
            "error": "email.send requires `text` or `html` (or both)."
        });
    }

    let org_provider = load_org_config_string(pool, org_id, "email.provider").await;
    let org_from = load_org_config_string(pool, org_id, "email.from").await;
    let org_cred = load_org_config_string(pool, org_id, "email.credential").await;
    let cf_account = load_org_config_string(pool, org_id, "email.cloudflareAccountId").await;

    let provider = if !org_provider.trim().is_empty() {
        org_provider.trim().to_ascii_lowercase()
    } else {
        std::env::var("JANUSLY_MAILER_PROVIDER")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };

    let from_in = input
        .get("from")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let from = from_in
        .or((!org_from.trim().is_empty()).then_some(org_from.trim()))
        .unwrap_or(if provider == "resend" {
            "onboarding@resend.dev"
        } else {
            ""
        });

    let cred_name = input
        .get("credential")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or((!org_cred.trim().is_empty()).then_some(org_cred.trim()))
        .unwrap_or("");

    let (url, headers, payload, provider_label) = match provider.as_str() {
        "simulator" => {
            let Some(base) = local_simulator_base() else {
                return json!({
                    "ok": false,
                    "dispatched": false,
                    "provider": "simulator",
                    "error": "Local integration simulator is not enabled"
                });
            };
            let mut body = json!({ "from": from, "to": to, "subject": subject });
            if !text.is_empty() {
                body["text"] = json!(text);
            }
            if !html.is_empty() {
                body["html"] = json!(html);
            }
            (
                format!("{base}/email/send"),
                vec![("Content-Type".to_owned(), "application/json".to_owned())],
                body,
                "simulator",
            )
        }
        "resend" => {
            let token = if !cred_name.is_empty() {
                resolve_named_credential(state, pool, org_id, cred_name, &["resend_api_key"], scope)
                    .await
            } else {
                std::env::var("RESEND_API_KEY")
                    .inspect(|v| scope.register_secret(v))
                    .map_err(|_| "RESEND_API_KEY not configured".to_owned())
            };
            let Ok(token) = token else {
                return json!({
                    "ok": false,
                    "dispatched": false,
                    "provider": "resend",
                    "error": token.unwrap_err()
                });
            };
            let mut body = json!({ "from": from, "to": [to], "subject": subject });
            if !text.is_empty() {
                body["text"] = json!(text);
            }
            if !html.is_empty() {
                body["html"] = json!(html);
            }
            (
                "https://api.resend.com/emails".to_owned(),
                vec![
                    ("Authorization".to_owned(), format!("Bearer {token}")),
                    ("Content-Type".to_owned(), "application/json".to_owned()),
                ],
                body,
                "resend",
            )
        }
        "sendgrid" => {
            if from.is_empty() {
                return json!({
                    "ok": false,
                    "dispatched": false,
                    "provider": "sendgrid",
                    "error": "SendGrid requires an explicit `from` address"
                });
            }
            let token = if !cred_name.is_empty() {
                resolve_named_credential(
                    state,
                    pool,
                    org_id,
                    cred_name,
                    &["sendgrid_api_key"],
                    scope,
                )
                .await
            } else {
                std::env::var("SENDGRID_API_KEY")
                    .inspect(|v| scope.register_secret(v))
                    .map_err(|_| "SENDGRID_API_KEY not configured".to_owned())
            };
            let Ok(token) = token else {
                return json!({
                    "ok": false,
                    "dispatched": false,
                    "provider": "sendgrid",
                    "error": token.unwrap_err()
                });
            };
            let mut content = Vec::new();
            if !text.is_empty() {
                content.push(json!({ "type": "text/plain", "value": text }));
            }
            if !html.is_empty() {
                content.push(json!({ "type": "text/html", "value": html }));
            }
            let body = json!({
                "personalizations": [{ "to": [{ "email": to }] }],
                "from": { "email": from },
                "subject": subject,
                "content": content,
            });
            (
                "https://api.sendgrid.com/v3/mail/send".to_owned(),
                vec![
                    ("Authorization".to_owned(), format!("Bearer {token}")),
                    ("Content-Type".to_owned(), "application/json".to_owned()),
                ],
                body,
                "sendgrid",
            )
        }
        "cloudflare" => {
            if cf_account.len() != 32 || !cf_account.chars().all(|c| c.is_ascii_hexdigit()) {
                return json!({
                    "ok": false,
                    "dispatched": false,
                    "provider": "cloudflare",
                    "error": "Cloudflare Email Service requires a valid 32-character hexadecimal account id (email.cloudflareAccountId)"
                });
            }
            let token = if !cred_name.is_empty() {
                resolve_named_credential(
                    state,
                    pool,
                    org_id,
                    cred_name,
                    &["cloudflare_email_token"],
                    scope,
                )
                .await
            } else {
                std::env::var("JANUSLY_CLOUDFLARE_EMAIL_API_TOKEN")
                    .inspect(|v| scope.register_secret(v))
                    .map_err(|_| "JANUSLY_CLOUDFLARE_EMAIL_API_TOKEN not configured".to_owned())
            };
            let Ok(token) = token else {
                return json!({
                    "ok": false,
                    "dispatched": false,
                    "provider": "cloudflare",
                    "error": token.unwrap_err()
                });
            };
            let mut body = json!({ "from": from, "to": to, "subject": subject });
            if !text.is_empty() {
                body["text"] = json!(text);
            }
            if !html.is_empty() {
                body["html"] = json!(html);
            }
            (
                format!(
                    "https://api.cloudflare.com/client/v4/accounts/{cf_account}/email/sending/send"
                ),
                vec![
                    ("Authorization".to_owned(), format!("Bearer {token}")),
                    ("Content-Type".to_owned(), "application/json".to_owned()),
                ],
                body,
                "cloudflare",
            )
        }
        _ => {
            return json!({
                "ok": false,
                "dispatched": false,
                "provider": "noop",
                "error": "Mailer not configured. Set email.provider (resend|sendgrid|cloudflare) and configure a vault credential (email.credential) or matching API key."
            });
        }
    };

    let started = Instant::now();
    let dispatched = Arc::new(AtomicBool::new(false));
    let body_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let res = fetch_http_target(
        &url,
        FetchOptions {
            method: Method::POST,
            headers,
            body: Some(body_bytes),
            timeout_ms: Some(15_000),
            max_response_bytes: Some(256 * 1024),
            max_redirects: Some(0),
            disable_redirects: true,
            discard_body: false,
            extra_sensitive_headers: vec!["authorization".to_owned()],
            dispatched: Some(dispatched.clone()),
        },
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as i32;

    match res {
        Ok(r) if (200..300).contains(&r.status_code) => {
            let msg_id = serde_json::from_str::<Value>(&r.body)
                .ok()
                .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| format!("{provider_label}-{}", Utc::now().timestamp_millis()));
            record_tool_usage_best_effort(
                pool,
                org_id,
                run_id,
                node_id,
                provider_label,
                "email.send",
                latency_ms,
                true,
            )
            .await;
            json!({
                "ok": true,
                "dispatched": true,
                "provider": provider_label,
                "providerMessageId": msg_id,
                "latencyMs": latency_ms,
            })
        }
        Ok(r) => {
            record_tool_usage_best_effort(
                pool,
                org_id,
                run_id,
                node_id,
                provider_label,
                "email.send",
                latency_ms,
                false,
            )
            .await;
            json!({
                "ok": false,
                "dispatched": true,
                "provider": provider_label,
                "statusCode": r.status_code,
                "error": format!("Email provider returned HTTP {}", r.status_code),
                "latencyMs": latency_ms,
            })
        }
        Err(err) => {
            record_tool_usage_best_effort(
                pool,
                org_id,
                run_id,
                node_id,
                provider_label,
                "email.send",
                latency_ms,
                false,
            )
            .await;
            json!({
                "ok": false,
                "dispatched": dispatched.load(Ordering::Acquire),
                "provider": provider_label,
                "error": err.to_string(),
                "latencyMs": latency_ms,
            })
        }
    }
}

/* ------------------------------ pdf.generate ------------------------------ */

async fn execute_pdf_generate(
    org_id: &str,
    run_id: &str,
    node_id: &str,
    input: &Map<String, Value>,
) -> Value {
    let template = input.get("template").and_then(Value::as_str).unwrap_or("");
    if template.trim().is_empty() || template.len() > PDF_TEMPLATE_MAX {
        return json!({
            "ok": false,
            "error": format!("template must be non-empty and at most {PDF_TEMPLATE_MAX} bytes")
        });
    }
    let format = input
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("markdown");
    if format != "markdown" && format != "html" {
        return json!({ "ok": false, "error": "format must be markdown or html" });
    }
    let filename = input
        .get("filename")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("document.pdf");
    if let Err(err) = validate_pdf_filename(filename) {
        return json!({ "ok": false, "error": err });
    }
    let mut vars = HashMap::new();
    if let Some(obj) = input.get("variables").and_then(Value::as_object) {
        for (k, v) in obj {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            vars.insert(k.clone(), s);
        }
    }
    let Some(expanded) =
        substitute_pdf_variables_bounded(template, &vars, PDF_EXPANDED_TEMPLATE_MAX)
    else {
        return json!({ "ok": false, "error": "expanded template exceeds maximum size" });
    };
    let pdf_bytes = if format == "html" {
        render_html_pdf(&expanded)
    } else {
        render_markdown_pdf(&expanded)
    };
    let final_name = if filename.to_ascii_lowercase().ends_with(".pdf") {
        filename.to_owned()
    } else {
        format!("{filename}.pdf")
    };
    let key = format!(
        "orgs/{org_id}/runs/{}/nodes/{}/{final_name}",
        if run_id.is_empty() { "adhoc" } else { run_id },
        if node_id.is_empty() { "pdf" } else { node_id },
    );
    let put_res = objectstore::put("", &key, &pdf_bytes, "application/pdf").await;
    if !put_res.ok {
        return json!({
            "ok": false,
            "provider": put_res.provider,
            "error": put_res.error,
        });
    }
    json!({
        "ok": true,
        "provider": put_res.provider,
        "key": put_res.key,
        "filename": final_name,
        "sizeBytes": put_res.size_bytes,
        "url": put_res.url,
        "contentType": "application/pdf",
    })
}

/* ------------------------------ sheet.append ------------------------------ */

fn csv_escape_cell(value: &Value) -> String {
    let raw = match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if raw.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw
    }
}

async fn execute_sheet_append(pool: &PgPool, org_id: &str, input: &Map<String, Value>) -> Value {
    let raw_name = input
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if raw_name.is_empty() || raw_name.contains("..") || raw_name.contains(['/', '\\']) {
        return json!({ "ok": false, "error": "sheet.append requires a safe base name" });
    }
    let Some(rows) = input.get("rows").and_then(Value::as_array) else {
        return json!({ "ok": false, "error": "sheet.append requires a non-empty rows array" });
    };
    if rows.is_empty() || rows.len() > SHEET_MAX_ROWS_PER_CALL {
        return json!({
            "ok": false,
            "error": format!("rows must contain 1..{SHEET_MAX_ROWS_PER_CALL} entries")
        });
    }

    let file_name = if raw_name.to_ascii_lowercase().ends_with(".csv") {
        raw_name.to_owned()
    } else {
        format!("{raw_name}.csv")
    };
    let key = format!("orgs/{org_id}/sheets/{file_name}");

    let Ok(mut tx) = pool.begin().await else {
        return json!({ "ok": false, "error": "failed to acquire sheet lock" });
    };
    if db_ex::acquire_sheet_lock_tx(&mut tx, &format!("sheet:{key}"))
        .await
        .is_err()
    {
        return json!({ "ok": false, "error": "failed to acquire sheet lock" });
    }

    let existing = objectstore::get("", &key, SHEET_MAX_BYTES).await;
    if !existing.ok {
        return json!({ "ok": false, "error": existing.error });
    }
    let existing_text = if existing.found {
        String::from_utf8_lossy(&existing.body).into_owned()
    } else {
        String::new()
    };

    let existing_header: Option<Vec<String>> = existing_text
        .lines()
        .next()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            l.split(',')
                .map(|c| c.trim().trim_matches('"').to_owned())
                .collect()
        });

    let explicit_header: Option<Vec<String>> =
        input.get("header").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });

    let header: Option<Vec<String>> = existing_header.clone().or(explicit_header).or_else(|| {
        rows.first().and_then(Value::as_object).map(|obj| {
            let mut keys: Vec<String> = obj.keys().cloned().collect();
            keys.sort();
            keys
        })
    });

    let mut buffer = existing_text;
    if !buffer.is_empty() && !buffer.ends_with('\n') {
        buffer.push('\n');
    }
    if existing_header.is_none()
        && let Some(ref cols) = header
    {
        let line: Vec<String> = cols.iter().map(|c| csv_escape_cell(&json!(c))).collect();
        buffer.push_str(&line.join(","));
        buffer.push('\n');
    }

    for row in rows {
        let cells: Vec<String> = match row {
            Value::Object(map) => {
                let cols = header.as_deref().unwrap_or(&[]);
                cols.iter()
                    .map(|c| csv_escape_cell(map.get(c).unwrap_or(&Value::Null)))
                    .collect()
            }
            Value::Array(arr) => arr.iter().map(csv_escape_cell).collect(),
            _ => return json!({ "ok": false, "error": "each row must be an object or array" }),
        };
        buffer.push_str(&cells.join(","));
        buffer.push('\n');
        if buffer.len() > SHEET_MAX_BYTES {
            return json!({
                "ok": false,
                "error": format!("sheet exceeds {SHEET_MAX_BYTES} byte cap")
            });
        }
    }

    let put_res = objectstore::put("", &key, buffer.as_bytes(), "text/csv").await;
    let _ = tx.commit().await;
    if !put_res.ok {
        return json!({ "ok": false, "provider": put_res.provider, "error": put_res.error });
    }
    json!({
        "ok": true,
        "provider": put_res.provider,
        "key": put_res.key,
        "appendedRows": rows.len(),
        "sizeBytes": put_res.size_bytes,
        "url": put_res.url,
    })
}

/* --------------------------- Extended GitHub Tools ------------------------ */

#[allow(clippy::too_many_arguments)]
async fn execute_github_extended(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    tool_name: &str,
    input: &Map<String, Value>,
    scope: &ExecScope,
) -> Value {
    let cred_name = input
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let owner = input
        .get("owner")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let repo = input
        .get("repo")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if cred_name.is_empty() || owner.is_empty() || repo.is_empty() {
        return json!({
            "ok": false,
            "error": format!("{tool_name} requires credential, owner, and repo")
        });
    }
    if !is_safe_url_path_segment(owner) || !is_safe_url_path_segment(repo) {
        return json!({
            "ok": false,
            "error": format!("{tool_name}: owner and repo must be safe path segments")
        });
    }
    let token =
        match resolve_named_credential(state, pool, org_id, cred_name, &["github_token"], scope)
            .await
        {
            Ok(t) => t,
            Err(err) => return json!({ "ok": false, "error": err }),
        };
    let base = local_simulator_base()
        .map(|b| format!("{b}/github"))
        .unwrap_or_else(|| "https://api.github.com".to_owned());

    let (method, url, body_opt) = match tool_name {
        "github.list_pull_requests" => {
            let state_q = input.get("state").and_then(Value::as_str).unwrap_or("open");
            if !matches!(state_q, "open" | "closed" | "all") {
                return json!({ "ok": false, "error": "github.list_pull_requests state must be open, closed, or all" });
            }
            let per_page = input
                .get("perPage")
                .and_then(Value::as_u64)
                .unwrap_or(30)
                .min(100);
            let page = input
                .get("page")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1);
            (
                Method::GET,
                format!(
                    "{base}/repos/{owner}/{repo}/pulls?state={state_q}&per_page={per_page}&page={page}"
                ),
                None,
            )
        }
        "github.get_pull_request" => {
            let Some(num) = input.get("pullNumber").and_then(Value::as_u64) else {
                return json!({ "ok": false, "error": "github.get_pull_request requires pullNumber" });
            };
            (
                Method::GET,
                format!("{base}/repos/{owner}/{repo}/pulls/{num}"),
                None,
            )
        }
        "github.list_issues" => {
            let state_q = input.get("state").and_then(Value::as_str).unwrap_or("open");
            if !matches!(state_q, "open" | "closed" | "all") {
                return json!({ "ok": false, "error": "github.list_issues state must be open, closed, or all" });
            }
            let per_page = input
                .get("perPage")
                .and_then(Value::as_u64)
                .unwrap_or(30)
                .min(100);
            let page = input
                .get("page")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1);
            (
                Method::GET,
                format!(
                    "{base}/repos/{owner}/{repo}/issues?state={state_q}&per_page={per_page}&page={page}"
                ),
                None,
            )
        }
        "github.list_commits" => {
            let per_page = input
                .get("perPage")
                .and_then(Value::as_u64)
                .unwrap_or(30)
                .min(100);
            let page = input
                .get("page")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1);
            (
                Method::GET,
                format!("{base}/repos/{owner}/{repo}/commits?per_page={per_page}&page={page}"),
                None,
            )
        }
        "github.create_comment" => {
            let Some(num) = input
                .get("issueNumber")
                .or_else(|| input.get("pullNumber"))
                .and_then(Value::as_u64)
            else {
                return json!({ "ok": false, "error": "github.create_comment requires issueNumber" });
            };
            let body_txt = input.get("body").and_then(Value::as_str).unwrap_or("");
            if body_txt.trim().is_empty() {
                return json!({ "ok": false, "error": "github.create_comment requires body" });
            }
            (
                Method::POST,
                format!("{base}/repos/{owner}/{repo}/issues/{num}/comments"),
                Some(serde_json::to_vec(&json!({ "body": body_txt })).unwrap_or_default()),
            )
        }
        "github.add_labels" => {
            let Some(num) = input
                .get("issueNumber")
                .or_else(|| input.get("pullNumber"))
                .and_then(Value::as_u64)
            else {
                return json!({ "ok": false, "error": "github.add_labels requires issueNumber" });
            };
            let Some(labels) = input.get("labels").and_then(Value::as_array) else {
                return json!({ "ok": false, "error": "github.add_labels requires labels array" });
            };
            (
                Method::POST,
                format!("{base}/repos/{owner}/{repo}/issues/{num}/labels"),
                Some(serde_json::to_vec(&json!({ "labels": labels })).unwrap_or_default()),
            )
        }
        _ => {
            return json!({ "ok": false, "error": format!("Unsupported GitHub tool: {tool_name}") });
        }
    };

    let started = Instant::now();
    let res = fetch_http_target(
        &url,
        FetchOptions {
            method,
            headers: vec![
                ("Authorization".to_owned(), format!("Bearer {token}")),
                (
                    "Accept".to_owned(),
                    "application/vnd.github+json".to_owned(),
                ),
                ("User-Agent".to_owned(), "janusly".to_owned()),
                ("Content-Type".to_owned(), "application/json".to_owned()),
            ],
            body: body_opt,
            timeout_ms: Some(15_000),
            max_response_bytes: Some(2 * 1024 * 1024),
            max_redirects: Some(0),
            disable_redirects: true,
            discard_body: false,
            extra_sensitive_headers: vec!["authorization".to_owned()],
            dispatched: None,
        },
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as i32;

    match res {
        Ok(r) if (200..300).contains(&r.status_code) => {
            let data: Value = serde_json::from_str(&r.body).unwrap_or_else(|_| json!(r.body));
            record_tool_usage_best_effort(
                pool, org_id, run_id, node_id, "github", tool_name, latency_ms, true,
            )
            .await;
            json!({ "ok": true, "statusCode": r.status_code, "data": data, "latencyMs": latency_ms })
        }
        Ok(r) => {
            record_tool_usage_best_effort(
                pool, org_id, run_id, node_id, "github", tool_name, latency_ms, false,
            )
            .await;
            json!({
                "ok": false,
                "statusCode": r.status_code,
                "error": format!("GitHub API returned HTTP {}", r.status_code),
                "latencyMs": latency_ms,
            })
        }
        Err(err) => {
            record_tool_usage_best_effort(
                pool, org_id, run_id, node_id, "github", tool_name, latency_ms, false,
            )
            .await;
            json!({ "ok": false, "error": err.to_string(), "latencyMs": latency_ms })
        }
    }
}

/* ----------------------------- PagerDuty API ------------------------------ */

#[allow(clippy::too_many_arguments)]
async fn execute_pagerduty_api(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    tool_name: &str,
    input: &Map<String, Value>,
    scope: &ExecScope,
) -> Value {
    let cred_name = input
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let requester = input
        .get("requesterEmail")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let incident_id = input
        .get("incidentId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if cred_name.is_empty() || requester.is_empty() || incident_id.is_empty() {
        return json!({
            "ok": false,
            "error": format!("{tool_name} requires credential, requesterEmail, and incidentId")
        });
    }
    if !is_safe_url_path_segment(incident_id) {
        return json!({
            "ok": false,
            "error": format!("{tool_name}: incidentId must be a safe path segment")
        });
    }
    let token = match resolve_named_credential(
        state,
        pool,
        org_id,
        cred_name,
        &["pagerduty_api_token"],
        scope,
    )
    .await
    {
        Ok(t) => t,
        Err(err) => return json!({ "ok": false, "error": err }),
    };
    let region = input
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("us")
        .trim()
        .to_ascii_lowercase();
    let base = local_simulator_base()
        .map(|b| format!("{b}/pagerduty"))
        .unwrap_or_else(|| {
            if region == "eu" {
                "https://api.eu.pagerduty.com".to_owned()
            } else {
                "https://api.pagerduty.com".to_owned()
            }
        });

    let (method, url, body_opt) = match tool_name {
        "pagerduty.incident.get" => (Method::GET, format!("{base}/incidents/{incident_id}"), None),
        "pagerduty.incident.acknowledge" => (
            Method::PUT,
            format!("{base}/incidents/{incident_id}"),
            Some(
                serde_json::to_vec(&json!({
                    "incident": { "type": "incident_reference", "status": "acknowledged" }
                }))
                .unwrap_or_default(),
            ),
        ),
        "pagerduty.incident.snooze" => {
            let duration = input
                .get("durationSeconds")
                .or_else(|| input.get("snoozeSeconds"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if duration <= 0 {
                return json!({ "ok": false, "error": "pagerduty.incident.snooze requires positive durationSeconds" });
            }
            (
                Method::POST,
                format!("{base}/incidents/{incident_id}/snooze"),
                Some(serde_json::to_vec(&json!({ "duration": duration })).unwrap_or_default()),
            )
        }
        _ => {
            return json!({ "ok": false, "error": format!("Unsupported PagerDuty tool: {tool_name}") });
        }
    };

    let started = Instant::now();
    let res = fetch_http_target(
        &url,
        FetchOptions {
            method,
            headers: vec![
                ("Authorization".to_owned(), format!("Token token={token}")),
                (
                    "Accept".to_owned(),
                    "application/vnd.pagerduty+json;version=2".to_owned(),
                ),
                ("From".to_owned(), requester.to_owned()),
                ("Content-Type".to_owned(), "application/json".to_owned()),
            ],
            body: body_opt,
            timeout_ms: Some(15_000),
            max_response_bytes: Some(1024 * 1024),
            max_redirects: Some(0),
            disable_redirects: true,
            discard_body: false,
            extra_sensitive_headers: vec!["authorization".to_owned()],
            dispatched: None,
        },
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as i32;

    match res {
        Ok(r) if (200..300).contains(&r.status_code) => {
            let data: Value = serde_json::from_str(&r.body).unwrap_or_else(|_| json!({}));
            record_tool_usage_best_effort(
                pool,
                org_id,
                run_id,
                node_id,
                "pagerduty",
                tool_name,
                latency_ms,
                true,
            )
            .await;
            json!({
                "ok": true,
                "statusCode": r.status_code,
                "incident": data.get("incident").cloned().unwrap_or(data),
                "latencyMs": latency_ms,
            })
        }
        Ok(r) => {
            record_tool_usage_best_effort(
                pool,
                org_id,
                run_id,
                node_id,
                "pagerduty",
                tool_name,
                latency_ms,
                false,
            )
            .await;
            json!({
                "ok": false,
                "statusCode": r.status_code,
                "error": format!("PagerDuty API returned HTTP {}", r.status_code),
                "latencyMs": latency_ms,
            })
        }
        Err(err) => {
            record_tool_usage_best_effort(
                pool,
                org_id,
                run_id,
                node_id,
                "pagerduty",
                tool_name,
                latency_ms,
                false,
            )
            .await;
            json!({ "ok": false, "error": err.to_string(), "latencyMs": latency_ms })
        }
    }
}

/* -------------------------- Customer Postgres DB -------------------------- */

fn allow_private_db_targets() -> bool {
    std::env::var("ALLOW_PRIVATE_DB_TARGETS").as_deref() == Ok("true")
        || std::env::var("ALLOW_PRIVATE_HTTP_TARGETS").as_deref() == Ok("true")
}

/// Extracts `(host, port)` targets from a PostgreSQL URL or libpq key=value DSN.
fn extract_pg_dsn_hosts(dsn: &str) -> Result<Vec<(String, u16)>, String> {
    let trimmed = dsn.trim();
    if trimmed.is_empty() {
        return Err("Postgres DSN is empty".to_owned());
    }
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        let parsed = url::Url::parse(trimmed).map_err(|_| "Invalid Postgres DSN URL".to_owned())?;
        let default_port = parsed.port().unwrap_or(5432);
        let mut hosts: Vec<(String, u16)> = Vec::new();
        if let Some(h) = parsed.host_str()
            && !h.is_empty()
        {
            hosts.push((h.to_owned(), default_port));
        }
        for (k, v) in parsed.query_pairs() {
            if k == "host" || k == "hostaddr" {
                for part in v.split(',') {
                    let p = part.trim();
                    if !p.is_empty() {
                        hosts.push((p.to_owned(), default_port));
                    }
                }
            }
        }
        if hosts.is_empty() {
            return Err("Postgres DSN must specify a host".to_owned());
        }
        return Ok(hosts);
    }

    // libpq key=value DSN parsing
    let mut hosts = Vec::new();
    let mut port: u16 = 5432;
    for token in trimmed.split_whitespace() {
        if let Some((k, raw_v)) = token.split_once('=') {
            let v = raw_v.trim_matches('\'').trim_matches('"');
            match k {
                "host" | "hostaddr" => {
                    for part in v.split(',') {
                        let p = part.trim();
                        if !p.is_empty() {
                            hosts.push(p.to_owned());
                        }
                    }
                }
                "port" => {
                    if let Some(first) = v.split(',').next()
                        && let Ok(p) = first.trim().parse::<u16>()
                    {
                        port = p;
                    }
                }
                _ => {}
            }
        }
    }
    if hosts.is_empty() {
        return Err("Postgres DSN must specify a host".to_owned());
    }
    Ok(hosts.into_iter().map(|h| (h, port)).collect())
}

async fn validate_customer_pg_dsn(dsn: &str, allow_private: bool) -> Result<(), String> {
    if allow_private {
        return Ok(());
    }
    let hosts = extract_pg_dsn_hosts(dsn)?;
    for (raw_host, port) in hosts {
        if raw_host.starts_with('/') {
            return Err("Postgres Unix socket targets are blocked".to_owned());
        }
        let norm = normalize_hostname(&raw_host);
        if is_private_hostname(&norm) {
            return Err(format!(
                "Postgres target host is private and blocked: {raw_host}"
            ));
        }
        if let Ok(ip) = norm.parse::<IpAddr>() {
            if is_private_ip(ip) {
                return Err(format!(
                    "Postgres target address is private and blocked: {raw_host}"
                ));
            }
            continue;
        }
        let addrs = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((norm.as_str(), port)),
        )
        .await
        .map_err(|_| format!("Postgres host DNS lookup timed out: {raw_host}"))?
        .map_err(|_| format!("Postgres host did not resolve: {raw_host}"))?;
        let mut count = 0usize;
        for sa in addrs {
            count += 1;
            if is_private_ip(sa.ip()) {
                return Err(format!(
                    "Postgres target resolves to a private address and is blocked: {raw_host}"
                ));
            }
        }
        if count == 0 {
            return Err(format!("Postgres host did not resolve: {raw_host}"));
        }
    }
    Ok(())
}

async fn connect_customer_pg(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    cred_name: &str,
    scope: &ExecScope,
) -> Result<PgPool, String> {
    let dsn =
        resolve_named_credential(state, pool, org_id, cred_name, &["postgres"], scope).await?;
    validate_customer_pg_dsn(&dsn, allow_private_db_targets()).await?;
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&dsn)
        .await
        .map_err(|e| redact_db_error(&e.to_string()))
}

async fn execute_db_schema_describe(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    input: &Map<String, Value>,
    scope: &ExecScope,
) -> Value {
    let cred_name = input
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if cred_name.is_empty() {
        return json!({ "ok": false, "error": "db.schema.describe requires credential" });
    }
    let schema = input
        .get("schema")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("public");
    if !is_safe_db_identifier(schema) {
        return json!({ "ok": false, "error": "schema must be a valid identifier" });
    }
    let cust_pool = match connect_customer_pg(state, pool, org_id, cred_name, scope).await {
        Ok(p) => p,
        Err(err) => return json!({ "ok": false, "error": err }),
    };

    let rows = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT table_name, column_name, data_type, is_nullable \
         FROM information_schema.columns \
         WHERE table_schema = $1 \
         ORDER BY table_name, ordinal_position \
         LIMIT 2000",
    )
    .bind(schema)
    .fetch_all(&cust_pool)
    .await;
    cust_pool.close().await;

    match rows {
        Ok(cols) => {
            let mut tables: HashMap<String, Vec<Value>> = HashMap::new();
            for (t, c, dt, nul) in cols {
                tables.entry(t).or_default().push(json!({
                    "name": c,
                    "dataType": dt,
                    "nullable": nul.eq_ignore_ascii_case("YES"),
                }));
            }
            json!({ "ok": true, "schema": schema, "tables": tables })
        }
        Err(err) => json!({ "ok": false, "error": redact_db_error(&err.to_string()) }),
    }
}

async fn execute_db_query(
    state: Option<&AppState>,
    pool: &PgPool,
    org_id: &str,
    input: &Map<String, Value>,
    write_allowed: bool,
    scope: &ExecScope,
) -> Value {
    let cred_name = input
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let sql = input.get("sql").and_then(Value::as_str).unwrap_or("");
    if cred_name.is_empty() || sql.trim().is_empty() {
        return json!({ "ok": false, "error": "db query requires credential and sql" });
    }
    let params = input
        .get("params")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Err(err) = validate_customer_sql(sql, write_allowed, params.len()) {
        return json!({ "ok": false, "error": err });
    }
    let max_rows = input
        .get("maxRows")
        .and_then(Value::as_i64)
        .unwrap_or(DB_MAX_ROWS_DEFAULT)
        .clamp(1, DB_MAX_ROWS_LIMIT) as usize;
    let timeout_ms = input
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(30_000)
        .clamp(100, 120_000);

    let cust_pool = match connect_customer_pg(state, pool, org_id, cred_name, scope).await {
        Ok(p) => p,
        Err(err) => return json!({ "ok": false, "error": err }),
    };

    let run_res = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        let mut tx = cust_pool.begin().await?;
        if !write_allowed {
            sqlx::query("SET TRANSACTION READ ONLY")
                .execute(&mut *tx)
                .await?;
        }
        let mut q = sqlx::query(sql);
        for p in &params {
            q = match p {
                Value::Null => q.bind(Option::<String>::None),
                Value::Bool(b) => q.bind(*b),
                Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        q.bind(i)
                    } else if let Some(f) = n.as_f64() {
                        q.bind(f)
                    } else {
                        q.bind(n.to_string())
                    }
                }
                Value::String(s) => q.bind(s.clone()),
                other => q.bind(sqlx::types::Json(other.clone())),
            };
        }
        let rows = q.fetch_all(&mut *tx).await?;
        let truncated = rows.len() > max_rows;
        let out_rows: Vec<Value> = rows
            .into_iter()
            .take(max_rows)
            .map(|r| pg_row_to_json(&r))
            .collect();
        tx.commit().await?;
        Ok::<(Vec<Value>, bool), sqlx::Error>((out_rows, truncated))
    })
    .await;
    cust_pool.close().await;

    match run_res {
        Ok(Ok((rows, truncated))) => json!({
            "ok": true,
            "rowCount": rows.len(),
            "truncated": truncated,
            "rows": rows,
        }),
        Ok(Err(err)) => json!({ "ok": false, "error": redact_db_error(&err.to_string()) }),
        Err(_) => json!({ "ok": false, "error": "database query timed out" }),
    }
}

fn pg_row_to_json(row: &sqlx::postgres::PgRow) -> Value {
    let mut map = Map::new();
    for (idx, col) in row.columns().iter().enumerate() {
        let name = col.name().to_owned();
        if let Ok(raw) = row.try_get_raw(idx)
            && raw.is_null()
        {
            map.insert(name, Value::Null);
            continue;
        }
        let val = row
            .try_get::<String, _>(idx)
            .map(Value::String)
            .or_else(|_| row.try_get::<i64, _>(idx).map(|n| json!(n)))
            .or_else(|_| row.try_get::<i32, _>(idx).map(|n| json!(n)))
            .or_else(|_| row.try_get::<f64, _>(idx).map(|n| json!(n)))
            .or_else(|_| row.try_get::<bool, _>(idx).map(Value::Bool))
            .or_else(|_| row.try_get::<Value, _>(idx))
            .unwrap_or(Value::Null);
        map.insert(name, val);
    }
    Value::Object(map)
}

/* ----------------------------- Vector Memory ------------------------------ */

async fn execute_vector_search(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    input: &Map<String, Value>,
) -> Value {
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return json!({ "ok": false, "error": "vector.search requires non-empty query" });
    }
    if !memory_enabled(pool, org_id).await {
        return json!({ "ok": true, "enabled": false, "matches": [] });
    }
    let matches = memory_recall(
        pool,
        MemoryRecallInput {
            org_id: org_id.to_owned(),
            workflow_id: String::new(),
            run_id: run_id.to_owned(),
            kind: "workflow_vector".to_owned(),
            query: query.to_owned(),
            prefer_workflow: false,
            redacted_values: Vec::new(),
        },
    )
    .await;
    json!({ "ok": true, "enabled": true, "matches": matches })
}

async fn execute_vector_upsert(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    input: &Map<String, Value>,
) -> Value {
    let content = input
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if content.is_empty() {
        return json!({ "ok": false, "error": "vector.upsert requires non-empty content" });
    }
    if !memory_enabled(pool, org_id).await {
        return json!({ "ok": false, "error": "vector memory is not enabled for this organization" });
    }
    let metadata = input.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let stored = memory_commit(
        pool,
        MemoryCommitInput {
            org_id: org_id.to_owned(),
            workflow_id: String::new(),
            run_id: run_id.to_owned(),
            kind: "workflow_vector".to_owned(),
            content: content.to_owned(),
            metadata,
            redacted_values: Vec::new(),
        },
    )
    .await;
    json!({ "ok": stored, "stored": stored })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn customer_pg_dsn_blocks_private_loopback_metadata_and_sockets() {
        let blocked = [
            "postgres://u:p@127.0.0.1:5432/db",
            "postgresql://u:p@localhost/db",
            "postgres://u:p@[::1]:5432/db",
            "postgres://u:p@169.254.169.254/db",
            "postgres:///db?host=/var/run/postgresql",
            "host=127.0.0.1 port=5432 dbname=app",
            "hostaddr=10.0.0.5 dbname=app",
            "dbname=nohost",
        ];
        for dsn in blocked {
            assert!(
                validate_customer_pg_dsn(dsn, false).await.is_err(),
                "expected blocked DSN: {dsn}"
            );
        }
        assert!(
            validate_customer_pg_dsn("postgres://u:p@127.0.0.1:5432/db", true)
                .await
                .is_ok()
        );
        assert!(
            validate_customer_pg_dsn("postgres://u:p@93.184.216.34:5432/db", false)
                .await
                .is_ok()
        );
    }
}
