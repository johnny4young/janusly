use std::collections::HashSet;
use std::sync::LazyLock;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::Role;
use janusly_core::wire::format_rfc3339_nano_go_local;
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::slack_interactions::{
    self as db_slack, NewSlackInteractionConnection, SlackInteractionConnectionRow,
    UpdateSlackInteractionConnection,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, OpResult};
use crate::routes::authenticate_and_gate;
use crate::routes::credentials::has_credential_secret_ref;
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const SLACK_CONNECTION_NAME_MAX: usize = 120;
const SLACK_TEAM_ID_MAX: usize = 64;
const SLACK_USER_ID_MAX: usize = 128;
const SLACK_USER_MAPPINGS_MAX: usize = 100;

static SLACK_TEAM_ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+$").unwrap());

const SLACK_ADMIN_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("credentials.write"),
};

pub async fn list_connections(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SLACK_ADMIN_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(list_core(&state, &ctx).await)
}

pub async fn create_connection(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SLACK_ADMIN_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(create_core(&state, &ctx, body).await)
}

pub async fn update_connection(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SLACK_ADMIN_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(update_core(&state, &ctx, &id, body).await)
}

pub async fn delete_connection(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SLACK_ADMIN_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(delete_core(&state, &ctx, &id).await)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SlackMapping {
    #[serde(default)]
    slack_user_id: String,
    #[serde(default)]
    user_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SlackConnectionBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    team_id: Option<String>,
    #[serde(default)]
    signing_credential_name: Option<String>,
    #[serde(default)]
    user_mappings: Option<Vec<SlackMapping>>,
    #[serde(default)]
    enabled: Option<bool>,
}

struct ParsedSlackConnection {
    name: String,
    team_id: String,
    signing_credential_name: String,
    mappings_json: Value,
    enabled: bool,
}

async fn parse_body(
    state: &AppState,
    ctx: &AuthContext,
    body: Body,
) -> Result<ParsedSlackConnection, OpResult> {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return Err(OpResult::internal_error());
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return Err(invalid_request("invalid body"));
    };
    let Ok(parsed) = serde_json::from_slice::<SlackConnectionBody>(&bytes) else {
        return Err(invalid_request("invalid body"));
    };

    let name = parsed.name.unwrap_or_default().trim().to_owned();
    let team_id = parsed.team_id.unwrap_or_default().trim().to_owned();
    let credential_name = parsed
        .signing_credential_name
        .unwrap_or_default()
        .trim()
        .to_owned();
    let mappings_len = parsed.user_mappings.as_ref().map_or(0, Vec::len);

    if name.is_empty()
        || name.len() > SLACK_CONNECTION_NAME_MAX
        || team_id.is_empty()
        || team_id.len() > SLACK_TEAM_ID_MAX
        || !SLACK_TEAM_ID_PATTERN.is_match(&team_id)
        || credential_name.is_empty()
        || mappings_len > SLACK_USER_MAPPINGS_MAX
    {
        return Err(invalid_request("invalid connection fields"));
    }

    if let Some(ref mappings) = parsed.user_mappings {
        let mut seen = HashSet::with_capacity(mappings.len());
        for m in mappings {
            if m.slack_user_id.is_empty()
                || m.slack_user_id.len() > SLACK_USER_ID_MAX
                || m.user_id.is_empty()
                || m.user_id.len() > SLACK_USER_ID_MAX
                || !seen.insert(m.slack_user_id.as_str())
            {
                return Err(invalid_request("invalid or duplicate user mapping"));
            }
        }
    }

    let cred = db_slack::get_credential_by_name_and_kind(
        pool,
        &ctx.org_id,
        "slack_signing_secret",
        &credential_name,
    )
    .await
    .ok()
    .flatten();
    let Some(cred) = cred else {
        return Err(invalid_request("signing credential not found or unresolvable"));
    };
    if !has_credential_secret_ref(pool, state.master_keys.as_ref(), &ctx.org_id, &cred.secret_ref)
        .await
    {
        return Err(invalid_request("signing credential not found or unresolvable"));
    }

    let mappings_json = match parsed.user_mappings {
        Some(list) => serde_json::to_value(list).unwrap_or(Value::Null),
        None => Value::Null,
    };

    Ok(ParsedSlackConnection {
        name,
        team_id,
        signing_credential_name: credential_name,
        mappings_json,
        enabled: parsed.enabled.unwrap_or(true),
    })
}

async fn list_core(state: &AppState, ctx: &AuthContext) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let rows = match db_slack::list_slack_interaction_connections(pool, &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let connections: Vec<Value> = rows.iter().map(connection_view).collect();
    OpResult::ok(&serde_json::json!({ "connections": connections }))
}

async fn create_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let input = match parse_body(state, ctx, body).await {
        Ok(i) => i,
        Err(res) => return res,
    };
    let id = Uuid::new_v4().to_string();
    if db_slack::insert_slack_interaction_connection(
        pool,
        NewSlackInteractionConnection {
            id: &id,
            org_id: &ctx.org_id,
            name: &input.name,
            team_id: &input.team_id,
            signing_credential_name: &input.signing_credential_name,
            user_mappings: &input.mappings_json,
            enabled: input.enabled,
            created_by: &ctx.user_id,
        },
    )
    .await
    .is_err()
    {
        return OpResult::error(
            StatusCode::CONFLICT,
            "slack_interaction_conflict",
            "connection name or team already exists",
            None,
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({ "teamId": input.team_id });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "slack.interaction.created",
            target_type: Some("slack-interaction"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    let Some(row) = db_slack::get_slack_interaction_connection(pool, &ctx.org_id, &id)
        .await
        .ok()
        .flatten()
    else {
        return OpResult::internal_error();
    };
    OpResult::ok(&serde_json::json!({ "connection": connection_view(&row) }))
}

async fn update_core(state: &AppState, ctx: &AuthContext, id: &str, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let input = match parse_body(state, ctx, body).await {
        Ok(i) => i,
        Err(res) => return res,
    };
    let updated = match db_slack::update_slack_interaction_connection(
        pool,
        UpdateSlackInteractionConnection {
            org_id: &ctx.org_id,
            id,
            name: &input.name,
            team_id: &input.team_id,
            signing_credential_name: &input.signing_credential_name,
            user_mappings: &input.mappings_json,
            enabled: input.enabled,
        },
    )
    .await
    {
        Ok(n) => n,
        Err(_) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "slack_interaction_conflict",
                "connection name or team already exists",
                None,
            );
        }
    };
    if updated == 0 {
        return not_found();
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "slack.interaction.updated",
            target_type: Some("slack-interaction"),
            target_id: Some(id),
            metadata: &meta,
        },
    )
    .await;

    let Some(row) = db_slack::get_slack_interaction_connection(pool, &ctx.org_id, id)
        .await
        .ok()
        .flatten()
    else {
        return OpResult::internal_error();
    };
    OpResult::ok(&serde_json::json!({ "connection": connection_view(&row) }))
}

async fn delete_core(state: &AppState, ctx: &AuthContext, id: &str) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let deleted = db_slack::delete_slack_interaction_connection(pool, &ctx.org_id, id)
        .await
        .unwrap_or(0);
    if deleted == 0 {
        return not_found();
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "slack.interaction.deleted",
            target_type: Some("slack-interaction"),
            target_id: Some(id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({ "ok": true }))
}

fn connection_view(row: &SlackInteractionConnectionRow) -> Value {
    let mappings: Option<Vec<SlackMapping>> =
        serde_json::from_value(row.user_mappings.0.clone()).ok();
    let escaped_id: String = url::form_urlencoded::byte_serialize(row.id.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    serde_json::json!({
        "callbackUrl": format!("/webhooks/slack/interactions/{escaped_id}"),
        "createdAt": format_rfc3339_nano_go_local(row.created_at),
        "enabled": row.enabled,
        "id": row.id,
        "name": row.name,
        "signingCredentialName": row.signing_credential_name,
        "teamId": row.team_id,
        "updatedAt": format_rfc3339_nano_go_local(row.updated_at),
        "userMappings": mappings,
    })
}

fn invalid_request(message: &str) -> OpResult {
    OpResult::error(
        StatusCode::BAD_REQUEST,
        "slack_interaction_invalid_request",
        message,
        None,
    )
}

fn not_found() -> OpResult {
    OpResult::error(
        StatusCode::NOT_FOUND,
        "slack_interaction_not_found",
        "interaction connection not found",
        None,
    )
}
