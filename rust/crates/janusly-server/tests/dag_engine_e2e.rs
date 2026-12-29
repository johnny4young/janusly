use std::sync::LazyLock;
use std::time::Duration;

use janusly_core::tokenhmac::SigningKeyRing;
use janusly_core::workflow::parse_workflow;
use janusly_db::connect_api_pool;
use janusly_server::dag_engine::DagEngine;
use janusly_server::run_engine::{start_run, RawStartInput};
use serde_json::{json, Value};
use tokio::sync::{watch, Mutex};
use uuid::Uuid;

// Serialize tests sharing the global Postgres run_nodes queue so a background worker pool
// in one test does not race deterministic step_once() calls in another.
static DB_QUEUE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

async fn test_pool() -> Option<sqlx::PgPool> {
    let url = std::env::var("JANUSLY_DATABASE_URL").ok()?;
    if url.trim().is_empty() {
        return None;
    }
    Some(connect_api_pool(&url, 5).await.expect("connect pg"))
}

async fn run_until_settled(engine: &DagEngine, max_steps: usize) {
    for _ in 0..max_steps {
        let did = engine.step_once().await.expect("step_once");
        let swept = engine.sweep_wakeups_once().await;
        if !did && swept == 0 {
            break;
        }
    }
}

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
            { "id": "branch_b", "type": "condition", "config": { "expression": "context.upper.output.value === 'JANUSLY'" } },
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
            "upper": "{{context.upper.output.value}}",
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

    let no_status: String =
        sqlx::query_scalar("SELECT status FROM run_nodes WHERE run_id = $1 AND node_id = 'no_path'")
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
        pool_engine.run_workers(rx, 2, Duration::from_millis(50)).await;
    });

    let mut final_status = String::new();
    for _ in 0..40 {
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

    let handled_status: String =
        sqlx::query_scalar("SELECT status FROM runs WHERE id = $1")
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

    let unhandled_status: String =
        sqlx::query_scalar("SELECT status FROM runs WHERE id = $1")
            .bind(&unhandled_run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(unhandled_status, "failed");
    let dlq_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM dead_letters WHERE run_id = $1")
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
        "outputs": { "loud": "{{context.echo.output.value}}" }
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
    assert_eq!(
        parent_out.unwrap().0["final"],
        json!("HELLO SUBWORKFLOW")
    );
}
