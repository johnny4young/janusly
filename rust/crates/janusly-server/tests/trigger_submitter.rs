//! Who sent a trigger event decides who may approve the calls of its run.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use common::*;
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use janusly_core::tokenhmac::SigningKeyRing;
use janusly_server::auth::{AuthConfig, AuthResolver};
use janusly_server::build_router;
use janusly_server::dag_engine::DagEngine;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-service-token-9f3c";

struct Office {
    pool: PgPool,
    app: Router,
    engine: DagEngine,
    org_id: String,
    workflow_id: String,
}

impl Office {
    /// An organization that needs a second person, with ana (editor), bob and
    /// carl (admins), and a paused workflow that keeps its events.
    async fn open(pool: &PgPool, trigger: Value) -> Self {
        let ring = || SigningKeyRing::load(|_| None).expect("dev ring");
        let config =
            AuthConfig::load(|k| (k == "JANUSLY_API_SERVICE_TOKEN").then(|| TOKEN.to_owned()));
        let mut state = app_state(pool);
        state.auth = Some(AuthResolver::new(pool.clone(), config, ring()));
        let org_id = format!("org-submitter-{}", Uuid::new_v4());
        for (key, value) in [
            ("tools.approvalRequired", json!("text.uppercase")),
            ("approvals.requireSecondPerson", json!(true)),
        ] {
            set_org_config(pool, &org_id, key, value).await;
        }
        for (user, role) in [("ana", "editor"), ("bob", "admin"), ("carl", "admin")] {
            add_member(pool, &org_id, user, role).await;
        }
        let workflow_id = format!("wf-{}", Uuid::new_v4());
        let dag = json!({
            "dslVersion": "1.0", "id": workflow_id, "name": "Held events",
            "nodes": [
                { "id": "hook", "type": "webhook_received", "config": trigger },
                { "id": "call", "type": "tool", "config": { "tool": "text.uppercase", "input": { "value": "a" } } }
            ],
            "edges": [{ "from": "hook", "to": "call" }]
        });
        sqlx::query("INSERT INTO workflows (id, org_id, name, status) VALUES ($1, $2, 'Held events', 'paused_manual')")
            .bind(&workflow_id)
            .bind(&org_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) VALUES ($1, $2, $3, 1, $4)")
            .bind(Uuid::new_v4().to_string())
            .bind(&org_id)
            .bind(&workflow_id)
            .bind(sqlx::types::Json(dag))
            .execute(pool)
            .await
            .unwrap();
        Self {
            pool: pool.clone(),
            app: build_router(state.clone()),
            engine: DagEngine::new(pool.clone(), Some(state), ring()),
            org_id,
            workflow_id,
        }
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: String,
    ) -> (u16, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("x-org-id", &self.org_id)
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let answer = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = answer.status().as_u16();
        let bytes = answer.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn send_event(&self, headers: &[(&str, &str)], event_id: &str) -> (u16, Value) {
        let body = json!({ "endpointKey": "orders", "eventId": event_id, "payload": { "n": 1 } });
        let path = format!("/v1/webhooks/{}", self.workflow_id);
        self.call("POST", &path, headers, body.to_string()).await
    }

    /// Lifts the pause and starts the held events, by hand or by the sweep.
    async fn release(&self, by: Option<&str>) {
        if let Some(user) = by {
            let path = format!("/workflows/{}/resume", self.workflow_id);
            let (status, body) = self
                .call("POST", &path, &[("x-user-id", user)], "{}".to_owned())
                .await;
            assert_eq!(status, 200, "{body}");
            return;
        }
        sqlx::query("UPDATE workflows SET status = 'active' WHERE id = $1")
            .bind(&self.workflow_id)
            .execute(&self.pool)
            .await
            .unwrap();
        janusly_server::upstream_poller::sweep(&self.pool, &mut Default::default())
            .await
            .unwrap();
    }

    /// The newest run, its starter and what its held call waits for.
    async fn waiting(&self) -> (String, String, Value) {
        run_until_settled(&self.engine, 10).await;
        let (run_id, starter): (String, String) = sqlx::query_as(
            "SELECT id, created_by FROM runs WHERE org_id = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&self.org_id)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        let (_, state, error) = step(&self.pool, &run_id, "call").await;
        assert!(state["waiting"].is_object(), "{state} {error}");
        (run_id, starter, state["waiting"].clone())
    }

    /// Starts a run from an existing event or run, and reads what it waits for.
    async fn start_again(&self, user: &str, path: &str, body: Value) -> (String, Value) {
        let headers = [("x-user-id", user)];
        let (status, answer) = self.call("POST", path, &headers, body.to_string()).await;
        assert_eq!(status, 200, "{path} {answer}");
        let (run_id, starter, waiting) = self.waiting().await;
        assert_eq!(starter, user, "{path}");
        (run_id, waiting)
    }

    async fn replay_event(&self, user: &str) -> (String, Value) {
        let event: String = sqlx::query_scalar("SELECT id FROM trigger_events WHERE org_id = $1")
            .bind(&self.org_id)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        let path = format!("/v1/workflows/{}/replay-event", self.workflow_id);
        self.start_again(user, &path, json!({ "triggerEventId": event }))
            .await
    }

    async fn approve(&self, waiting: &Value, user: &str) -> (u16, Value) {
        let body = json!({
            "approvalId": waiting["approvalId"],
            "paramsDigest": waiting["paramsDigest"],
            "decision": "approve",
        });
        let headers = [("x-user-id", user)];
        self.call(
            "POST",
            "/runs/tool-approvals/decide",
            &headers,
            body.to_string(),
        )
        .await
    }

    async fn inbox_has(&self, waiting: &Value, user: &str) -> bool {
        let headers = [("x-user-id", user)];
        let (status, inbox) = self
            .call("GET", "/needs-you", &headers, String::new())
            .await;
        assert_eq!(status, 200, "{inbox}");
        inbox
            .to_string()
            .contains(waiting["approvalId"].as_str().unwrap())
    }
}

async fn add_member(pool: &PgPool, org_id: &str, user: &str, role: &str) {
    sqlx::query("INSERT INTO org_members (id, org_id, user_id, role) VALUES ($1, $2, $3, $4)")
        .bind(Uuid::new_v4().to_string())
        .bind(org_id)
        .bind(user)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
}

fn orders() -> Value {
    json!({ "endpointKey": "orders" })
}

fn code(answer: &(u16, Value)) -> (u16, &str) {
    let body = &answer.1;
    let code = body["code"].as_str().or(body["error"]["code"].as_str());
    (answer.0, code.unwrap_or_default())
}

#[tokio::test]
async fn whoever_sent_a_held_event_cannot_approve_its_run() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    for (by, starter, left) in [
        (None, "system:upstream-health", 2),
        (Some("carl"), "carl", 1),
    ] {
        let office = Office::open(&pool, orders()).await;
        let sent = office.send_event(&[("x-user-id", "ana")], "e-1").await;
        assert_eq!(sent.0, 202, "{}", sent.1);
        office.release(by).await;
        let (_, started_by, waiting) = office.waiting().await;
        assert_eq!(started_by, starter);
        assert_eq!(waiting["eligibleApprovers"], json!(left), "{waiting}");
        assert!(!office.inbox_has(&waiting, "ana").await);
        assert!(office.inbox_has(&waiting, "bob").await);
        let refused = office.approve(&waiting, "ana").await;
        assert_eq!(code(&refused), (403, "tool_approval_self"));
        let approved = office.approve(&waiting, "bob").await;
        assert_eq!(approved.0, 200, "{}", approved.1);

        let path = format!("/workflows/{}/trigger-events", office.workflow_id);
        let headers = [("x-user-id", "bob")];
        let (status, events) = office.call("GET", &path, &headers, String::new()).await;
        assert_eq!(status, 200, "{events}");
        assert!(!events.to_string().contains("ana"), "{events}");
    }
}

#[tokio::test]
async fn nobody_approves_a_run_whose_event_has_no_known_sender() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let office = Office::open(&pool, orders()).await;
    office.send_event(&[("x-user-id", "ana")], "e-1").await;
    sqlx::query("UPDATE trigger_events SET submitted_by = NULL WHERE org_id = $1")
        .bind(&office.org_id)
        .execute(&pool)
        .await
        .unwrap();
    office.release(None).await;
    let (run_id, _, waiting) = office.waiting().await;
    assert_eq!(waiting["eligibleApprovers"], json!(0));
    for user in ["ana", "bob", "carl"] {
        assert!(!office.inbox_has(&waiting, user).await);
        let refused = office.approve(&waiting, user).await;
        assert_eq!(code(&refused), (403, "tool_approval_submitter_unknown"));
        assert!(refused.1.to_string().contains("Cancel the run"));
    }
    let path = format!(
        "/needs-you/tool-approvals/{}",
        waiting["approvalId"].as_str().unwrap()
    );
    let headers = [("x-user-id", "bob")];
    let (_, read) = office.call("GET", &path, &headers, String::new()).await;
    assert_eq!(read["canDecide"], json!(false), "{read}");
    assert_eq!(read["excluded"][0]["reason"], json!("submitter_unknown"));

    // Neither way out of the refusal needs the missing name.
    let cancel = json!({ "runId": run_id }).to_string();
    let (status, body) = office.call("POST", "/run/cancel", &headers, cancel).await;
    assert_eq!(status, 200, "{body}");
    let sent = office.send_event(&[("x-user-id", "ana")], "e-2").await;
    assert_eq!(sent.0, 200, "{}", sent.1);
    let (_, _, waiting) = office.waiting().await;
    assert_eq!(office.approve(&waiting, "bob").await.0, 200);
}

#[tokio::test]
async fn an_unknown_sender_matters_only_with_a_second_person() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let office = Office::open(&pool, orders()).await;
    office.send_event(&[("x-user-id", "ana")], "e-1").await;
    sqlx::query("UPDATE trigger_events SET submitted_by = NULL WHERE org_id = $1")
        .bind(&office.org_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM org_configs WHERE org_id = $1 AND key = 'approvals.requireSecondPerson'",
    )
    .bind(&office.org_id)
    .execute(&pool)
    .await
    .unwrap();
    office.release(None).await;
    let (_, _, waiting) = office.waiting().await;
    assert_eq!(waiting["eligibleApprovers"], json!(3));
    assert_eq!(office.approve(&waiting, "ana").await.0, 200);
}

#[tokio::test]
async fn an_event_no_person_sent_can_be_approved() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let signing = "github-signing-value";
    let trigger = json!({ "provider": "github", "webhookCredential": "gh" });
    let signed = Office::open(&pool, trigger).await;
    let kind = "github_webhook_secret";
    seed_credential(&pool, &signed.org_id, "gh", kind, signing).await;
    let body = json!({ "action": "opened", "issue": { "number": 1 } }).to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(signing.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    let signature = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    let headers = [
        ("x-hub-signature-256", signature.as_str()),
        ("x-github-event", "issues"),
        ("x-github-delivery", "d-1"),
    ];
    let path = format!("/webhooks/inbound/github/{}/hook", signed.workflow_id);
    let (status, answer) = signed.call("POST", &path, &headers, body).await;
    assert_eq!(status, 202, "{answer}");

    // The name a service token gives in a header is not an identity.
    let bearer = format!("Bearer {TOKEN}");
    let headers = [("authorization", bearer.as_str()), ("x-user-id", "bob")];
    let tokened = Office::open(&pool, orders()).await;
    let sent = tokened.send_event(&headers, "e-1").await;
    assert_eq!(sent.0, 202, "{}", sent.1);

    for (office, sender) in [
        (signed, "system:webhook:github"),
        (tokened, "service-token:9f3c"),
    ] {
        let stored: String =
            sqlx::query_scalar("SELECT submitted_by FROM trigger_events WHERE org_id = $1")
                .bind(&office.org_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored, sender);
        office.release(None).await;
        let (_, _, waiting) = office.waiting().await;
        assert_eq!(waiting["eligibleApprovers"], json!(3), "{waiting}");
        assert_eq!(office.approve(&waiting, "bob").await.0, 200);
    }
}

#[tokio::test]
async fn a_sender_is_barred_only_in_the_organization_of_the_event() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let ours = Office::open(&pool, orders()).await;
    let theirs = Office::open(&pool, orders()).await;
    ours.send_event(&[("x-user-id", "ana")], "e-1").await;
    theirs.send_event(&[("x-user-id", "bob")], "e-1").await;
    ours.release(None).await;
    theirs.release(None).await;
    let (_, _, our_call) = ours.waiting().await;
    let (_, _, their_call) = theirs.waiting().await;
    let requesters = |waiting: &Value| waiting["requesterIds"].clone();
    assert_eq!(
        requesters(&our_call),
        json!(["ana", "system:upstream-health"])
    );
    assert_eq!(
        requesters(&their_call),
        json!(["bob", "system:upstream-health"])
    );
    assert_eq!(ours.approve(&their_call, "carl").await.0, 404);
    assert_eq!(ours.approve(&our_call, "bob").await.0, 200);
    assert_eq!(theirs.approve(&their_call, "ana").await.0, 200);
}

#[tokio::test]
async fn whoever_sent_an_event_cannot_approve_what_others_start_from_it() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let office = Office::open(&pool, orders()).await;
    add_member(&pool, &office.org_id, "dan", "admin").await;
    office.send_event(&[("x-user-id", "ana")], "e-1").await;
    office.release(None).await;
    let (first_run, _, waiting) = office.waiting().await;
    assert_eq!(office.approve(&waiting, "bob").await.0, 200);
    run_until_settled(&office.engine, 10).await;

    let settle = async |waiting: &Value, barred: &[&str], label: &str| {
        for user in barred {
            let refused = office.approve(waiting, user).await;
            assert_eq!(
                code(&refused),
                (403, "tool_approval_self"),
                "{label} {user}"
            );
        }
        assert_eq!(office.approve(waiting, "dan").await.0, 200, "{label}");
        run_until_settled(&office.engine, 10).await;
    };
    let (_, waiting) = office.replay_event("bob").await;
    settle(&waiting, &["ana", "bob"], "replay").await;
    let (_, waiting) = office.replay_event("carl").await;
    settle(&waiting, &["ana", "carl"], "second replay").await;

    let from_call = |run: &str, key: &str| json!({ "sourceRunId": run, key: "call" });
    let source = json!({ "sourceRunId": first_run });
    let (_, waiting) = office.start_again("carl", "/runs/replay-lab", source).await;
    settle(&waiting, &["ana", "carl"], "lab").await;
    let source = from_call(&first_run, "forkNodeId");
    let (_, waiting) = office
        .start_again("carl", "/runs/replay-lab/fork", source)
        .await;
    settle(&waiting, &["ana", "carl"], "fork").await;
    let source = from_call(&first_run, "nodeId");
    let (rerun, waiting) = office.start_again("bob", "/runs/rerun", source).await;
    settle(&waiting, &["ana", "bob"], "rerun").await;
    let source = from_call(&rerun, "nodeId");
    let (_, waiting) = office.start_again("carl", "/runs/rerun", source).await;
    settle(&waiting, &["ana", "bob", "carl"], "rerun of a rerun").await;
}

#[tokio::test]
async fn a_replay_keeps_unknown_and_no_person_apart() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    for (stored, refused) in [(None, true), (Some("system:webhook:github"), false)] {
        let office = Office::open(&pool, orders()).await;
        office.send_event(&[("x-user-id", "ana")], "e-1").await;
        office.release(None).await;
        office.waiting().await;
        sqlx::query("UPDATE trigger_events SET submitted_by = $2 WHERE org_id = $1")
            .bind(&office.org_id)
            .bind(stored)
            .execute(&pool)
            .await
            .unwrap();
        let (_, waiting) = office.replay_event("bob").await;
        let answer = office.approve(&waiting, "ana").await;
        let expected = (403, "tool_approval_submitter_unknown");
        assert_eq!(code(&answer) == expected, refused, "{}", answer.1);
        assert_eq!(answer.0 == 200, !refused, "{}", answer.1);
    }
}

/// A dead-letter replay (by hand or by auto-healing) links its run as `replay`,
/// and a child run as `subworkflow`.
#[tokio::test]
async fn a_linked_run_inherits_the_sender() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let office = Office::open(&pool, orders()).await;
    office.send_event(&[("x-user-id", "ana")], "e-1").await;
    office.release(None).await;
    let (source, _, _) = office.waiting().await;
    for (link, node) in [("replay", None), ("subworkflow", Some("call"))] {
        let run_id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO runs (id, org_id, workflow_version_id, status, created_by, parent_run_id, parent_node_id, parent_link_kind, input_json) VALUES ($1, $2, $1, 'succeeded', 'system:auto-healing', $3, $4, $5, '{}')")
            .bind(&run_id)
            .bind(&office.org_id)
            .bind(&source)
            .bind(node)
            .bind(link)
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        let requesters = janusly_db::engine_extras::list_tool_approval_requesters_tx(
            &mut conn, &run_id, "call", 32,
        )
        .await
        .unwrap();
        assert!(
            requesters.contains(&"ana".to_owned()),
            "{link} {requesters:?}"
        );
    }
}
