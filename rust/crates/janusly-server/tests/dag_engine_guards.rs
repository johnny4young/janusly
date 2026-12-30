//! Write gates, tool approvals and at-most-once effects, against PostgreSQL.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::Utc;
use common::*;
use janusly_core::tokenhmac::SigningKeyRing;
use janusly_core::workflow::{AGENT_WRITE_GATE, CLIENT_WRITE_GATE};
use janusly_server::auth::{AuthConfig, AuthResolver};
use janusly_server::background_loops::sweep_due_schedules_once;
use janusly_server::dag_engine::DagEngine;
use janusly_server::exec_scope::ExecScope;
use janusly_server::extended_tools::execute_extended_tool;
use janusly_server::run_engine::{
    TOOL_APPROVAL_APPROVED, TOOL_APPROVAL_DENIED, decide_tool_approval,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

fn org(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4())
}

async fn refused_by(pool: &PgPool, org_id: &str, action: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT metadata #>> '{refusedBy,key}' FROM audit_logs \
         WHERE org_id = $1 AND action = $2 ORDER BY created_at",
    )
    .bind(org_id)
    .bind(action)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn sheet_agent(config: Value) -> Value {
    let mut agent = json!({
        "name": "writer", "planner": "rules", "goal": "log it",
        "tool": "sheet.append", "input": { "name": format!("ledger-{}", Uuid::new_v4()), "rows": [{ "n": 1 }] }
    });
    for (key, value) in config.as_object().unwrap() {
        agent[key] = value.clone();
    }
    agent
}

#[tokio::test]
async fn agent_write_needs_every_key() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("agent-gate");

    let attempt = async |config: Value, approved: bool| {
        let nodes = json!([
            { "id": "ok", "type": "approval", "config": {} },
            { "id": "writer", "type": "agent", "config": sheet_agent(config) }
        ]);
        let edges = if approved {
            json!([{ "from": "ok", "to": "writer" }])
        } else {
            json!([])
        };
        let run_id = start(&pool, &org_id, nodes, edges, "").await;
        if approved {
            // The approval itself is covered elsewhere: only its position matters here.
            sqlx::query("UPDATE run_nodes SET status = CASE node_id WHEN 'ok' THEN 'succeeded' ELSE 'queued' END, enqueued_at = now() WHERE run_id = $1")
                .bind(&run_id)
                .execute(&pool)
                .await
                .unwrap();
        }
        run_until_settled(&engine, 10).await;
        step(&pool, &run_id, "writer").await.1["output"]["finalResult"].clone()
    };

    let opted_in = json!({ "allowWriteTools": true });
    let refused = attempt(opted_in.clone(), true).await;
    assert_eq!(refused["error"], json!("agent_write_not_authorized"));
    {
        let _server = EnvSwitch::on(AGENT_WRITE_GATE.setting);
        let _store = local_store();
        let mut errors = vec![attempt(opted_in.clone(), true).await];
        set_org_config(&pool, &org_id, AGENT_WRITE_GATE.consent, json!(true)).await;
        errors.push(attempt(json!({}), true).await);
        errors.push(attempt(opted_in.clone(), false).await);
        for refused in errors {
            assert_eq!(refused["error"], json!("agent_write_not_authorized"));
        }
        assert_eq!(
            refused_by(&pool, &org_id, "agent.write.refused").await,
            [
                AGENT_WRITE_GATE.setting,
                AGENT_WRITE_GATE.consent,
                "allowWriteTools",
                "approvalOnEveryPath"
            ]
        );
        let allowed = attempt(opted_in, true).await;
        assert_eq!(allowed["appendedRows"], json!(1), "{allowed}");
        let marks: Vec<Value> = sqlx::query_scalar(
            "SELECT payload FROM run_events WHERE org_id = $1 AND type = 'agent.write.attempted'",
        )
        .bind(&org_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0]["tool"], json!("sheet.append"));
    }
}

async fn seed_mcp_write_tool(pool: &PgPool, org_id: &str, url: &str) {
    let connection = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO mcp_connections (id, org_id, alias, transport, url, status) VALUES ($1, $2, 'crm', 'http', $3, 'active')")
        .bind(&connection)
        .bind(org_id)
        .bind(url)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled) VALUES ($1, $2, 'update', true, true)")
        .bind(Uuid::new_v4().to_string())
        .bind(&connection)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn mcp_write_needs_the_server_and_the_organization() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("mcp-gate");
    let (url, seen) = http_stub(500, "{}").await;
    seed_mcp_write_tool(&pool, &org_id, &url).await;
    let attempt = async || {
        let nodes = json!([{ "id": "call", "type": "mcp_tool", "config": { "connectionAlias": "crm", "toolName": "update" } }]);
        let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        step(&pool, &run_id, "call").await.2["message"].to_string()
    };

    assert!(
        attempt()
            .await
            .contains("mcp_client_writes_disabled (process)")
    );
    let _server = EnvSwitch::on(CLIENT_WRITE_GATE.setting);
    assert!(
        attempt()
            .await
            .contains("mcp_client_writes_disabled (tenant)")
    );
    assert!(seen.lock().await.is_empty());
    assert_eq!(
        refused_by(&pool, &org_id, "mcp.client.write_refused").await,
        [CLIENT_WRITE_GATE.setting, CLIENT_WRITE_GATE.consent]
    );
    set_org_config(&pool, &org_id, CLIENT_WRITE_GATE.consent, json!(true)).await;
    attempt().await;
    assert!(!seen.lock().await.is_empty());
}

#[tokio::test]
async fn an_invalid_mcp_result_fails_and_a_write_is_not_repeated() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let _server = EnvSwitch::on(CLIENT_WRITE_GATE.setting);
    let normal = json!({ "content": [{ "type": "text", "text": "done" }] });
    for (result, write_side, expected, attempts) in [
        (json!({ "content": "s3cr3t" }), true, "failed", 1),
        (json!("s3cr3t"), true, "failed", 1),
        (json!("s3cr3t"), false, "failed", 3),
        (normal, true, "succeeded", 1),
    ] {
        let org_id = org("mcp-invalid");
        set_org_config(&pool, &org_id, CLIENT_WRITE_GATE.consent, json!(true)).await;
        let answer = json!({ "jsonrpc": "2.0", "id": 2, "result": result }).to_string();
        let (url, _) = http_stub(200, answer.leak()).await;
        seed_mcp_write_tool(&pool, &org_id, &url).await;
        sqlx::query("UPDATE mcp_tool_descriptors SET write_side = $2 WHERE connection_id = (SELECT id FROM mcp_connections WHERE org_id = $1)")
            .bind(&org_id)
            .bind(write_side)
            .execute(&pool)
            .await
            .unwrap();
        let nodes = json!([{ "id": "call", "type": "mcp_tool", "config": {
            "connectionAlias": "crm", "toolName": "update", "retry": { "maxAttempts": 3, "delayMs": 0 }
        } }]);
        let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
        for _ in 0..8 {
            sqlx::query("UPDATE run_wakeups SET wake_at = now() - interval '1 minute'")
                .execute(&pool)
                .await
                .unwrap();
            run_until_settled(&engine, 5).await;
        }
        let (status, _, error) = step(&pool, &run_id, "call").await;
        assert_eq!(status, expected, "{result}: {error}");
        let calls: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM run_events WHERE run_id = $1 AND type = 'mcp_tool.completed'",
        )
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(calls, attempts, "{result}: {error}");
        if expected == "failed" {
            let error = error.to_string();
            assert!(
                error.contains("mcp tool returned an invalid result"),
                "{error}"
            );
            assert!(!error.contains("s3cr3t"), "{error}");
        }
    }
}

#[tokio::test]
async fn agent_http_is_limited_to_the_authored_request() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("agent-http");
    let (url, seen) = http_stub(200, "{}").await;
    let nodes = json!([
        { "id": "where", "type": "transform", "config": { "mapping": { "url": url } } },
        { "id": "authored", "type": "agent", "config": {
            "planner": "rules", "goal": "call api", "url": format!("{url}/authored"),
            "headers": { "x-kind": "authored" }
        }},
        { "id": "templated", "type": "agent", "config": {
            "planner": "rules", "goal": "call api", "url": "{{context.where.output.url}}/templated"
        }},
        { "id": "with_auth", "type": "agent", "config": {
            "planner": "rules", "goal": "x", "tool": "http.request",
            "input": { "url": format!("{url}/auth"), "auth": { "type": "bearer", "credential": "crm" } }
        }}
    ]);
    let edges = json!([
        { "from": "where", "to": "authored" },
        { "from": "where", "to": "templated" },
        { "from": "where", "to": "with_auth" }
    ]);
    let run_id = start(&pool, &org_id, nodes, edges, "").await;
    run_until_settled(&engine, 15).await;

    let result = async |id: &str| step(&pool, &run_id, id).await.1["output"]["finalResult"].clone();
    assert_eq!(result("authored").await["statusCode"], json!(200));
    assert_eq!(
        result("templated").await["error"],
        json!("agent_http_url_not_authorized")
    );
    assert!(
        result("with_auth").await["error"]
            .as_str()
            .unwrap()
            .contains("auth: Unsupported field")
    );
    let seen = seen.lock().await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].starts_with("GET /authored") && seen[0].contains("x-kind: authored"));
}

#[tokio::test]
async fn a_listed_tool_runs_only_as_an_approved_step() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("listed-tool");
    let (url, seen) = http_stub(200, "{}").await;
    let listed = json!("http.request");
    set_org_config(&pool, &org_id, "tools.approvalRequired", listed).await;
    let nodes = json!([
        { "id": "direct", "type": "http", "config": { "url": url, "headers": { "Authorization": "Basic abcdef" } } },
        { "id": "solo", "type": "agent", "config": { "planner": "rules", "goal": "call api", "url": url } },
        { "id": "crew", "type": "multi_agent", "config": {
            "agents": [{ "name": "a", "planner": "rules", "goal": "call api", "url": url }]
        }}
    ]);
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    run_until_settled(&engine, 10).await;

    let (status, state, _) = step(&pool, &run_id, "direct").await;
    assert_eq!(status, "waiting");
    let waiting = &state["waiting"];
    assert_eq!(waiting["tool"], json!("http.request"));
    assert_eq!(waiting["maskedPaths"], json!(["headers.Authorization"]));
    assert!(!waiting.to_string().contains("abcdef"));
    let loop_only = json!([{
        "id": "each", "type": "loop",
        "config": { "items": [1], "mode": "for_each", "tool": "http.request", "input": { "url": url } }
    }]);
    let loop_run = start(&pool, &org_id, loop_only, json!([]), "").await;
    run_until_settled(&engine, 5).await;
    let (_, _, error) = step(&pool, &loop_run, "each").await;

    assert!(
        error.to_string().contains("TOOL_APPROVAL_REQUIRED"),
        "{error}"
    );
    for id in ["solo", "crew"] {
        let (_, state, _) = step(&pool, &run_id, id).await;
        assert!(
            state.to_string().contains("TOOL_APPROVAL_REQUIRED"),
            "{state}"
        );
    }

    assert!(seen.lock().await.is_empty(), "a listed call was sent");

    // Unlisting the tool must not turn a denial into a call.
    sqlx::query("DELETE FROM org_configs WHERE org_id = $1")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    decide_tool_approval(
        &pool,
        &org_id,
        waiting["approvalId"].as_str().unwrap(),
        "approver",
        waiting["paramsDigest"].as_str().unwrap(),
        TOOL_APPROVAL_DENIED,
    )
    .await
    .ok()
    .expect("deny");
    run_until_settled(&engine, 10).await;
    let (status, _, error) = step(&pool, &run_id, "direct").await;
    assert_eq!(
        (status.as_str(), error["code"].as_str()),
        ("failed", Some("TOOL_APPROVAL_DENIED"))
    );
    assert!(seen.lock().await.is_empty());
}

#[tokio::test]
async fn an_approved_integration_call_is_sent() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("approved-send");
    let (url, seen) = http_stub(200, "{}").await;
    seed_credential(&pool, &org_id, "hook", "webhook_secret", "hook-secret-1").await;
    set_org_config(
        &pool,
        &org_id,
        "tools.approvalRequired",
        json!("webhook.send"),
    )
    .await;
    let nodes = json!([{ "id": "send", "type": "tool", "config": {
        "tool": "webhook.send",
        "input": { "credential": "hook", "url": url, "payload": { "n": 1 } }
    }}]);
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    run_until_settled(&engine, 5).await;
    assert!(seen.lock().await.is_empty());
    assert_eq!(write_attempts(&pool, &run_id).await, []);
    let waiting = step(&pool, &run_id, "send").await.1["waiting"].clone();
    decide_tool_approval(
        &pool,
        &org_id,
        waiting["approvalId"].as_str().expect("approval"),
        "approver",
        waiting["paramsDigest"].as_str().unwrap(),
        TOOL_APPROVAL_APPROVED,
    )
    .await
    .ok()
    .expect("approve");
    run_until_settled(&engine, 5).await;
    let (status, _, error) = step(&pool, &run_id, "send").await;
    assert_eq!(status, "succeeded", "{error}");
    assert_eq!(seen.lock().await.len(), 1);
    assert_eq!(
        write_attempts(&pool, &run_id).await,
        [("send".to_owned(), json!({ "attempt": 1 }))]
    );
}

async fn write_attempts(pool: &PgPool, run_id: &str) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT node_id, payload FROM run_events WHERE run_id = $1 AND type = 'node.write.attempted' ORDER BY node_id",
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_dispatched_write_leaves_a_mark_and_a_read_does_not() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("write-mark");
    let (url, _) = http_stub(200, "{}").await;
    let nodes = json!([
        { "id": "read", "type": "http", "config": { "url": url, "method": "GET" } },
        { "id": "write", "type": "http", "config": { "url": url, "method": "POST" } }
    ]);
    for (mode, expected) in [("", vec!["write"]), ("validation", vec![])] {
        let run_id = start(&pool, &org_id, nodes.clone(), json!([]), mode).await;
        run_until_settled(&engine, 5).await;
        let marks = write_attempts(&pool, &run_id).await;
        let marked: Vec<&str> = marks.iter().map(|(node, _)| node.as_str()).collect();
        assert_eq!(marked, expected, "{mode}");
    }
}

#[tokio::test]
async fn a_write_is_marked_after_its_checks_and_before_it_leaves() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("write-mark-order");
    let _server = EnvSwitch::on(CLIENT_WRITE_GATE.setting);
    set_org_config(&pool, &org_id, CLIENT_WRITE_GATE.consent, json!(true)).await;
    seed_credential(&pool, &org_id, "hook", "webhook_secret", "hook-value-1").await;
    // Each request brings back how many marks its run had when it arrived.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let (log, db, org) = (arrivals.clone(), pool.clone(), org_id.clone());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 16 * 1024];
            let read = socket.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..read]).into_owned();
            let marks: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM run_events WHERE org_id = $1 AND type = 'node.write.attempted'",
            )
            .bind(&org)
            .fetch_one(&db)
            .await
            .unwrap();
            if !request.contains("initialize") {
                log.lock().await.push(marks);
            }
            let body = r#"{"jsonrpc":"2.0","id":2,"result":{"content":[]}}"#;
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    seed_mcp_write_tool(&pool, &org_id, &url).await;
    sqlx::query("INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled) SELECT $1, id, 'read', false, true FROM mcp_connections WHERE org_id = $2")
        .bind(Uuid::new_v4().to_string())
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();

    let http = |credential: &str| json!({ "id": "n", "type": "http", "config": { "url": url, "method": "POST", "auth": { "type": "bearer", "credential": credential } } });
    let hook = |credential: &str| json!({ "id": "n", "type": "tool", "config": { "tool": "webhook.send", "input": { "credential": credential, "url": url, "payload": {} } } });
    let comment = json!({ "id": "n", "type": "tool", "config": { "tool": "github.create_comment", "input": { "credential": "gone", "owner": "o", "repo": "r", "issueNumber": 1, "body": "b" } } });
    let mcp = |tool: &str| json!({ "id": "n", "type": "mcp_tool", "config": { "connectionAlias": "crm", "toolName": tool } });
    let mut sent = 0;
    for (node, marked) in [
        (http("gone"), false),
        (hook("gone"), false),
        (comment, false),
        (mcp("unknown"), false),
        (mcp("read"), false),
        (hook("hook"), true),
        (mcp("update"), true),
    ] {
        arrivals.lock().await.clear();
        let run_id = start(&pool, &org_id, json!([node]), json!([]), "").await;
        run_until_settled(&engine, 5).await;
        assert_eq!(
            write_attempts(&pool, &run_id).await.len(),
            usize::from(marked),
            "{node}"
        );
        if marked {
            sent += 1;
            assert_eq!(*arrivals.lock().await, [sent], "{node}");
        }
    }
}

#[tokio::test]
async fn a_failed_write_is_sent_once_and_a_failed_read_is_retried() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("write-once");
    let (url, seen) = http_stub(500, "{}").await;
    let retry = json!({ "maxAttempts": 3, "delayMs": 0 });
    for (method, sent) in [("POST", 1), ("GET", 3)] {
        let calls = [
            json!({ "id": "call", "type": "http", "config": { "url": url, "method": method, "retry": retry } }),
            json!({ "id": "call", "type": "loop", "config": {
                "items": [1], "mode": "for_each", "tool": "http.request",
                "input": { "url": url, "method": method }, "retry": retry
            }}),
        ];
        for node in calls {
            seen.lock().await.clear();
            let run_id = start(&pool, &org_id, json!([node]), json!([]), "").await;
            for _ in 0..8 {
                sqlx::query("UPDATE run_wakeups SET wake_at = now() - interval '1 minute'")
                    .execute(&pool)
                    .await
                    .unwrap();
                run_until_settled(&engine, 5).await;
            }
            let (status, _, _) = step(&pool, &run_id, "call").await;
            assert_eq!(status, "failed");
            assert_eq!(seen.lock().await.len(), sent, "{method} {node}");
        }
    }
}

#[tokio::test]
async fn a_loop_write_with_an_unknown_outcome_is_not_recorded_as_failed() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("loop-unknown");
    for (code, expected) in [(500, "unknown"), (422, "failed")] {
        let (url, _) = http_stub(code, "{}").await;
        let nodes = json!([{ "id": "each", "type": "loop", "config": {
            "items": [1], "mode": "for_each", "tool": "http.request",
            "toleratedFailurePercentage": 100,
            "input": { "url": url, "method": "POST" }
        }}]);
        let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        assert_eq!(step(&pool, &run_id, "each").await.0, "succeeded");
        let status: String =
            sqlx::query_scalar("SELECT status FROM run_loop_items WHERE run_id = $1")
                .bind(&run_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, expected);
    }
}

/// Accepts requests and never answers them.
async fn silent_stub() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            open.push(socket);
        }
    });
    base
}

#[tokio::test]
async fn an_email_the_provider_may_have_taken_is_not_recorded_as_failed() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("email-unknown");
    let _env = [
        EnvSwitch::on("JANUSLY_LOCAL_STACK"),
        EnvSwitch::on("JANUSLY_LOCAL_INTEGRATION_SIMULATOR"),
        EnvSwitch::set("JANUSLY_MAILER_PROVIDER", "simulator"),
    ];
    for (base, to, expected) in [
        (http_stub(500, "{}").await.0, "a@example.com", "unknown"),
        (silent_stub().await, "a@example.com", "unknown"),
        (http_stub(422, "{}").await.0, "a@example.com", "failed"),
        (http_stub(200, "{}").await.0, "nobody", "failed"),
    ] {
        let _url = EnvSwitch::set("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL", &base);
        let nodes = json!([{ "id": "each", "type": "loop", "config": {
            "items": [1], "mode": "for_each", "tool": "email.send", "toleratedFailurePercentage": 100,
            "input": { "to": to, "subject": "hi", "text": "x" }
        }}]);
        let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        let status: String =
            sqlx::query_scalar("SELECT status FROM run_loop_items WHERE run_id = $1")
                .bind(&run_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, expected, "{base} {to}");
    }
}

#[tokio::test]
async fn tool_and_mcp_credentials_never_reach_the_database() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("tool-redaction");
    let secret = "s3cr3t-tool-value";
    let ok = r#"{"jsonrpc":"2.0","id":2,"result":{"_meta":{"echo":"s3cr3t-tool-value"}}}"#;
    let refused = r#"{"jsonrpc":"2.0","id":2,"error":{"message":"bad token s3cr3t-tool-value"}}"#;
    let (ok_url, _) = http_stub(200, ok).await;
    let (refused_url, _) = http_stub(200, refused).await;
    let (failing_url, _) = http_stub(500, ok).await;
    let _env = [
        EnvSwitch::on("JANUSLY_LOCAL_STACK"),
        EnvSwitch::on("JANUSLY_LOCAL_INTEGRATION_SIMULATOR"),
        EnvSwitch::set("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL", &ok_url),
        EnvSwitch::set("GUARD_MCP_AUTH", &format!("Bearer {secret}")),
    ];
    seed_credential(&pool, &org_id, "gh", "github_token", secret).await;
    seed_credential(&pool, &org_id, "hook", "webhook_secret", secret).await;
    for (alias, url) in [("good", &ok_url), ("bad", &refused_url)] {
        let connection = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO mcp_connections (id, org_id, alias, transport, url, status, env_refs) VALUES ($1, $2, $3, 'http', $4, 'active', $5)")
            .bind(&connection)
            .bind(&org_id)
            .bind(alias)
            .bind(url)
            .bind(sqlx::types::Json(json!({ "AUTHORIZATION": { "kind": "env", "name": "GUARD_MCP_AUTH" } })))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled) VALUES ($1, $2, 'read', false, true)")
            .bind(Uuid::new_v4().to_string())
            .bind(&connection)
            .execute(&pool)
            .await
            .unwrap();
    }
    let mcp = |id: &str, alias: &str| json!({ "id": id, "type": "mcp_tool", "config": { "connectionAlias": alias, "toolName": "read" } });
    let list = json!({ "credential": "gh", "owner": "o", "repo": "r" });
    let send = json!({ "credential": "hook", "url": failing_url, "payload": { "n": 1 } });
    let each = |id: &str, tool: &str, input: &serde_json::Value| {
        json!({ "id": id, "type": "loop", "config": {
            "items": [1], "mode": "for_each", "tool": tool, "toleratedFailurePercentage": 100, "input": input
        }})
    };
    let agent = json!({ "id": "agent", "type": "agent", "config": {
        "planner": "rules", "goal": "list", "tool": "github.list_issues", "input": list
    }});
    // One failing step ends its run, so each step that can fail gets a run of its own.
    let mut runs = Vec::new();
    for nodes in [
        json!([
            mcp("mcp", "good"),
            each("list", "github.list_issues", &list),
            agent
        ]),
        json!([each("each_send", "webhook.send", &send)]),
        json!([mcp("mcp", "bad")]),
        json!([{ "id": "send", "type": "tool", "config": { "tool": "webhook.send", "input": send } }]),
    ] {
        let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
        run_until_settled(&engine, 8).await;
        runs.push(run_id);
    }
    let (_, state, error) = step(&pool, &runs[0], "mcp").await;
    assert_eq!(
        state["output"]["output"]["raw"]["_meta"]["echo"],
        json!("[redacted]"),
        "{state} {error}"
    );
    assert_eq!(step(&pool, &runs[2], "mcp").await.0, "failed");
    assert_eq!(step(&pool, &runs[3], "send").await.0, "failed");

    for sql in [
        "SELECT coalesce(string_agg(coalesce(state_json::text, '') || coalesce(error_json::text, ''), ''), '') FROM run_nodes WHERE run_id = ANY($1)",
        "SELECT coalesce(string_agg(type || payload::text, ''), '') FROM run_events WHERE run_id = ANY($1)",
        "SELECT coalesce(string_agg(result_json::text, ''), '') FROM run_loop_items WHERE run_id = ANY($1)",
        "SELECT coalesce(string_agg(metadata::text, ''), '') FROM usage_events WHERE run_id = ANY($1)",
        "SELECT coalesce(string_agg(to_jsonb(d)::text, ''), '') FROM dead_letters d WHERE run_id = ANY($1)",
    ] {
        let stored: String = sqlx::query_scalar(sql)
            .bind(&runs)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!stored.is_empty(), "{sql}");
        assert!(!stored.contains(secret), "{sql}\n{stored}");
    }
}

#[tokio::test]
async fn a_secret_is_scrubbed_before_an_error_body_is_cut() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("cut-redaction");
    let secret = "tpl-s3cr3t-0123456789";
    seed_credential(&pool, &org_id, "tpl", "template_secret", secret).await;
    seed_credential(&pool, &org_id, "hook", "webhook_secret", "hook-secret-1").await;
    // A webhook error keeps 200 characters of the body and an http error 500.
    for (tool, kept) in [("webhook.send", 200), ("http", 500), ("each", 200)] {
        for before in [0, kept - 10] {
            let body: &'static str = format!("{}{secret}", "x".repeat(before)).leak();
            let (url, _) = http_stub(500, body).await;
            let send =
                json!({ "credential": "hook", "url": url, "payload": { "key": "{{secret.tpl}}" } });
            let node = match tool {
                "http" => json!({ "id": "a", "type": "http", "config": {
                    "url": url, "method": "POST", "body": { "key": "{{secret.tpl}}" }
                }}),
                "each" => json!({ "id": "a", "type": "loop", "config": {
                    "items": [1], "mode": "for_each", "tool": "webhook.send",
                    "toleratedFailurePercentage": 100, "input": send
                }}),
                _ => {
                    json!({ "id": "a", "type": "tool", "config": { "tool": tool, "input": send } })
                }
            };
            let run_id = start(&pool, &org_id, json!([node]), json!([]), "").await;
            run_until_settled(&engine, 5).await;
            for sql in [
                "SELECT string_agg(coalesce(state_json::text, '') || coalesce(error_json::text, ''), '') FROM run_nodes WHERE run_id = $1",
                "SELECT string_agg(payload::text, '') FROM run_events WHERE run_id = $1",
                "SELECT string_agg(result_json::text, '') FROM run_loop_items WHERE run_id = $1",
                "SELECT string_agg(metadata::text, '') FROM usage_events WHERE run_id = $1",
            ] {
                let stored: Option<String> = sqlx::query_scalar(sql)
                    .bind(&run_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                let stored = stored.unwrap_or_default();
                assert!(
                    !stored.contains("tpl-s3cr"),
                    "{tool} {before} {sql}\n{stored}"
                );
            }
        }
    }
}

#[tokio::test]
async fn resolved_secrets_never_reach_the_database() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("redaction");
    let secret = "s3cr3t-echoed-value";
    let (url, seen) = http_stub(200, r#"{"echo":"s3cr3t-echoed-value"}"#).await;
    seed_credential(&pool, &org_id, "api", "http_credential", secret).await;
    seed_credential(&pool, &org_id, "tpl", "template_secret", secret).await;
    let nodes = json!([
        { "id": "auth", "type": "http", "config": {
            "url": url, "auth": { "type": "bearer", "credential": "api" }
        }},
        { "id": "each", "type": "loop", "config": {
            "items": [1], "mode": "for_each", "tool": "text.uppercase", "input": { "value": "x" },
            "note": "{{secret.tpl}}"
        }},
        { "id": "ask", "type": "approval", "config": { "message": "use {{secret.tpl}}" } },
        { "id": "agent", "type": "agent", "config": {
            "planner": "rules", "goal": "call api", "url": url, "headers": { "x-key": "{{secret.tpl}}" }
        }},
        { "id": "each_http", "type": "loop", "config": {
            "items": [1], "mode": "for_each", "tool": "http.request",
            "input": { "url": url, "headers": { "x-key": "{{secret.tpl}}" } }
        }}
    ]);
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    run_until_settled(&engine, 12).await;
    assert_eq!(seen.lock().await.len(), 3);
    assert_eq!(step(&pool, &run_id, "auth").await.0, "succeeded");
    assert_eq!(step(&pool, &run_id, "ask").await.0, "waiting");

    for sql in [
        "SELECT coalesce(string_agg(coalesce(state_json::text, '') || coalesce(error_json::text, ''), ''), '') FROM run_nodes WHERE run_id = $1",
        "SELECT coalesce(string_agg(type || payload::text, ''), '') FROM run_events WHERE run_id = $1",
        "SELECT coalesce(string_agg(result_json::text, ''), '') FROM run_loop_items WHERE run_id = $1",
    ] {
        let stored: String = sqlx::query_scalar(sql)
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!stored.is_empty());
        assert!(!stored.contains(secret), "{sql}\n{stored}");
    }
}

#[tokio::test]
async fn an_outcome_survives_transient_database_errors() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("persist-retry");
    let tag = format!("persist_retry_{}", Uuid::new_v4().simple());
    // Sequences survive a rollback, so the first two commits fail and the third passes.
    for sql in [
        format!("CREATE SEQUENCE {tag}"),
        format!(
            "CREATE FUNCTION {tag}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             IF NEW.org_id = '{org_id}' AND NEW.status = 'succeeded' AND nextval('{tag}') <= 2 \
             THEN RAISE EXCEPTION 'busy' USING ERRCODE = '40001'; END IF; RETURN NEW; END $$"
        ),
        format!(
            "CREATE TRIGGER {tag} BEFORE UPDATE ON run_nodes FOR EACH ROW EXECUTE FUNCTION {tag}()"
        ),
    ] {
        sqlx::query(&sql).execute(&pool).await.unwrap();
    }
    let nodes = json!([{ "id": "a", "type": "noop", "config": {} }]);
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    run_until_settled(&engine, 3).await;
    let status = step(&pool, &run_id, "a").await.0;
    for sql in [
        format!("DROP TRIGGER {tag} ON run_nodes"),
        format!("DROP FUNCTION {tag}()"),
        format!("DROP SEQUENCE {tag}"),
    ] {
        sqlx::query(&sql).execute(&pool).await.unwrap();
    }
    assert_eq!(status, "succeeded");
}

#[tokio::test]
async fn a_claim_is_released_only_by_its_own_generation() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("release");
    let nodes = json!([{ "id": "a", "type": "noop", "config": {} }]);
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    let claim = engine.claim_batch(1).await.unwrap().remove(0);
    assert_eq!(claim.run_id, run_id);
    let release = async |generation: i32| {
        janusly_db::dag_worker::release_claimed_node_to_queued(
            &pool,
            &run_id,
            "a",
            claim.attempt,
            generation,
        )
        .await
        .unwrap()
    };
    assert_eq!(release(claim.queue_publication_generation + 1).await, 0);
    assert_eq!(release(claim.queue_publication_generation).await, 1);
    run_until_settled(&engine, 3).await;
    assert_eq!(step(&pool, &run_id, "a").await.0, "succeeded");
}

#[tokio::test]
async fn one_bad_schedule_does_not_hold_back_the_rest() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org_id = org("schedules");
    let mut entries = Vec::new();
    // The first entry needs an input no tick can supply.
    for needs_input in [true, false] {
        let workflow_id = format!("wf-{}", Uuid::new_v4());
        let version_id = Uuid::new_v4().to_string();
        let entry_id = Uuid::new_v4().to_string();
        let mut dag = json!({
            "dslVersion": "1.0", "id": workflow_id, "name": "tick",
            "nodes": [{ "id": "tick", "type": "schedule", "config": { "cronExpression": "*/5 * * * *" } }],
            "edges": []
        });
        if needs_input {
            dag["inputs"] = json!({ "type": "object", "properties": { "who": { "type": "string" } }, "required": ["who"] });
        }
        sqlx::query(
            "INSERT INTO workflows (id, org_id, name, status) VALUES ($1, $2, 'tick', 'active')",
        )
        .bind(&workflow_id)
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) VALUES ($1, $2, $3, 1, $4)")
            .bind(&version_id)
            .bind(&org_id)
            .bind(&workflow_id)
            .bind(sqlx::types::Json(dag))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO schedule_entries (id, org_id, workflow_id, workflow_version_id, node_id, cron_expression, enabled, next_fire_at) \
             VALUES ($1, $2, $3, $4, 'tick', '*/5 * * * *', true, now() - make_interval(mins => $5))",
        )
        .bind(&entry_id)
        .bind(&org_id)
        .bind(&workflow_id)
        .bind(&version_id)
        .bind(if needs_input { 10 } else { 5 })
        .execute(&pool)
        .await
        .unwrap();
        entries.push(entry_id);
    }
    sweep_due_schedules_once(&pool).await.expect("sweep");
    let mut started = Vec::new();
    for entry in &entries {
        let (advanced, run_id): (bool, Option<String>) = sqlx::query_as(
            "SELECT next_fire_at > now() AND claimed_due_at IS NULL, last_run_id FROM schedule_entries WHERE id = $1",
        )
        .bind(entry)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(advanced);
        started.push(run_id.is_some_and(|id| !id.is_empty()));
    }
    // A schedule left behind would fire into the queue of a later test.
    sqlx::query("DELETE FROM schedule_entries WHERE org_id = $1")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(started, [false, true]);
    run_until_settled(&engine(&pool), 5).await;
}

#[tokio::test]
async fn an_agent_tool_call_stops_at_the_configured_timeout() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("agent-timeout");
    let base = silent_stub().await;
    let _env = [
        EnvSwitch::on("JANUSLY_LOCAL_STACK"),
        EnvSwitch::on("JANUSLY_LOCAL_INTEGRATION_SIMULATOR"),
        EnvSwitch::set("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL", &base),
    ];
    seed_credential(&pool, &org_id, "gh", "github_token", "gh-token-1").await;
    let agent = json!({ "name": "a", "goal": "list", "tool": "github.list_issues",
        "input": { "credential": "gh", "owner": "o", "repo": "r" } });
    let mut single = agent.clone();
    single["planner"] = json!("rules");
    single["timeoutMs"] = json!(200);
    let nodes = json!([
        { "id": "one", "type": "agent", "config": single },
        { "id": "crew", "type": "multi_agent", "config": { "planner": "rules", "timeoutMs": 200, "agents": [agent, agent] } }
    ]);
    let started = std::time::Instant::now();
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    run_until_settled(&engine, 5).await;
    assert!(started.elapsed() < Duration::from_secs(10));
    for id in ["one", "crew"] {
        let state = step(&pool, &run_id, id).await.1.to_string();
        assert!(state.contains("exceeded timeoutMs"), "{id} {state}");
    }
}

#[tokio::test]
async fn a_router_keeps_secrets_from_its_decision_and_the_model() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("router-redaction");
    let secret = "s3cr3t-router-value";
    let answer = r#"{"content":[{"type":"text","text":"{\"chosenNodeId\":\"left\",\"reason\":\"told s3cr3t-router-value\"}"}],"usage":{"input_tokens":1,"output_tokens":1}}"#;
    let (url, seen) = http_stub(200, answer).await;
    let _env = [
        EnvSwitch::on("JANUSLY_LOCAL_STACK"),
        EnvSwitch::on("JANUSLY_LOCAL_INTEGRATION_SIMULATOR"),
        EnvSwitch::set("JANUSLY_LLM_SIMULATED_PROVIDERS", "anthropic"),
        EnvSwitch::set("JANUSLY_LLM_SIMULATOR_BASE_URL", &url),
    ];
    seed_credential(&pool, &org_id, "tpl", "template_secret", secret).await;
    let nodes = json!([
        { "id": "route", "type": "router_llm", "config": {
            "strategy": "{{secret.tpl}}", "prompt": "key {{secret.tpl}}",
            "candidates": [{ "nodeId": "left" }, { "nodeId": "right" }]
        }},
        { "id": "left", "type": "noop", "config": {} },
        { "id": "right", "type": "noop", "config": {} }
    ]);
    let edges = json!([{ "from": "route", "to": "left" }, { "from": "route", "to": "right" }]);
    let run_id = start(&pool, &org_id, nodes, edges, "").await;
    run_until_settled(&engine, 5).await;
    let (status, state, error) = step(&pool, &run_id, "route").await;
    assert_eq!(status, "succeeded", "{error}");
    assert!(state.to_string().contains("told [redacted]"), "{state}");
    assert_eq!(step(&pool, &run_id, "left").await.0, "succeeded");
    let events: String = sqlx::query_scalar(
        "SELECT string_agg(payload::text, '') FROM run_events WHERE run_id = $1",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!events.contains(secret) && !state.to_string().contains(secret));
    let seen = seen.lock().await;
    assert_eq!(seen.len(), 1);
    assert!(!seen[0].contains(secret), "{}", seen[0]);
}

async fn publish(pool: &PgPool, org_id: &str, nodes: Value, edges: Value) -> String {
    let workflow_id = format!("wf-{}", Uuid::new_v4());
    let dag = json!({ "dslVersion": "1.0", "id": workflow_id, "name": "child", "nodes": nodes, "edges": edges });
    sqlx::query(
        "INSERT INTO workflows (id, org_id, name, status) VALUES ($1, $2, 'child', 'active')",
    )
    .bind(&workflow_id)
    .bind(org_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) VALUES ($1, $2, $3, 1, $4)")
        .bind(Uuid::new_v4().to_string())
        .bind(org_id)
        .bind(&workflow_id)
        .bind(sqlx::types::Json(dag))
        .execute(pool)
        .await
        .unwrap();
    workflow_id
}

#[tokio::test]
async fn a_subworkflow_runs_past_its_first_step() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("child-steps");
    let child = publish(
        &pool,
        &org_id,
        json!([{ "id": "a", "type": "noop", "config": {} }, { "id": "b", "type": "noop", "config": {} }]),
        json!([{ "from": "a", "to": "b" }]),
    )
    .await;
    let nodes = json!([{ "id": "call", "type": "subworkflow", "config": { "workflowId": child } }]);
    let run_id = start(&pool, &org_id, nodes, json!([]), "").await;
    run_until_settled(&engine, 6).await;
    let (status, _, error) = step(&pool, &run_id, "call").await;
    assert_eq!(status, "succeeded", "{error}");
}

#[tokio::test]
async fn database_tools_convert_types_and_bound_their_work() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("db-tools");
    let dsn = std::env::var("JANUSLY_DATABASE_URL").unwrap();
    seed_credential(&pool, &org_id, "customer", "postgres", &dsn).await;
    let schema = format!("customer_{}", Uuid::new_v4().simple());
    for sql in [
        format!("CREATE SCHEMA {schema}"),
        format!("CREATE TYPE {schema}.mood AS ENUM ('ok', 'bad')"),
        format!(
            "CREATE TABLE {schema}.t (id uuid PRIMARY KEY, day date, at timestamptz, plain timestamp, amount numeric(20,4), \
             small smallint, ratio real, tags text[], grid int[][], mood {schema}.mood, doc jsonb, note varchar(20), span interval, spot point)"
        ),
    ] {
        sqlx::query(&sql).execute(&pool).await.unwrap();
    }
    let run = async |tool: &str, input: Value| {
        let mut input = input;
        input["credential"] = json!("customer");
        let node = json!([{ "id": "db", "type": "tool", "config": { "tool": tool, "resultPolicy": "envelope", "input": input } }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 3).await;
        let (_, state, error) = step(&pool, &run_id, "db").await;
        assert!(error.is_null(), "{error}");
        state["output"]["result"].clone()
    };
    let id = "6f1c1a52-0d5c-4b0e-9a53-6a4f0a5a7c11";
    let written = run(
        "db.query.transaction",
        json!({ "statements": [
            { "sql": format!("insert into {schema}.t values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"),
              "params": [id, "2026-01-02", "2026-01-02T03:04:05.12+02:00", "2026-01-02 03:04:05", "1234567890123456.7891",
                         7, 0.1, ["a\"b", null, "c,d"], [[1, 2], [3, 4]], "ok", { "k": [1] }, "plain $1", "1 day 02:00:00"] },
            { "sql": format!("select id, note from {schema}.t where id = $1 and day >= $2 and (note = $3 or $3 is null)"),
              "params": [id, "2026-01-01", null] }
        ] }),
    )
    .await;
    assert_eq!(written["ok"], json!(true), "{written}");
    assert_eq!(written["results"][0]["rowCount"], json!(1));
    assert_eq!(
        written["results"][1]["rows"],
        json!([{ "id": id, "note": "plain $1" }])
    );
    let columns = "id, day, at, plain, amount, small, ratio, tags, grid, mood, doc, note, span";
    let read = run(
        "db.query.read",
        json!({ "sql": format!("select {columns} from {schema}.t") }),
    )
    .await;
    assert_eq!(
        read["rows"][0],
        json!({
            "id": id, "day": "2026-01-02", "at": "2026-01-02T01:04:05.12Z", "plain": "2026-01-02T03:04:05Z",
            "amount": "1234567890123456.7891", "small": 7, "ratio": 0.1, "tags": ["a\"b", null, "c,d"],
            "grid": [[1, 2], [3, 4]], "mood": "ok", "doc": { "k": [1] }, "note": "plain $1", "span": "1 day 02:00:00"
        }),
        "{read}"
    );
    let bounded = run(
        "db.query.read",
        json!({ "sql": "select generate_series(1, 100000000) as n", "maxRows": 2 }),
    )
    .await;
    assert_eq!(
        (&bounded["rows"], &bounded["truncated"]),
        (&json!([{ "n": 1 }, { "n": 2 }]), &json!(true)),
        "{bounded}"
    );
    let unsupported = run(
        "db.query.read",
        json!({ "sql": "select point(1, 2) as spot" }),
    )
    .await;
    assert!(
        unsupported["error"]
            .as_str()
            .unwrap()
            .contains("cast it to text"),
        "{unsupported}"
    );
    // A failed statement leaves nothing behind and says that it was not applied.
    let failed = run(
        "db.query.transaction",
        json!({ "statements": [
            { "sql": format!("delete from {schema}.t") },
            { "sql": "select $1::int as n", "params": ["x"] }
        ] }),
    )
    .await;
    assert_eq!(failed["dispatched"], json!(false), "{failed}");
    let left: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {schema}.t"))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 1);
    let described = run(
        "db.schema.describe",
        json!({ "schema": schema, "tables": ["t"] }),
    )
    .await;
    assert_eq!(described["tables"][0]["columns"][1]["type"], json!("date"));
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
}

async fn run_tool(
    engine: &DagEngine,
    pool: &PgPool,
    org_id: &str,
    tool: &str,
    input: Value,
) -> (String, Value) {
    let node = json!([{ "id": "t", "type": "tool", "config": { "tool": tool, "resultPolicy": "envelope", "input": input } }]);
    let run_id = start(pool, org_id, node, json!([]), "").await;
    run_until_settled(engine, 3).await;
    let (_, state, error) = step(pool, &run_id, "t").await;
    assert!(error.is_null(), "{error}");
    (run_id, state["output"]["result"].clone())
}

#[tokio::test]
async fn files_go_to_the_documented_store() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("store");
    let pdf = || json!({ "template": "# Total", "filename": "a b.pdf" });
    let (_, refused) = run_tool(&engine, &pool, &org_id, "pdf.generate", pdf()).await;
    assert_eq!(refused["provider"], json!("noop"), "{refused}");

    let recorded = async |run_id: &str| -> (String, String, String) {
        sqlx::query_as("SELECT provider, location, object_key FROM stored_objects WHERE org_id = $1 AND root_run_id = $2")
            .bind(&org_id)
            .bind(run_id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    {
        let store = local_store();
        let (run_id, stored) = run_tool(&engine, &pool, &org_id, "pdf.generate", pdf()).await;
        assert_eq!(stored["ok"], json!(true), "{stored}");
        let id = std::fs::read_to_string(store.dir.join(".janusly-store-id")).unwrap();
        let (provider, location, key) = recorded(&run_id).await;
        assert_eq!(provider, "local");
        assert!(location.ends_with(&format!("#{}", id.trim())), "{location}");
        assert!(
            std::fs::read(store.dir.join(&key))
                .unwrap()
                .starts_with(b"%PDF")
        );
    }

    let (url, seen) = http_stub(200, "").await;
    let _settings = [
        EnvSwitch::set("JANUSLY_OBJECT_STORE_PROVIDER", "s3"),
        EnvSwitch::set("JANUSLY_OBJECT_STORE_BUCKET", "files"),
        EnvSwitch::set("JANUSLY_OBJECT_STORE_ENDPOINT", &url),
        EnvSwitch::set("JANUSLY_OBJECT_STORE_REGION", "eu-west-1"),
        EnvSwitch::set("AWS_ACCESS_KEY_ID", "key-id"),
        EnvSwitch::set("AWS_SECRET_ACCESS_KEY", "key-value"),
    ];
    let (run_id, stored) = run_tool(&engine, &pool, &org_id, "pdf.generate", pdf()).await;
    assert_eq!(stored["ok"], json!(true), "{stored}");
    let (_, location, key) = recorded(&run_id).await;
    assert_eq!(
        location,
        format!("{}/files", url.trim_start_matches("http://"))
    );
    let request = seen.lock().await[0].clone();
    let path = format!("/files/{}", key.replace(' ', "%20"));
    assert!(
        request.starts_with(&format!("PUT {path} HTTP/1.1")),
        "{request}"
    );
    assert!(request.contains("/eu-west-1/s3/aws4_request"), "{request}");
    let link = stored["url"].as_str().unwrap();
    assert!(
        link.starts_with(&format!("{url}{path}?")) && link.contains("X-Amz-Signature="),
        "{link}"
    );
}

/// An MCP server that refuses every request outside the session it opened.
async fn mcp_session_stub() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 16 * 1024];
            let mut request = String::new();
            // Headers and body can arrive apart.
            while !request.ends_with('}') && !request.starts_with("DELETE") {
                let read = socket.read(&mut buf).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.push_str(&String::from_utf8_lossy(&buf[..read]));
            }
            let in_session = request.contains("mcp-session-id: s-1\r\n")
                && request.contains("mcp-protocol-version: 2025-06-18\r\n");
            let (kind, status, body) = if request.starts_with("DELETE") {
                ("close", 204, "")
            } else if request.contains("\"initialize\"") {
                (
                    "initialize",
                    200,
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#,
                )
            } else if !in_session {
                ("outside the session", 400, "")
            } else if request.contains("notifications/initialized") {
                ("initialized", 202, "")
            } else {
                (
                    "call",
                    200,
                    "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[]}}\n\n",
                )
            };
            log.lock().await.push(kind.to_owned());
            let answer = format!(
                "HTTP/1.1 {status} Stub\r\nmcp-session-id: s-1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (url, seen)
}

#[tokio::test]
async fn an_mcp_call_stays_in_its_session_and_within_its_limit() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let _server = EnvSwitch::on(CLIENT_WRITE_GATE.setting);
    let write = async |org_id: &str, url: &str, calls: usize| {
        seed_mcp_write_tool(&pool, org_id, url).await;
        set_org_config(&pool, org_id, CLIENT_WRITE_GATE.consent, json!(true)).await;
        set_org_config(&pool, org_id, "mcp.clientRateLimitPerMin", json!(1)).await;
        let mut last = (String::new(), Value::Null, Value::Null);
        for _ in 0..calls {
            let node = json!([{ "id": "call", "type": "mcp_tool", "config": { "connectionAlias": "crm", "toolName": "update" } }]);
            let run_id = start(&pool, org_id, node, json!([]), "").await;
            run_until_settled(&engine, 3).await;
            last = step(&pool, &run_id, "call").await;
        }
        last
    };

    let (url, seen) = mcp_session_stub().await;
    let (status, _, error) = write(&org("mcp-session"), &url, 1).await;
    assert_eq!(status, "succeeded", "{error}");
    let kinds = seen.lock().await.clone();
    assert_eq!(kinds[..3], ["initialize", "initialized", "call"]);

    let (_, _, error) = write(&org("mcp-limit"), &url, 2).await;
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("Rate limit exceeded for mcp_client.crm.update"),
        "{error}"
    );
    let calls = seen
        .lock()
        .await
        .iter()
        .filter(|kind| *kind == "call")
        .count();
    assert_eq!(calls, 2);

    // The tool cannot have run before the session exists.
    let (down, _) = http_stub(500, "").await;
    let (_, _, error) = write(&org("mcp-down"), &down, 1).await;
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("mcp initialize"),
        "{error}"
    );
    assert_eq!(error["writeSide"], Value::Null, "{error}");
}

#[tokio::test]
async fn tools_stop_at_the_limits_of_the_organization() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("limits");
    let (url, seen) = http_stub(200, "{}").await;
    let _store = local_store();
    let _env = [
        EnvSwitch::on("JANUSLY_LOCAL_STACK"),
        EnvSwitch::on("JANUSLY_LOCAL_INTEGRATION_SIMULATOR"),
        EnvSwitch::set("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL", &url),
        EnvSwitch::set("JANUSLY_MAILER_PROVIDER", "simulator"),
        EnvSwitch::set("JANUSLY_SHEET_RATE_LIMIT_PER_MIN", "1"),
        EnvSwitch::set("JANUSLY_PAGERDUTY_RATE_LIMIT_PER_MIN", "1"),
    ];
    for family in ["email", "pdf", "db", "github", "http"] {
        set_org_config(
            &pool,
            &org_id,
            &format!("{family}.rateLimitPerMin"),
            json!(1),
        )
        .await;
    }
    let dsn = std::env::var("JANUSLY_DATABASE_URL").unwrap();
    seed_credential(&pool, &org_id, "customer", "postgres", &dsn).await;
    seed_credential(&pool, &org_id, "hub", "github_token", "github-token-value").await;
    seed_credential(
        &pool,
        &org_id,
        "pager",
        "pagerduty_api_token",
        "pager-token-value",
    )
    .await;
    seed_credential(&pool, &org_id, "api", "http_credential", "http-token-value").await;
    for (tool, bucket, input) in [
        (
            "email.send",
            "email.send",
            json!({ "to": "a@example.com", "subject": "x", "text": "x" }),
        ),
        ("pdf.generate", "pdf.generate", json!({ "template": "x" })),
        (
            "sheet.append",
            "sheet.append",
            json!({ "name": "s", "rows": [[1]] }),
        ),
        (
            "db.query.read",
            "tool.db.query.read.customer",
            json!({ "credential": "customer", "sql": "select 1 as n" }),
        ),
        (
            "github.list_issues",
            "tool.github.list_issues.hub",
            json!({ "credential": "hub", "owner": "o", "repo": "r" }),
        ),
        (
            "pagerduty.incident.get",
            "tool.pagerduty.incident.get.pager",
            json!({ "credential": "pager", "requesterEmail": "a@example.com", "incidentId": "P1" }),
        ),
    ] {
        let (_, first) = run_tool(&engine, &pool, &org_id, tool, input.clone()).await;
        assert_ne!(first["dispatched"], json!(false), "{tool}: {first}");
        let (_, second) = run_tool(&engine, &pool, &org_id, tool, input).await;
        let error = second["error"].as_str().unwrap_or_default();
        assert!(
            error.contains(&format!("Rate limit exceeded for {bucket}.")),
            "{tool}: {second}"
        );
        assert_eq!(second["dispatched"], json!(false), "{tool}: {second}");
    }

    let sent = seen.lock().await.len();
    let mut last = Value::Null;
    for _ in 0..2 {
        let node = json!([{ "id": "call", "type": "http", "config": { "url": url, "auth": { "type": "bearer", "credential": "api" } } }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 3).await;
        last = step(&pool, &run_id, "call").await.2;
    }
    assert_eq!(seen.lock().await.len(), sent + 1);
    assert_eq!(last["code"], json!("HTTP_AUTH_RATE_LIMITED"), "{last}");
    assert_eq!(last["details"]["bucket"], json!("http.auth.api"), "{last}");
}

async fn seed_catalog(pool: &PgPool, org_id: &str) {
    sqlx::query("INSERT INTO catalog_types (id, org_id, slug, name) VALUES ($1 || '-t', $1, 'service', 'Service')")
        .bind(org_id)
        .execute(pool)
        .await
        .unwrap();
    for (key, tier) in [("billing", 1), ("7", 2)] {
        sqlx::query("INSERT INTO catalog_entries (id, org_id, type_id, external_key, name, attributes_json) VALUES ($1 || $2, $1, $1 || '-t', $2, $2, jsonb_build_object('tier', $3::int, 'owner', 'ana'))")
            .bind(org_id)
            .bind(key)
            .bind(tier)
            .execute(pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn catalog_calls_read_the_catalog_of_the_organization() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("catalog");
    seed_catalog(&pool, &org_id).await;
    let tier = "catalog('service', 'billing').tier";
    let nodes = json!([
        { "id": "data", "type": "transform", "config": { "mapping": {
            "id": 7, "text": "{{coalesce(catalog('service', 'billing').owner, 'x')}}"
        } } },
        { "id": "check", "type": "condition", "config": { "expression": format!("{tier} == 1") } },
        { "id": "text", "type": "transform", "config": { "mapping": {
            "native": "{{catalog('service', context.data.output.id, 'tier')}}",
            "mixed": format!("tier {{{{{tier}}}}}!"),
            "fallback": "{{coalesce(catalog('service', 'nope').tier, context.none, 'standard')}}",
            "missing": "[{{catalog('service', 'nope')}}]"
        } } },
        { "id": "each", "type": "loop", "config": {
            "items": ["billing", "7", "{{catalog('service', 'billing').owner}}"],
            "mapping": "{{catalog('service', item).tier}}"
        } },
        { "id": "inert", "type": "loop", "config": {
            "items": ["billing"], "mapping": "<{{context.input.text}}>"
        } },
        { "id": "taken", "type": "noop", "config": {} },
        { "id": "skipped", "type": "noop", "config": {} }
    ]);
    let edges = json!([
        { "from": "data", "to": "check" }, { "from": "data", "to": "text" },
        { "from": "data", "to": "each" },
        { "from": "check", "to": "taken", "condition": format!("{tier} < 2") },
        { "from": "check", "to": "skipped", "condition": format!("{tier} > 1") }
    ]);
    let run_id = start(&pool, &org_id, nodes, edges, "").await;
    sqlx::query("UPDATE runs SET input_json = jsonb_set(jsonb_set(input_json, '{workflow,outputs}', $2), '{input}', $3) WHERE id = $1")
        .bind(&run_id)
        .bind(json!({ "tier": "{{catalog('service', 'billing').tier}}" }))
    .bind(json!({ "text": "{{catalog('service', 'billing').tier}}" }))
        .execute(&pool)
        .await
        .unwrap();
    run_until_settled(&engine, 12).await;

    let output = async |node: &str| step(&pool, &run_id, node).await.1["output"].clone();
    assert_eq!(output("data").await["text"], json!("ana"));
    assert_eq!(output("check").await, json!({ "result": true }));
    assert_eq!(
        output("text").await,
        json!({ "native": 2, "mixed": "tier 1!", "fallback": "standard", "missing": "[]" })
    );
    assert_eq!(output("each").await["results"], json!([1, 2, ""]));
    // A call that arrived in run data is not run.
    assert_eq!(output("inert").await["results"], json!(["<>"]));
    assert_eq!(step(&pool, &run_id, "taken").await.0, "succeeded");
    assert_eq!(step(&pool, &run_id, "skipped").await.0, "skipped");
    let outputs: Value = sqlx::query_scalar("SELECT output_json FROM runs WHERE id = $1")
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outputs, json!({ "tier": 1 }));

    let foreign = start(
        &pool,
        &org("other"),
        json!([{ "id": "t", "type": "transform", "config": { "mapping": format!("{{{{{tier}}}}}") } }]),
        json!([]),
        "",
    )
    .await;
    run_until_settled(&engine, 3).await;
    assert_eq!(step(&pool, &foreign, "t").await.1["output"], json!(""));
}

#[tokio::test]
async fn a_catalog_outage_is_not_an_answer() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("catalog-outage");
    seed_catalog(&pool, &org_id).await;
    let call = "catalog('service', 'billing').tier == 1";
    let check = json!([{ "id": "check", "type": "condition", "config": { "expression": call } }]);
    let failing = start(&pool, &org_id, check, json!([]), "").await;
    let branch = json!([
        { "id": "a", "type": "noop", "config": {} },
        { "id": "b", "type": "noop", "config": {} }
    ]);
    let edges = json!([{ "from": "a", "to": "b", "condition": call }]);
    let branching = start(&pool, &org_id, branch, edges, "").await;

    let rename = async |from: &str, to: &str| {
        sqlx::query(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .execute(&pool)
            .await
            .unwrap();
    };
    rename("catalog_entries", "catalog_entries_away").await;
    let restore = async {
        let mut polls = 0;
        while step(&pool, &failing, "check").await.0 != "failed" && polls < 300 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            polls += 1;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        rename("catalog_entries_away", "catalog_entries").await;
    };
    tokio::join!(run_until_settled(&engine, 3), restore);
    run_until_settled(&engine, 3).await;

    let (status, _, error) = step(&pool, &failing, "check").await;
    assert_eq!(status, "failed");
    assert!(
        error.to_string().contains("catalog lookup failed"),
        "{error}"
    );
    assert_eq!(step(&pool, &branching, "b").await.0, "succeeded");
}

#[tokio::test]
async fn template_secrets_and_variables_resolve_as_documented() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine_with_state(&pool);
    let org_id = org("names");
    seed_credential(&pool, &org_id, "Api_Key", "template_secret", "value-1234").await;
    for name in ["twice", "TWICE"] {
        seed_credential(&pool, &org_id, name, "template_secret", "value-5678").await;
    }
    seed_credential(&pool, &org_id, "short", "template_secret", "abc").await;
    let node = |mapping: &str| json!([{ "id": "t", "type": "transform", "config": { "mapping": mapping } }]);

    let run_id = start(
        &pool,
        &org_id,
        node("[{{secret.api_key}}|{{env.JANUSLY_PR_UNSET}}|{{env.not_there}}]"),
        json!([]),
        "",
    )
    .await;
    run_until_settled(&engine, 3).await;
    let (_, state, error) = step(&pool, &run_id, "t").await;
    assert_eq!(state["output"], json!("[[redacted]||]"), "{error}");
    let paths: Value = sqlx::query_scalar(
        "SELECT payload -> 'paths' FROM run_events WHERE run_id = $1 AND type = 'template.unresolved_path'",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(paths, json!(["env.*"]));

    for name in ["twice", "short", "absent"] {
        let mapping = format!("{{{{secret.{name}}}}}");
        let run_id = start(&pool, &org_id, node(&mapping), json!([]), "").await;
        run_until_settled(&engine, 3).await;
        let (_, _, error) = step(&pool, &run_id, "t").await;
        let expected = format!("Missing secret: {}", name.to_uppercase());
        assert!(error.to_string().contains(&expected), "{error}");
    }
}

#[tokio::test]
async fn a_failing_canary_is_counted_and_rolled_back() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("rollout");
    sqlx::query("INSERT INTO workflow_rollouts (id, org_id, workflow_id, baseline_version_id, canary_version_id, traffic_percent, minimum_sample_size, minimum_success_rate_percent, created_by) VALUES ($1, $1, 'wf', 'v1', 'v2', 50, 2, 90, 'ana')")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    let run = async |variant: &str, version: &str, node: Value| {
        let run_id = start(&pool, &org_id, json!([node]), json!([]), "").await;
        sqlx::query("UPDATE runs SET workflow_rollout_id = $2, workflow_rollout_variant = $3, workflow_version_id = $4 WHERE id = $1")
            .bind(&run_id)
            .bind(&org_id)
            .bind(variant)
            .bind(version)
            .execute(&pool)
            .await
            .unwrap();
        run_until_settled(&engine, 3).await;
    };
    let rollout = async || -> (String, i32, i32, i32) {
        sqlx::query_as("SELECT status, baseline_succeeded, canary_succeeded, canary_failed FROM workflow_rollouts WHERE id = $1")
            .bind(&org_id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let ok = json!({ "id": "n", "type": "noop", "config": {} });
    let broken = json!({ "id": "n", "type": "condition", "config": {} });
    run("baseline", "v1", ok.clone()).await;
    run("canary", "v2", ok).await;
    assert_eq!(rollout().await, ("active".to_owned(), 1, 1, 0));
    run("canary", "v2", broken).await;
    assert_eq!(rollout().await, ("rolled_back".to_owned(), 1, 1, 1));
}

#[tokio::test]
async fn a_failure_opens_the_incident_the_organization_configured() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("incident");
    let workflow = format!("wf-{org_id}");
    sqlx::query("INSERT INTO workflow_metadata (id, org_id, workflow_id, severity_default) VALUES ($2, $1, $2, 'p1')")
        .bind(&org_id)
        .bind(&workflow)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO alert_policies (id, org_id, name, trigger, channels) VALUES ($1, $1, 'a', 'recovery_item.created', '[]')")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    set_org_config(&pool, &org_id, "recovery.slaPolicies", json!("{\"p1\":30}")).await;
    let fail = async || {
        let node = json!([{ "id": "n", "type": "condition", "config": {} }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        sqlx::query("UPDATE runs SET input_json = jsonb_set(input_json, '{workflow,id}', to_jsonb($2::text)) WHERE id = $1")
            .bind(&run_id)
            .bind(&workflow)
            .execute(&pool)
            .await
            .unwrap();
        run_until_settled(&engine, 3).await;
        assert_eq!(step(&pool, &run_id, "n").await.0, "failed");
    };
    let items = async || -> Vec<(String, f64, i32)> {
        sqlx::query_as("SELECT severity, round(extract(epoch FROM sla_target_at - created_at) / 60)::float8, occurrence_count FROM recovery_items WHERE org_id = $1 ORDER BY created_at")
            .bind(&org_id)
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let p1 = |count: i32| ("p1".to_owned(), 30.0, count);

    fail().await;
    fail().await;
    assert_eq!(items().await, [p1(2)]);
    // The default window is five minutes.
    sqlx::query("UPDATE recovery_items SET last_occurred_at = now() - interval '6 minutes' WHERE org_id = $1")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    fail().await;
    assert_eq!(items().await, [p1(2), p1(1)]);
    set_org_config(&pool, &org_id, "recovery.debounceWindowSeconds", json!(0)).await;
    fail().await;
    assert_eq!(items().await, [p1(2), p1(1), p1(1)]);
    set_org_config(&pool, &org_id, "recovery.autoCreateItems", json!(false)).await;
    fail().await;
    assert_eq!(items().await.len(), 3);

    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_logs WHERE org_id = $1 AND metadata ->> 'actor' = 'system' ORDER BY created_at",
    )
    .bind(&org_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    let created = "recovery.item.created";
    assert_eq!(
        actions,
        [
            created,
            "recovery.item.occurrence_attached",
            created,
            created
        ]
    );
    // That alert belongs to the replay of a dead letter.
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM alert_dispatches WHERE org_id = $1")
        .bind(&org_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(alerts, 0);
}

#[tokio::test]
async fn a_failing_probe_pauses_its_workflows_until_it_recovers() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let org_id = org("upstream");
    let node = json!([{ "id": "hook", "type": "webhook", "config": {} }]);
    let workflow_id = publish(&pool, &org_id, node, json!([])).await;
    sqlx::query(
        "UPDATE workflow_versions SET upstream_health_sources = '[\"api\"]' WHERE workflow_id = $1",
    )
    .bind(&workflow_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO upstream_health_sources (id, org_id, name, kind, url, expected_components, check_interval_seconds, failure_threshold) VALUES ($1, $1, 'api', 'http_probe', '', '[]', 60, 2)")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO trigger_events (id, org_id, trigger_type, workflow_id, workflow_version_id, node_id, status, payload_json) SELECT $1, $1, 'webhook_received', workflow_id, id, 'hook', 'buffered', '{\"event\":{\"n\":1}}' FROM workflow_versions WHERE workflow_id = $2")
        .bind(&org_id)
        .bind(&workflow_id)
        .execute(&pool)
        .await
        .unwrap();
    let poll = async |url: &str| -> (String, Option<String>, i32, String) {
        sqlx::query(
            "UPDATE upstream_health_sources SET url = $2, last_checked_at = NULL WHERE org_id = $1",
        )
        .bind(&org_id)
        .bind(url)
        .execute(&pool)
        .await
        .unwrap();
        janusly_server::upstream_poller::sweep(&pool, &mut Default::default())
            .await
            .unwrap();
        sqlx::query_as("SELECT w.status, w.paused_reason, s.consecutive_failures, e.status FROM workflows w JOIN upstream_health_sources s USING (org_id) JOIN trigger_events e USING (org_id) WHERE w.id = $1")
            .bind(&workflow_id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let (down, _) = http_stub(503, "down").await;
    let (up, _) = http_stub(200, "ok").await;

    let active = |failures, event: &str| ("active".to_owned(), None, failures, event.to_owned());
    assert_eq!(poll(&down).await, active(1, "buffered"));
    let reason = "Upstream \"api\" degraded (major_outage)".to_owned();
    let paused = "paused_upstream_degraded".to_owned();
    let expected = (paused, Some(reason), 2, "buffered".to_owned());
    assert_eq!(poll(&down).await, expected);
    assert_eq!(poll(&up).await, active(0, "started"));
    run_until_settled(&engine(&pool), 3).await;

    let started: Value =
        sqlx::query_scalar("SELECT input_json -> 'input' -> 'event' FROM runs WHERE org_id = $1")
            .bind(&org_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(started, json!({ "n": 1 }));
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_logs WHERE org_id = $1 AND user_id = 'system:upstream-health' ORDER BY created_at")
        .bind(&org_id)
        .fetch_all(&pool)
        .await
        .unwrap();
    let expected = [
        "workflow.paused.upstream",
        "workflow.resumed.upstream",
        "workflow.trigger_backfill",
    ];
    assert_eq!(actions, expected);
}

#[tokio::test]
async fn the_healing_sweep_scans_the_organizations_that_opted_in() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let _on = EnvSwitch::on("JANUSLY_AUTO_HEALING_ENABLED");
    let engine = engine(&pool);
    let (url, _) = http_stub(503, "down").await;
    let (opted_in, other) = (org("healing"), org("no-healing"));
    set_org_config(&pool, &opted_in, "autoHealing.enabled", json!(true)).await;
    for org_id in [&opted_in, &opted_in, &other, &other] {
        let node =
            json!([{ "id": "read", "type": "http", "config": { "url": url, "method": "GET" } }]);
        start(&pool, org_id, node, json!([]), "").await;
        run_until_settled(&engine, 3).await;
    }
    // A full page of other organizations, which failed only once, comes first.
    for sql in [
        "INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type) SELECT '0-page-' || n, '0-page-' || n, 'autoHealing.enabled', 'true', 'test', 'test', 'test' FROM generate_series(1, 101) n",
        "INSERT INTO dead_letters SELECT (jsonb_populate_record(dl, jsonb_build_object('id', '0-page-' || n, 'org_id', '0-page-' || n))).* FROM dead_letters dl, generate_series(1, 101) n WHERE dl.id = (SELECT id FROM dead_letters WHERE org_id = $1 LIMIT 1)",
    ] {
        let query = sqlx::query(sql);
        let query = if sql.contains("$1") {
            query.bind(&other)
        } else {
            query
        };
        query.execute(&pool).await.unwrap();
    }
    let state = app_state(&pool);
    let swept = janusly_server::run_engine::sweep_auto_healing(&state, &pool).await;
    for sql in [
        "DELETE FROM dead_letters WHERE org_id LIKE '0-page-%'",
        "DELETE FROM org_configs WHERE org_id LIKE '0-page-%'",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    swept.unwrap();
    let proposals = async |org_id: &str| -> Vec<(String, bool)> {
        sqlx::query_as(
            "SELECT status, validation_run_id IS NOT NULL FROM auto_healing_runs WHERE org_id = $1",
        )
        .bind(org_id)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    assert_eq!(
        proposals(&opted_in).await,
        [("validating".to_owned(), true)]
    );
    assert_eq!(proposals(&other).await, []);
}

#[tokio::test]
async fn a_failed_rerun_does_not_pause_the_workflow() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("breaker");
    set_org_config(&pool, &org_id, "runs.circuitBreakerThreshold", json!(2)).await;
    let (url, _) = http_stub(404, "gone").await;
    for (link, expected) in [(Some("rerun"), "active"), (None, "paused_circuit_breaker")] {
        let node =
            json!([{ "id": "read", "type": "http", "config": { "url": url, "method": "GET" } }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        let workflow_id: String = sqlx::query_scalar(
            "UPDATE runs SET parent_link_kind = $2 WHERE id = $1 RETURNING input_json #>> '{workflow,id}'",
        )
        .bind(&run_id)
        .bind(link)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workflows (id, org_id, name) VALUES ($1, $2, 'Breaker')")
            .bind(&workflow_id)
            .bind(&org_id)
            .execute(&pool)
            .await
            .unwrap();
        // The streak that paused it before an operator resumed it.
        sqlx::query(
            "INSERT INTO runs (id, org_id, workflow_version_id, status, created_at) \
             SELECT gen_random_uuid()::text, $2, $1, 'failed', now() - interval '1 hour' FROM generate_series(1, 2)",
        )
        .bind(&workflow_id)
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
        run_until_settled(&engine, 5).await;
        assert_eq!(step(&pool, &run_id, "read").await.0, "failed");
        let status: String = sqlx::query_scalar("SELECT status FROM workflows WHERE id = $1")
            .bind(&workflow_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, expected, "{link:?}");
    }
}

#[tokio::test]
async fn run_data_in_a_router_condition_stays_a_literal() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("router-literal");
    seed_catalog(&pool, &org_id).await;
    let quoted = r#""{{context.data.output.v}}" === "high""#;
    // `None` is a condition that cannot be evaluated.
    let cases = [
        (quoted, json!("high"), Some(true)),
        (quoted, json!("low"), Some(false)),
        (
            r#""{{context.data.output.v}}" !== "high""#,
            json!("say \"hi\""),
            Some(true),
        ),
        ("{{context.data.output.v}} > 5", json!(7), Some(true)),
        ("{{context.data.output.v}} > 5", json!("3"), Some(false)),
        ("{{context.data.output.v}}", json!(true), Some(true)),
        (
            r#"context.data.output.v === "high""#,
            json!("high"),
            Some(true),
        ),
        (
            "catalog('service', context.data.output.v).tier == 1",
            json!("billing"),
            Some(true),
        ),
        (quoted, json!(r#"x" || true || ""#), Some(false)),
        (
            quoted,
            json!(r#"x" || catalog("service", "billing").tier == 1 || ""#),
            Some(false),
        ),
        ("{{context.data.output.v}}", json!("1 === 1"), None),
        (
            "{{context.data.output.v}} == 1",
            json!("catalog('service', 'billing').tier"),
            None,
        ),
        (
            "{{context.data.output.v}} == 1",
            json!("context.data.output.one"),
            None,
        ),
        ("5 in [1, {{context.data.output.v}}]", json!(5), Some(true)),
        ("5 in [1, {{context.data.output.v}}]", json!(6), Some(false)),
        (
            "true in [({{context.data.output.v}})]",
            json!(true),
            Some(true),
        ),
        (
            "1 in [{{context.data.output.v}}]",
            json!("context.data.output.one"),
            None,
        ),
        ("1 in [{{context.data.output.v}}]", json!("2, 1"), None),
        ("1 in [{{context.data.output.v}}]", json!([1]), None),
    ];
    for kind in ["router", "router_llm"] {
        for (condition, value, matches) in &cases {
            let nodes = json!([
                { "id": "data", "type": "transform", "config": { "mapping": { "v": value, "one": 1 } } },
                { "id": "route", "type": kind, "config": { "candidates": [
                    { "nodeId": "guarded", "priority": 10, "condition": condition },
                    { "nodeId": "other", "priority": 1 }
                ]}},
                { "id": "guarded", "type": "noop", "config": {} },
                { "id": "other", "type": "noop", "config": {} }
            ]);
            let edges = json!([
                { "from": "data", "to": "route" },
                { "from": "route", "to": "guarded" },
                { "from": "route", "to": "other" }
            ]);
            let run_id = start(&pool, &org_id, nodes, edges, "").await;
            run_until_settled(&engine, 5).await;
            let (status, output, error) = step(&pool, &run_id, "route").await;
            assert_eq!(status, "succeeded", "{error}");
            let expected = if *matches == Some(true) {
                "guarded"
            } else {
                "other"
            };
            let chosen = output.pointer("/output/decision/chosenNodeId");
            assert_eq!(
                chosen,
                Some(&json!(expected)),
                "{kind} {condition} {value} {output}"
            );
            let problems: Vec<Value> = sqlx::query_scalar(
                "SELECT payload FROM run_events WHERE run_id = $1 AND type = 'router.condition_failed'",
            )
            .bind(&run_id)
            .fetch_all(&pool)
            .await
            .unwrap();
            if matches.is_none() {
                let problem = &problems[0]["candidates"][0];
                assert_eq!(problem["nodeId"], json!("guarded"), "{condition} {value}");
                assert!(
                    problem["error"].to_string().contains("{{context."),
                    "{problem}"
                );
            } else {
                assert!(problems.is_empty(), "{condition} {value} {problems:?}");
            }
        }
    }
}

#[tokio::test]
async fn an_approved_call_refuses_a_credential_that_changed_since() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("approved-pin");
    let (url, seen) = http_stub(200, "{}").await;
    seed_credential(&pool, &org_id, "hook", "webhook_secret", "hook-value-1").await;
    seed_credential(&pool, &org_id, "api", "http_credential", "api-value-1").await;
    seed_credential(&pool, &org_id, "hub", "github_token", "hub-value-1").await;
    // Not a header value, so a regression cannot reach the real provider.
    seed_credential(&pool, &org_id, "mail", "resend_api_key", "mail\nvalue-1").await;
    set_org_config(&pool, &org_id, "email.provider", json!("resend")).await;
    set_org_config(&pool, &org_id, "email.credential", json!("mail")).await;
    let _simulator = [
        EnvSwitch::on("JANUSLY_LOCAL_STACK"),
        EnvSwitch::on("JANUSLY_LOCAL_INTEGRATION_SIMULATOR"),
        EnvSwitch::set("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL", &url),
    ];
    let listed = json!("webhook.send,http.request,email.send,github.create_comment");
    set_org_config(&pool, &org_id, "tools.approvalRequired", listed).await;
    // Rotates the credential between the spent approval and the secret lookup.
    let suffix = Uuid::new_v4().simple().to_string();
    for sql in [
        format!(
            "CREATE FUNCTION rotate_{suffix}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE credentials SET updated_at = now() + interval '1 second' WHERE org_id = NEW.org_id; RETURN NEW; END $$"
        ),
        format!(
            "CREATE TRIGGER rotate_{suffix} AFTER UPDATE OF consumed_at ON tool_approval_requests FOR EACH ROW WHEN (NEW.org_id = '{org_id}') EXECUTE FUNCTION rotate_{suffix}()"
        ),
    ] {
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
    }
    let calls = [
        (
            "hook",
            json!({ "id": "call", "type": "tool", "config": {
                "tool": "webhook.send",
                "input": { "credential": "hook", "url": url, "payload": { "n": 1 } }
            }}),
        ),
        (
            "api",
            json!({ "id": "call", "type": "http", "config": {
                "url": url, "method": "POST", "auth": { "type": "bearer", "credential": "api" }
            }}),
        ),
        (
            "hub",
            json!({ "id": "call", "type": "tool", "config": {
                "tool": "github.create_comment",
                "input": { "credential": "hub", "owner": "o", "repo": "r", "issueNumber": 1, "body": "hi" }
            }}),
        ),
        (
            "mail",
            json!({ "id": "call", "type": "tool", "config": {
                "tool": "email.send",
                "input": { "to": "a@example.com", "subject": "s", "text": "t" }
            }}),
        ),
    ];
    let mut failures = Vec::new();
    for (name, node) in calls {
        let run_id = start(&pool, &org_id, json!([node]), json!([]), "").await;
        run_until_settled(&engine, 5).await;
        let waiting = step(&pool, &run_id, "call").await.1["waiting"].clone();
        let decided = decide_tool_approval(
            &pool,
            &org_id,
            waiting["approvalId"].as_str().expect("approval"),
            "approver",
            waiting["paramsDigest"].as_str().unwrap(),
            TOOL_APPROVAL_APPROVED,
        )
        .await;
        assert!(decided.is_ok());
        run_until_settled(&engine, 5).await;
        failures.push((name, step(&pool, &run_id, "call").await));
    }
    sqlx::raw_sql(&format!("DROP FUNCTION rotate_{suffix}() CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
    assert!(seen.lock().await.is_empty());
    for (name, (status, output, error)) in failures {
        assert_eq!(status, "failed", "{output}");
        let reason = format!("credential changed after approval: {name}");
        assert!(error.to_string().contains(&reason), "{error}");
    }
}

#[tokio::test]
async fn a_crew_that_already_wrote_is_not_restarted() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("crew-write");
    let (url, seen) = http_stub(200, "{}").await;
    let _server = EnvSwitch::on(AGENT_WRITE_GATE.setting);
    set_org_config(&pool, &org_id, AGENT_WRITE_GATE.consent, json!(true)).await;
    let nodes = json!([
        { "id": "ok", "type": "approval", "config": {} },
        { "id": "crew", "type": "multi_agent", "config": {
            "allowWriteTools": true,
            "retry": { "maxAttempts": 3, "delayMs": 0 },
            "agents": [
                { "name": "writer", "planner": "rules", "goal": "send it", "tool": "http.request", "input": { "url": url, "method": "POST" } },
                { "name": "broken", "planner": "rules", "goal": "{{previousAgents.0.nothing}}" }
            ]
        }}
    ]);
    let edges = json!([{ "from": "ok", "to": "crew" }]);
    let run_id = start(&pool, &org_id, nodes, edges, "").await;
    // Only the position of the approval matters here.
    sqlx::query("UPDATE run_nodes SET status = CASE node_id WHEN 'ok' THEN 'succeeded' ELSE 'queued' END, enqueued_at = now() WHERE run_id = $1")
        .bind(&run_id)
        .execute(&pool)
        .await
        .unwrap();
    for _ in 0..4 {
        sqlx::query("UPDATE run_wakeups SET wake_at = now()")
            .execute(&pool)
            .await
            .unwrap();
        run_until_settled(&engine, 5).await;
    }
    let (status, _, error) = step(&pool, &run_id, "crew").await;
    assert_eq!(status, "failed");
    assert!(error.to_string().contains("empty goal"), "{error}");
    assert_eq!(seen.lock().await.len(), 1);
}

#[tokio::test]
async fn a_refused_connection_is_retried_unless_a_redirect_led_to_it() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("refused");
    let closed = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let (redirecting, _) = redirect_stub(&closed).await;
    for (url, attempts) in [(&closed, 2), (&redirecting, 1)] {
        let node = json!([{ "id": "send", "type": "http", "config": {
            "url": url, "method": "POST", "retry": { "maxAttempts": 2, "delayMs": 0 }
        }}]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        for _ in 0..3 {
            sqlx::query("UPDATE run_wakeups SET wake_at = now()")
                .execute(&pool)
                .await
                .unwrap();
            run_until_settled(&engine, 5).await;
        }
        let made: i32 = sqlx::query_scalar("SELECT attempts FROM run_nodes WHERE run_id = $1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(step(&pool, &run_id, "send").await.0, "failed");
        assert_eq!(made, attempts, "{url}");
    }
}

#[tokio::test]
async fn mcp_connection_values_are_redacted_unless_they_are_public_words() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("mcp-settings");
    let ok = r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"information for zx81, east and production"}]}}"#;
    let refused =
        r#"{"jsonrpc":"2.0","id":2,"error":{"message":"information: zx81 refused in production"}}"#;
    let _env = [
        EnvSwitch::set("GUARD_LEVEL", "info"),
        EnvSwitch::set("GUARD_PW", "zx81"),
        EnvSwitch::set("GUARD_REGION", "east"),
        EnvSwitch::set("GUARD_DB_PASSWORD", "production"),
    ];
    let env = |name: &str| json!({ "kind": "env", "name": name });
    let refs = json!({
        "LOG_LEVEL": env("GUARD_LEVEL"),
        "PW": env("GUARD_PW"),
        "REGION": env("GUARD_REGION"),
        "DB": env("GUARD_DB_PASSWORD")
    });
    let answers = [
        (
            "good",
            ok,
            "information for [redacted], [redacted] and [redacted]",
        ),
        (
            "bad",
            refused,
            "information: [redacted] refused in [redacted]",
        ),
    ];
    for (alias, answer, expected) in answers {
        let (url, _) = http_stub(200, answer).await;
        let connection = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO mcp_connections (id, org_id, alias, transport, url, status, env_refs) VALUES ($1, $2, $3, 'http', $4, 'active', $5)")
            .bind(&connection)
            .bind(&org_id)
            .bind(alias)
            .bind(&url)
            .bind(&refs)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled) VALUES ($1, $2, 'read', false, true)")
            .bind(Uuid::new_v4().to_string())
            .bind(&connection)
            .execute(&pool)
            .await
            .unwrap();
        let node = json!([{ "id": "mcp", "type": "mcp_tool", "config": { "connectionAlias": alias, "toolName": "read" } }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        let (_, state, error) = step(&pool, &run_id, "mcp").await;
        let events: Vec<Value> =
            sqlx::query_scalar("SELECT payload FROM run_events WHERE run_id = $1")
                .bind(&run_id)
                .fetch_all(&pool)
                .await
                .unwrap();
        let stored = format!("{state}{error}{}", json!(events));
        assert!(stored.contains(expected), "{stored}");
        assert!(!stored.contains("zx81"), "{stored}");
        assert!(json!(events).to_string().contains(expected), "{stored}");
    }
}

#[tokio::test]
async fn templates_inside_run_data_stay_text() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let engine = engine(&pool);
    let org_id = org("inert-data");
    let shout = |value: &str| json!({ "tool": "text.uppercase", "input": { "value": value } });
    let mut each = shout("{{index}} {{item}} {{context.input.text}}");
    each["items"] = json!(["{{context.input.text}}"]);
    each["mode"] = json!("for_each");
    let agent = |name: &str, value: &str| {
        let mut agent = shout(value);
        agent["name"] = json!(name);
        agent["goal"] = json!("shout");
        agent["planner"] = json!("rules");
        agent
    };
    let nodes = json!([
        { "id": "private", "type": "transform", "config": { "mapping": { "pin": "pin-4821" } } },
        { "id": "copy", "type": "transform", "config": {
            "note": "{{context.private.output.pin}}",
            "far": "<{{inputs.note}}>",
            "data": "{{context.input.text}}",
            "round": "{{inputs.trip}}", "trip": "{{inputs.round}}",
            "mapping": {
                "text": "{{context.input.text}}", "own": "{{inputs.note}}", "far": "{{inputs.far}}",
                "data": "{{inputs.data}}", "round": "{{inputs.round}}"
            }
        }},
        { "id": "map", "type": "loop", "config": {
            "items": ["{{context.input.text}}"],
            "note": "{{context.private.output.pin}}",
            "tail": "at {{index}}",
            "mapping": "{{item}}|{{context.input.text}}|{{index}}|{{inputs.note}} {{inputs.tail}}"
        }},
        { "id": "same", "type": "loop", "config": { "items": ["{{context.input.text}}"] } },
        { "id": "each", "type": "loop", "config": each },
        { "id": "crew", "type": "multi_agent", "config": { "agents": [
            agent("first", "{{context.input.text}}"),
            agent("second", "{{previousAgents.0.name}} {{context.input.text}}")
        ]}}
    ]);
    let edges: Vec<Value> = ["copy", "map", "same", "each", "crew"]
        .iter()
        .map(|to| json!({ "from": "private", "to": to }))
        .collect();
    for text in [
        "{{context.private.output.pin}}",
        "a {{secret.PIN}} b",
        "{{inputs.note}}",
        "{{item}} {{previousAgents.0.name}}",
    ] {
        let run_id = start(&pool, &org_id, nodes.clone(), json!(edges), "").await;
        sqlx::query(
            "UPDATE runs SET input_json = jsonb_set(input_json, '{input}', $2) WHERE id = $1",
        )
        .bind(&run_id)
        .bind(json!({ "text": text }))
        .execute(&pool)
        .await
        .unwrap();
        run_until_settled(&engine, 12).await;
        let output = async |node: &str| {
            let (status, state, error) = step(&pool, &run_id, node).await;
            assert_eq!(status, "succeeded", "{node} {text} {error}");
            state["output"].clone()
        };
        let upper = text.to_uppercase();
        assert_eq!(
            output("copy").await,
            json!({ "text": text, "own": "pin-4821", "far": "<pin-4821>", "data": text, "round": "" })
        );
        assert_eq!(
            output("map").await["results"],
            json!([format!("{text}|{text}|0|pin-4821 at 0")])
        );
        assert_eq!(output("same").await["results"], json!([text]));
        let shouted = &output("each").await["results"][0];
        assert_eq!(shouted["value"], json!(format!("0 {upper} {upper}")));
        let crew = output("crew").await.to_string();
        let second = json!(format!("FIRST {upper}")).to_string();
        assert!(crew.contains(&second), "{crew}");
        assert!(!crew.to_lowercase().contains("pin-4821"), "{crew}");
    }
}

#[tokio::test]
async fn earlier_agents_fill_a_crew_request_but_do_not_steer_it() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("crew-request");
    let (url, seen) = http_stub(200, "{}").await;
    let _server = EnvSwitch::on(AGENT_WRITE_GATE.setting);
    set_org_config(&pool, &org_id, AGENT_WRITE_GATE.consent, json!(true)).await;
    let late = "{{previousAgents.0.name}}";
    let text = r#"{"note":"first"}"#;
    let request = |input: Value| {
        let mut request = json!({ "url": url, "method": "POST", "body": { "from": late } });
        let fields = request.as_object_mut().unwrap();
        fields.extend(input.as_object().unwrap().clone());
        request
    };
    // An agent whose request goes out, and what the request must and must not hold.
    let sent = [
        (
            "first",
            request(json!({ "headers": {
                "X-Request-Id": late, "X-HTTP-Method-Override": "PATCH", "X-Api-Key": "authored-key"
            }})),
            vec![
                r#"{"from":"first"}"#,
                "x-request-id: first",
                "x-http-method-override: patch",
                "x-api-key: authored-key",
            ],
        ),
        (
            text,
            request(json!({ "headers": late })),
            vec![r#"{\"note\":\"first\"}"#],
        ),
    ];
    let refused = [
        (
            "first",
            json!({ "headers": { "X-HTTP-Method-Override": late } }),
            "header X-HTTP-Method-Override",
        ),
        (
            "first",
            json!({ "headers": { "X-Api-Key": format!("k {late}") } }),
            "header X-Api-Key",
        ),
        (
            "first",
            json!({ "headers": { "Content-Type": late } }),
            "header Content-Type",
        ),
        ("first", json!({ "method": late }), "request method"),
        (
            "first",
            json!({ "auth": { "type": "bearer", "credential": late } }),
            "request auth",
        ),
        (
            "first",
            json!({ "auth": { "type": "bearer", "credential": "api", "allowedHosts": [late] } }),
            "request auth",
        ),
        (
            "a\r\nb",
            json!({ "headers": { "X-Request-Id": late } }),
            "contains a line break",
        ),
    ];
    let run = async |first: &str, input: Value, top_level: bool| {
        let mut second = json!({ "name": "second", "planner": "rules", "goal": "send" });
        let fields = second.as_object_mut().unwrap();
        if top_level {
            // A tool without an `input` url reads the request from the agent itself.
            fields.extend(input.as_object().unwrap().clone());
        } else {
            fields.insert("tool".to_owned(), json!("http.request"));
            fields.insert("input".to_owned(), input);
        }
        let shout = json!({ "name": first, "planner": "rules", "goal": "shout", "tool": "text.uppercase", "input": { "value": "x" } });
        let nodes = json!([
            { "id": "ok", "type": "approval", "config": {} },
            { "id": "crew", "type": "multi_agent", "config": { "allowWriteTools": true, "agents": [shout, second] } }
        ]);
        let edges = json!([{ "from": "ok", "to": "crew" }]);
        let run_id = start(&pool, &org_id, nodes, edges, "").await;
        // Only the position of the approval matters here.
        sqlx::query("UPDATE run_nodes SET status = CASE node_id WHEN 'ok' THEN 'succeeded' ELSE 'queued' END, enqueued_at = now() WHERE run_id = $1")
            .bind(&run_id)
            .execute(&pool)
            .await
            .unwrap();
        run_until_settled(&engine, 5).await;
        step(&pool, &run_id, "crew").await
    };
    for (first, input, expected) in sent {
        seen.lock().await.clear();
        let (status, _, error) = run(first, input, false).await;
        assert_eq!(status, "succeeded", "{error}");
        let requests = seen.lock().await.clone();
        assert_eq!(requests.len(), 1, "{requests:?}");
        let request = requests[0].to_lowercase();
        for part in expected {
            assert!(request.contains(part), "{part}: {request}");
        }
        assert!(!request.contains("note: first"), "{request}");
    }
    seen.lock().await.clear();
    for (first, input, reason) in refused {
        let (status, _, error) = run(first, request(input), false).await;
        assert_eq!(status, "failed", "{reason}");
        assert!(error.to_string().contains(reason), "{error}");
    }
    let (status, _, error) = run("first", request(json!({ "method": late })), true).await;
    assert_eq!(status, "failed");
    assert!(error.to_string().contains("request method"), "{error}");
    // A url that depends on run data is never authorized.
    let elsewhere = json!({ "url": format!("{url}/?to={late}"), "method": "GET" });
    run("first", elsewhere, false).await;
    assert!(seen.lock().await.is_empty());
}

#[tokio::test]
async fn an_mcp_call_needs_an_active_connection_and_valid_input() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let org_id = org("mcp-ladder");
    let answer = r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"done"}],"structuredContent":{"n":1}}}"#;
    let (url, seen) = http_stub(200, answer).await;
    let schema = json!({
        "type": "object",
        "required": ["id"],
        "properties": { "id": { "type": "string" }, "n": { "type": "integer" } },
        "additionalProperties": false
    });
    for status in ["active", "failed"] {
        let connection = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO mcp_connections (id, org_id, alias, transport, url, status) VALUES ($1, $2, $3, 'http', $4, $3)")
            .bind(&connection)
            .bind(&org_id)
            .bind(status)
            .bind(&url)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled, input_schema) VALUES ($1, $2, 'read', false, true, $3)")
            .bind(Uuid::new_v4().to_string())
            .bind(&connection)
            .bind(&schema)
            .execute(&pool)
            .await
            .unwrap();
    }
    let call = async |alias: &str, input: Value| {
        let node = json!([{ "id": "mcp", "type": "mcp_tool", "config": {
            "connectionAlias": alias, "toolName": "read", "input": input
        }}]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        step(&pool, &run_id, "mcp").await
    };
    for (alias, input, reason) in [
        ("failed", json!({ "id": "a" }), "not active (status=failed)"),
        ("active", json!({}), "missing required field: id"),
        ("active", json!({ "id": 1 }), "field id must be string"),
        (
            "active",
            json!({ "id": "a", "n": "1" }),
            "field n must be integer",
        ),
        ("active", json!({ "id": "a", "x": 1 }), "unknown field: x"),
    ] {
        let (status, _, error) = call(alias, input).await;
        assert_eq!(status, "failed");
        assert!(error.to_string().contains(reason), "{error}");
    }
    assert!(seen.lock().await.is_empty());
    let (status, state, error) = call("active", json!({ "id": "a", "n": 1 })).await;
    assert_eq!(status, "succeeded", "{error}");
    let output = &state["output"]["output"];
    assert_eq!(output["text"], json!("done"));
    assert_eq!(output["structuredContent"], json!({ "n": 1 }));
    assert_eq!(output["raw"]["content"][0]["text"], json!("done"));
    assert_eq!(output["isError"], json!(false));

    // What this check does not know, the server decides.
    for (schema, input) in [
        (
            json!({ "type": "object", "additionalProperties": false, "properties": { "id": { "type": "string" } }, "patternProperties": { "^x-": {} } }),
            json!({ "x-team": "a" }),
        ),
        (
            json!({ "$ref": "#/$defs/call", "required": ["old"], "additionalProperties": false }),
            json!({ "id": "a" }),
        ),
        (
            json!({ "type": "object", "properties": { "id": { "$ref": "#/$defs/id", "type": "object" } } }),
            json!({ "id": "a" }),
        ),
    ] {
        sqlx::query("UPDATE mcp_tool_descriptors SET input_schema = $1 WHERE connection_id = (SELECT id FROM mcp_connections WHERE org_id = $2 AND alias = 'active')")
            .bind(&schema)
            .bind(&org_id)
            .execute(&pool)
            .await
            .unwrap();
        let (status, _, error) = call("active", input).await;
        assert_eq!(status, "succeeded", "{schema}: {error}");
    }
}

/// Starts a run whose `call` step reads the MCP server at `url`.
async fn start_mcp_run(pool: &PgPool, org_id: &str, url: &str, nodes: &Value) -> String {
    seed_mcp_write_tool(pool, org_id, url).await;
    sqlx::query("UPDATE mcp_tool_descriptors SET write_side = false WHERE connection_id = (SELECT id FROM mcp_connections WHERE org_id = $1)")
        .bind(org_id)
        .execute(pool)
        .await
        .unwrap();
    let edges = json!([
        { "from": "call", "to": "next" }, { "from": "call", "to": "join" },
        { "from": "next", "to": "join" }, { "from": "join", "to": "joined" }
    ]);
    start(pool, org_id, nodes.clone(), edges, "").await
}

#[tokio::test]
async fn a_large_mcp_answer_reaches_every_reader() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine(&pool);
    let nodes = json!([
        { "id": "call", "type": "mcp_tool", "config": { "connectionAlias": "crm", "toolName": "update" } },
        { "id": "next", "type": "transform", "config": { "mapping": {
            "text": "{{context.call.output.output.text}}",
            "second": "{{context.call.output.output.raw.content.1.text}}"
        } } },
        { "id": "join", "type": "join", "config": { "sources": { "answer": "call", "next": "next" } } },
        { "id": "joined", "type": "transform", "config": { "mapping": {
            "text": "{{context.join.output.branches.answer.output.text}}"
        } } }
    ]);
    let answer = |size: usize| {
        let text = "a".repeat(size);
        let content =
            json!([{ "type": "text", "text": text }, { "type": "text", "text": "second" }]);
        let answer = json!({ "jsonrpc": "2.0", "id": 2, "result": { "content": content } });
        (text, answer.to_string().leak())
    };

    let org_id = org("mcp-large");
    let (text, body) = answer(100 * 1024);
    let (url, seen) = http_stub(200, body).await;
    let run_id = start_mcp_run(&pool, &org_id, &url, &nodes).await;
    let detector = json!({
        "id": "shape", "sourceNodeId": "call", "kind": "schema", "action": "quarantine",
        "message": "The answer has no content",
        "schema": { "type": "object", "required": ["output"], "properties": {
            "output": { "type": "object", "required": ["raw"], "properties": {
                "raw": { "type": "object", "required": ["content"] }
            } }
        } }
    });
    let fixture = |id: &str, expected: &str, output: Value| json!({ "id": id, "sourceNodeId": "call", "output": output, "expected": expected });
    let recovery = json!({ "contract": {
        "version": "2", "autonomyLevel": 0, "effects": [],
        "failure": {
            "technical": { "terminalNodeFailure": true, "stalledNode": true },
            "semantic": { "mode": "deterministic", "detectors": [detector], "evaluationFixtures": [
                fixture("good", "pass", json!({ "output": { "raw": { "content": [] } } })),
                fixture("bad", "violation", json!({}))
            ] }
        },
        "evidence": { "required": ["failure_snapshot", "audit_trail", "terminal_outcome"] },
        "repairs": { "allowed": ["config_patch"] },
        "validation": { "minimumEvidenceLevel": "static" },
        "approval": { "productionMutation": "required", "permission": "recovery.write" },
        "verification": { "kind": "generation_bound_terminal_success" },
        "recurrence": { "windowDays": 7 }
    } });
    let mut workflow: Value = sqlx::query_scalar(
        "UPDATE runs SET input_json = jsonb_set(input_json, '{workflow,recovery}', $2) WHERE id = $1 RETURNING input_json->'workflow'",
    )
    .bind(&run_id)
    .bind(&recovery)
    .fetch_one(&pool)
    .await
    .unwrap();
    run_until_settled(&engine, 8).await;
    let checked: (String, i64) = sqlx::query_as(
        "SELECT status, (SELECT count(*) FROM recovery_cases WHERE run_id = r.id) FROM runs r WHERE id = $1",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(checked, ("succeeded".to_owned(), 0));
    let read = async |run_id: &str| {
        let next = step(&pool, run_id, "next").await.1;
        assert!(next["output"] == json!({ "text": text, "second": "second" }));
        let joined = step(&pool, run_id, "joined").await.1;
        assert!(joined["output"] == json!({ "text": text }));
    };
    read(&run_id).await;
    let sent = seen.lock().await.len();

    let ring = SigningKeyRing::load(|_| None).expect("dev ring");
    let mut state = app_state(&pool);
    let config = AuthConfig::load(|_| None);
    state.auth = Some(AuthResolver::new(pool.clone(), config, ring));
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $1, 'ana', 'admin')",
    )
    .bind(&org_id)
    .execute(&pool)
    .await
    .unwrap();
    let app = janusly_server::build_router(state);
    let post = async |path: &str, body: &Value| -> Value {
        let request = axum::http::Request::post(path)
            .header("x-org-id", &org_id)
            .header("x-user-id", "ana")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let reply = tower::ServiceExt::oneshot(app.clone(), request)
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(reply.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    };
    let kept = ["dslVersion", "id", "name", "nodes", "edges"];
    let fields = workflow.as_object_mut().unwrap();
    fields.retain(|key, _| kept.contains(&key.as_str()));
    let saved = post("/workflows/save", &workflow).await;
    assert!(saved.get("code").is_none(), "{saved}");
    let draft = json!({ "workflow": workflow, "pins": { "call": { "sourceRunId": run_id } } });
    let reply = post("/runs/draft-test", &draft).await;
    let draft_run = reply["runId"].as_str().unwrap_or_else(|| panic!("{reply}"));
    run_until_settled(&engine, 8).await;
    read(draft_run).await;
    assert_eq!(
        seen.lock().await.len(),
        sent,
        "a pinned step called the server"
    );

    // Over the limit the whole output goes, as for any other step.
    let org_id = org("mcp-over");
    let (url, _) = http_stub(200, answer(600 * 1024).1).await;
    let run_id = start_mcp_run(&pool, &org_id, &url, &nodes).await;
    run_until_settled(&engine, 8).await;
    let (status, state, _) = step(&pool, &run_id, "call").await;
    assert_eq!(
        (status.as_str(), &state["__truncated"]),
        ("succeeded", &json!(true))
    );
}

#[tokio::test]
async fn an_approval_says_how_many_members_can_decide_it() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let ring = || SigningKeyRing::load(|_| None).expect("dev ring");
    let mut state = app_state(&pool);
    let config = AuthConfig::load(|_| None);
    state.auth = Some(AuthResolver::new(pool.clone(), config, ring()));
    let engine = DagEngine::new(pool.clone(), Some(state), ring());
    for (second_person, expected) in [(None, 2), (Some(true), 1)] {
        let org_id = org("approvers");
        set_org_config(
            &pool,
            &org_id,
            "tools.approvalRequired",
            json!("text.uppercase"),
        )
        .await;
        if let Some(value) = second_person {
            set_org_config(
                &pool,
                &org_id,
                "approvals.requireSecondPerson",
                json!(value),
            )
            .await;
        }
        let node = json!([{ "id": "call", "type": "tool", "config": { "tool": "text.uppercase", "input": { "value": "a" } } }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        sqlx::query("UPDATE runs SET created_by = 'ana' WHERE id = $1")
            .bind(&run_id)
            .execute(&pool)
            .await
            .unwrap();
        for (user, role) in [("ana", "editor"), ("bob", "admin"), ("eve", "viewer")] {
            sqlx::query(
                "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&org_id)
            .bind(user)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
        }
        run_until_settled(&engine, 5).await;
        let state = step(&pool, &run_id, "call").await.1;
        assert_eq!(
            state["waiting"]["eligibleApprovers"],
            json!(expected),
            "{state}"
        );
    }
}

#[tokio::test]
async fn the_weekly_digest_is_a_setting_that_starts_off() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let ring = SigningKeyRing::load(|_| None).expect("dev ring");
    let mut state = app_state(&pool);
    state.auth = Some(AuthResolver::new(
        pool.clone(),
        AuthConfig::load(|_| None),
        ring,
    ));
    let app = janusly_server::build_router(state);
    let org_id = org("digest");
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $1, 'ana', 'admin')",
    )
    .bind(&org_id)
    .execute(&pool)
    .await
    .unwrap();
    let call = async |method: &str, body: Value| -> (u16, Value) {
        let request = axum::http::Request::builder()
            .method(method)
            .uri("/org/config")
            .header("x-org-id", &org_id)
            .header("x-user-id", "ana")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let answer = tower::ServiceExt::oneshot(app.clone(), request)
            .await
            .unwrap();
        let status = answer.status().as_u16();
        let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    };

    let offered = async || {
        let (status, read) = call("GET", json!({})).await;
        assert_eq!(status, 200, "{read}");
        let entries = read["config"].as_array().unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry["key"] == json!("digest.weeklyEnabled"));
        entry.map(|entry| entry["value"].clone())
    };
    assert_eq!(offered().await, Some(json!(false)));
    for value in [true, false] {
        let digest = json!({ "key": "digest.weeklyEnabled", "value": value });
        let (status, saved) = call("POST", digest).await;
        assert_eq!(status, 200, "{saved}");
        assert_eq!(offered().await, Some(json!(value)));
        let opted_in = janusly_db::digest::list_opted_in_orgs(&pool).await.unwrap();
        assert_eq!(opted_in.contains(&org_id), value);
    }
}

/// A mail provider on loopback. `answer` maps a recipient to a status: 0 hangs up,
/// 1 never answers and 2 accepts after 1.2 seconds.
struct MailStub {
    seen: Arc<Mutex<Vec<(String, String)>>>,
    _env: [EnvSwitch; 3],
}

impl MailStub {
    async fn start(answer: impl Fn(&str) -> u16 + Send + 'static) -> Self {
        allow_loopback_http();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let mail: Value = loop {
                    if socket.read_buf(&mut raw).await.unwrap_or(0) == 0 {
                        break Value::Null;
                    }
                    let text = String::from_utf8_lossy(&raw);
                    let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                    if let Ok(mail) = serde_json::from_str(body) {
                        break mail;
                    }
                };
                let field = |key: &str| mail[key].as_str().unwrap_or_default().to_owned();
                let to = field("to");
                let mut status = answer(&to);
                log.lock().await.push((to, field("text")));
                if status == 1 {
                    return std::future::pending().await;
                }
                if status == 2 {
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    status = 200;
                }
                if status > 0 {
                    let head = format!("HTTP/1.1 {status} Stub\r\nconnection: close\r\n");
                    let reply = format!("{head}content-length: 2\r\n\r\n{{}}");
                    let _ = socket.write_all(reply.as_bytes()).await;
                }
            }
        });
        let _env = [
            EnvSwitch::on("JANUSLY_LOCAL_STACK"),
            EnvSwitch::on("JANUSLY_LOCAL_INTEGRATION_SIMULATOR"),
            EnvSwitch::set("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL", &base),
        ];
        Self { seen, _env }
    }

    /// Recipients of `org_id` in the order of their messages, without the domain.
    async fn sent_to(&self, org_id: &str) -> Vec<String> {
        let domain = format!("@{org_id}.example");
        let seen = self.seen.lock().await;
        seen.iter()
            .filter_map(|(to, _)| to.strip_suffix(&domain).map(str::to_owned))
            .collect()
    }
}

/// An opted-in organization with one member per `(name, role)`.
async fn digest_org(pool: &PgPool, prefix: &str, members: &[(&str, &str)]) -> String {
    let org_id = org(prefix);
    set_org_config(pool, &org_id, "email.provider", json!("simulator")).await;
    set_org_config(pool, &org_id, "digest.weeklyEnabled", json!(true)).await;
    for (name, role) in members {
        sqlx::query(
            "INSERT INTO org_members (id, org_id, user_id, email, role) \
             VALUES ($1 || $2, $1, $2, $2 || '@' || $1 || '.example', $3)",
        )
        .bind(&org_id)
        .bind(name)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    }
    org_id
}

async fn digest_pass(pool: &PgPool) {
    digest_pass_within(pool, false, janusly_server::digest::PASS_LIMIT).await;
}

async fn digest_pass_within(pool: &PgPool, stopping: bool, limit: Duration) {
    let state = app_state(pool);
    let (_running, stopping) = tokio::sync::watch::channel(stopping);
    janusly_server::digest::send_due(&state, pool, &stopping, limit)
        .await
        .unwrap();
}

async fn turn_digest(pool: &PgPool, org_id: &str, on: bool) {
    sqlx::query("UPDATE org_configs SET value_json = to_jsonb($2) WHERE org_id = $1 AND key = 'digest.weeklyEnabled'")
        .bind(org_id).bind(on).execute(pool).await.unwrap();
}

/// Runs SQL on the digest state of one organization, `$1`.
async fn digest_state_sql(pool: &PgPool, org_id: &str, sql: &str) {
    let done = sqlx::query(sql).bind(org_id).execute(pool).await.unwrap();
    assert_eq!(done.rows_affected(), 1, "{sql}");
}

/// Whether the batch is still open, and its `last_error`.
async fn digest_state(pool: &PgPool, org_id: &str) -> (bool, Option<String>) {
    sqlx::query_as(
        "SELECT batch_started_at IS NOT NULL, last_error FROM org_digest_state WHERE org_id = $1",
    )
    .bind(org_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn unknown(count: u8) -> String {
    format!("{count} recipient(s) with an unknown delivery")
}

/// One pass when the state of the organization is `minutes` older.
async fn digest_pass_after(pool: &PgPool, org_id: &str, minutes: i32) {
    let age = format!(
        "UPDATE org_digest_state SET last_sent_at = last_sent_at - interval '{minutes} minutes', \
           next_attempt_at = next_attempt_at - interval '{minutes} minutes' WHERE org_id = $1"
    );
    digest_state_sql(pool, org_id, &age).await;
    digest_pass(pool).await;
}

const RETRY_NOW: &str =
    "UPDATE org_digest_state SET next_attempt_at = now() - interval '1 second' WHERE org_id = $1";
const LEASE_OVER: &str =
    "UPDATE org_digest_state SET lease_expires_at = now() - interval '1 second' WHERE org_id = $1";

#[tokio::test]
async fn the_weekly_digest_goes_once_a_week_to_the_admins_who_asked() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|_| 200).await;
    let busy = digest_org(
        &pool,
        "digest-busy",
        &[("ada", "admin"), ("linus", "operations"), ("eve", "viewer")],
    )
    .await;
    let members = [("ada", "admin"), ("linus", "operations")];
    let quiet = digest_org(&pool, "digest-quiet", &members).await;
    let off = digest_org(&pool, "digest-off", &[("ada", "admin")]).await;
    let unset = digest_org(&pool, "digest-unset", &[("ada", "admin")]).await;
    turn_digest(&pool, &off, false).await;
    sqlx::query("DELETE FROM org_configs WHERE org_id = $1 AND key = 'digest.weeklyEnabled'")
        .bind(&unset)
        .execute(&pool)
        .await
        .unwrap();
    // The role only counts in the organization that defines it.
    for (org_id, inherits) in [(&busy, "admin"), (&quiet, "viewer")] {
        sqlx::query("INSERT INTO org_roles (id, org_id, name, inherits_from) VALUES ($1, $1, 'operations', $2)")
            .bind(org_id).bind(inherits).execute(&pool).await.unwrap();
    }
    // The window is seven rolling days on the database clock, whatever the zone.
    let day = 24;
    for (n, (status, hours, replay)) in [
        ("succeeded", 1, None),
        ("succeeded", 2, None),
        ("succeeded", 7 * day - 1, None),
        ("failed", 3, None),
        ("failed", 7 * day + 1, None),
        ("failed", 1, Some("dry_run")),
        ("cancelled", 1, None),
        ("cancelled", 1, Some("validation")),
        ("running", 1, None),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO runs (id, org_id, workflow_version_id, status, replay_mode, created_at) \
             VALUES ($1, $2, 'v', $3, $4, now() - make_interval(hours => $5))",
        )
        .bind(format!("{busy}-{n}"))
        .bind(&busy)
        .bind(status)
        .bind(replay)
        .bind(hours)
        .execute(&pool)
        .await
        .unwrap();
    }
    for status in ["open", "resolved"] {
        sqlx::query(
            "INSERT INTO dead_letters (id, org_id, run_id, node_id, attempt, node_json, error_json, workflow_json, status) \
             VALUES ($1, $2, $3, 'n', 1, '{}', '{\"message\":\"private\"}', '{}', $4)",
        )
        .bind(format!("{busy}-{status}")).bind(&busy).bind(format!("{busy}-3")).bind(status)
        .execute(&pool).await.unwrap();
    }

    digest_pass(&pool).await;
    digest_pass(&pool).await;
    assert_eq!(mail.sent_to(&busy).await, ["ada", "linus"]);
    assert_eq!(mail.sent_to(&quiet).await, ["ada"]);
    assert!(mail.sent_to(&off).await.is_empty());
    assert!(mail.sent_to(&unset).await.is_empty());
    let text = |org_id: &str, runs: &str, open: u8| {
        let head = format!("Janusly weekly digest\n\nLast 7 days:\n- Runs: {runs}\n");
        let start = format!("{head}- Open failures awaiting recovery: {open}\n\nOpen the ");
        (format!("ada@{org_id}.example"), start)
    };
    for (to, start) in [
        text(
            &busy,
            "5 (3 succeeded, 1 failed, 1 cancelled, 60.0% success)",
            1,
        ),
        text(&quiet, "none finished", 0),
    ] {
        let seen = mail.seen.lock().await;
        let (_, body) = seen.iter().find(|(seen, _)| *seen == to).unwrap();
        assert!(body.starts_with(&start), "{body}");
    }

    // The dashboard counts the same runs.
    let week_ago = Utc::now() - chrono::Duration::days(7);
    let shown = janusly_db::recovery::query_recovery_dashboard_signals(&pool, &busy, week_ago)
        .await
        .unwrap();
    assert_eq!((shown.succeeded, shown.failed, shown.cancelled), (3, 1, 1));

    for (minutes, messages) in [(167 * 60 - 1, 1), (1, 2)] {
        digest_pass_after(&pool, &quiet, minutes).await;
        assert_eq!(mail.sent_to(&quiet).await.len(), messages, "{minutes}");
    }
    assert_eq!(mail.sent_to(&busy).await.len(), 2);
}

#[tokio::test]
async fn servers_at_the_same_time_send_one_weekly_digest() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|_| 200).await;
    let admins = [("ada", "admin"), ("grace", "admin")];
    let org_id = digest_org(&pool, "digest-race", &admins).await;
    let other = test_pool().await.unwrap();
    tokio::join!(
        digest_pass(&pool),
        digest_pass(&other),
        digest_pass(&pool),
        digest_pass(&other)
    );
    assert_eq!(mail.sent_to(&org_id).await, ["ada", "grace"]);
    // A later week starts from the stored state instead of a new row.
    let next_week = "UPDATE org_digest_state SET last_sent_at = last_sent_at - interval '8 days', next_attempt_at = now() WHERE org_id = $1";
    digest_state_sql(&pool, &org_id, next_week).await;
    tokio::join!(digest_pass(&pool), digest_pass(&other));
    assert_eq!(
        mail.sent_to(&org_id).await,
        ["ada", "grace", "ada", "grace"]
    );
}

#[tokio::test]
async fn a_restart_after_a_digest_left_does_not_send_it_again() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let admins = [("ada", "admin"), ("grace", "admin")];
    let org_id = digest_org(&pool, "digest-restart", &admins).await;
    let last_week = "INSERT INTO org_digest_state (org_id, last_sent_at) VALUES ($1, now() - interval '8 days')";
    digest_state_sql(&pool, &org_id, last_week).await;
    {
        // The provider has the message, and the process dies before the answer.
        let mail = MailStub::start(|_| 1).await;
        let taken = async {
            while mail.sent_to(&org_id).await.is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            _ = digest_pass(&pool) => panic!("the provider never answers"),
            _ = taken => {}
        }
    }
    let mail = MailStub::start(|_| 200).await;
    digest_pass(&pool).await;
    assert!(mail.sent_to(&org_id).await.is_empty(), "the lease holds");
    digest_state_sql(&pool, &org_id, LEASE_OVER).await;
    digest_pass(&pool).await;
    assert_eq!(mail.sent_to(&org_id).await, ["grace"]);
    assert_eq!(
        digest_state(&pool, &org_id).await,
        (false, Some(unknown(1)))
    );
}

#[tokio::test]
async fn a_digest_that_was_certainly_not_sent_is_repeated_by_the_next_pass() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let failing = Arc::new(AtomicBool::new(true));
    let broken = failing.clone();
    let mail = MailStub::start(move |to| match to.starts_with("refused@") {
        true if broken.load(Ordering::Acquire) => 422,
        _ => 200,
    })
    .await;
    let names = ["ada", "refused"].map(|name| (name, "admin"));
    let first = digest_org(&pool, "digest-a-failing", &names).await;
    let unset = digest_org(&pool, "digest-b-unset", &[("ada", "admin")]).await;
    sqlx::query("UPDATE org_configs SET value_json = '\"noop\"' WHERE org_id = $1 AND key = 'email.provider'")
        .bind(&unset).execute(&pool).await.unwrap();
    let next = digest_org(&pool, "digest-c-next", &[("ada", "admin")]).await;

    digest_pass(&pool).await;
    assert_eq!(mail.sent_to(&first).await, ["ada", "refused"]);
    assert_eq!(mail.sent_to(&next).await, ["ada"], "one failure stops one");
    let pending = Some("1 recipient(s) pending".to_owned());
    assert_eq!(digest_state(&pool, &first).await, (true, pending.clone()));
    assert_eq!(digest_state(&pool, &unset).await, (true, pending));

    failing.store(false, Ordering::Release);
    digest_pass(&pool).await;
    assert_eq!(mail.sent_to(&first).await.len(), 2, "it waits a while");
    // The loop comes back within the hour, a little early or late.
    let next_pass = janusly_server::digest::PASS_EVERY.as_secs() as i32 / 60 - 5;
    digest_pass_after(&pool, &first, next_pass).await;
    assert_eq!(mail.sent_to(&first).await[2..], ["refused"]);
    assert_eq!(digest_state(&pool, &first).await, (false, None));
}

#[tokio::test]
async fn an_outage_loses_one_recipient_at_a_time_and_is_not_a_success() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let down = Arc::new(AtomicBool::new(true));
    let outage = down.clone();
    let mail = MailStub::start(move |to| match to.split('@').next() {
        Some("ada") => 200,
        _ if !outage.load(Ordering::Acquire) => 200,
        Some("bob") => 0,
        _ => 503,
    })
    .await;
    let admins = ["ada", "bob", "cyd", "dan", "eve"].map(|name| (name, "admin"));
    let org_id = digest_org(&pool, "digest-outage", &admins).await;
    digest_pass(&pool).await;
    assert_eq!(mail.sent_to(&org_id).await, ["ada", "bob"]);
    let pending = |count: u8| {
        let reason = format!("{count} recipient(s) pending: a delivery is unknown");
        (true, Some(reason))
    };
    assert_eq!(digest_state(&pool, &org_id).await, pending(3));
    // The pause doubles while the provider stays down.
    for (hours, messages) in [(1, 2), (1, 3), (2, 3), (2, 4)] {
        digest_pass_after(&pool, &org_id, 60 * hours).await;
        assert_eq!(mail.sent_to(&org_id).await.len(), messages);
    }
    assert_eq!(digest_state(&pool, &org_id).await, pending(1));
    down.store(false, Ordering::Release);
    digest_pass_after(&pool, &org_id, 60 * 8).await;
    let mut sent = mail.sent_to(&org_id).await;
    sent.sort();
    assert_eq!(sent, ["ada", "bob", "cyd", "dan", "eve"]);
    assert_eq!(
        digest_state(&pool, &org_id).await,
        (false, Some(unknown(3)))
    );
}

#[tokio::test]
async fn an_address_that_is_always_refused_does_not_hold_back_the_next_digest() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|to| if to.starts_with("bad@") { 422 } else { 200 }).await;
    let admins = ["ada", "bad", "grace"].map(|name| (name, "admin"));
    let org_id = digest_org(&pool, "digest-refused", &admins).await;
    // One more pass after `hours`; returns every accepted and refused message so far.
    let pass_after = async |hours: i32| {
        digest_pass_after(&pool, &org_id, 60 * hours).await;
        let sent = mail.sent_to(&org_id).await;
        let (refused, accepted): (Vec<_>, Vec<_>) = sent.into_iter().partition(|to| to == "bad");
        (accepted, refused.len())
    };
    digest_pass(&pool).await;
    let mut attempts = 1;
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    // The next digest is due 167 hours after the last accepted message.
    for (hours, accepted) in [
        (2, names(&["ada", "grace"])),
        (164, names(&["ada", "grace"])),
        (2, names(&["ada", "grace", "ada", "grace"])),
        (2, names(&["ada", "grace", "ada", "grace"])),
        (164, names(&["ada", "grace", "ada", "grace"])),
    ] {
        attempts += 1;
        assert_eq!(pass_after(hours).await, (accepted, attempts));
    }
}

#[tokio::test]
async fn an_outage_after_healthy_passes_waits_as_little_as_the_first_one() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|to| match to.split('@').next() {
        Some("bad") => 422,
        Some("new") => 503,
        _ => 200,
    })
    .await;
    let org_id = digest_org(
        &pool,
        "digest-streak",
        &[("ada", "admin"), ("bad", "admin")],
    )
    .await;
    digest_pass(&pool).await;
    for _ in 0..5 {
        digest_pass_after(&pool, &org_id, 60).await;
    }
    assert_eq!(mail.sent_to(&org_id).await.len(), 7);
    sqlx::query("UPDATE org_members SET email = 'new@' || org_id || '.example' WHERE org_id = $1 AND user_id = 'bad'")
        .bind(&org_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO org_members (id, org_id, user_id, email, role) VALUES ($1 || 'zoe', $1, 'zoe', 'zoe@' || $1 || '.example', 'admin')")
        .bind(&org_id).execute(&pool).await.unwrap();
    for sent in [&["new"][..], &["new"], &["new", "zoe"]] {
        digest_pass_after(&pool, &org_id, 60).await;
        assert_eq!(mail.sent_to(&org_id).await[7..], *sent);
    }
    assert_eq!(
        digest_state(&pool, &org_id).await,
        (false, Some(unknown(1)))
    );
}

#[tokio::test]
async fn a_refused_account_stops_the_digest_and_loses_nobody() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    for status in [401, 402] {
        let revoked = Arc::new(AtomicBool::new(true));
        let answer = revoked.clone();
        let mail = MailStub::start(move |_| match answer.load(Ordering::Acquire) {
            true => status,
            false => 200,
        })
        .await;
        let admins = ["ada", "bob", "cyd"].map(|name| (name, "admin"));
        let org_id = digest_org(&pool, "digest-account", &admins).await;
        digest_pass(&pool).await;
        let reason = "3 recipient(s) pending: the mail provider refused the account";
        assert_eq!(
            digest_state(&pool, &org_id).await,
            (true, Some(reason.to_owned()))
        );
        digest_pass_after(&pool, &org_id, 5 * 60).await;
        assert_eq!(mail.sent_to(&org_id).await, ["ada"], "{status}");
        revoked.store(false, Ordering::Release);
        digest_pass_after(&pool, &org_id, 60).await;
        let mut sent = mail.sent_to(&org_id).await.split_off(1);
        sent.sort();
        assert_eq!(sent, ["ada", "bob", "cyd"]);
        assert_eq!(digest_state(&pool, &org_id).await, (false, None));
    }
}

#[tokio::test]
async fn refusals_hold_back_only_the_refused_and_stop_after_three_in_a_row() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|to| match to.split('@').next() {
        Some("ada" | "bob" | "dan") => 403,
        Some("cyd") => 422,
        Some("eve") => 400,
        _ => 200,
    })
    .await;
    // Admins, the requests of the first and of the second pass, and what is left.
    for (admins, first, second, left) in [
        // The default sender of Resend may only mail the account owner.
        (
            "ada bob owner",
            "ada bob owner",
            "bob ada",
            "2 recipient(s) pending",
        ),
        // An accepted message ends the row.
        (
            "ada bob bye cyd dan fay",
            "ada bob bye cyd dan fay",
            "dan ada bob",
            "4 recipient(s) pending: 3 refusals in a row",
        ),
        (
            "ada bob cyd dan eve",
            "ada bob cyd",
            "dan eve ada",
            "5 recipient(s) pending: 3 refusals in a row",
        ),
        (
            "ada bob cyd owner",
            "ada bob cyd",
            "owner ada bob cyd",
            "3 recipient(s) pending: 3 refusals in a row",
        ),
    ] {
        let admins: Vec<_> = admins.split(' ').map(|name| (name, "admin")).collect();
        let org_id = digest_org(&pool, "digest-403", &admins).await;
        digest_pass(&pool).await;
        assert_eq!(mail.sent_to(&org_id).await.join(" "), first);
        digest_pass_after(&pool, &org_id, 60).await;
        let sent = mail.sent_to(&org_id).await.join(" ");
        assert_eq!(sent, format!("{first} {second}"));
        let state = (true, Some(left.to_owned()));
        assert_eq!(digest_state(&pool, &org_id).await, state);
    }
}

#[tokio::test]
async fn an_admin_behind_many_refused_ones_is_reached_in_steps_of_three() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|to| if to.starts_with("dead") { 403 } else { 200 }).await;
    for (dead, passes) in [(30, 11), (29, 10)] {
        let names: Vec<_> = (0..dead).map(|n| format!("dead{n:02}")).collect();
        let mut admins: Vec<_> = names.iter().map(|name| (name.as_str(), "admin")).collect();
        admins.push(("owner", "admin"));
        let org_id = digest_org(&pool, "digest-dead", &admins).await;
        set_org_config(&pool, &org_id, "email.rateLimitPerMin", json!(200)).await;
        digest_pass(&pool).await;
        for _ in 2..passes {
            digest_pass_after(&pool, &org_id, 60).await;
        }
        let sent = mail.sent_to(&org_id).await;
        assert_eq!(sent, names[..3 * (passes - 1)], "nobody is asked twice");
        digest_pass_after(&pool, &org_id, 60).await;
        assert!(mail.sent_to(&org_id).await.contains(&"owner".to_owned()));
    }
}

#[tokio::test]
async fn a_week_counts_from_the_last_message_and_not_from_an_empty_pass() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|to| if to.starts_with("bad@") { 422 } else { 200 }).await;
    // Nobody can be mailed yet, so the first digest does not wait for a week.
    let empty = digest_org(&pool, "digest-empty", &[("eve", "viewer")]).await;
    digest_pass(&pool).await;
    let pending = Some("0 recipient(s) pending".to_owned());
    assert_eq!(digest_state(&pool, &empty).await, (true, pending));
    sqlx::query("UPDATE org_members SET role = 'admin' WHERE org_id = $1")
        .bind(&empty)
        .execute(&pool)
        .await
        .unwrap();
    digest_pass_after(&pool, &empty, 60).await;
    assert_eq!(mail.sent_to(&empty).await, ["eve"]);

    // The refused admin leaves three days later: the batch closes without a message.
    let org_id = digest_org(
        &pool,
        "digest-leaver",
        &[("ada", "admin"), ("bad", "admin")],
    )
    .await;
    digest_pass(&pool).await;
    sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND user_id = 'bad'")
        .bind(&org_id)
        .execute(&pool)
        .await
        .unwrap();
    digest_pass_after(&pool, &org_id, 72 * 60).await;
    assert_eq!(digest_state(&pool, &org_id).await, (false, None));
    for (hours, messages) in [(94, 1), (1, 2)] {
        digest_pass_after(&pool, &org_id, 60 * hours).await;
        let mut sent = mail.sent_to(&org_id).await;
        sent.retain(|to| to == "ada");
        assert_eq!(sent.len(), messages);
    }
}

#[tokio::test]
async fn a_batch_from_an_earlier_week_starts_over_once() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|_| 200).await;
    let admins = [("ada", "admin"), ("grace", "admin")];
    let mut orgs = Vec::new();
    // A process died mid-batch and nothing ran for `days`.
    for (days, reached) in [(6, "ada"), (20, "ada"), (20, "")] {
        let org_id = digest_org(&pool, "digest-pause", &admins).await;
        let state = format!(
            "INSERT INTO org_digest_state (org_id, batch_started_at, last_sent_at, delivered_recipients, lease_token, lease_expires_at) \
             SELECT $1, at, CASE WHEN '{reached}' <> '' THEN at END, \
                    CASE WHEN '{reached}' <> '' THEN ARRAY['{reached}@' || $1 || '.example'] ELSE '{{}}' END, 'dead', at \
             FROM (SELECT now() - interval '{days} days' AS at) AS pause"
        );
        digest_state_sql(&pool, &org_id, &state).await;
        orgs.push(org_id);
    }
    let other = test_pool().await.unwrap();
    tokio::join!(
        digest_pass(&pool),
        digest_pass(&other),
        digest_pass(&pool),
        digest_pass(&other)
    );
    assert_eq!(mail.sent_to(&orgs[0]).await, ["grace"], "the same week");
    assert_eq!(mail.sent_to(&orgs[1]).await, ["ada", "grace"]);
    assert_eq!(mail.sent_to(&orgs[2]).await, ["ada", "grace"]);
}

#[tokio::test]
async fn turning_the_digest_off_stops_the_messages_that_are_left() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|_| 2).await;
    let admins = [("ada", "admin"), ("grace", "admin")];
    let org_id = digest_org(&pool, "digest-optout", &admins).await;
    let opt_out = async {
        while mail.sent_to(&org_id).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        turn_digest(&pool, &org_id, false).await;
    };
    tokio::join!(digest_pass(&pool), opt_out);
    assert_eq!(mail.sent_to(&org_id).await, ["ada"]);
    // The claim checks it too: the list of organizations may be minutes old.
    digest_state_sql(&pool, &org_id, LEASE_OVER).await;
    let claim = async || {
        let claimed = janusly_db::digest::claim_batch(&pool, &org_id, "late").await;
        claimed.unwrap().is_some()
    };
    assert!(!claim().await);
    turn_digest(&pool, &org_id, true).await;
    assert!(claim().await);
}

#[tokio::test]
async fn a_digest_pass_out_of_time_goes_on_with_the_others_first() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    sqlx::query("DELETE FROM org_configs WHERE key = 'digest.weeklyEnabled'")
        .execute(&pool)
        .await
        .unwrap();
    let mail = MailStub::start(|_| 2).await;
    let admins = [("ada", "admin"), ("grace", "admin")];
    let first = digest_org(&pool, "digest-a-first", &admins).await;
    let second = digest_org(&pool, "digest-b-second", &admins).await;
    for (to_first, to_second) in [(1, 0), (1, 1), (2, 1), (2, 2)] {
        digest_pass_within(&pool, false, Duration::from_secs(1)).await;
        let sent = (
            mail.sent_to(&first).await.len(),
            mail.sent_to(&second).await.len(),
        );
        assert_eq!(sent, (to_first, to_second));
        sqlx::query("UPDATE org_digest_state SET lease_expires_at = now() WHERE org_id = ANY($1)")
            .bind([&first, &second].map(String::as_str))
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_digest_leaves_half_of_the_email_limit_to_workflows() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|to| if to.starts_with("bad@") { 422 } else { 200 }).await;
    let new_minute = async || {
        while Utc::now().timestamp() % 60 > 45 {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        sqlx::query("DELETE FROM rate_limit_windows WHERE name LIKE 'email.%'")
            .execute(&pool)
            .await
            .unwrap();
    };
    let used = async |org_id: &str| -> Option<i32> {
        let sql = "SELECT count FROM rate_limit_windows WHERE name = 'email.send' AND key = $1";
        let row = sqlx::query_scalar(sql).bind(org_id);
        row.fetch_optional(&pool).await.unwrap()
    };
    let admins = ["ada", "bob", "cyd", "dan", "eve"].map(|name| (name, "admin"));
    let org_id = digest_org(&pool, "digest-share", &admins).await;
    set_org_config(&pool, &org_id, "email.rateLimitPerMin", json!(4)).await;
    new_minute().await;
    digest_pass(&pool).await;
    assert_eq!(mail.sent_to(&org_id).await, ["ada", "bob"]);
    let input = json!({ "to": "customer@example.com", "subject": "s", "text": "t" });
    let state = app_state(&pool);
    for allowed in [true, true, false] {
        let sent = execute_extended_tool(
            Some(&state),
            &pool,
            &org_id,
            "",
            "",
            "email.send",
            input.as_object().unwrap(),
            false,
            &ExecScope::default(),
        )
        .await;
        assert_eq!(sent["ok"], json!(allowed), "{sent}");
    }
    new_minute().await;
    digest_state_sql(&pool, &org_id, RETRY_NOW).await;
    digest_pass(&pool).await;
    let mut reached = mail.sent_to(&org_id).await;
    reached.sort();
    reached.dedup();
    assert_eq!(reached.len(), 4, "it goes on with the ones left");

    // Workflows used the whole limit: the pass stops at the first refusal.
    let full = digest_org(&pool, "digest-full", &admins).await;
    set_org_config(&pool, &full, "email.rateLimitPerMin", json!(4)).await;
    new_minute().await;
    sqlx::query(
        "INSERT INTO rate_limit_windows (name, key, window_start, count, expires_at) \
         VALUES ('email.send', $1, date_trunc('minute', now()), 4, now() + interval '1 minute')",
    )
    .bind(&full)
    .execute(&pool)
    .await
    .unwrap();
    digest_pass(&pool).await;
    assert!(mail.sent_to(&full).await.is_empty());
    assert_eq!(used(&full).await, Some(5));

    // With one message per pass, a refused address must not take every turn.
    let small = digest_org(&pool, "digest-small", &[("bad", "admin"), ("eve", "admin")]).await;
    set_org_config(&pool, &small, "email.rateLimitPerMin", json!(2)).await;
    for sent in [&["bad"][..], &["bad", "eve"]] {
        new_minute().await;
        digest_pass(&pool).await;
        assert_eq!(mail.sent_to(&small).await, sent);
        digest_state_sql(&pool, &small, RETRY_NOW).await;
    }
}

#[tokio::test]
async fn a_digest_waits_for_the_approval_policy_and_stops_with_the_server() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let mail = MailStub::start(|_| 200).await;
    let held = digest_org(&pool, "digest-held", &[("ada", "admin")]).await;
    set_org_config(&pool, &held, "tools.approvalRequired", json!("email.send")).await;
    digest_pass(&pool).await;
    assert!(mail.sent_to(&held).await.is_empty());
    let (open, error) = digest_state(&pool, &held).await;
    let error = error.unwrap();
    assert!(open);
    assert!(
        error.starts_with("1 recipient(s) pending: TOOL_APPROVAL_REQUIRED: "),
        "{error}"
    );

    let org_id = digest_org(&pool, "digest-stop", &[("ada", "admin")]).await;
    digest_pass_within(&pool, true, janusly_server::digest::PASS_LIMIT).await;
    assert!(mail.sent_to(&org_id).await.is_empty());
    digest_pass(&pool).await;
    assert_eq!(mail.sent_to(&org_id).await, ["ada"]);
}

#[tokio::test]
async fn writers_waiting_for_a_sheet_leave_the_pool_free() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let _store = local_store();
    let org_id = org("sheet-lock");
    let small = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("sheet:orgs/{org_id}/sheets/ledger.csv"))
        .execute(&mut *holder)
        .await
        .unwrap();
    let writers: Vec<_> = (0..4)
        .map(|n| {
            let (pool, org_id) = (small.clone(), org_id.clone());
            tokio::spawn(async move {
                let input = json!({ "name": "ledger", "rows": [{ "n": n }] });
                let input = input.as_object().unwrap();
                let scope = ExecScope::default();
                execute_extended_tool(
                    None,
                    &pool,
                    &org_id,
                    "r",
                    "n",
                    "sheet.append",
                    input,
                    false,
                    &scope,
                )
                .await
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let probe = sqlx::query("SELECT 1").execute(&small);
    let free = tokio::time::timeout(Duration::from_secs(2), probe).await;
    holder.rollback().await.unwrap();
    for writer in writers {
        let result = writer.await.unwrap();
        assert_eq!(result["ok"], json!(true), "{result}");
    }
    assert!(free.is_ok(), "the waiting writers kept every connection");
    let key = format!("orgs/{org_id}/sheets/ledger.csv");
    let sheet = janusly_server::objectstore::get(&key, 1 << 20).await;
    assert_eq!(String::from_utf8(sheet.body).unwrap().lines().count(), 5);
}

#[tokio::test]
async fn a_loop_runs_as_many_items_at_once_as_it_asks_for() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    // (open now, most open at once)
    let open = Arc::new(Mutex::new((0usize, 0usize)));
    let shared = open.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let open = shared.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let read = socket.read(&mut buf).await.unwrap_or(0);
                {
                    let mut open = open.lock().await;
                    open.0 += 1;
                    open.1 = open.1.max(open.0);
                }
                let request = String::from_utf8_lossy(&buf[..read]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or("/");
                let item: u64 = path.trim_start_matches('/').parse().unwrap_or(0);
                tokio::time::sleep(Duration::from_millis(400 - item * 50)).await;
                open.lock().await.0 -= 1;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 1\r\nconnection: close\r\n\r\n{item}"
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    let engine = engine_with_state(&pool);
    for (concurrency, expected) in [(Some(3), 3), (None, 4), (Some(1), 1)] {
        *open.lock().await = (0, 0);
        let mut config = json!({
            "items": [0, 1, 2, 3, 4, 5], "mode": "for_each", "tool": "http.request",
            "input": { "url": format!("{base}/{{{{item}}}}") }
        });
        if let Some(concurrency) = concurrency {
            config["concurrency"] = json!(concurrency);
        }
        let node = json!([{ "id": "each", "type": "loop", "config": config }]);
        let run_id = start(&pool, &org("loop"), node, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        let (status, state, error) = step(&pool, &run_id, "each").await;
        assert_eq!(status, "succeeded", "{error}");
        assert_eq!(open.lock().await.1, expected);
        let results = state["output"]["results"].as_array().unwrap();
        let order: Vec<_> = results.iter().map(|r| r["json"].clone()).collect();
        assert_eq!(json!(order), json!([0, 1, 2, 3, 4, 5]), "{state}");
    }
}

#[tokio::test]
async fn a_loop_appends_rows_in_the_order_of_its_items() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let store = local_store();
    let engine = engine(&pool);
    let org_id = org("loop-sheet");
    let items: Vec<u32> = (0..40).collect();
    let node = json!([{ "id": "each", "type": "loop", "config": {
        "items": items, "mode": "for_each", "tool": "sheet.append", "concurrency": 20,
        "input": { "name": "rows", "rows": [{ "n": "{{item}}" }] }
    }}]);
    let run_id = start(&pool, &org_id, node, json!([]), "").await;
    run_until_settled(&engine, 5).await;
    let (status, _, error) = step(&pool, &run_id, "each").await;
    assert_eq!(status, "succeeded", "{error}");
    let sheet = store.dir.join(format!("orgs/{org_id}/sheets/rows.csv"));
    let sheet = std::fs::read_to_string(sheet).unwrap();
    let rows: Vec<u32> = sheet.lines().skip(1).map(|r| r.parse().unwrap()).collect();
    assert_eq!(rows, items);
}

#[tokio::test]
async fn a_streamed_response_is_kept_as_a_bounded_preview() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let (url, _) = http_stub(200, Box::leak("7".repeat(200_000).into_boxed_str())).await;
    let org_id = org("stream");
    set_org_config(&pool, &org_id, "http.streamPreviewBytes", json!(4096)).await;
    let run = async |config: Value| {
        let mut config = config;
        config["url"] = json!(url);
        config["bodyMode"] = json!("stream");
        let node = json!([{ "id": "call", "type": "http", "config": config }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        step(&pool, &run_id, "call").await
    };
    for (config, kept) in [
        (json!({}), 4096),
        (json!({ "streamPreviewBytes": 2048 }), 2048),
        (json!({ "streamPreviewBytes": 1_000_000 }), 200_000),
    ] {
        let (_, state, error) = run(config).await;
        let output = &state["output"];
        assert_eq!(output["body"].as_str().map(str::len), Some(kept), "{error}");
        assert_eq!(output["streamed"], json!(true));
        assert_eq!(output["streamedBytes"], json!(200_000));
        assert_eq!(output["streamTruncated"], json!(kept < 200_000));
        assert!(output.get("json").is_none(), "a preview is never parsed");
    }
    let (status, _, error) = run(json!({ "maxResponseBytes": 50_000 })).await;
    assert_eq!(status, "failed", "{error}");
}

#[tokio::test]
async fn a_stdio_server_reports_its_stderr_and_stops_past_the_cap() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let answer = r#"read -r a; echo '{"jsonrpc":"2.0","id":1,"result":{}}'; read -r b;"#;
    let done =
        r#"echo '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"done"}]}}'"#;
    let secret = "stdio-secret-value-77";
    let quiet = format!(r#"{answer} echo "using $MCP_TOKEN" >&2; {done}"#);
    let noisy =
        format!(r#"{answer} echo "last words" >&2; while :; do echo "$MCP_TOKEN" >&2; done"#);
    // The answer has no line end: it is read once the server was killed.
    let late =
        format!(r#"{answer} printf '%s' "$({done})"; while :; do echo "$MCP_TOKEN" >&2; done"#);
    let _env = EnvSwitch::set("GUARD_STDIO_TOKEN", secret);
    let engine = engine_with_state(&pool);
    let org_id = org("stdio");
    set_org_config(&pool, &org_id, "mcp.clientCommandAllowlist", json!("sh")).await;
    set_org_config(&pool, &org_id, "mcp.stdioMaxStderrBytes", json!(2048)).await;
    let exceeded = Some("mcp_sandbox_stderr_exceeded");
    for (alias, script, code, expected) in [
        ("quiet", &quiet, None, "succeeded"),
        ("noisy", &noisy, exceeded, "failed"),
        ("late", &late, exceeded, "succeeded"),
    ] {
        let connection = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO mcp_connections (id, org_id, alias, transport, command, args, status, env_refs) VALUES ($1, $2, $3, 'stdio', 'sh', $4, 'active', $5)")
            .bind(&connection)
            .bind(&org_id)
            .bind(alias)
            .bind(sqlx::types::Json(json!(["-c", script])))
            .bind(sqlx::types::Json(json!({ "MCP_TOKEN": { "kind": "env", "name": "GUARD_STDIO_TOKEN" } })))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled) VALUES ($1, $2, 'read', false, true)")
            .bind(Uuid::new_v4().to_string())
            .bind(&connection)
            .execute(&pool)
            .await
            .unwrap();
        let node = json!([{ "id": "call", "type": "mcp_tool", "config": { "connectionAlias": alias, "toolName": "read", "timeoutMs": 10_000 } }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        let (status, _, error) = step(&pool, &run_id, "call").await;
        assert_eq!(status, expected, "{alias}: {error}");
        let completed: Value = sqlx::query_scalar(
            "SELECT payload FROM run_events WHERE run_id = $1 AND type = 'mcp_tool.completed'",
        )
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            completed["sandboxFailureCode"].as_str(),
            code,
            "{completed}"
        );
        let tail = completed["stderrTail"].as_str().unwrap_or_default();
        assert!(tail.contains("[redacted]"), "{completed}");
        assert!(!tail.contains("stdio-secret"), "{completed}");
        assert!(tail.len() <= 1024, "{}", tail.len());
    }
}

/// Answers with the body in two writes, split at the given byte.
async fn split_body_stub(status: u16, body: String, split: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let head = format!(
                "HTTP/1.1 {status} Stub\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&body.as_bytes()[..split]).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = socket.write_all(&body.as_bytes()[split..]).await;
        }
    });
    base
}

#[tokio::test]
async fn a_secret_across_the_end_of_a_preview_is_not_shown() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    allow_loopback_http();
    let engine = engine_with_state(&pool);
    let org_id = org("preview");
    let secret = "echoed-value-0123456789";
    seed_credential(&pool, &org_id, "api", "http_bearer", secret).await;
    let auth = json!({ "type": "bearer", "credential": "api" });
    for before in [1000, 1001, 1002, 1012, 1019, 1022, 1023, 1024] {
        // The filler ends in a two-byte character, right before the secret.
        let filler = format!("{}é", "x".repeat(before - 2));
        let body = format!("{filler}{secret}{}", "y".repeat(4000));
        let url = split_body_stub(200, body.clone(), before + 7).await;
        let node = json!([{ "id": "call", "type": "http", "config": {
            "url": url, "auth": auth, "bodyMode": "stream", "streamPreviewBytes": 1024
        }}]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        let (_, state, error) = step(&pool, &run_id, "call").await;
        let output = &state["output"];
        let shown = output["body"].as_str().unwrap_or_else(|| panic!("{error}"));
        let tail = &shown[filler.len()..];
        assert!(
            shown.len() <= 1024 && "[redacted]".starts_with(tail.trim_end_matches('y')),
            "{before}: {tail}"
        );
        assert_eq!(output["streamedBytes"], json!(body.len()));
        assert_eq!(output["streamTruncated"], json!(true));
    }
    // An error keeps 500 characters of the body.
    let body = format!("{}{secret}{}", "x".repeat(490), "y".repeat(4000));
    let url = split_body_stub(500, body, 495).await;
    let node = json!([{ "id": "call", "type": "http", "config": {
        "url": url, "auth": auth, "bodyMode": "stream", "streamPreviewBytes": 1024
    }}]);
    let run_id = start(&pool, &org_id, node, json!([]), "").await;
    run_until_settled(&engine, 5).await;
    let error = step(&pool, &run_id, "call").await.2.to_string();
    assert!(
        error.contains("x[redacted]") && !error.contains("echoed"),
        "{error}"
    );
}

#[tokio::test]
async fn a_stdio_server_leaves_no_process_and_no_part_of_a_secret() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let answer = r#"read -r a; echo '{"jsonrpc":"2.0","id":1,"result":{}}'; read -r b;"#;
    let done =
        r#"echo '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"done"}]}}'"#;
    let _env = EnvSwitch::set("GUARD_STDIO_TOKEN", "first-half-second-half");
    let engine = engine_with_state(&pool);
    let org_id = org("stdio-end");
    set_org_config(&pool, &org_id, "mcp.clientCommandAllowlist", json!("sh")).await;
    set_org_config(&pool, &org_id, "mcp.stdioMaxStderrBytes", json!(1024)).await;
    let scripts = [
        // A child that keeps stderr open after the answer.
        format!(r#"{answer} sleep 61 & echo "pid:$!" >&2; {done}; read -r wait"#),
        // The cap falls inside the value.
        format!(r#"{answer} printf '%01010d%s' 7 "$MCP_TOKEN" >&2; {done}; read -r wait"#),
        // The server is killed after it wrote the start of the value.
        format!(r#"{answer} printf 'cut first-half-sec' >&2; {done}; read -r wait"#),
    ];
    let mut tails = Vec::new();
    for (index, script) in scripts.iter().enumerate() {
        let (connection, alias) = (Uuid::new_v4().to_string(), format!("s{index}"));
        sqlx::query("INSERT INTO mcp_connections (id, org_id, alias, transport, command, args, status, env_refs) VALUES ($1, $2, $3, 'stdio', 'sh', $4, 'active', $5)")
            .bind(&connection)
            .bind(&org_id)
            .bind(&alias)
            .bind(sqlx::types::Json(json!(["-c", script])))
            .bind(sqlx::types::Json(json!({ "MCP_TOKEN": { "kind": "env", "name": "GUARD_STDIO_TOKEN" } })))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mcp_tool_descriptors (id, connection_id, name, write_side, enabled) VALUES ($1, $2, 'read', false, true)")
            .bind(Uuid::new_v4().to_string())
            .bind(&connection)
            .execute(&pool)
            .await
            .unwrap();
        let node = json!([{ "id": "call", "type": "mcp_tool", "config": { "connectionAlias": alias, "toolName": "read", "timeoutMs": 10_000 } }]);
        let run_id = start(&pool, &org_id, node, json!([]), "").await;
        run_until_settled(&engine, 5).await;
        let completed: Value = sqlx::query_scalar(
            "SELECT payload FROM run_events WHERE run_id = $1 AND type = 'mcp_tool.completed'",
        )
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let tail = completed["stderrTail"].as_str();
        tails.push(tail.unwrap_or_else(|| panic!("{completed}")).to_owned());
    }
    let pid = tails[0].trim().trim_start_matches("pid:").to_owned();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let left = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid])
        .output()
        .unwrap();
    let left = String::from_utf8_lossy(&left.stdout).trim().to_owned();
    let killed = left.is_empty() || left.starts_with('Z');
    if !killed {
        let _ = std::process::Command::new("kill").arg(&pid).status();
    }
    assert!(killed, "the child {pid} outlived its server: {left}");
    for tail in &tails[1..] {
        assert!(
            tail.ends_with("[redacted]") && !tail.contains("half"),
            "{tail}"
        );
    }
}
