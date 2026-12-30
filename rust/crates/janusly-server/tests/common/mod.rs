//! Helpers shared by the PostgreSQL-backed engine tests.

#![allow(dead_code)]

use std::sync::{Arc, LazyLock, Once};
use std::time::Duration;

use janusly_core::headers::BrowserHeadersPolicy;
use janusly_core::tokenhmac::SigningKeyRing;
use janusly_core::workflow::parse_workflow;
use janusly_db::connect_api_pool;
use janusly_server::AppState;
use janusly_server::dag_engine::DagEngine;
use janusly_server::ratelimit::RateLimiter;
use janusly_server::routes::status_page::StatusPageCache;
use janusly_server::routes::system_ops::QueueHealthCache;
use janusly_server::run_engine::{RawStartInput, start_run};
use janusly_server::stream_hub::StreamHub;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

/// Serializes tests that share the one run_nodes queue.
pub static DB_QUEUE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Connects to the test database. Without one the test is skipped locally and
/// fails in CI, where a skip would look like a pass.
pub async fn test_pool() -> Option<PgPool> {
    let url = std::env::var("JANUSLY_DATABASE_URL").unwrap_or_default();
    if url.trim().is_empty() {
        assert!(
            std::env::var_os("CI").is_none(),
            "JANUSLY_DATABASE_URL must be set in CI"
        );
        eprintln!("skipped: JANUSLY_DATABASE_URL is not set");
        return None;
    }
    Some(connect_api_pool(&url, 5).await.expect("connect pg"))
}

pub async fn run_until_settled(engine: &DagEngine, max_steps: usize) {
    for _ in 0..max_steps {
        let did = engine.step_once().await.expect("step_once");
        let swept = engine.sweep_wakeups_once().await;
        if !did && swept == 0 {
            break;
        }
    }
}

pub fn engine(pool: &PgPool) -> DagEngine {
    DagEngine::new(
        pool.clone(),
        None,
        SigningKeyRing::load(|_| None).expect("dev ring"),
    )
}

pub fn app_state(pool: &PgPool) -> AppState {
    let (_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    AppState {
        headers_policy: BrowserHeadersPolicy::load(|_| None),
        readiness_probe: None,
        readiness_timeout: Duration::from_secs(1),
        auth: None,
        master_keys: None,
        limiter: Some(RateLimiter::new(pool.clone())),
        status_pages: StatusPageCache::new(),
        queue_health: QueueHealthCache::new(),
        stream_hub: StreamHub::new(),
        shutdown_rx,
        web_dist: None,
    }
}

/// An engine with server state, so it can resolve credentials.
pub fn engine_with_state(pool: &PgPool) -> DagEngine {
    DagEngine::new(
        pool.clone(),
        Some(app_state(pool)),
        SigningKeyRing::load(|_| None).expect("dev ring"),
    )
}

/// Stores a credential whose secret is `value`. Call it while holding DB_QUEUE_LOCK.
pub async fn seed_credential(pool: &PgPool, org_id: &str, name: &str, kind: &str, value: &str) {
    let variable = format!("GUARD_{}", Uuid::new_v4().simple());
    // SAFETY: the caller holds DB_QUEUE_LOCK, so no engine code reads the environment.
    unsafe { std::env::set_var(&variable, value) };
    sqlx::query(
        "INSERT INTO credentials (id, org_id, name, kind, secret_ref) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(name)
    .bind(kind)
    .bind(variable)
    .execute(pool)
    .await
    .expect("credential");
}

/// Lets the engine reach loopback stubs. Call it while holding DB_QUEUE_LOCK.
pub fn allow_loopback_http() {
    static ONCE: Once = Once::new();
    // SAFETY: tests hold DB_QUEUE_LOCK, so no engine code reads the environment.
    ONCE.call_once(|| unsafe { std::env::set_var("ALLOW_PRIVATE_HTTP_TARGETS", "true") });
}

pub async fn start(
    pool: &PgPool,
    org_id: &str,
    nodes: Value,
    edges: Value,
    replay_mode: &str,
) -> String {
    let doc = json!({
        "dslVersion": "1.0",
        "id": format!("wf-{}", Uuid::new_v4()),
        "name": "Engine guards",
        "nodes": nodes,
        "edges": edges,
    });
    let wf = parse_workflow(&serde_json::to_vec(&doc).unwrap()).unwrap();
    start_run(
        pool,
        RawStartInput {
            org_id,
            workflow: &wf,
            workflow_version_id: "",
            input: Some(json!({})),
            created_by: "requester",
            started_by: "requester",
            service_principal: "",
            replay_mode,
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
    .expect("start run")
}

pub async fn set_org_config(pool: &PgPool, org_id: &str, key: &str, value: Value) {
    sqlx::query(
        "INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type) \
         VALUES ($1, $2, $3, $4, 'test', 'test', 'test')",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(org_id)
    .bind(key)
    .bind(sqlx::types::Json(value))
    .execute(pool)
    .await
    .expect("org config");
}

/// Status, `state_json` and `error_json` of one step.
pub async fn step(pool: &PgPool, run_id: &str, node_id: &str) -> (String, Value, Value) {
    let (status, state, error): (
        String,
        Option<sqlx::types::Json<Value>>,
        Option<sqlx::types::Json<Value>>,
    ) = sqlx::query_as(
        "SELECT status, state_json, error_json FROM run_nodes WHERE run_id = $1 AND node_id = $2",
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_one(pool)
    .await
    .expect("run node");
    (
        status,
        state.map(|j| j.0).unwrap_or(Value::Null),
        error.map(|j| j.0).unwrap_or(Value::Null),
    )
}

/// Answers every request with one status and keeps the raw request text.
pub async fn http_stub(status: u16, body: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    http_stub_with(status, String::new(), body).await
}

/// Answers every request with a redirect that keeps the method.
pub async fn redirect_stub(location: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    http_stub_with(307, format!("location: {location}\r\n"), "").await
}

async fn http_stub_with(
    status: u16,
    headers: String,
    body: &'static str,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 16 * 1024];
            let read = socket.read(&mut buf).await.unwrap_or(0);
            log.lock()
                .await
                .push(String::from_utf8_lossy(&buf[..read]).into_owned());
            let answer = format!(
                "HTTP/1.1 {status} Stub\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (base, seen)
}

/// Turns one process switch on for as long as the caller holds DB_QUEUE_LOCK.
pub struct EnvSwitch(&'static str);

impl EnvSwitch {
    pub fn on(name: &'static str) -> Self {
        Self::set(name, "true")
    }

    pub fn set(name: &'static str, value: &str) -> Self {
        // SAFETY: the caller holds DB_QUEUE_LOCK, so no engine code reads the environment.
        unsafe { std::env::set_var(name, value) };
        Self(name)
    }
}

impl Drop for EnvSwitch {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { std::env::remove_var(self.0) };
    }
}

/// A folder that is the object store until the value is dropped.
pub struct LocalStore {
    pub dir: std::path::PathBuf,
    _settings: [EnvSwitch; 2],
}

pub fn local_store() -> LocalStore {
    let dir = std::env::temp_dir().join(format!("janusly-store-{}", Uuid::new_v4()));
    LocalStore {
        _settings: [
            EnvSwitch::set("JANUSLY_OBJECT_STORE_PROVIDER", "local"),
            EnvSwitch::set("JANUSLY_OBJECT_STORE_LOCAL_DIR", dir.to_str().unwrap()),
        ],
        dir,
    }
}

impl Drop for LocalStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
