use std::collections::HashSet;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::evidence::{eval_export_filename, scrub_evidence_text, truncate_prompt};
use janusly_core::rbac::Role;
use janusly_core::wire::format_millis_utc;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::evals::{
    self as db_evals, EvalDatasetRow, EvalExampleRow, ExperimentRow, NewEvalDataset, NewEvalExample,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::RouteGate;
use crate::response::{OpResult, write_unversioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const NO_CAUSE_SIGNATURE: &str = "Unknown error";
const EXPERIMENT_MAX_PROVIDER_CALLS: i32 = 20;
const EXPERIMENT_MAX_ARM_OUTPUT_UNITS: i32 = 256;

const EVALS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("evals.read"),
};
const EVALS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("evals.write"),
};

fn eval_dataset_view(row: &EvalDatasetRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "description": row.description,
        "workflowId": row.workflow_id,
        "exampleCount": row.example_count,
        "retentionDays": row.retention_days,
        "createdBy": row.created_by,
        "createdAt": format_millis_utc(row.created_at),
    })
}

fn eval_example_view(row: &EvalExampleRow) -> Value {
    json!({
        "id": row.id,
        "workflowId": row.workflow_id,
        "deadLetterId": row.dead_letter_id,
        "failureSignature": scrub_evidence_text(&row.failure_signature),
        "inputContext": scrub_evidence_text(&row.input_context),
        "expectedApproachLabel": row.expected_approach_label,
        "accepted": row.accepted,
        "suggestionMode": row.suggestion_mode,
    })
}

pub(crate) fn experiment_view(row: &ExperimentRow) -> Value {
    let summary: Value = row
        .summary_json
        .as_ref()
        .and_then(|raw| serde_json::from_str::<Value>(raw.0.get()).ok())
        .unwrap_or(Value::Null);
    json!({
        "id": row.id,
        "name": row.name,
        "kind": row.kind,
        "controlRef": row.control_ref,
        "candidateRef": row.candidate_ref,
        "evalDatasetId": row.eval_dataset_id,
        "scorerKind": row.scorer_kind,
        "status": row.status,
        "summary": summary,
        "createdBy": row.created_by,
        "createdAt": format_millis_utc(row.created_at),
        "completedAt": row.completed_at.map(format_millis_utc),
    })
}

pub async fn list_eval_datasets(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        EVALS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(rows) = db_evals::list_eval_datasets(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let datasets: Vec<Value> = rows.iter().map(eval_dataset_view).collect();
    write_unversioned(OpResult::ok(&json!({ "datasets": datasets })))
}

pub async fn create_eval_dataset(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        EVALS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CreateEvalDatasetBody {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        workflow_id: Option<String>,
        #[serde(default)]
        retention_days: Option<i32>,
    }

    let invalid_body = || {
        write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "eval_dataset_name_required",
            "Invalid eval dataset body",
            None,
        ))
    };

    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return invalid_body();
    };
    let Ok(parsed) = serde_json::from_slice::<CreateEvalDatasetBody>(&bytes) else {
        return invalid_body();
    };
    let raw_name = parsed.name.unwrap_or_default();
    let description = parsed.description.unwrap_or_default();
    let workflow_id = parsed.workflow_id.unwrap_or_default();
    let retention_days = parsed.retention_days.unwrap_or(0);

    if raw_name.trim().is_empty()
        || raw_name.len() > 120
        || description.len() > 2000
        || !(0..=3650).contains(&retention_days)
    {
        return invalid_body();
    }
    let name = raw_name.trim().to_owned();

    match db_evals::find_eval_dataset_by_name(pool, &ctx.org_id, &name).await {
        Ok(Some(_)) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "eval_dataset_name_exists",
                "An eval dataset with that name already exists",
                None,
            ));
        }
        Ok(None) => {}
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let workflow_filter = (!workflow_id.is_empty()).then_some(workflow_id.as_str());
    let Ok(eligible) =
        db_evals::query_eligible_feedback_for_eval(pool, &ctx.org_id, workflow_filter).await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let dataset_id = Uuid::new_v4().to_string();
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(String::new());
    let mut examples: Vec<NewEvalExample> = Vec::with_capacity(eligible.len());

    for row in eligible {
        let comment = match row.comment {
            Some(ref raw) => {
                let scrubbed = scrub_evidence_text(raw);
                let (bounded, _) = truncate_prompt(scrubbed.trim(), 4000);
                bounded
            }
            None => String::new(),
        };
        let raw_sig = row.failure_signature.unwrap_or_default();
        let dedup_key = if raw_sig.is_empty() || raw_sig == NO_CAUSE_SIGNATURE {
            if !comment.is_empty() {
                comment.as_str()
            } else {
                raw_sig.as_str()
            }
        } else {
            raw_sig.as_str()
        };
        if seen.contains(dedup_key) {
            continue;
        }
        seen.insert(dedup_key.to_owned());
        examples.push(NewEvalExample {
            id: Uuid::new_v4().to_string(),
            org_id: ctx.org_id.clone(),
            dataset_id: dataset_id.clone(),
            source_feedback_id: row.feedback_id,
            workflow_id: (!row.workflow_id.is_empty()).then_some(row.workflow_id),
            dead_letter_id: (!row.dead_letter_id.is_empty()).then_some(row.dead_letter_id),
            failure_signature: raw_sig,
            input_context: comment,
            expected_approach_label: row.approach_label,
            accepted: true,
            suggestion_mode: row.suggestion_mode,
            created_at: row.accepted_at,
        });
    }

    let Ok(mut tx) = pool.begin().await else {
        return write_unversioned(OpResult::internal_error());
    };
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let new_dataset = NewEvalDataset {
        id: &dataset_id,
        org_id: &ctx.org_id,
        name: &name,
        description: &description,
        workflow_id: workflow_filter,
        example_count: examples.len() as i32,
        retention_days: (retention_days > 0).then_some(retention_days),
        created_by: actor_id,
    };
    if db_evals::insert_eval_dataset_tx(&mut tx, &new_dataset)
        .await
        .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }
    for example in &examples {
        if db_evals::insert_eval_example_tx(&mut tx, example)
            .await
            .is_err()
        {
            return write_unversioned(OpResult::internal_error());
        }
    }
    let Ok(Some(dataset)) = db_evals::get_eval_dataset_tx(&mut tx, &ctx.org_id, &dataset_id).await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    if tx.commit().await.is_err() {
        return write_unversioned(OpResult::internal_error());
    }

    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "name": name,
        "workflowId": workflow_id,
        "exampleCount": examples.len(),
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "eval.dataset.created",
            target_type: Some("eval-dataset"),
            target_id: Some(&dataset_id),
            metadata: &meta,
        },
    )
    .await;

    let payload = json!({ "dataset": eval_dataset_view(&dataset) });
    let mut res = OpResult::ok(&payload);
    res.status = StatusCode::CREATED;
    write_unversioned(res)
}

pub async fn get_eval_dataset(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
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
        EVALS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(Some(dataset)) = db_evals::get_eval_dataset(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "eval_dataset_not_found",
            "Eval dataset not found",
            None,
        ));
    };
    let Ok(rows) = db_evals::list_eval_examples(pool, &ctx.org_id, &dataset.id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let examples: Vec<Value> = rows.iter().map(eval_example_view).collect();
    write_unversioned(OpResult::ok(&json!({
        "dataset": eval_dataset_view(&dataset),
        "examples": examples,
    })))
}

pub async fn export_eval_dataset(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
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
        EVALS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let pairs = query_pairs(&uri);
    let raw_format = query_first(&pairs, "format").unwrap_or("").to_lowercase();
    let format = if raw_format.is_empty() {
        "jsonl"
    } else {
        raw_format.as_str()
    };
    if format != "jsonl" && format != "json" {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "eval_dataset_unknown_format",
            "Unknown format. Use \"jsonl\" or \"json\".",
            None,
        ));
    }

    let Ok(Some(dataset)) = db_evals::get_eval_dataset(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "eval_dataset_not_found",
            "Eval dataset not found",
            None,
        ));
    };
    let Ok(rows) = db_evals::list_eval_examples(pool, &ctx.org_id, &dataset.id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let examples: Vec<Value> = rows.iter().map(eval_example_view).collect();

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "name": dataset.name,
        "format": format,
        "exampleCount": examples.len(),
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "eval.dataset.exported",
            target_type: Some("eval-dataset"),
            target_id: Some(&dataset.id),
            metadata: &meta,
        },
    )
    .await;

    let filename = eval_export_filename(&dataset.name, examples.len(), format);
    let disposition = format!("attachment; filename=\"{filename}\"");
    let disposition_val = HeaderValue::from_str(&disposition)
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));

    if format == "json" {
        let mut bytes = serde_json::to_vec(&json!({
            "dataset": eval_dataset_view(&dataset),
            "examples": examples,
        }))
        .unwrap_or_else(|_| b"{}".to_vec());
        bytes.push(b'\n');
        let mut resp = Response::new(Body::from(bytes));
        *resp.status_mut() = StatusCode::OK;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        resp.headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition_val);
        return resp;
    }

    let mut bytes = Vec::new();
    for example in &examples {
        if let Ok(line) = serde_json::to_vec(example) {
            bytes.extend_from_slice(&line);
            bytes.push(b'\n');
        }
    }
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CONTENT_DISPOSITION, disposition_val);
    resp
}

pub async fn delete_eval_dataset(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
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
        EVALS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(mut tx) = pool.begin().await else {
        return write_unversioned(OpResult::internal_error());
    };
    if db_evals::delete_eval_examples_for_dataset_tx(&mut tx, &ctx.org_id, &id)
        .await
        .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }
    let deleted = match db_evals::delete_eval_dataset_tx(&mut tx, &ctx.org_id, &id).await {
        Ok(count) => count,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    if deleted == 0 {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "eval_dataset_not_found",
            "Eval dataset not found",
            None,
        ));
    }
    if tx.commit().await.is_err() {
        return write_unversioned(OpResult::internal_error());
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let empty_meta = json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "eval.dataset.deleted",
            target_type: Some("eval-dataset"),
            target_id: Some(&id),
            metadata: &empty_meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "ok": true })))
}

pub async fn list_experiments(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        EVALS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(rows) = db_evals::list_experiments(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let views: Vec<Value> = rows.iter().map(experiment_view).collect();
    write_unversioned(OpResult::ok(&json!({
        "experiments": views,
        "limits": {
            "maxProviderCalls": EXPERIMENT_MAX_PROVIDER_CALLS,
            "maxArmOutputUnits": EXPERIMENT_MAX_ARM_OUTPUT_UNITS,
        },
    })))
}

pub async fn get_experiment(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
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
        EVALS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(Some(row)) = db_evals::get_experiment(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "experiment_not_found",
            "Experiment not found",
            None,
        ));
    };
    write_unversioned(OpResult::ok(
        &json!({ "experiment": experiment_view(&row) }),
    ))
}
