use std::collections::HashSet;
use std::sync::LazyLock;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::rbac::{Mode, Role, Source};
use janusly_core::trigger_ingest::{
    SLACK_ACTION_AGENT_GATE_APPROVE, SLACK_ACTION_AGENT_GATE_DENY,
    SLACK_ACTION_NODE_APPROVAL_APPROVE, SLACK_ACTION_NODE_APPROVAL_REJECT,
    SLACK_ACTION_PUBLISH_APPROVE, SLACK_ACTION_PUBLISH_REJECT, SLACK_ACTION_RECOVERY_ACKNOWLEDGE,
    SLACK_ACTION_RECOVERY_OPEN, SLACK_ACTION_TOOL_APPROVAL_APPROVE,
    SLACK_ACTION_TOOL_APPROVAL_DENY, SlackInteraction, is_slack_recovery_action,
    parse_slack_interaction_payload, slack_receipt_id, slack_required_permission,
    verify_slack_signature,
};
use janusly_core::wire::format_rfc3339_nano_local;
use janusly_db::auth as db_auth;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row, insert_audit_log_row_tx};
use janusly_db::run_lifecycle as db_rl;
use janusly_db::runs as db_runs;
use janusly_db::slack_interactions::{
    self as db_slack, NewSlackInteractionConnection, SlackInteractionConnectionRow,
    UpdateSlackInteractionConnection,
};
use janusly_db::trigger_ingest as db_ti;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned};
use crate::routes::agent_sessions::decide_gate_by_actor;
use crate::routes::authenticate_and_gate;
use crate::routes::credentials::{has_credential_secret_ref, resolve_credential_secret_ref};
use crate::routes::publish_requests::decide_publish_request_by_actor;
use crate::routes::trigger_ingest::read_raw_body_bounded;
use crate::run_engine::{
    CancelWaitingApprovalError, ResumeRunError, TOOL_APPROVAL_APPROVED, TOOL_APPROVAL_DENIED,
    ToolApprovalError, UNKNOWN_SUBMITTER_CODE, UNKNOWN_SUBMITTER_MESSAGE, cancel_waiting_approval,
    decide_tool_approval, resume_run_as,
};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const SLACK_BODY_MAX_BYTES: usize = 64_000;
const SLACK_RECEIPT_TTL_HOURS: i64 = 24;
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
        return Err(invalid_request(
            "signing credential not found or unresolvable",
        ));
    };
    if !has_credential_secret_ref(
        pool,
        state.master_keys.as_ref(),
        &ctx.org_id,
        &cred.secret_ref,
    )
    .await
    {
        return Err(invalid_request(
            "signing credential not found or unresolvable",
        ));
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
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "enabled": row.enabled,
        "id": row.id,
        "name": row.name,
        "signingCredentialName": row.signing_credential_name,
        "teamId": row.team_id,
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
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

/* --------------------- Public Slack Interactions Callback ----------------- */

pub async fn slack_callback(
    State(state): State<AppState>,
    Path(connection_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    let connection =
        match db_ti::get_slack_interaction_connection_for_callback(pool, &connection_id).await {
            Ok(Some(row)) if row.enabled => row,
            _ => return write_unversioned(not_found()),
        };

    let mut secret = String::new();
    if let Ok(Some(cred)) = db_slack::get_credential_by_name_and_kind(
        pool,
        &connection.org_id,
        "slack_signing_secret",
        &connection.signing_credential_name,
    )
    .await
        && let Some(resolved) = resolve_credential_secret_ref(
            pool,
            state.master_keys.as_ref(),
            &connection.org_id,
            &cred.secret_ref,
        )
        .await
    {
        secret = resolved;
    }

    let raw_bytes = match read_raw_body_bounded(body, SLACK_BODY_MAX_BYTES).await {
        Ok(b) => b,
        Err(resp) => return write_unversioned(resp),
    };
    let raw_body = String::from_utf8_lossy(&raw_bytes).into_owned();

    let ts_header = headers
        .get("x-slack-request-timestamp")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let sig_header = headers
        .get("x-slack-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let timestamp = match verify_slack_signature(
        ts_header,
        sig_header,
        &raw_body,
        &secret,
        Utc::now().timestamp(),
    ) {
        Ok(ts) => ts,
        Err(_) => {
            return write_unversioned(OpResult::error(
                StatusCode::UNAUTHORIZED,
                "slack_interaction_invalid_signature",
                "invalid Slack signature",
                None,
            ));
        }
    };

    let audit_rejected = |reason: &'static str, extra: Option<Map<String, Value>>| {
        let pool = pool.clone();
        let org_id = connection.org_id.clone();
        let conn_id = connection.id.clone();
        async move {
            let mut payload = Map::new();
            payload.insert("reason".to_owned(), json!(reason));
            if let Some(ext) = extra {
                for (k, v) in ext {
                    payload.insert(k, v);
                }
            }
            let audit_id = Uuid::new_v4().to_string();
            let _ = insert_audit_log_row(
                &pool,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &org_id,
                    user_id: Some("slack:interaction"),
                    action: "slack.interaction.rejected",
                    target_type: Some("slack-interaction"),
                    target_id: Some(&conn_id),
                    metadata: &Value::Object(payload),
                },
            )
            .await;
        }
    };

    let Some(interaction) = parse_slack_interaction_payload(&raw_body) else {
        audit_rejected("invalid_payload", None).await;
        return write_unversioned(invalid_request("invalid Slack interaction payload"));
    };

    if interaction.team_id != connection.team_id {
        let mut extra = Map::new();
        extra.insert("signedTeamId".to_owned(), json!(interaction.team_id));
        audit_rejected("team_mismatch", Some(extra)).await;
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "slack_interaction_unauthorized",
            "Slack team is not authorized",
            None,
        ));
    }

    let mappings: Vec<SlackMapping> =
        serde_json::from_value(connection.user_mappings.0.clone()).unwrap_or_default();
    let Some(mapped_user_id) = mappings
        .iter()
        .find(|m| m.slack_user_id == interaction.slack_user_id)
        .map(|m| m.user_id.clone())
    else {
        let mut extra = Map::new();
        extra.insert("slackUserId".to_owned(), json!(interaction.slack_user_id));
        audit_rejected("user_unmapped", Some(extra)).await;
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "slack_interaction_unauthorized",
            "Slack user is not authorized",
            None,
        ));
    };

    let required_perm = slack_required_permission(&interaction.action_id);
    let mut permitted = false;
    if let Ok(Some(membership)) =
        db_auth::get_org_membership(pool, &connection.org_id, &mapped_user_id).await
        && let Ok(Some(role)) = resolver
            .resolve_role_from_membership(&connection.org_id, &membership.role, Mode::Supabase)
            .await
        && role.inherits_from >= Role::Editor
        && let Ok(perms) = resolver
            .effective_permissions(&connection.org_id, Some(&role))
            .await
    {
        permitted = perms.contains(required_perm);
    }
    if !permitted {
        let mut extra = Map::new();
        extra.insert("slackUserId".to_owned(), json!(interaction.slack_user_id));
        extra.insert("mappedUserId".to_owned(), json!(mapped_user_id));
        extra.insert("requiredPermission".to_owned(), json!(required_perm));
        audit_rejected("permission_denied", Some(extra)).await;
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "slack_interaction_unauthorized",
            "mapped user lacks required permission",
            None,
        ));
    }

    let actor = AuthContext {
        org_id: connection.org_id.clone(),
        user_id: mapped_user_id.clone(),
        mode: Mode::Supabase,
        source: Source::Web,
        service_token_suffix: String::new(),
        browser_session_id: String::new(),
        membership_role: String::new(),
        email: String::new(),
    };
    let mut slack_meta = Map::new();
    slack_meta.insert("source".to_owned(), json!("slack"));
    slack_meta.insert(
        "slack".to_owned(),
        json!({
            "connectionId": connection.id,
            "teamId": connection.team_id,
            "slackUserId": interaction.slack_user_id,
        }),
    );

    let receipt_id = slack_receipt_id(&connection.id, timestamp, &raw_body);
    if !is_slack_recovery_action(&interaction.action_id) {
        return write_unversioned(
            handle_slack_decision_action(
                &state,
                &connection,
                &actor,
                &interaction,
                &receipt_id,
                &slack_meta,
            )
            .await,
        );
    }

    if interaction.action_id == SLACK_ACTION_RECOVERY_OPEN {
        let audit_id = Uuid::new_v4().to_string();
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &connection.org_id,
                user_id: Some(&mapped_user_id),
                action: "slack.interaction.opened",
                target_type: Some("recovery-item"),
                target_id: Some(&interaction.value),
                metadata: &Value::Object(slack_meta),
            },
        )
        .await;
        return write_unversioned(OpResult::ok(&json!({ "ok": true })));
    }

    let Ok(mut tx) = pool.begin().await else {
        return write_unversioned(OpResult::internal_error());
    };
    let cutoff = Utc::now() - ChronoDuration::hours(SLACK_RECEIPT_TTL_HOURS);
    let _ =
        db_ti::purge_expired_slack_receipts_tx(&mut tx, &connection.org_id, &connection.id, cutoff)
            .await;
    let claimed = match db_ti::insert_slack_interaction_receipt_tx(
        &mut tx,
        &receipt_id,
        &connection.org_id,
        &connection.id,
    )
    .await
    {
        Ok(n) => n,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    if claimed == 0 {
        return write_unversioned(OpResult::ok(&json!({ "ok": true, "duplicate": true })));
    }

    let item =
        match db_ti::get_recovery_item_by_id_tx(&mut tx, &connection.org_id, &interaction.value)
            .await
        {
            Ok(Some(row)) => row,
            Ok(None) => {
                return write_unversioned(OpResult::error(
                    StatusCode::NOT_FOUND,
                    "recovery_item_not_found",
                    "recovery item not found",
                    None,
                ));
            }
            Err(_) => return write_unversioned(OpResult::internal_error()),
        };

    let (action_kind, audit_name, to_status, from_statuses): (&str, &str, &str, Vec<&str>) =
        if interaction.action_id == SLACK_ACTION_RECOVERY_ACKNOWLEDGE {
            (
                "acknowledge",
                "recovery.item.acknowledged",
                "acknowledged",
                vec!["open", "reopened"],
            )
        } else {
            (
                "assign_to_me",
                "recovery.item.assigned",
                item.status.as_str(),
                vec![item.status.as_str()],
            )
        };

    let moved = match db_ti::transition_recovery_item_tx(
        &mut tx,
        &connection.org_id,
        &interaction.value,
        to_status,
        &mapped_user_id,
        &mapped_user_id,
        &from_statuses,
    )
    .await
    {
        Ok(n) => n,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    if moved == 0 {
        let mut params = Map::new();
        params.insert("currentStatus".to_owned(), json!(item.status));
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "recovery_item_transition_invalid",
            "recovery action is no longer available",
            Some(params),
        ));
    }

    let after = db_ti::get_recovery_item_by_id_tx(&mut tx, &connection.org_id, &interaction.value)
        .await
        .ok()
        .flatten();
    let mut transition_meta = Map::new();
    transition_meta.insert(
        "before".to_owned(),
        json!({ "status": item.status, "owner": item.owner }),
    );
    transition_meta.insert(
        "after".to_owned(),
        json!({
            "status": after.as_ref().map(|a| a.status.as_str()).unwrap_or(to_status),
            "owner": after.as_ref().and_then(|a| a.owner.as_deref()),
        }),
    );
    for (k, v) in slack_meta {
        transition_meta.insert(k, v);
    }

    let audit_id = Uuid::new_v4().to_string();
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &connection.org_id,
            user_id: Some(&mapped_user_id),
            action: audit_name,
            target_type: Some("recovery-item"),
            target_id: Some(&interaction.value),
            metadata: &Value::Object(transition_meta),
        },
    )
    .await
    .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }
    if tx.commit().await.is_err() {
        return write_unversioned(OpResult::internal_error());
    }

    let message = if action_kind == "acknowledge" {
        "Janusly acknowledged the recovery item."
    } else {
        "Janusly assigned the recovery item to you."
    };
    write_unversioned(OpResult::ok(&json!({
        "ok": true,
        "response_type": "ephemeral",
        "text": message,
    })))
}

async fn handle_slack_decision_action(
    state: &AppState,
    connection: &SlackInteractionConnectionRow,
    actor: &AuthContext,
    interaction: &SlackInteraction,
    receipt_id: &str,
    slack_meta: &Map<String, Value>,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    if db_ti::has_slack_interaction_receipt(pool, receipt_id, &connection.org_id, &connection.id)
        .await
        .unwrap_or(false)
    {
        return OpResult::ok(&json!({ "ok": true, "duplicate": true }));
    }

    let (result, text) = match interaction.action_id.as_str() {
        SLACK_ACTION_TOOL_APPROVAL_APPROVE | SLACK_ACTION_TOOL_APPROVAL_DENY => {
            let approve = interaction.action_id == SLACK_ACTION_TOOL_APPROVAL_APPROVE;
            slack_decide_tool_approval(pool, actor, &interaction.value, approve, slack_meta).await
        }
        SLACK_ACTION_AGENT_GATE_APPROVE | SLACK_ACTION_AGENT_GATE_DENY => {
            let approve = interaction.action_id == SLACK_ACTION_AGENT_GATE_APPROVE;
            let decision = if approve { "approve" } else { "deny" };
            let res = decide_gate_by_actor(
                pool,
                actor,
                &interaction.value,
                decision,
                "Decided via Slack",
                Some(slack_meta),
            )
            .await;
            let msg = if approve {
                "Janusly approved the agent tool gate."
            } else {
                "Janusly denied the agent tool gate."
            };
            (res, msg)
        }
        SLACK_ACTION_PUBLISH_APPROVE | SLACK_ACTION_PUBLISH_REJECT => {
            let approve = interaction.action_id == SLACK_ACTION_PUBLISH_APPROVE;
            let res = decide_publish_request_by_actor(
                resolver,
                actor,
                &interaction.value,
                approve,
                "Decided via Slack",
                Some(slack_meta),
            )
            .await;
            let msg = if approve {
                "Janusly approved and published the workflow draft."
            } else {
                "Janusly rejected the publish request."
            };
            (res, msg)
        }
        SLACK_ACTION_NODE_APPROVAL_APPROVE | SLACK_ACTION_NODE_APPROVAL_REJECT => {
            let approve = interaction.action_id == SLACK_ACTION_NODE_APPROVAL_APPROVE;
            slack_decide_node_approval(resolver, actor, &interaction.value, approve, slack_meta)
                .await
        }
        _ => return invalid_request("unsupported action"),
    };

    if result.status == StatusCode::CONFLICT
        && db_ti::has_slack_interaction_receipt(
            pool,
            receipt_id,
            &connection.org_id,
            &connection.id,
        )
        .await
        .unwrap_or(false)
    {
        return OpResult::ok(&json!({ "ok": true, "duplicate": true }));
    }
    if result.status.as_u16() >= 400 {
        return result;
    }

    let cutoff = Utc::now() - ChronoDuration::hours(SLACK_RECEIPT_TTL_HOURS);
    let _ =
        db_ti::purge_expired_slack_receipts(pool, &connection.org_id, &connection.id, cutoff).await;
    let _ = db_ti::insert_slack_interaction_receipt(
        pool,
        receipt_id,
        &connection.org_id,
        &connection.id,
    )
    .await;

    OpResult::ok(&json!({
        "ok": true,
        "response_type": "ephemeral",
        "text": text,
    }))
}

async fn slack_decide_tool_approval(
    pool: &sqlx::PgPool,
    actor: &AuthContext,
    raw_value: &str,
    approve: bool,
    slack_meta: &Map<String, Value>,
) -> (OpResult, &'static str) {
    let Some((approval_id, params_digest)) = raw_value.split_once(':') else {
        return (invalid_request("invalid tool approval action value"), "");
    };
    if approval_id.is_empty() || params_digest.is_empty() {
        return (invalid_request("invalid tool approval action value"), "");
    }
    let (target_status, text) = if approve {
        (TOOL_APPROVAL_APPROVED, "Janusly approved the tool call.")
    } else {
        (TOOL_APPROVAL_DENIED, "Janusly denied the tool approval.")
    };

    match decide_tool_approval(
        pool,
        &actor.org_id,
        approval_id,
        &actor.user_id,
        params_digest,
        target_status,
    )
    .await
    {
        Ok((row, replayed)) => {
            if !replayed {
                let mut meta = Map::new();
                meta.insert("approvalId".to_owned(), json!(row.id));
                meta.insert("nodeId".to_owned(), json!(row.node_id));
                meta.insert("tool".to_owned(), json!(row.tool));
                meta.insert("paramsDigest".to_owned(), json!(row.params_digest));
                meta.insert(
                    "selfApproved".to_owned(),
                    json!(approve && row.requester_ids.iter().any(|r| r == &actor.user_id)),
                );
                for (k, v) in slack_meta {
                    meta.insert(k.clone(), v.clone());
                }
                let audit_id = Uuid::new_v4().to_string();
                let action = format!("tool_approval.{target_status}");
                let _ = insert_audit_log_row(
                    pool,
                    NewAuditLog {
                        id: &audit_id,
                        org_id: &actor.org_id,
                        user_id: Some(&actor.user_id),
                        action: &action,
                        target_type: Some("run"),
                        target_id: Some(&row.run_id),
                        metadata: &Value::Object(meta),
                    },
                )
                .await;
            }
            (OpResult::ok(&json!({ "runId": row.run_id })), text)
        }
        Err(ToolApprovalError::NotFound) => (
            OpResult::error(
                StatusCode::NOT_FOUND,
                "tool_approval_not_found",
                "Tool approval not found",
                None,
            ),
            "",
        ),
        Err(ToolApprovalError::SelfApproval) => (
            OpResult::error(
                StatusCode::FORBIDDEN,
                "tool_approval_self",
                "You cannot approve your own workflow action",
                None,
            ),
            "",
        ),
        Err(ToolApprovalError::UnknownSubmitter) => (
            OpResult::error(
                StatusCode::FORBIDDEN,
                UNKNOWN_SUBMITTER_CODE,
                UNKNOWN_SUBMITTER_MESSAGE,
                None,
            ),
            "",
        ),
        Err(ToolApprovalError::Stale) => (
            OpResult::error(
                StatusCode::CONFLICT,
                "tool_approval_stale",
                "Tool approval parameters changed since this request was opened",
                None,
            ),
            "",
        ),
        Err(ToolApprovalError::Conflict) => (
            OpResult::error(
                StatusCode::CONFLICT,
                "tool_approval_conflict",
                "Tool approval has already been decided",
                None,
            ),
            "",
        ),
        Err(ToolApprovalError::Internal) => (OpResult::internal_error(), ""),
    }
}

async fn slack_decide_node_approval(
    resolver: &crate::auth::AuthResolver,
    actor: &AuthContext,
    raw_value: &str,
    approve: bool,
    slack_meta: &Map<String, Value>,
) -> (OpResult, &'static str) {
    let pool = resolver.pool();
    let Some((run_id, node_id)) = raw_value.split_once(':') else {
        return (invalid_request("invalid approval action value"), "");
    };
    if run_id.is_empty() || node_id.is_empty() {
        return (invalid_request("invalid approval action value"), "");
    }

    let run = match db_runs::get_run(pool, run_id, &actor.org_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (
                OpResult::error(
                    StatusCode::NOT_FOUND,
                    "run_not_found",
                    "Run not found",
                    None,
                ),
                "",
            );
        }
        Err(_) => return (OpResult::internal_error(), ""),
    };
    let node = match db_rl::get_run_node(pool, &run.id, node_id).await {
        Ok(Some(n)) => n,
        Ok(None) => {
            return (
                OpResult::error(
                    StatusCode::NOT_FOUND,
                    "node_not_found",
                    "Node not found",
                    None,
                ),
                "",
            );
        }
        Err(_) => return (OpResult::internal_error(), ""),
    };
    if node.status != "waiting" {
        return (
            OpResult::error(
                StatusCode::CONFLICT,
                "approval_not_waiting",
                "Approval node is no longer waiting",
                None,
            ),
            "",
        );
    }
    let state_val: Value = serde_json::from_str(node.state_json.0.get()).unwrap_or(Value::Null);
    if state_val
        .get("waiting")
        .and_then(|w| w.get("kind"))
        .and_then(Value::as_str)
        != Some("approval")
    {
        return (
            OpResult::error(
                StatusCode::CONFLICT,
                "approval_kind_mismatch",
                "Waiting step is not an approval node",
                None,
            ),
            "",
        );
    }

    if approve {
        match resume_run_as(
            pool,
            resolver.signing_keys(),
            &run.id,
            node_id,
            None,
            "",
            &actor.user_id,
        )
        .await
        {
            Ok(()) => {
                let mut meta = Map::new();
                meta.insert("nodeId".to_owned(), json!(node_id));
                meta.insert("decision".to_owned(), json!("approved"));
                for (k, v) in slack_meta {
                    meta.insert(k.clone(), v.clone());
                }
                let audit_id = Uuid::new_v4().to_string();
                let _ = insert_audit_log_row(
                    pool,
                    NewAuditLog {
                        id: &audit_id,
                        org_id: &actor.org_id,
                        user_id: Some(&actor.user_id),
                        action: "run.resumed",
                        target_type: Some("run"),
                        target_id: Some(&run.id),
                        metadata: &Value::Object(meta),
                    },
                )
                .await;
                (
                    OpResult::ok(&json!({ "runId": run.id })),
                    "Janusly approved the workflow step.",
                )
            }
            Err(ResumeRunError::Conflict) => (
                OpResult::error(
                    StatusCode::CONFLICT,
                    "approval_not_waiting",
                    "Approval node is no longer waiting",
                    None,
                ),
                "",
            ),
            Err(ResumeRunError::NodeNotFound) => (
                OpResult::error(
                    StatusCode::NOT_FOUND,
                    "node_not_found",
                    "Node not found",
                    None,
                ),
                "",
            ),
            Err(_) => (OpResult::internal_error(), ""),
        }
    } else {
        let reason_val = json!("Rejected via Slack");
        match cancel_waiting_approval(pool, &run.id, node_id, &actor.user_id, Some(&reason_val))
            .await
        {
            Ok(()) => {
                let mut meta = Map::new();
                meta.insert("nodeId".to_owned(), json!(node_id));
                meta.insert("decision".to_owned(), json!("rejected"));
                for (k, v) in slack_meta {
                    meta.insert(k.clone(), v.clone());
                }
                let audit_id = Uuid::new_v4().to_string();
                let _ = insert_audit_log_row(
                    pool,
                    NewAuditLog {
                        id: &audit_id,
                        org_id: &actor.org_id,
                        user_id: Some(&actor.user_id),
                        action: "run.cancelled",
                        target_type: Some("run"),
                        target_id: Some(&run.id),
                        metadata: &Value::Object(meta),
                    },
                )
                .await;
                (
                    OpResult::ok(&json!({ "runId": run.id })),
                    "Janusly rejected the workflow approval and cancelled the run.",
                )
            }
            Err(
                CancelWaitingApprovalError::Conflict | CancelWaitingApprovalError::AlreadyTerminal,
            ) => (
                OpResult::error(
                    StatusCode::CONFLICT,
                    "approval_not_waiting",
                    "Approval node is no longer waiting",
                    None,
                ),
                "",
            ),
            Err(CancelWaitingApprovalError::NodeNotFound) => (
                OpResult::error(
                    StatusCode::NOT_FOUND,
                    "node_not_found",
                    "Node not found",
                    None,
                ),
                "",
            ),
            Err(CancelWaitingApprovalError::Internal) => (OpResult::internal_error(), ""),
        }
    }
}
