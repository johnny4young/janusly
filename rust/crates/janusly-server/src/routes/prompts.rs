use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::LazyLock;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use janusly_core::orgconfig::{
    ai_provider_configured, get_definition, json_number, resolve_model_price, resolve_one,
};
use janusly_core::prompts::{
    decode_variables, validate_prompt_name, PROMPT_DESCRIPTION_MAX_CHARS, PROMPT_TEMPLATE_MAX_BYTES,
};
use janusly_core::rbac::Role;
use janusly_core::wire::{
    compact_json_preserving_order, format_millis_utc, format_rfc3339_nano_go_local, raw_or_null,
};
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::org_admin as db_org;
use janusly_db::prompts::{
    self as db_pr, ConfidenceCalibrationRow, HandoffRow, NewPromptVersion, PromptRow,
    PromptVersionRow,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, write_versioned, OpResult};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const CALIBRATION_WINDOW_DAYS: i32 = 30;
const CALIBRATION_MIN_SAMPLES: i32 = 20;
const USAGE_COST_ROW_CAP: i64 = 10_000;
const USAGE_COST_DEFAULT_STEPS: usize = 20;
const USAGE_COST_MAX_STEPS: usize = 100;
const USAGE_COST_MAX_MODELS: usize = 50;

const FEEDBACK_APPROACH_LABELS: &[&str] = &[
    "add_retry",
    "raise_timeout",
    "swap_secret_ref",
    "add_approval",
    "fix_url",
    "other",
];

const AUTH_ONLY_GATE: RouteGate = RouteGate {
    role: None,
    permission: None,
};
const PROMPTS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("prompts.read"),
};
const PROMPTS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("prompts.write"),
};
const RECOVERY_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("recovery.read"),
};
const HANDOFF_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("ai.write"),
};
const RUNS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TemplateCatalogView {
    id: String,
    name: String,
    description: String,
    category: String,
    name_code: String,
    description_code: String,
    category_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_credentials: Option<Vec<String>>,
    workflow: Box<RawValue>,
}

static TEMPLATE_CATALOG_JSON: &str =
    include_str!("../../../../../internal/httpapi/assets/templates.json");

static TEMPLATE_CATALOG: LazyLock<Vec<TemplateCatalogView>> = LazyLock::new(|| {
    let mut parsed: Vec<TemplateCatalogView> =
        serde_json::from_str(TEMPLATE_CATALOG_JSON).expect("embedded template catalog is valid");
    for item in &mut parsed {
        let compact = compact_json_preserving_order(item.workflow.get());
        if let Ok(raw) = RawValue::from_string(compact) {
            item.workflow = raw;
        }
    }
    parsed
});

/* -------------------------------- prompts -------------------------------- */

pub async fn list_prompts(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PROMPTS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_pr::list_prompts(pool, &ctx.org_id, 100).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let prompts: Vec<Value> = rows.iter().map(prompt_view).collect();
    write_unversioned(OpResult::ok(&serde_json::json!({ "prompts": prompts })))
}

pub async fn create_prompt(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PROMPTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(create_prompt_core(&state, &ctx, body).await)
}

pub async fn create_prompt_version(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(name): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PROMPTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(create_prompt_version_core(&state, &ctx, &name, body).await)
}

pub async fn pin_prompt_version(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path((name, raw_version)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PROMPTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let version = match raw_version.parse::<i32>() {
        Ok(n) if n > 0 => n.min(1_000_000),
        _ => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "prompts_invalid_url",
                "invalid url",
                None,
            ));
        }
    };
    write_unversioned(pin_prompt_version_core(&state, &ctx, &name, version).await)
}

async fn create_prompt_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CreatePromptBody {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return invalid_prompt_name();
    };
    let Ok(parsed) = serde_json::from_slice::<CreatePromptBody>(&bytes) else {
        return invalid_prompt_name();
    };
    let name = parsed.name.unwrap_or_default();
    if validate_prompt_name(&name).is_err() {
        return invalid_prompt_name();
    }
    let description = parsed.description.unwrap_or_default();
    if description.chars().count() > PROMPT_DESCRIPTION_MAX_CHARS {
        let mut params = Map::new();
        params.insert("max".to_owned(), Value::from(PROMPT_DESCRIPTION_MAX_CHARS));
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "prompts_description_too_long",
            "description too long",
            Some(params),
        );
    }

    match db_pr::get_prompt_by_name(pool, &ctx.org_id, &name).await {
        Ok(Some(_)) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "prompts_name_duplicate",
                "a prompt with this name already exists",
                None,
            );
        }
        Ok(None) => {}
        Err(_) => return OpResult::internal_error(),
    }

    let id = Uuid::new_v4().to_string();
    let desc_opt = (!description.is_empty()).then_some(description.as_str());
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if let Err(err) = db_pr::insert_prompt(pool, &id, &ctx.org_id, &name, desc_opt, actor_id).await
    {
        if is_unique_violation(&err) {
            return OpResult::error(
                StatusCode::CONFLICT,
                "prompts_name_duplicate",
                "a prompt with this name already exists",
                None,
            );
        }
        return OpResult::internal_error();
    }

    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({ "name": name });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "prompt.created",
            target_type: Some("prompt"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    let Some(created) = db_pr::get_prompt_by_name(pool, &ctx.org_id, &name)
        .await
        .ok()
        .flatten()
    else {
        return OpResult::internal_error();
    };
    let payload = serde_json::json!({ "prompt": prompt_view(&created) });
    OpResult {
        status: StatusCode::CREATED,
        code: None,
        message: None,
        params: None,
        data_raw: serde_json::value::to_raw_value(&payload).ok(),
    }
}

async fn create_prompt_version_core(
    state: &AppState,
    ctx: &AuthContext,
    name: &str,
    body: Body,
) -> OpResult {
    if validate_prompt_name(name).is_err() {
        return invalid_prompt_name();
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct CreateVersionBody {
        #[serde(default)]
        template_text: Option<String>,
        #[serde(default)]
        variables: Option<Box<RawValue>>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "prompts_template_required",
            "templateText is required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<CreateVersionBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "prompts_template_required",
            "templateText is required",
            None,
        );
    };
    let template_text = parsed.template_text.unwrap_or_default();
    if template_text.trim().is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "prompts_template_required",
            "templateText is required",
            None,
        );
    }
    if template_text.len() > PROMPT_TEMPLATE_MAX_BYTES {
        let mut params = Map::new();
        params.insert("max".to_owned(), Value::from(PROMPT_TEMPLATE_MAX_BYTES));
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "prompts_template_too_long",
            "templateText too long",
            Some(params),
        );
    }

    let vars_raw = parsed
        .variables
        .as_ref()
        .map(|r| r.get().as_bytes())
        .unwrap_or(b"[]");
    let declared = match decode_variables(vars_raw) {
        Ok(d) => d,
        Err(msg) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "prompts_variables_invalid",
                msg,
                None,
            );
        }
    };
    let vars_json = match serde_json::to_value(&declared) {
        Ok(v) => v,
        Err(_) => return OpResult::internal_error(),
    };

    let Some(prompt) = (match db_pr::get_prompt_by_name(pool, &ctx.org_id, name).await {
        Ok(p) => p,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "prompts_not_found",
            "prompt not found",
            None,
        );
    };

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    for _ in 0..3 {
        let next = match db_pr::next_prompt_version_number(pool, &ctx.org_id, &prompt.id).await {
            Ok(n) => n,
            Err(_) => return OpResult::internal_error(),
        };
        let id = Uuid::new_v4().to_string();
        if let Err(err) = db_pr::insert_prompt_version(
            pool,
            NewPromptVersion {
                id: &id,
                org_id: &ctx.org_id,
                prompt_id: &prompt.id,
                version: next,
                template_text: &template_text,
                variables_json: &vars_json,
                created_by: actor_id,
            },
        )
        .await
        {
            if is_unique_violation(&err) {
                continue;
            }
            return OpResult::internal_error();
        }

        let Some(created) = db_pr::get_prompt_version_by_id(pool, &ctx.org_id, &id)
            .await
            .ok()
            .flatten()
        else {
            return OpResult::internal_error();
        };

        let audit_id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "name": prompt.name,
            "promptId": prompt.id,
            "version": next,
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "prompt.version_created",
                target_type: Some("prompt_version"),
                target_id: Some(&id),
                metadata: &meta,
            },
        )
        .await;

        let payload = PromptVersionResponse {
            version: prompt_version_view(created),
        };
        return OpResult {
            status: StatusCode::CREATED,
            code: None,
            message: None,
            params: None,
            data_raw: serde_json::value::to_raw_value(&payload).ok(),
        };
    }

    OpResult::error(
        StatusCode::CONFLICT,
        "prompts_version_conflict",
        "concurrent version writes — please retry",
        None,
    )
}

async fn pin_prompt_version_core(
    state: &AppState,
    ctx: &AuthContext,
    name: &str,
    version: i32,
) -> OpResult {
    if validate_prompt_name(name).is_err() {
        return invalid_prompt_name();
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Some(prompt) = (match db_pr::get_prompt_by_name(pool, &ctx.org_id, name).await {
        Ok(p) => p,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "prompts_not_found",
            "prompt not found",
            None,
        );
    };
    let Some(target) = (match db_pr::get_prompt_version_by_number(
        pool,
        &ctx.org_id,
        &prompt.id,
        version,
    )
    .await
    {
        Ok(v) => v,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "prompts_version_not_found",
            "prompt version not found",
            None,
        );
    };

    if db_pr::pin_prompt_version(pool, &ctx.org_id, &prompt.id, &target.id)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({
        "name": prompt.name,
        "version": version,
        "versionId": target.id,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "prompt.version_pinned",
            target_type: Some("prompt"),
            target_id: Some(&prompt.id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({
        "ok": true,
        "pinnedVersionId": target.id,
    }))
}

fn prompt_view(row: &PromptRow) -> Value {
    let created_at = row
        .created_at
        .map(|t| Value::String(format_millis_utc(t)))
        .unwrap_or(Value::Null);
    let updated_at = row
        .updated_at
        .map(|t| Value::String(format_millis_utc(t)))
        .unwrap_or(Value::Null);
    serde_json::json!({
        "createdAt": created_at,
        "createdBy": row.created_by,
        "description": row.description,
        "id": row.id,
        "name": row.name,
        "orgId": row.org_id,
        "pinnedVersionId": row.pinned_version_id,
        "updatedAt": updated_at,
    })
}

#[derive(Serialize)]
struct PromptVersionResponse {
    version: PromptVersionView,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PromptVersionView {
    created_at: Option<String>,
    created_by: Option<String>,
    id: String,
    org_id: String,
    prompt_id: String,
    status: String,
    template_text: String,
    variables: Box<RawValue>,
    version: i32,
}

fn prompt_version_view(row: PromptVersionRow) -> PromptVersionView {
    PromptVersionView {
        created_at: row.created_at.map(format_millis_utc),
        created_by: row.created_by,
        id: row.id,
        org_id: row.org_id,
        prompt_id: row.prompt_id,
        status: row.status,
        template_text: row.template_text,
        variables: raw_or_null(Some(row.variables.0)),
        version: row.version,
    }
}

fn invalid_prompt_name() -> OpResult {
    OpResult::error(
        StatusCode::BAD_REQUEST,
        "prompts_name_invalid",
        "name must be a URL-safe 1..128 character identifier",
        None,
    )
}

/* --------------------------- memory governance --------------------------- */

pub async fn get_memory_consent_status_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RECOVERY_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(memory_consent_status_core(&state, &ctx).await)
}

pub async fn get_memory_consent_status_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RECOVERY_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, memory_consent_status_core(&state, &ctx).await)
}

fn memory_purge_delay() -> Duration {
    if let Ok(raw) = std::env::var("JANUSLY_MEMORY_PURGE_DELAY_HOURS")
        && let Ok(hours) = raw.parse::<i64>()
        && (0..=24 * 30).contains(&hours)
    {
        return Duration::hours(hours);
    }
    Duration::days(7)
}

async fn memory_consent_status_core(state: &AppState, ctx: &AuthContext) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let process_enabled = std::env::var("JANUSLY_MEMORY_ENABLED").ok().as_deref() == Some("true");
    let tenant_enabled = load_org_bool(pool, &ctx.org_id, "memory.enabled").await;

    let purge = if tenant_enabled {
        serde_json::json!({ "scheduledFor": Value::Null, "status": "none" })
    } else {
        match db_pr::get_memory_consent_revoked_at(pool, &ctx.org_id).await {
            Ok(None) => serde_json::json!({ "scheduledFor": Value::Null, "status": "none" }),
            Ok(Some(None)) | Err(_) => {
                serde_json::json!({ "scheduledFor": Value::Null, "status": "unknown" })
            }
            Ok(Some(Some(revoked))) => {
                let scheduled_for = revoked + memory_purge_delay();
                let scheduled_str = scheduled_for.to_rfc3339_opts(SecondsFormat::Secs, true);
                if Utc::now() < scheduled_for {
                    serde_json::json!({
                        "scheduledFor": scheduled_str,
                        "status": "scheduled",
                    })
                } else {
                    match db_pr::count_memory_entries_for_org(pool, &ctx.org_id).await {
                        Ok(0) => {
                            serde_json::json!({ "scheduledFor": Value::Null, "status": "none" })
                        }
                        Ok(_) => serde_json::json!({
                            "scheduledFor": scheduled_str,
                            "status": "running",
                        }),
                        Err(_) => {
                            serde_json::json!({ "scheduledFor": Value::Null, "status": "unknown" })
                        }
                    }
                }
            }
        }
    };

    OpResult::ok(&serde_json::json!({
        "enabled": process_enabled && tenant_enabled,
        "processEnabled": process_enabled,
        "purge": purge,
        "tenantEnabled": tenant_enabled,
    }))
}

/* ----------------------------- calibrations ------------------------------ */

pub async fn list_calibrations(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RECOVERY_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(items) = load_active_calibrations(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(OpResult::ok(&serde_json::json!({ "calibrations": items })))
}

pub async fn get_calibration_status(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RECOVERY_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(items) = load_active_calibrations(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let enabled = load_org_bool(pool, &ctx.org_id, "ai.confidenceCalibrationEnabled").await;
    write_unversioned(OpResult::ok(&serde_json::json!({
        "calibrations": items,
        "enabled": enabled,
        "minimumSampleSize": CALIBRATION_MIN_SAMPLES,
        "windowDays": CALIBRATION_WINDOW_DAYS,
    })))
}

fn is_active_calibration(row: &ConfidenceCalibrationRow, now: DateTime<Utc>) -> bool {
    let slope = f64::from(row.curve_slope);
    let intercept = f64::from(row.curve_intercept);
    let accept_rate = f64::from(row.accept_rate);
    FEEDBACK_APPROACH_LABELS.contains(&row.approach_label.as_str())
        && row.sample_size >= CALIBRATION_MIN_SAMPLES
        && accept_rate.is_finite()
        && (0.0..=1.0).contains(&accept_rate)
        && slope.is_finite()
        && slope > 0.0
        && intercept.is_finite()
        && row.last_computed_at >= now - Duration::hours(48)
        && row.last_computed_at <= now + Duration::minutes(5)
}

async fn load_active_calibrations(pool: &PgPool, org_id: &str) -> Result<Vec<Value>, sqlx::Error> {
    let rows = db_pr::list_confidence_calibrations(pool, org_id).await?;
    let now = Utc::now();
    let items = rows
        .iter()
        .filter(|row| is_active_calibration(row, now))
        .map(|row| {
            serde_json::json!({
                "acceptRate": json_number(f64::from(row.accept_rate)),
                "approachLabel": row.approach_label,
                "curveIntercept": json_number(f64::from(row.curve_intercept)),
                "curveSlope": json_number(f64::from(row.curve_slope)),
                "lastComputedAt": format_rfc3339_nano_go_local(row.last_computed_at),
                "sampleSize": row.sample_size,
            })
        })
        .collect();
    Ok(items)
}

/* -------------------------------- handoffs ------------------------------- */

pub async fn get_handoff_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(handoff_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, HANDOFF_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(get_handoff_core(&state, &ctx, &handoff_id).await)
}

pub async fn get_handoff_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(handoff_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, HANDOFF_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, get_handoff_core(&state, &ctx, &handoff_id).await)
}

#[derive(Serialize)]
struct HandoffEnvelope {
    handoff: HandoffView,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HandoffView {
    answer: Option<String>,
    answered_at: Option<String>,
    answered_by: Option<String>,
    answers: Vec<String>,
    created_at: String,
    draft_name: Option<String>,
    from: String,
    id: String,
    kind: String,
    outcome: Box<RawValue>,
    question: String,
    questions: Vec<String>,
    requested_by: String,
    status: String,
    workflow_id: Option<String>,
}

async fn get_handoff_core(state: &AppState, ctx: &AuthContext, handoff_id: &str) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Some(row) = (match db_pr::get_handoff(pool, &ctx.org_id, handoff_id).await {
        Ok(h) => h,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "handoff_not_found",
            "Handoff not found",
            None,
        );
    };
    OpResult::ok(&HandoffEnvelope {
        handoff: handoff_view(row),
    })
}

fn handoff_view(row: HandoffRow) -> HandoffView {
    #[derive(Deserialize, Default)]
    struct DraftCtx {
        #[serde(default)]
        questions: Option<Vec<String>>,
        #[serde(default)]
        answers: Option<Vec<String>>,
    }
    let draft: DraftCtx = serde_json::from_value(row.context.0).unwrap_or_default();
    HandoffView {
        answer: row.answer,
        answered_at: row.answered_at.map(format_millis_utc),
        answered_by: row.answered_by,
        answers: draft.answers.unwrap_or_default(),
        created_at: format_millis_utc(row.created_at),
        draft_name: row.draft_name,
        from: row.from_actor,
        id: row.id,
        kind: row.kind,
        outcome: raw_or_null(row.outcome.map(|j| j.0)),
        question: row.question,
        questions: draft.questions.unwrap_or_default(),
        requested_by: row.requested_by,
        status: row.status,
        workflow_id: row.workflow_id,
    }
}

/* ------------------------------- templates ------------------------------- */

pub async fn get_templates_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if let Err(res) =
        authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUTH_ONLY_GATE).await
    {
        return res;
    }
    write_unversioned(OpResult::ok(&*TEMPLATE_CATALOG))
}

pub async fn get_templates_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if let Err(res) =
        authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUTH_ONLY_GATE).await
    {
        return res;
    }
    write_versioned(&req_id, OpResult::ok(&*TEMPLATE_CATALOG))
}

/* ------------------------------ usage costs ------------------------------ */

pub async fn get_usage_costs_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_READ_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, usage_costs_core(&state, &ctx, &uri).await)
}

#[derive(Default, Clone)]
struct UsageCostTally {
    calls: i64,
    uncached_input_tokens: i64,
    cached_input_tokens: i64,
    cache_creation_input_tokens: i64,
    output_tokens: i64,
    cost_usd: Option<f64>,
    unknown_cost_calls: i64,
    simulated_calls: i64,
}

impl UsageCostTally {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        calls: i64,
        simulated: i64,
        priced: i64,
        cost: f64,
        input: f64,
        cached: f64,
        cache_creation: f64,
        output: f64,
    ) {
        self.calls += calls;
        self.uncached_input_tokens += input as i64;
        self.cached_input_tokens += cached as i64;
        self.cache_creation_input_tokens += cache_creation as i64;
        self.output_tokens += output as i64;
        self.unknown_cost_calls += calls - priced - simulated;
        self.simulated_calls += simulated;
        if priced > 0 {
            let next = self.cost_usd.unwrap_or(0.0) + cost;
            self.cost_usd = Some(next);
        }
    }

    fn to_wire(&self) -> UsageCostTallyWire {
        UsageCostTallyWire {
            calls: self.calls,
            uncached_input_tokens: self.uncached_input_tokens,
            cached_input_tokens: self.cached_input_tokens,
            cache_creation_input_tokens: self.cache_creation_input_tokens,
            output_tokens: self.output_tokens,
            cost_usd: self.cost_usd.map(json_number),
            unknown_cost_calls: self.unknown_cost_calls,
            simulated_calls: self.simulated_calls,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageCostTallyWire {
    calls: i64,
    uncached_input_tokens: i64,
    cached_input_tokens: i64,
    cache_creation_input_tokens: i64,
    output_tokens: i64,
    cost_usd: Option<Value>,
    unknown_cost_calls: i64,
    simulated_calls: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LongContextPriceWire {
    threshold_tokens: i64,
    #[serde(rename = "inputUsdPer1M")]
    input_usd_per_1m: Value,
    #[serde(rename = "outputUsdPer1M")]
    output_usd_per_1m: Value,
    #[serde(rename = "longInputUsdPer1M")]
    long_input_usd_per_1m: Value,
    #[serde(rename = "longOutputUsdPer1M")]
    long_output_usd_per_1m: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageCostModelWire {
    provider: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    long_context: Option<LongContextPriceWire>,
    #[serde(flatten)]
    tally: UsageCostTallyWire,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageCostStepWire {
    run_id: String,
    run_available: bool,
    workflow_name: String,
    node_id: Option<String>,
    provider: String,
    model: String,
    #[serde(flatten)]
    tally: UsageCostTallyWire,
}

fn compare_cost_desc(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(av), Some(bv)) => bv.total_cmp(&av),
    }
}

fn display_provider(provider: &str) -> &str {
    match provider {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "ollama" => "Ollama",
        "google" => "Google",
        "mistral" => "Mistral",
        other => other,
    }
}

fn effective_long_context(model: &str) -> Option<LongContextPriceWire> {
    let lookup_env = |name: &str| std::env::var(name).ok();
    let price = resolve_model_price(model, &lookup_env)?;
    let tier = price.long_context?;
    Some(LongContextPriceWire {
        threshold_tokens: tier.threshold_tokens,
        input_usd_per_1m: json_number(price.input_usd_per_1m),
        output_usd_per_1m: json_number(price.output_usd_per_1m),
        long_input_usd_per_1m: json_number(tier.input_usd_per_1m),
        long_output_usd_per_1m: json_number(tier.output_usd_per_1m),
    })
}

fn bounded_query_int(pairs: &[(String, String)], name: &str, fallback: i64, low: i64, high: i64) -> i64 {
    query_first(pairs, name)
        .and_then(|v| v.parse::<i64>().ok())
        .map(|n| n.clamp(low, high))
        .unwrap_or(fallback)
}

async fn usage_costs_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let window_days = bounded_query_int(&pairs, "windowDays", 30, 1, 90);
    let limit = bounded_query_int(
        &pairs,
        "limit",
        USAGE_COST_DEFAULT_STEPS as i64,
        1,
        USAGE_COST_MAX_STEPS as i64,
    ) as usize;
    let model_filter = query_first(&pairs, "model").filter(|s| !s.is_empty());
    let since = Utc::now() - Duration::days(window_days);

    let model_rows = match db_pr::list_usage_cost_models(pool, &ctx.org_id, since).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let step_rows =
        match db_pr::list_usage_cost_steps(pool, &ctx.org_id, since, USAGE_COST_ROW_CAP, model_filter)
            .await
        {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        };

    let mut totals = UsageCostTally::default();
    let mut without_run = UsageCostTally::default();
    struct ModelAcc {
        provider: String,
        model: String,
        tally: UsageCostTally,
    }
    let mut models_by_key: HashMap<(String, String), usize> = HashMap::new();
    let mut models_acc: Vec<ModelAcc> = Vec::new();
    for row in model_rows {
        totals.add(
            row.calls,
            row.simulated_calls,
            row.priced_calls,
            row.cost_usd,
            row.input_tokens,
            row.cached_input_tokens,
            row.cache_creation_input_tokens,
            row.output_tokens,
        );
        if row.without_run {
            without_run.add(
                row.calls,
                row.simulated_calls,
                row.priced_calls,
                row.cost_usd,
                row.input_tokens,
                row.cached_input_tokens,
                row.cache_creation_input_tokens,
                row.output_tokens,
            );
        }
        let key = (row.provider.clone(), row.model.clone());
        let idx = if let Some(&existing) = models_by_key.get(&key) {
            existing
        } else {
            let pos = models_acc.len();
            models_by_key.insert(key, pos);
            models_acc.push(ModelAcc {
                provider: display_provider(&row.provider).to_owned(),
                model: row.model.clone(),
                tally: UsageCostTally::default(),
            });
            pos
        };
        models_acc[idx].tally.add(
            row.calls,
            row.simulated_calls,
            row.priced_calls,
            row.cost_usd,
            row.input_tokens,
            row.cached_input_tokens,
            row.cache_creation_input_tokens,
            row.output_tokens,
        );
    }

    struct StepAcc {
        run_id: String,
        node_id: Option<String>,
        provider: String,
        model: String,
        tally: UsageCostTally,
    }
    let mut slice_calls = 0i64;
    let mut covered_since: Option<DateTime<Utc>> = None;
    let mut steps_acc: Vec<StepAcc> = Vec::with_capacity(step_rows.len());
    for row in step_rows {
        slice_calls += row.calls;
        covered_since = Some(match covered_since {
            None => row.oldest_at,
            Some(prev) => prev.min(row.oldest_at),
        });
        let mut tally = UsageCostTally::default();
        tally.add(
            row.calls,
            row.simulated_calls,
            row.priced_calls,
            row.cost_usd,
            row.input_tokens,
            row.cached_input_tokens,
            row.cache_creation_input_tokens,
            row.output_tokens,
        );
        steps_acc.push(StepAcc {
            run_id: row.run_id,
            node_id: (!row.node_id.is_empty()).then_some(row.node_id),
            provider: display_provider(&row.provider).to_owned(),
            model: row.model,
            tally,
        });
    }

    let steps_truncated = slice_calls >= USAGE_COST_ROW_CAP;
    if !steps_truncated {
        covered_since = None;
    }

    models_acc.sort_by(|a, b| compare_cost_desc(a.tally.cost_usd, b.tally.cost_usd));
    steps_acc.sort_by(|a, b| compare_cost_desc(a.tally.cost_usd, b.tally.cost_usd));
    let models_total = models_acc.len();
    let steps_total = steps_acc.len();
    models_acc.truncate(USAGE_COST_MAX_MODELS);
    steps_acc.truncate(limit);

    let run_ids: Vec<String> = steps_acc.iter().map(|s| s.run_id.clone()).collect();
    let run_rows = match db_pr::list_usage_cost_runs(pool, &ctx.org_id, &run_ids).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let wf_names: HashMap<String, String> = run_rows
        .into_iter()
        .map(|r| (r.id, r.workflow_name))
        .collect();

    let steps: Vec<UsageCostStepWire> = steps_acc
        .into_iter()
        .map(|s| {
            let (wf_name, available) = match wf_names.get(&s.run_id) {
                Some(name) => (name.clone(), true),
                None => (String::new(), false),
            };
            UsageCostStepWire {
                run_id: s.run_id,
                run_available: available,
                workflow_name: wf_name,
                node_id: s.node_id,
                provider: s.provider,
                model: s.model,
                tally: s.tally.to_wire(),
            }
        })
        .collect();

    let models: Vec<UsageCostModelWire> = models_acc
        .into_iter()
        .map(|m| {
            let long_context = effective_long_context(&m.model);
            UsageCostModelWire {
                provider: m.provider,
                model: m.model,
                long_context,
                tally: m.tally.to_wire(),
            }
        })
        .collect();

    let retention_days = load_org_number(pool, &ctx.org_id, "retention.usageEventsDays").await as i64;
    let lookup_env = |name: &str| std::env::var(name).ok();
    let ai_configured = ai_provider_configured(&lookup_env);

    let covered_val = covered_since
        .map(|t| Value::String(format_millis_utc(t)))
        .unwrap_or(Value::Null);

    OpResult::ok(&serde_json::json!({
        "aiConfigured": ai_configured,
        "models": models,
        "modelsTotal": models_total,
        "retentionDays": retention_days,
        "rowCap": USAGE_COST_ROW_CAP,
        "steps": steps,
        "stepsCoveredSince": covered_val,
        "stepsTotal": steps_total,
        "stepsTruncated": steps_truncated,
        "totals": totals.to_wire(),
        "windowDays": window_days,
        "withoutRun": without_run.to_wire(),
    }))
}

/* -------------------------------- helpers -------------------------------- */

async fn load_org_bool(pool: &PgPool, org_id: &str, key: &str) -> bool {
    load_org_val(pool, org_id, key)
        .await
        .as_bool()
        .unwrap_or(false)
}

async fn load_org_number(pool: &PgPool, org_id: &str, key: &str) -> f64 {
    load_org_val(pool, org_id, key)
        .await
        .as_f64()
        .unwrap_or(0.0)
}

async fn load_org_val(pool: &PgPool, org_id: &str, key: &str) -> Value {
    let Some(def) = get_definition(key) else {
        return Value::Null;
    };
    let mut tenant_rows = HashMap::new();
    if let Ok(Some(raw)) = db_org::get_org_config_value(pool, org_id, key).await
        && let Ok(v) = serde_json::from_str::<Value>(raw.0.get())
    {
        tenant_rows.insert(key.to_owned(), v);
    }
    let lookup_env = |name: &str| std::env::var(name).ok();
    resolve_one(def, &tenant_rows, &lookup_env).0
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(
        err,
        sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505")
    )
}
