use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, Uri};
use chrono::{Duration, SecondsFormat, TimeZone, Utc};
use janusly_core::cron::{self, CronFire, MAX_FIRE_ROWS, MAX_HISTORY_DAYS, NEXT_FIRES_COUNT};
use janusly_core::rbac::Role;
use janusly_db::schedule as db_sched;
use serde_json::{Value, json};

use crate::auth::RouteGate;
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const WORKFLOWS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};

fn build_schedule_preview(uri: &Uri) -> Value {
    let invalid = json!({ "valid": false, "nextFires": [] });
    let pairs = query_pairs(uri);
    let expression = query_first(&pairs, "cron").unwrap_or("").trim();
    if expression.is_empty() || expression.len() > 100 {
        return invalid;
    }
    if cron::parse(expression).is_err() {
        return invalid;
    }
    let fires = cron::next_fires(expression, Utc::now(), 3);
    if fires.len() != 3 {
        return invalid;
    }
    let next_fires: Vec<String> = fires
        .into_iter()
        .map(|fire| fire.to_rfc3339_opts(SecondsFormat::Secs, true))
        .collect();
    json!({ "valid": true, "nextFires": next_fires })
}

pub async fn get_schedule_preview_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if let Err(resp) = authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        return resp;
    }
    let payload = build_schedule_preview(&uri);
    write_versioned(&request_id.0, OpResult::ok(&payload))
}

pub async fn get_schedule_preview_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if let Err(resp) = authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        return resp;
    }
    let payload = build_schedule_preview(&uri);
    write_unversioned(OpResult::ok(&payload))
}

pub async fn get_schedule_history(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let now = Utc::now();
    let since = now - Duration::days(MAX_HISTORY_DAYS);
    let Ok(rows) =
        db_sched::list_schedule_fire_history(pool, &ctx.org_id, &workflow_id, since).await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let zero_time = Utc.with_ymd_and_hms(1, 1, 1, 0, 0, 0).single().unwrap();
    let fires: Vec<CronFire> = rows
        .iter()
        .map(|row| CronFire {
            at: row.created_at.unwrap_or(zero_time),
            status: row.status.clone(),
        })
        .collect();

    let Ok(entries) =
        db_sched::list_schedule_entries_for_workflow(pool, &ctx.org_id, &workflow_id).await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let workflow_status: Value =
        match db_sched::get_workflow_ingest_state(pool, &ctx.org_id, &workflow_id).await {
            Ok(Some(owner)) => Value::String(owner.status),
            Ok(None) => Value::Null,
            Err(_) => return write_unversioned(OpResult::internal_error()),
        };

    let previews: Vec<Value> = entries
        .into_iter()
        .map(|entry| {
            let next_fires: Vec<String> =
                cron::next_fires(&entry.cron_expression, now, NEXT_FIRES_COUNT)
                    .into_iter()
                    .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
                    .collect();
            json!({
                "nodeId": entry.node_id,
                "cron": entry.cron_expression,
                "enabled": entry.enabled,
                "nextFires": next_fires,
            })
        })
        .collect();

    let cells = cron::build_heatmap(&fires);
    let payload = json!({
        "timezone": "UTC",
        "windowDays": MAX_HISTORY_DAYS,
        "cells": cells,
        "totalFires": fires.len(),
        "rowCap": MAX_FIRE_ROWS,
        "capped": rows.len() >= MAX_FIRE_ROWS,
        "workflowStatus": workflow_status,
        "schedules": previews,
    });
    write_unversioned(OpResult::ok(&payload))
}
