use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use janusly_core::rbac::Role;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::org_extras::{self as db_extra, PublicStatusPageRow, StatusPageDailyStatRow};
use janusly_db::workflow_meta as db_meta;
use rand::RngCore;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::RouteGate;
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned};
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const STATUS_PAGE_ADMIN_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};

const PUBLIC_STATUS_PAGE_LIMIT: RateLimitOptions = RateLimitOptions {
    name: "public:status-page",
    max: 60,
    window: Duration::from_secs(60),
};

const STATUS_PAGE_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct CachedSnapshot {
    page: PublicStatusPageRow,
    days: Vec<StatusPageDailyStatRow>,
    last_success: Option<DateTime<Utc>>,
    at: Instant,
}

#[derive(Clone, Default)]
pub struct StatusPageCache {
    entries: Arc<Mutex<HashMap<String, CachedSnapshot>>>,
}

impl StatusPageCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, digest: &str) -> Option<CachedSnapshot> {
        let guard = self.entries.lock().ok()?;
        let entry = guard.get(digest)?;
        if entry.at.elapsed() > STATUS_PAGE_CACHE_TTL {
            return None;
        }
        Some(entry.clone())
    }

    fn forget(&self, workflow_id: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|_, v| v.page.workflow_id != workflow_id);
        }
    }

    fn put(&self, digest: String, entry: CachedSnapshot) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|_, v| v.at.elapsed() <= STATUS_PAGE_CACHE_TTL);
            guard.insert(digest, entry);
        }
    }
}

pub async fn get_status_page(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        STATUS_PAGE_ADMIN_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, &workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }
    match db_extra::get_workflow_status_page(pool, &ctx.org_id, &workflow_id).await {
        Ok(Some(created_at)) => {
            write_unversioned(OpResult::ok(&status_page_admin_view("", created_at)))
        }
        Ok(None) => write_unversioned(OpResult::ok(&serde_json::json!({ "enabled": false }))),
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}

pub async fn rotate_status_page(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        STATUS_PAGE_ADMIN_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, &workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let token = hex::encode(raw);
    let digest = status_page_token_digest(&token);
    if db_extra::upsert_workflow_status_page(pool, &ctx.org_id, &workflow_id, &digest)
        .await
        .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }
    state.status_pages.forget(&workflow_id);

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let empty_meta = serde_json::json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.status_page.rotated",
            target_type: Some("workflow"),
            target_id: Some(&workflow_id),
            metadata: &empty_meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&status_page_admin_view(&token, Utc::now())))
}

pub async fn revoke_status_page(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        STATUS_PAGE_ADMIN_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, &workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }
    let revoked = match db_extra::delete_workflow_status_page(pool, &ctx.org_id, &workflow_id).await
    {
        Ok(n) => n,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    state.status_pages.forget(&workflow_id);
    if revoked > 0 {
        let audit_id = Uuid::new_v4().to_string();
        let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
        let empty_meta = serde_json::json!({});
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "workflow.status_page.revoked",
                target_type: Some("workflow"),
                target_id: Some(&workflow_id),
                metadata: &empty_meta,
            },
        )
        .await;
    }

    write_unversioned(OpResult::ok(&serde_json::json!({ "enabled": false })))
}

pub async fn serve_public_status_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response<Body> {
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return plain_text(StatusCode::NOT_FOUND, "404 page not found\n");
    }

    if let Some(limiter) = state.limiter.as_ref() {
        let client_ip = client_address(&headers, connect_info.map(|Extension(c)| c.0));
        let key = format!("ip:{client_ip}");
        if let Err(limited) = limiter.enforce(&key, PUBLIC_STATUS_PAGE_LIMIT).await {
            return Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                )
                .header(
                    header::RETRY_AFTER,
                    HeaderValue::from(limited.retry_after_sec),
                )
                .body(Body::from("rate limited\n"))
                .expect("429 response must build");
        }
    }

    let Some(resolver) = state.auth.as_ref() else {
        return plain_text(StatusCode::SERVICE_UNAVAILABLE, "unavailable\n");
    };
    let digest = status_page_token_digest(&token);
    let snapshot = match load_status_page(&state, resolver.pool(), &digest).await {
        Ok(Some(s)) => s,
        Ok(None) => return plain_text(StatusCode::NOT_FOUND, "404 page not found\n"),
        Err(()) => return plain_text(StatusCode::SERVICE_UNAVAILABLE, "unavailable\n"),
    };

    let mut succeeded = 0i32;
    let mut failed = 0i32;
    for day in &snapshot.days {
        succeeded += day.succeeded;
        failed += day.failed;
    }

    let (verdict, tone) = if succeeded + failed == 0 {
        ("No recent runs", "#64748b")
    } else if failed > 0 && succeeded == 0 {
        ("Failing", "#dc2626")
    } else if failed > 0 {
        ("Degraded", "#d97706")
    } else {
        ("Operational", "#16a34a")
    };

    let mut bars = String::new();
    for day in &snapshot.days {
        let total = day.succeeded + day.failed;
        let rate = if total > 0 {
            (day.succeeded * 100) / total
        } else {
            0
        };
        let mut bar_tone = "#16a34a";
        if day.failed > 0 {
            bar_tone = "#d97706";
        }
        if day.succeeded == 0 && day.failed > 0 {
            bar_tone = "#dc2626";
        }
        let local_day = day.day.with_timezone(&Local);
        let title_date = format!("{} {}", local_day.format("%b"), local_day.format("%-d"));
        let label_date = local_day.format("%m/%d").to_string();
        bars.push_str(&format!(
            r#"<div class="day" title="{}: {} ok / {} failed"><div class="bar" style="height:{}%;background:{}"></div><span>{}</span></div>"#,
            title_date,
            day.succeeded,
            day.failed,
            rate.max(6),
            bar_tone,
            label_date
        ));
    }

    let last_success_label = match snapshot.last_success {
        Some(ts) => ts.format("%Y-%m-%d %H:%M UTC").to_string(),
        None => "—".to_owned(),
    };

    let wf_escaped = escape_html(&snapshot.page.workflow_name);
    let html = render_public_status_html(
        &wf_escaped,
        tone,
        &escape_html(verdict),
        succeeded + failed,
        succeeded,
        &escape_html(&last_success_label),
        &bars,
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )
        .header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=60"),
        )
        .header(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        )
        .header("x-robots-tag", HeaderValue::from_static("noindex"))
        .body(Body::from(html))
        .expect("status page response must build")
}

async fn load_status_page(
    state: &AppState,
    pool: &sqlx::PgPool,
    digest: &str,
) -> Result<Option<CachedSnapshot>, ()> {
    if let Some(cached) = state.status_pages.get(digest) {
        return Ok(Some(cached));
    }
    let page = match db_extra::find_workflow_status_page_by_token_digest(pool, digest).await {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(None),
        Err(_) => return Ok(None),
    };
    let days = db_extra::list_status_page_daily_stats(pool, &page.org_id, &page.workflow_id)
        .await
        .map_err(|_| ())?;
    let last_success =
        db_extra::get_status_page_last_success(pool, &page.org_id, &page.workflow_id)
            .await
            .ok()
            .flatten();
    let entry = CachedSnapshot {
        page,
        days,
        last_success,
        at: Instant::now(),
    };
    state.status_pages.put(digest.to_owned(), entry.clone());
    Ok(Some(entry))
}

fn status_page_admin_view(token: &str, created_at: DateTime<Utc>) -> serde_json::Value {
    let ts = created_at.to_rfc3339_opts(SecondsFormat::Secs, true);
    if token.is_empty() {
        serde_json::json!({
            "createdAt": ts,
            "enabled": true,
        })
    } else {
        serde_json::json!({
            "createdAt": ts,
            "enabled": true,
            "path": format!("/public/status/{token}"),
            "token": token,
        })
    }
}

fn status_page_token_digest(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn client_address(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    if std::env::var("JANUSLY_TRUSTED_PROXY").as_deref() == Ok("true")
        && let Some(last) = headers.get_all("x-forwarded-for").iter().next_back()
        && let Ok(raw) = last.to_str()
    {
        let hop = raw.rsplit(',').next().unwrap_or(raw).trim();
        if let Ok(ip) = hop.parse::<IpAddr>() {
            return ip.to_string();
        }
    }
    peer.map(|addr| addr.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_owned())
}

fn plain_text(status: StatusCode, body: &'static str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )
        .body(Body::from(body))
        .expect("plain text response must build")
}

/// Mirrors Go's `html.EscapeString` exact replacement table.
fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            other => out.push(other),
        }
    }
    out
}

fn render_public_status_html(
    wf_name: &str,
    tone: &str,
    verdict: &str,
    total_runs: i32,
    succeeded: i32,
    last_success: &str,
    bars: &str,
) -> String {
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>{wf_name} — status</title>
<style>
  body{{margin:0;font:15px/1.5 system-ui,sans-serif;background:#f8fafc;color:#0f172a;
       display:grid;place-items:center;min-height:100vh}}
  main{{width:min(560px,92vw);background:#fff;border:1px solid #e2e8f0;border-radius:14px;
       padding:28px 32px;box-shadow:0 1px 3px rgba(15,23,42,.06)}}
  .verdict{{display:inline-flex;align-items:center;gap:8px;font-weight:600;color:{tone}}}
  .verdict::before{{content:"";width:10px;height:10px;border-radius:50%;background:currentColor}}
  h1{{font-size:19px;margin:6px 0 18px}}
  dl{{display:grid;grid-template-columns:1fr 1fr 1fr;gap:12px;margin:0 0 20px}}
  dt{{font-size:12px;color:#64748b}}dd{{margin:0;font-weight:600;font-variant-numeric:tabular-nums}}
  .days{{display:flex;gap:8px;align-items:flex-end;height:74px}}
  .day{{flex:1;display:flex;flex-direction:column;justify-content:flex-end;align-items:center;gap:4px;height:100%}}
  .day .bar{{width:100%;border-radius:4px 4px 0 0;min-height:4px}}
  .day span{{font-size:10px;color:#94a3b8}}
  footer{{margin-top:22px;font-size:12px;color:#94a3b8}}
</style></head><body><main>
<span class="verdict">{verdict}</span>
<h1>{wf_name}</h1>
<dl>
  <div><dt>Runs (7 days)</dt><dd>{total_runs}</dd></div>
  <div><dt>Succeeded</dt><dd>{succeeded}</dd></div>
  <div><dt>Last success</dt><dd>{last_success}</dd></div>
</dl>
<div class="days">{bars}</div>
<footer>Powered by Janusly</footer>
</main></body></html>
"#
    )
}
