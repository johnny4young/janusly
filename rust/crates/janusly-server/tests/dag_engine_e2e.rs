mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use common::*;
use janusly_core::tokenhmac::SigningKeyRing;
use janusly_core::workflow::parse_workflow;
use janusly_server::background_loops::SweepHealthRegistry;
use janusly_server::build_router;
use janusly_server::dag_engine::DagEngine;
use janusly_server::internal_server::{BuildIdentity, InternalServerState, build_internal_router};
use janusly_server::run_engine::{
    RawStartInput, cancel_run_with_result, cancel_waiting_approval, start_run,
};
use serde_json::{Value, json};
use tokio::sync::watch;
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
async fn dag_engine_executes_linear_conditional_fork_join_loop_and_outputs() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("dag-e2e-{}", Uuid::new_v4());
    let engine = DagEngine::new(
        pool.clone(),
        None,
        SigningKeyRing::load(|_| None).expect("dev ring"),
    );

    let wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-{}", Uuid::new_v4()),
        "name": "Rust DAG E2E",
        "nodes": [
            { "id": "prep", "type": "transform", "config": { "mapping": { "name": "{{context.input.name}}", "items": [1, 2, 3] } } },
            { "id": "upper", "type": "tool", "config": { "tool": "text.uppercase", "input": { "value": "{{context.prep.output.name}}" } } },
            { "id": "fork", "type": "parallel_fork", "config": { "branches": [{"label":"a"},{"label":"b"}] } },
            { "id": "branch_a", "type": "loop", "config": { "items": "{{context.prep.output.items}}", "mode": "reduce", "operation": "sum" } },
            { "id": "branch_b", "type": "condition", "config": { "expression": "context.upper.output.result.value === 'JANUSLY'" } },
            { "id": "join", "type": "join", "config": { "sources": { "a": "branch_a", "b": "branch_b" } } },
            { "id": "yes_path", "type": "noop", "config": {} },
            { "id": "no_path", "type": "noop", "config": {} }
        ],
        "edges": [
            { "from": "prep", "to": "upper" },
            { "from": "upper", "to": "fork" },
            { "from": "fork", "to": "branch_a" },
            { "from": "fork", "to": "branch_b" },
            { "from": "branch_a", "to": "join" },
            { "from": "branch_b", "to": "join" },
            { "from": "join", "to": "yes_path", "condition": "context.branch_b.output.result === true" },
            { "from": "join", "to": "no_path", "condition": "context.branch_b.output.result === false" }
        ],
        "outputs": {
            "upper": "{{context.upper.output.result.value}}",
            "sum": "{{context.branch_a.output.value}}"
        }
    });
    let wf = parse_workflow(&serde_json::to_vec(&wf_json).unwrap()).unwrap();
    let run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &org_id,
            workflow: &wf,
            workflow_version_id: "",
            input: Some(json!({ "name": "janusly" })),
            created_by: "test-user",
            started_by: "test-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start_run");

    run_until_settled(&engine, 30).await;

    let (status, output_json): (String, Option<sqlx::types::Json<Value>>) =
        sqlx::query_as("SELECT status, output_json FROM runs WHERE id = $1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "succeeded");
    let out = output_json.unwrap().0;
    assert_eq!(out["upper"], json!("JANUSLY"));
    assert_eq!(out["sum"], json!(6.0));

    let no_status: String = sqlx::query_scalar(
        "SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'no_path'",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(no_status, "skipped");
}

#[tokio::test]
async fn dag_engine_handles_wait_until_router_and_background_worker_pool() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("dag-pool-{}", Uuid::new_v4());
    let engine = DagEngine::new(
        pool.clone(),
        None,
        SigningKeyRing::load(|_| None).expect("dev ring"),
    );

    let wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-{}", Uuid::new_v4()),
        "name": "Router + WaitUntil",
        "nodes": [
            { "id": "route", "type": "router", "config": {
                "candidates": [
                    { "nodeId": "fast", "priority": 10 },
                    { "nodeId": "slow", "priority": 1 }
                ]
            }},
            { "id": "fast", "type": "wait_until", "config": { "until": "2020-01-01T00:00:00Z" } },
            { "id": "slow", "type": "noop", "config": {} },
            { "id": "done", "type": "transform", "config": { "mapping": { "ok": true } } }
        ],
        "edges": [
            { "from": "route", "to": "fast" },
            { "from": "route", "to": "slow" },
            { "from": "fast", "to": "done" }
        ],
        "outputs": { "ok": "{{context.done.output.ok}}" }
    });
    let wf = parse_workflow(&serde_json::to_vec(&wf_json).unwrap()).unwrap();
    let run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &org_id,
            workflow: &wf,
            workflow_version_id: "",
            input: Some(json!({})),
            created_by: "test-user",
            started_by: "test-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start_run");

    let (tx, rx) = watch::channel(false);
    let pool_engine = engine.clone();
    let worker_task = tokio::spawn(async move {
        pool_engine
            .run_workers(rx, 2, Duration::from_millis(50))
            .await;
    });

    let mut final_status = String::new();
    for _ in 0..600 {
        final_status = sqlx::query_scalar("SELECT status FROM runs WHERE id = $1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        if final_status == "succeeded" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = tx.send(true);
    let _ = worker_task.await;

    assert_eq!(final_status, "succeeded");
    let slow_status: String =
        sqlx::query_scalar("SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'slow'")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(slow_status, "skipped");
}

#[tokio::test]
async fn dag_engine_routes_on_error_and_creates_dlq_for_unhandled_failure() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("dag-err-{}", Uuid::new_v4());
    let engine = DagEngine::new(
        pool.clone(),
        None,
        SigningKeyRing::load(|_| None).expect("dev ring"),
    );

    // 1. Handled failure via onError edge -> run succeeds, no DLQ row.
    let handled_wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-{}", Uuid::new_v4()),
        "name": "OnError Handled",
        "nodes": [
            { "id": "boom", "type": "tool", "config": { "tool": "json.parse", "input": { "value": "not-json" } } },
            { "id": "recover", "type": "transform", "config": { "mapping": { "recovered": true } } }
        ],
        "edges": [
            { "from": "boom", "to": "recover", "onError": true }
        ],
        "outputs": { "recovered": "{{context.recover.output.recovered}}" }
    });
    let handled_wf = parse_workflow(&serde_json::to_vec(&handled_wf_json).unwrap()).unwrap();
    let handled_run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &org_id,
            workflow: &handled_wf,
            workflow_version_id: "",
            input: Some(json!({})),
            created_by: "test-user",
            started_by: "test-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start handled run");

    run_until_settled(&engine, 15).await;

    let handled_status: String = sqlx::query_scalar("SELECT status FROM runs WHERE id = $1")
        .bind(&handled_run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(handled_status, "succeeded");
    let handled_dlq: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM dead_letters WHERE run_id = $1")
            .bind(&handled_run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(handled_dlq, 0);

    // 2. Unhandled failure -> run fails, dead_letter + recovery_item created.
    let unhandled_wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-{}", Uuid::new_v4()),
        "name": "Unhandled Failure",
        "nodes": [
            { "id": "boom", "type": "tool", "config": { "tool": "json.parse", "input": { "value": "not-json" } } }
        ],
        "edges": []
    });
    let unhandled_wf = parse_workflow(&serde_json::to_vec(&unhandled_wf_json).unwrap()).unwrap();
    let unhandled_run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &org_id,
            workflow: &unhandled_wf,
            workflow_version_id: "",
            input: Some(json!({})),
            created_by: "test-user",
            started_by: "test-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start unhandled run");

    run_until_settled(&engine, 15).await;

    let unhandled_status: String = sqlx::query_scalar("SELECT status FROM runs WHERE id = $1")
        .bind(&unhandled_run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(unhandled_status, "failed");
    let dlq_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dead_letters WHERE run_id = $1")
        .bind(&unhandled_run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(dlq_count, 1);
    let rec_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM recovery_items ri \
         JOIN dead_letters dl ON dl.id = ri.dead_letter_id \
         WHERE dl.run_id = $1",
    )
    .bind(&unhandled_run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rec_count, 1);
}

#[tokio::test]
async fn dag_engine_executes_subworkflow_and_human_form_signed_resume() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("dag-sub-{}", Uuid::new_v4());
    let ring = SigningKeyRing::load(|_| None).expect("dev ring");
    let engine = DagEngine::new(pool.clone(), None, ring.clone());

    // Ensure organization row exists for FK constraints on workflows/versions.
    sqlx::query("INSERT INTO organizations (id, owner_user_id, name) VALUES ($1, $2, $3)")
        .bind(&org_id)
        .bind("test-user")
        .bind("Subworkflow Test Org")
        .execute(&pool)
        .await
        .unwrap();

    // Create child workflow + version.
    let child_wf_id = format!("wf-child-{}", Uuid::new_v4());
    let child_ver_id = Uuid::new_v4().to_string();
    let child_dag = json!({
        "dslVersion": "1.0",
        "id": &child_wf_id,
        "name": "Child WF",
        "nodes": [
            { "id": "echo", "type": "tool", "config": { "tool": "text.uppercase", "input": { "value": "{{context.input.msg}}" } } }
        ],
        "edges": [],
        "outputs": { "loud": "{{context.echo.output.result.value}}" }
    });
    sqlx::query("INSERT INTO workflows (id, org_id, name) VALUES ($1, $2, $3)")
        .bind(&child_wf_id)
        .bind(&org_id)
        .bind("Child WF")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) \
         VALUES ($1, $2, $3, 1, $4)",
    )
    .bind(&child_ver_id)
    .bind(&org_id)
    .bind(&child_wf_id)
    .bind(sqlx::types::Json(&child_dag))
    .execute(&pool)
    .await
    .unwrap();

    // Parent workflow: human_form -> subworkflow -> output.
    let parent_wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-parent-{}", Uuid::new_v4()),
        "name": "Parent WF",
        "nodes": [
            { "id": "form", "type": "human_form", "config": {
                "title": "Provide message",
                "schema": {
                    "type": "object",
                    "properties": { "msg": { "type": "string" } },
                    "required": ["msg"]
                }
            }},
            { "id": "call_child", "type": "subworkflow", "config": {
                "workflowId": &child_wf_id,
                "input": { "msg": "{{context.form.output.msg}}" }
            }}
        ],
        "edges": [
            { "from": "form", "to": "call_child" }
        ],
        "outputs": {
            "final": "{{context.call_child.output.loud}}"
        }
    });
    let parent_wf = parse_workflow(&serde_json::to_vec(&parent_wf_json).unwrap()).unwrap();
    let parent_run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &org_id,
            workflow: &parent_wf,
            workflow_version_id: "",
            input: Some(json!({})),
            created_by: "test-user",
            started_by: "test-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start parent run");

    run_until_settled(&engine, 10).await;

    // Human form should now be waiting with a signed resume token.
    let (form_status, token): (String, Option<String>) = sqlx::query_as(
        "SELECT status, state_json #>> '{waiting,resumeToken}' \
         FROM run_nodes WHERE run_id = $1 AND node_id = 'form'",
    )
    .bind(&parent_run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(form_status, "waiting");
    let token = token.expect("signed resumeToken");
    assert!(!token.is_empty());

    // Resume the human_form node using the real run_engine::resume_run path.
    let mut resume_input = serde_json::Map::new();
    resume_input.insert("msg".to_owned(), json!("hello subworkflow"));
    janusly_server::run_engine::resume_run_as(
        &pool,
        &ring,
        &parent_run_id,
        "form",
        Some(&resume_input),
        &token,
        "test-user",
    )
    .await
    .ok()
    .expect("resume human_form");

    // Step through subworkflow launch -> child execution -> parent notification -> parent settle.
    run_until_settled(&engine, 25).await;

    let (parent_status, parent_out): (String, Option<sqlx::types::Json<Value>>) =
        sqlx::query_as("SELECT status, output_json FROM runs WHERE id = $1")
            .bind(&parent_run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(parent_status, "succeeded");
    assert_eq!(parent_out.unwrap().0["final"], json!("HELLO SUBWORKFLOW"));

    let traces: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT DISTINCT trace_id FROM runs WHERE id = $1 OR parent_run_id = $1",
    )
    .bind(&parent_run_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        matches!(&traces[..], [Some(_)]),
        "the child keeps the trace id of its parent: {traces:?}"
    );
}

#[tokio::test]
async fn dag_engine_executes_ai_fallback_agent_multi_agent_and_router_llm() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("dag-ai-{}", Uuid::new_v4());
    let engine = DagEngine::new(
        pool.clone(),
        None,
        SigningKeyRing::load(|_| None).expect("dev ring"),
    );

    let wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-{}", Uuid::new_v4()),
        "name": "AI + Agent + MultiAgent + RouterLLM",
        "nodes": [
            { "id": "summarize", "type": "ai", "config": {
                "prompt": "Summarize {{context.input.topic}}",
                "outputSchema": { "type": "object", "properties": { "summary": { "type": "string" } }, "required": ["summary"] }
            }},
            { "id": "solo", "type": "agent", "config": {
                "name": "solo_agent",
                "planner": "rules",
                "goal": "uppercase text",
                "value": "{{context.input.topic}}"
            }},
            { "id": "crew", "type": "multi_agent", "config": {
                "mode": "sequential",
                "aggregation": "last",
                "agents": [
                    { "name": "first", "planner": "rules", "goal": "uppercase step 1", "value": "alpha" },
                    { "name": "second", "planner": "rules", "goal": "uppercase {{previousAgents.0.result.finalAnswer}}", "value": "{{previousAgents.0.result.finalAnswer}}" }
                ]
            }},
            { "id": "route", "type": "router_llm", "config": {
                "prompt": "Pick best path",
                "candidates": [
                    { "nodeId": "win", "priority": 10 },
                    { "nodeId": "lose", "priority": 1 }
                ]
            }},
            { "id": "win", "type": "noop", "config": {} },
            { "id": "lose", "type": "noop", "config": {} }
        ],
        "edges": [
            { "from": "summarize", "to": "solo" },
            { "from": "solo", "to": "crew" },
            { "from": "crew", "to": "route" },
            { "from": "route", "to": "win" },
            { "from": "route", "to": "lose" }
        ],
        "outputs": {
            "aiMode": "{{context.summarize.output.mode}}",
            "soloAnswer": "{{context.solo.output.finalAnswer}}",
            "crewAnswer": "{{context.crew.output.finalAnswer}}"
        }
    });
    let wf = parse_workflow(&serde_json::to_vec(&wf_json).unwrap()).unwrap();
    let run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &org_id,
            workflow: &wf,
            workflow_version_id: "",
            input: Some(json!({ "topic": "billing" })),
            created_by: "test-user",
            started_by: "test-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start ai run");

    run_until_settled(&engine, 25).await;

    let (status, out_opt): (String, Option<sqlx::types::Json<Value>>) =
        sqlx::query_as("SELECT status, output_json FROM runs WHERE id = $1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "succeeded");
    let out = out_opt.unwrap().0;
    assert_eq!(out["aiMode"], json!("fallback"));
    assert_eq!(out["soloAnswer"], json!("BILLING"));
    assert_eq!(out["crewAnswer"], json!("ALPHA"));

    let lose_status: String =
        sqlx::query_scalar("SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'lose'")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(lose_status, "skipped");
}

#[tokio::test]
async fn dag_engine_executes_pdf_sheet_and_tool_approval_pause_resume() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let _store = local_store();
    let org_id = format!("dag-tools-{}", Uuid::new_v4());
    let ring = SigningKeyRing::load(|_| None).expect("dev ring");
    let engine = DagEngine::new(pool.clone(), None, ring);

    let wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-{}", Uuid::new_v4()),
        "name": "PDF + Sheet + Tool Approval",
        "nodes": [
            { "id": "make_pdf", "type": "tool", "config": {
                "tool": "pdf.generate",
                "input": {
                    "template": "# Invoice {{inv}}\n\nTotal: **{{total}}**",
                    "variables": { "inv": "INV-42", "total": "$99" },
                    "filename": "inv-42.pdf"
                }
            }},
            { "id": "log_sheet", "type": "tool", "config": {
                "tool": "sheet.append",
                "requireApproval": true,
                "input": {
                    "name": format!("ledger-{}", Uuid::new_v4()),
                    "rows": [
                        { "invoice": "INV-42", "amount": 99 }
                    ]
                }
            }}
        ],
        "edges": [
            { "from": "make_pdf", "to": "log_sheet" }
        ],
        "outputs": {
            "pdfKey": "{{context.make_pdf.output.result.key}}",
            "appended": "{{context.log_sheet.output.result.appendedRows}}"
        }
    });
    let wf = parse_workflow(&serde_json::to_vec(&wf_json).unwrap()).unwrap();
    let run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &org_id,
            workflow: &wf,
            workflow_version_id: "",
            input: Some(json!({})),
            created_by: "requester-user",
            started_by: "requester-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start tools run");

    run_until_settled(&engine, 15).await;

    // `log_sheet` should pause waiting for human tool approval.
    let (sheet_status, approval_id, digest): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, state_json #>> '{waiting,approvalId}', state_json #>> '{waiting,paramsDigest}' \
             FROM run_nodes WHERE run_id = $1 AND node_id = 'log_sheet'",
        )
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sheet_status, "waiting");
    let approval_id = approval_id.expect("approvalId");
    let digest = digest.expect("paramsDigest");

    // Approver approves tool call -> node requeues and completes.
    janusly_server::run_engine::decide_tool_approval(
        &pool,
        &org_id,
        &approval_id,
        "approver-user",
        &digest,
        janusly_server::run_engine::TOOL_APPROVAL_APPROVED,
    )
    .await
    .ok()
    .expect("approve tool call");

    run_until_settled(&engine, 15).await;

    let (status, out_opt): (String, Option<sqlx::types::Json<Value>>) =
        sqlx::query_as("SELECT status, output_json FROM runs WHERE id = $1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "succeeded");
    let out = out_opt.unwrap().0;
    assert!(out["pdfKey"].as_str().unwrap().ends_with("inv-42.pdf"));
    assert_eq!(out["appended"], json!(1));
}

#[tokio::test]
async fn dag_engine_dispatches_alert_with_cooldown_and_trips_circuit_breaker() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("dag-brk-{}", Uuid::new_v4());
    let engine = DagEngine::new(
        pool.clone(),
        None,
        SigningKeyRing::load(|_| None).expect("dev ring"),
    );

    sqlx::query("INSERT INTO organizations (id, owner_user_id, name) VALUES ($1, $2, $3)")
        .bind(&org_id)
        .bind("test-user")
        .bind("Breaker Test Org")
        .execute(&pool)
        .await
        .unwrap();

    let wf_id = format!("wf-brk-{}", Uuid::new_v4());
    let wf_ver_id = Uuid::new_v4().to_string();
    let wf_json = json!({
        "dslVersion": "1.0",
        "id": &wf_id,
        "name": "Breaker WF",
        "recovery": { "circuitBreaker": 2 },
        "nodes": [
            { "id": "boom", "type": "tool", "config": { "tool": "json.parse", "input": { "value": "{bad" } } }
        ],
        "edges": []
    });
    sqlx::query("INSERT INTO workflows (id, org_id, name) VALUES ($1, $2, $3)")
        .bind(&wf_id)
        .bind(&org_id)
        .bind("Breaker WF")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) \
         VALUES ($1, $2, $3, 1, $4)",
    )
    .bind(&wf_ver_id)
    .bind(&org_id)
    .bind(&wf_id)
    .bind(sqlx::types::Json(&wf_json))
    .execute(&pool)
    .await
    .unwrap();

    // Seed an enabled alert policy for dlq.entry_created (using an unsupported channel type
    // so delivery settles cleanly without external network calls).
    let policy_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO alert_policies (id, org_id, name, trigger, parameters, channels, cooldown_seconds, enabled) \
         VALUES ($1, $2, 'DLQ Watch', 'dlq.entry_created', '{}'::jsonb, $3, 900, true)",
    )
    .bind(&policy_id)
    .bind(&org_id)
    .bind(sqlx::types::Json(json!([{ "type": "email", "params": {} }])))
    .execute(&pool)
    .await
    .unwrap();

    let wf = parse_workflow(&serde_json::to_vec(&wf_json).unwrap()).unwrap();
    for _ in 0..2 {
        let _run_id = start_run(
            &pool,
            RawStartInput {
                org_id: &org_id,
                workflow: &wf,
                workflow_version_id: &wf_ver_id,
                input: Some(json!({})),
                created_by: "test-user",
                started_by: "test-user",
                service_principal: "",
                replay_mode: "",
                trigger_event_id: "",
                idempotency_key: "",
                idempotency_request_hash: "",
                idempotency_actor: "",
                workflow_rollout_id: "",
                workflow_rollout_variant: "",
                source_trigger_event_id: "",
                rerun: None,
                draft_test: None,
            },
        )
        .await
        .expect("start failing run");
        run_until_settled(&engine, 10).await;
    }

    // Cooldown dedupe holds the dedupe key so only 1 alert_dispatches row exists across both runs.
    let dispatch_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM alert_dispatches WHERE org_id = $1 AND policy_id = $2",
    )
    .bind(&org_id)
    .bind(&policy_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(dispatch_count, 1);

    // After 2 consecutive failures, circuit breaker pauses the workflow + writes audit log.
    let wf_status: String =
        sqlx::query_scalar("SELECT status FROM workflows WHERE org_id = $1 AND id = $2")
            .bind(&org_id)
            .bind(&wf_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(wf_status, "paused_circuit_breaker");

    let audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_logs \
         WHERE org_id = $1 AND target_id = $2 AND action = 'workflow.circuit_breaker.tripped'",
    )
    .bind(&org_id)
    .bind(&wf_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit_count, 1);
}

#[tokio::test]
async fn background_loops_schedule_reaper_retention_and_supervisor_drain() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("bg-loop-{}", Uuid::new_v4());
    let ring = SigningKeyRing::load(|_| None).expect("dev ring");
    let engine = DagEngine::new(pool.clone(), None, ring);

    sqlx::query("INSERT INTO organizations (id, owner_user_id, name) VALUES ($1, $2, $3)")
        .bind(&org_id)
        .bind("test-user")
        .bind("BG Loop Org")
        .execute(&pool)
        .await
        .unwrap();

    // 1. Schedule sweep fires due schedule entry -> creates run and advances next_fire_at.
    let wf_id = format!("wf-sched-{}", Uuid::new_v4());
    let ver_id = Uuid::new_v4().to_string();
    let wf_json = json!({
        "dslVersion": "1.0",
        "id": &wf_id,
        "name": "Scheduled WF",
        "nodes": [{ "id": "tick", "type": "schedule", "config": { "cronExpression": "*/5 * * * *" } }],
        "edges": []
    });
    sqlx::query("INSERT INTO workflows (id, org_id, name) VALUES ($1, $2, $3)")
        .bind(&wf_id)
        .bind(&org_id)
        .bind("Scheduled WF")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) \
         VALUES ($1, $2, $3, 1, $4)",
    )
    .bind(&ver_id)
    .bind(&org_id)
    .bind(&wf_id)
    .bind(sqlx::types::Json(&wf_json))
    .execute(&pool)
    .await
    .unwrap();
    let sched_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO schedule_entries (id, org_id, workflow_id, workflow_version_id, node_id, cron_expression, enabled, next_fire_at) \
         VALUES ($1, $2, $3, $4, 'tick', '*/5 * * * *', true, now() - interval '1 minute')",
    )
    .bind(&sched_id)
    .bind(&org_id)
    .bind(&wf_id)
    .bind(&ver_id)
    .execute(&pool)
    .await
    .unwrap();

    let (fired, _dropped) = janusly_server::background_loops::sweep_due_schedules_once(&pool)
        .await
        .expect("schedule sweep");
    assert!(fired >= 1);
    let last_run_id: Option<String> =
        sqlx::query_scalar("SELECT last_run_id FROM schedule_entries WHERE id = $1")
            .bind(&sched_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    // A schedule left behind would fire into the queue of a later test.
    sqlx::query("DELETE FROM schedule_entries WHERE org_id = $1")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    let run_id = last_run_id.expect("scheduled run id");

    // 2. Stalled-node reaper reaps a node stuck in running past threshold into DLQ.
    sqlx::query(
        "UPDATE run_nodes SET status = 'running', started_at = now() - interval '30 minutes', \
                              heartbeat_at = now() - interval '30 minutes' \
         WHERE run_id = $1 AND node_id = 'tick'",
    )
    .bind(&run_id)
    .execute(&pool)
    .await
    .unwrap();

    let reaped = janusly_server::background_loops::reap_stalled_nodes_once(
        &engine,
        Duration::from_secs(600),
        50,
    )
    .await
    .expect("reap stalled");
    assert!(reaped >= 1);
    let dlq_code: String = sqlx::query_scalar(
        "SELECT error_json->>'code' FROM dead_letters WHERE run_id = $1 AND node_id = 'tick'",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(dlq_code, "worker_stalled");

    // 3. Retention sweep cleans expired rate_limit_windows and tombstoned workflows.
    let dead_wf_id = format!("wf-dead-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO workflows (id, org_id, name, deleted_at) \
         VALUES ($1, $2, 'Tombstone', now() - interval '40 days')",
    )
    .bind(&dead_wf_id)
    .bind(&org_id)
    .execute(&pool)
    .await
    .unwrap();
    let (_running, stopping) = tokio::sync::watch::channel(false);
    let counts = janusly_server::retention::sweep(&pool, 30, &stopping)
        .await
        .expect("retention sweep");
    assert!(counts.workflows_purged >= 1);

    // 4. Supervisor starts all 12 loops + GateHub and drains cleanly on shutdown.
    let supervisor = janusly_server::background_loops::BackgroundSupervisor::start_all(
        pool.clone(),
        pool.clone(),
        engine,
        janusly_server::background_loops::SupervisorConfig {
            worker_concurrency: 1,
            poll_interval: Duration::from_millis(100),
            enable_gate_hub: true,
            ..Default::default()
        },
    );
    // The calibration interval is a day, so only a pass at startup shows up here.
    let mut calibrated = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sweeps = supervisor.sweeps.snapshot();
        calibrated = sweeps
            .get("confidence-calibration")
            .is_some_and(|sweep| sweep.last_success_unix.is_some());
        if calibrated {
            break;
        }
    }
    supervisor.shutdown().await;
    assert!(calibrated, "calibration did not run at startup");
}

#[tokio::test]
async fn background_loops_calibration_and_memory_consent_purge() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("bg-cal-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO organizations (id, owner_user_id, name) VALUES ($1, $2, $3)")
        .bind(&org_id)
        .bind("test-user")
        .bind("Calibration Org")
        .execute(&pool)
        .await
        .unwrap();

    // Seed 12 feedback rows so calibration fits a monotonic curve.
    for i in 0..12 {
        let conf = 40 + i * 5;
        let accepted = i >= 4;
        sqlx::query(
            "INSERT INTO recovery_feedback (id, org_id, dead_letter_id, workflow_id, suggestion_mode, approach_label, accepted, raw_confidence) \
             VALUES ($1, $2, $3, 'wf-1', 'deterministic', 'retry_backoff', $4, $5)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&org_id)
        .bind(Uuid::new_v4().to_string())
        .bind(accepted)
        .bind(conf)
        .execute(&pool)
        .await
        .unwrap();
    }

    let written = janusly_server::background_loops::run_calibration_sweep_once(&pool)
        .await
        .expect("calibration sweep");
    assert!(written >= 1);
    let sample_size: i32 = sqlx::query_scalar(
        "SELECT sample_size FROM confidence_calibrations WHERE org_id = $1 AND approach_label = 'retry_backoff'",
    )
    .bind(&org_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(sample_size, 12);

    // Seed revoked memory consent + memory entry and run purge sweep.
    sqlx::query(
        "INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type, updated_at) \
         VALUES ($1, $2, 'memory.enabled', 'false'::jsonb, 'ai', 'memory', 'boolean', now() - interval '10 days')",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&org_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO memory_entries (id, org_id, kind, content, embedding, embedding_provider, embedding_model, embedding_dimension, retain_until) \
         VALUES ($1, $2, 'run_summary', 'old summary', array_fill(0.0::float4, ARRAY[1024])::vector, 'test', 'test', 1024, now() + interval '30 days')",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&org_id)
    .execute(&pool)
    .await
    .unwrap();

    let purged_orgs = janusly_server::background_loops::sweep_memory_consent_purges_once(
        &pool,
        Duration::from_secs(7 * 24 * 3600),
    )
    .await
    .expect("memory purge");
    assert!(purged_orgs >= 1);
    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_entries WHERE org_id = $1")
            .bind(&org_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);

    // Exercise reconciler, run-summary, auto-healing, and upstream poller SQL paths cleanly.
    let _ = janusly_server::background_loops::reconcile_subworkflow_terminals_once(&pool)
        .await
        .expect("subworkflow reconciler");
    let _ = janusly_server::background_loops::process_run_summary_memory_once(&pool)
        .await
        .expect("run summary memory");
    let _ = janusly_server::run_engine::sweep_auto_healing(&common::app_state(&pool), &pool)
        .await
        .expect("auto healing");
    let _ = janusly_server::upstream_poller::sweep(&pool, &mut Default::default())
        .await
        .expect("upstream health");
}

#[tokio::test]
async fn dag_worker_sql_retire_semantic_outcome_and_auto_healing_evidence() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("org-sql-fix-{}", Uuid::new_v4());
    let wf_id = Uuid::new_v4().to_string();
    let ver_id = Uuid::new_v4().to_string();
    let run_id = Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO workflows (id, org_id, name, status) VALUES ($1, $2, 'sql-fix-wf', 'published')",
    )
    .bind(&wf_id)
    .bind(&org_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) \
         VALUES ($1, $2, $3, 1, '{\"id\":\"wf\",\"nodes\":[],\"edges\":[]}'::jsonb)",
    )
    .bind(&ver_id)
    .bind(&org_id)
    .bind(&wf_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO runs (id, org_id, workflow_id, workflow_version_id, status, trigger_kind, input_json, validation_evidence_level) \
         VALUES ($1, $2, $3, $4, 'running', 'manual', '{}'::jsonb, 'live_verified')",
    )
    .bind(&run_id)
    .bind(&org_id)
    .bind(&wf_id)
    .bind(&ver_id)
    .execute(&pool)
    .await
    .unwrap();

    // 1. retire_tool_approvals_tx updates tool_approval_requests without violating CHECK constraints.
    let approval_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO tool_approval_requests (id, org_id, run_id, node_id, tool, params_json, params_digest, requester_ids, status, expires_at) \
         VALUES ($1, $2, $3, 'n1', 'slack.post', '{}'::jsonb, 'digest-1', ARRAY['user-1']::text[], 'pending', now() + interval '1 hour')",
    )
    .bind(&approval_id)
    .bind(&org_id)
    .bind(&run_id)
    .execute(&pool)
    .await
    .unwrap();

    let mut tx = pool.begin().await.unwrap();
    janusly_db::dag_worker::retire_tool_approvals_tx(&mut tx, &run_id, "n1")
        .await
        .expect("retire_tool_approvals_tx must succeed against tool_approval_requests");

    // 2. Semantic recovery case uses 'semantic_violation' and set_run_semantic_outcome_tx succeeds.
    let case_id = Uuid::new_v4().to_string();
    janusly_db::dag_worker::insert_semantic_recovery_case_tx(
        &mut tx,
        &case_id,
        &org_id,
        &run_id,
        Some(&wf_id),
        &ver_id,
        "det-1",
        "n1",
        "schema",
        "quarantine",
        "bad output",
        &serde_json::json!({}),
        "contained",
    )
    .await
    .expect("insert_semantic_recovery_case_tx");
    let counts = janusly_db::dag_worker::count_run_semantic_cases_tx(&mut tx, &org_id, &run_id)
        .await
        .expect("count_run_semantic_cases_tx");
    assert_eq!(counts.total, 1);
    assert_eq!(counts.open_quarantines, 1);

    janusly_db::dag_worker::set_run_semantic_outcome_tx(&mut tx, &run_id, true, "quarantined", 1)
        .await
        .expect("set_run_semantic_outcome_tx must not reference nonexistent runs.updated_at");
    tx.commit().await.unwrap();

    let (approval_status, consumed): (String, bool) = sqlx::query_as(
        "SELECT status, consumed_at IS NOT NULL FROM tool_approval_requests WHERE id = $1",
    )
    .bind(&approval_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(approval_status, "expired");
    assert!(consumed);

    let case_source: String = sqlx::query_scalar("SELECT source FROM recovery_cases WHERE id = $1")
        .bind(&case_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(case_source, "semantic_violation");

    // 3. sweep_auto_healing_once copies validation_evidence_level when promoting.
    let val_run_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO runs (id, org_id, workflow_id, workflow_version_id, status, trigger_kind, input_json, validation_evidence_level) \
         VALUES ($1, $2, $3, $4, 'succeeded', 'manual', '{}'::jsonb, 'live_verified')",
    )
    .bind(&val_run_id)
    .bind(&org_id)
    .bind(&wf_id)
    .bind(&ver_id)
    .execute(&pool)
    .await
    .unwrap();
    let dl_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO dead_letters (id, org_id, run_id, node_id, attempt, workflow_json, node_json, error_json) \
         VALUES ($1, $2, $3, 'n1', 1, '{}'::jsonb, '{}'::jsonb, '{}'::jsonb)",
    )
    .bind(&dl_id)
    .bind(&org_id)
    .bind(&run_id)
    .execute(&pool)
    .await
    .unwrap();
    let heal_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO auto_healing_runs (id, org_id, dead_letter_id, signature, status, validation_run_id, loop_attempt_count) \
         VALUES ($1, $2, $3, 'sig-1', 'validating', $4, 1)",
    )
    .bind(&heal_id)
    .bind(&org_id)
    .bind(&dl_id)
    .bind(&val_run_id)
    .execute(&pool)
    .await
    .unwrap();

    let swept = janusly_server::run_engine::sweep_auto_healing(&common::app_state(&pool), &pool)
        .await
        .expect("sweep_auto_healing_once");
    assert!(swept.promoted >= 1);

    let (heal_status, evidence): (String, Option<String>) = sqlx::query_as(
        "SELECT status, validation_evidence_level FROM auto_healing_runs WHERE id = $1",
    )
    .bind(&heal_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(heal_status, "validated");
    assert_eq!(evidence.as_deref(), Some("live_verified"));

    // 4. sso_connections enforces global uniqueness on (provider, provider_connection_id).
    let shared_conn_id = format!("conn_{}", Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO sso_connections (id, org_id, provider, provider_connection_id, status, enforced_sso) \
         VALUES ($1, $2, 'workos', $3, 'active', false)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&org_id)
    .bind(&shared_conn_id)
    .execute(&pool)
    .await
    .expect("first org registers workos connection");

    let other_org = format!("org-sso-dup-{}", Uuid::new_v4());
    let dup_err = sqlx::query(
        "INSERT INTO sso_connections (id, org_id, provider, provider_connection_id, status, enforced_sso) \
         VALUES ($1, $2, 'workos', $3, 'active', false)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&other_org)
    .bind(&shared_conn_id)
    .execute(&pool)
    .await
    .expect_err("second org must not register the same workos provider_connection_id");
    assert!(
        dup_err
            .to_string()
            .contains("sso_connections_provider_conn_id_idx")
    );

    // 5. enqueue_run_summary_memory_job_if_enabled_tx respects memory.enabled consent.
    let mem_run_id = Uuid::new_v4().to_string();
    let mut tx2 = pool.begin().await.unwrap();
    let inserted_off = janusly_db::background_loops::enqueue_run_summary_memory_job_if_enabled_tx(
        &mut tx2,
        &org_id,
        &mem_run_id,
    )
    .await
    .unwrap();
    assert_eq!(inserted_off, 0);
    sqlx::query(
        "INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type, updated_at) \
         VALUES ($1, $2, 'memory.enabled', 'true'::jsonb, 'ai', 'memory', 'boolean', now())",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&org_id)
    .execute(&mut *tx2)
    .await
    .unwrap();
    let inserted_on = janusly_db::background_loops::enqueue_run_summary_memory_job_if_enabled_tx(
        &mut tx2,
        &org_id,
        &mem_run_id,
    )
    .await
    .unwrap();
    assert_eq!(inserted_on, 1);
    tx2.commit().await.unwrap();

    // 6. for_each loop persists run_loop_items, loop_item_count, and loop_config_digest.
    let _guard = DB_QUEUE_LOCK.lock().await;
    let loop_org = format!("org-loop-ckpt-{}", Uuid::new_v4());
    let loop_wf_json = json!({
        "dslVersion": "1.0",
        "id": format!("wf-loop-ckpt-{}", Uuid::new_v4()),
        "name": "Loop Checkpoint WF",
        "nodes": [
            {
                "id": "batch",
                "type": "loop",
                "config": {
                    "mode": "for_each",
                    "items": ["alpha", "beta"],
                    "tool": "text.uppercase",
                    "input": { "value": "{{item}}" }
                }
            }
        ],
        "edges": []
    });
    let loop_wf = parse_workflow(&serde_json::to_vec(&loop_wf_json).unwrap()).unwrap();
    let loop_run_id = start_run(
        &pool,
        RawStartInput {
            org_id: &loop_org,
            workflow: &loop_wf,
            workflow_version_id: "",
            input: Some(json!({})),
            created_by: "test-user",
            started_by: "test-user",
            service_principal: "",
            replay_mode: "",
            trigger_event_id: "",
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: "",
            workflow_rollout_variant: "",
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    .expect("start for_each run");

    let engine = DagEngine::new(
        pool.clone(),
        None,
        SigningKeyRing::load(|_| None).expect("dev ring"),
    );
    run_until_settled(&engine, 20).await;

    let (item_count, digest): (Option<i32>, Option<String>) = sqlx::query_as(
        "SELECT loop_item_count, loop_config_digest FROM run_nodes WHERE run_id = $1 AND node_id = 'batch'",
    )
    .bind(&loop_run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(item_count, Some(2));
    assert!(digest.as_deref().is_some_and(|d| !d.is_empty()));

    let loop_items =
        janusly_db::dag_worker::list_run_loop_items(&pool, &loop_org, &loop_run_id, "batch")
            .await
            .unwrap();
    assert_eq!(loop_items.len(), 2);
    assert!(loop_items.iter().all(|r| r.status == "succeeded"));
}

#[tokio::test]
async fn replaying_a_dead_letter_sends_the_incident_alert() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = common::engine(&pool);
    let org_id = format!("replay-alert-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO alert_policies (id, org_id, name, trigger, channels) VALUES ($1, $1, 'a', 'recovery_item.created', '[]')")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    let node = json!([{ "id": "n", "type": "condition", "config": {} }]);
    common::start(&pool, &org_id, node, json!([]), "").await;
    run_until_settled(&engine, 3).await;
    let dead_letter: String = sqlx::query_scalar("SELECT id FROM dead_letters WHERE org_id = $1")
        .bind(&org_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    janusly_server::run_engine::redrive_dead_letter_with_options(
        &pool,
        None,
        &org_id,
        &dead_letter,
        Default::default(),
    )
    .await
    .unwrap();
    let alerts: Vec<(String, String)> = sqlx::query_as(
        "SELECT dedupe_key, trigger_payload ->> 'severity' FROM alert_dispatches WHERE org_id = $1",
    )
    .bind(&org_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(alerts, [(format!("item:{dead_letter}"), "p3".to_owned())]);
}

async fn scrape(pool: &sqlx::PgPool) -> String {
    let internal = build_internal_router(InternalServerState {
        identity: BuildIdentity::from_parts(
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ),
        instance_id: "test".to_owned(),
        api_pool: Some(pool.clone()),
        worker_pool: Some(pool.clone()),
        limiter: None,
        sweeps: SweepHealthRegistry::default(),
    });
    let request = Request::builder().uri("/metrics").body(Body::empty());
    let response = internal.oneshot(request.unwrap()).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20).await;
    String::from_utf8(body.unwrap().to_vec()).unwrap()
}

fn sample(text: &str, series: &str) -> i64 {
    let value = text.lines().find_map(|line| line.strip_prefix(series));
    let value = value.unwrap_or_else(|| panic!("{series} is missing\n{text}"));
    value.trim().parse().unwrap()
}

#[tokio::test]
async fn a_cancelled_run_is_counted_whichever_way_it_was_cancelled() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine_with_state(&pool);
    let org_id = format!("cancelled-{}", Uuid::new_v4());
    let ask = json!([{ "id": "ask", "type": "approval", "config": {} }]);
    let mut runs = Vec::new();
    for _ in 0..2 {
        runs.push(start(&pool, &org_id, ask.clone(), json!([]), "").await);
    }
    run_until_settled(&engine, 5).await;
    let series = "janusly_runs_terminal_total{status=\"cancelled\"}";
    let before = sample(&scrape(&pool).await, series);
    let by_run = cancel_run_with_result(&pool, &runs[0], "tester", None).await;
    assert!(by_run.is_ok());
    let by_approval = cancel_waiting_approval(&pool, &runs[1], "ask", "tester", None).await;
    assert!(by_approval.is_ok());
    assert_eq!(sample(&scrape(&pool).await, series), before + 2);
}

#[tokio::test]
async fn a_step_that_waits_for_its_next_attempt_is_not_queued_work() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = format!("backoff-{}", Uuid::new_v4());
    let nodes = json!([
        { "id": "a", "type": "noop", "config": {} },
        { "id": "b", "type": "noop", "config": {} }
    ]);
    let depth = async || {
        let text = scrape(&pool).await;
        ["queued", "retry_backoff"]
            .map(|state| sample(&text, &format!("janusly_queue_depth{{state=\"{state}\"}}")))
    };
    let [queued, parked] = depth().await;
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    assert_eq!(depth().await, [queued + 2, parked]);
    sqlx::query("INSERT INTO run_wakeups (run_node_id, wake_at, reason) SELECT id, now() + interval '1 hour', 'retry' FROM run_nodes WHERE run_id = $1 AND node_id = 'a'")
        .bind(&run_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(depth().await, [queued + 1, parked + 1]);
    let cancelled = cancel_run_with_result(&pool, &run_id, "tester", None).await;
    assert!(cancelled.is_ok());
    assert_eq!(depth().await, [queued, parked]);
}

#[tokio::test]
async fn a_blocked_database_costs_a_scrape_only_the_queue_series() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE run_nodes, dead_letters IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let text = scrape(&pool).await;
    let elapsed = started.elapsed();
    lock.rollback().await.unwrap();
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
    assert!(!text.contains("janusly_queue_depth"));
    assert!(text.contains("janusly_runs_terminal_total"), "{text}");
    assert!(scrape(&pool).await.contains("janusly_queue_depth"));
}

#[tokio::test]
async fn the_metrics_feed_every_shipped_alert_and_dashboard() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine_with_state(&pool);
    let org_id = format!("metrics-{}", Uuid::new_v4());
    let nodes = json!([
        { "id": "ok", "type": "tool", "config": { "tool": "text.uppercase", "input": { "value": "a" } } },
        { "id": "bad", "type": "tool", "config": { "tool": "no.such.tool" } }
    ]);
    start(&pool, &org_id, nodes, json!([]), "").await;
    run_until_settled(&engine, 5).await;

    let state = app_state(&pool);
    let request = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
    build_router(state)
        .oneshot(request("/no/such/page"))
        .await
        .unwrap();
    let sweeps = SweepHealthRegistry::default();
    sweeps.record_pass("retention", std::time::Instant::now(), None);
    sweeps.record_pass("auto-healing", std::time::Instant::now(), Some("down"));
    let internal = build_internal_router(InternalServerState {
        identity: BuildIdentity::from_env(),
        instance_id: "test".to_owned(),
        api_pool: Some(pool.clone()),
        worker_pool: Some(pool.clone()),
        limiter: None,
        sweeps,
    });
    let response = internal.oneshot(request("/metrics")).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    let shipped = concat!(
        include_str!("../../../../deploy/observability/prometheus/rules.yml"),
        include_str!("../../../../deploy/observability/grafana/dashboards/janusly-operations.json"),
    );
    let names = regex::Regex::new(r"\b(janusly|workflow_queue|process)_[a-z_]+(_total|_seconds|_bucket|_buckets|_depth|_letters|_connections|_jobs)\b").unwrap();
    for name in names.find_iter(shipped).map(|found| found.as_str()) {
        // SQLx has no counter for a pool that ran empty.
        let known_gap = name == "janusly_db_pool_acquires_total";
        let exported = text.lines().any(|line| {
            line.strip_prefix(name)
                .is_some_and(|rest| rest.starts_with(['{', ' ']))
        });
        assert!(exported || known_gap, "{name} is not exported");
    }
    for line in [
        "janusly_node_completions_total{outcome=\"failed\"}",
        "janusly_node_completions_total{outcome=\"succeeded\"}",
        "janusly_runs_terminal_total{status=\"failed\"}",
        "janusly_queue_depth{state=\"queued\"}",
        "janusly_http_requests_total{pattern=\"other\",status=\"404\"}",
        "janusly_node_execution_seconds_bucket{node_type=\"tool\",le=\"+Inf\"}",
        "janusly_sweep_failures_total{sweep=\"auto-healing\"} 1",
        "janusly_sweep_failures_total{sweep=\"upstream-health\"} 0",
        "janusly_sweep_last_success_timestamp_seconds{sweep=\"retention\"}",
    ] {
        assert!(text.contains(line), "{line} is missing\n{text}");
    }
    let never = "janusly_sweep_last_success_timestamp_seconds{sweep=\"auto-healing\"}";
    assert!(!text.contains(never), "a failing sweep has no success time");
}
