//! Traces and the access log of the real executable, against a fake collector.

mod common;

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::post;
use common::test_pool;
use serde_json::{Value, json};
use uuid::Uuid;

/// Two servers would take each other's runs from the one queue.
static ONE_SERVER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const SECRET: &str = "telemetry-secret-4417";

#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Vec<Value>>>);

impl Collector {
    async fn start() -> (Self, String) {
        let collector = Self::default();
        let received = collector.0.clone();
        let take = move |axum::Json(body): axum::Json<Value>| {
            let received = received.clone();
            async move { received.lock().unwrap().push(body) }
        };
        let app = Router::new().route("/v1/traces", post(take));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (collector, url)
    }

    fn text(&self) -> String {
        json!(*self.0.lock().unwrap()).to_string()
    }

    fn spans(&self) -> Vec<Value> {
        let batches = self.0.lock().unwrap();
        let spans = batches
            .iter()
            .map(|batch| &batch["resourceSpans"][0]["scopeSpans"][0]["spans"]);
        spans
            .flat_map(|spans| spans.as_array().unwrap().clone())
            .collect()
    }
}

fn attribute(span: &Value, key: &str) -> String {
    let attributes = span["attributes"].as_array().unwrap();
    let found = attributes.iter().find(|pair| pair["key"] == key);
    let value = found.and_then(|pair| pair["value"].as_object()?.values().next());
    value
        .map(|value| value.as_str().map_or(value.to_string(), str::to_owned))
        .unwrap_or_default()
}

/// Ends the process when a test fails before it stops the server.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Server {
    child: Running,
    url: String,
    output: std::thread::JoinHandle<String>,
}

fn free_port() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port().to_string()
}

impl Server {
    async fn start(settings: &[(&str, &str)]) -> Self {
        let port = free_port();
        let database = std::env::var("JANUSLY_DATABASE_URL").unwrap();
        let command = Command::new(env!("CARGO_BIN_EXE_janusly"))
            .env_clear()
            .env("JANUSLY_DATABASE_URL", database)
            .env("JANUSLY_PORT", &port)
            .env("JANUSLY_INTERNAL_PORT", free_port())
            .env("OTEL_BSP_SCHEDULE_DELAY", "100")
            .envs(settings.iter().copied())
            .stdout(Stdio::piped())
            .spawn();
        let mut child = Running(command.expect("run janusly"));
        let mut stdout = child.0.stdout.take().unwrap();
        let output = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            text
        });
        let url = format!("http://127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(60);
        while reqwest::get(format!("{url}/readyz")).await.is_err() {
            assert!(Instant::now() < deadline, "janusly did not start");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Self { child, url, output }
    }

    /// Ends the process as an orchestrator does and returns its log.
    fn stop(mut self) -> String {
        // SAFETY: the pid belongs to a child that was not waited for yet.
        unsafe { libc::kill(self.child.0.id() as i32, libc::SIGTERM) };
        assert!(self.child.0.wait().unwrap().success());
        self.output.join().unwrap()
    }
}

async fn call(server: &Server, path: &str, id: &str, body: Value) -> Value {
    let answer = reqwest::Client::new()
        .post(format!("{}{path}", server.url))
        .header("x-org-id", "default")
        .header("x-user-id", "dev-user")
        .header("x-request-id", id)
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap()
}

fn get(server: &Server, path: &str, id: &str) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .get(format!("{}{path}", server.url))
        .header("x-org-id", "default")
        .header("x-user-id", "dev-user")
        .header("x-request-id", id)
}

async fn wait_for(pool: &sqlx::PgPool, run_id: &str, wanted: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status: String = sqlx::query_scalar("SELECT status FROM runs WHERE id = $1")
            .bind(run_id)
            .fetch_one(pool)
            .await
            .unwrap();
        if status == wanted {
            return;
        }
        assert!(Instant::now() < deadline, "the run is {status}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_and_a_run_are_traced_and_logged_without_secrets() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let _alone = ONE_SERVER.lock().await;
    let (collector, endpoint) = Collector::start().await;
    let server = Server::start(&[
        ("OTEL_EXPORTER", "otlp"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint),
        ("OTEL_SERVICE_INSTANCE_ID", "replica-1"),
        ("JANUSLY_ACCESS_LOG", "all"),
    ])
    .await;
    let http = reqwest::Client::new();
    let workflow = json!({
        "dslVersion": "1.0", "id": format!("wf-{}", Uuid::new_v4()), "name": "Traced",
        "nodes": [
            { "id": "first", "type": "noop", "config": {} },
            { "id": "refused", "type": "http", "config": {
                "method": "GET", "url": format!("http://127.0.0.1:1/{SECRET}?key={SECRET}"),
            }},
        ],
        "edges": [{ "from": "first", "to": "refused" }],
    });
    let path = format!("/v1/start?token={SECRET}");
    let body = json!({ "workflow": workflow, "input": { "password": SECRET } });
    let answer = call(&server, &path, "request-7", body).await;
    let run_id = answer["data"]["runId"].as_str();
    let run_id = run_id.unwrap_or_else(|| panic!("no run started: {answer}"));

    for path in [
        "public/status/",
        "v1/webhooks/",
        "webhooks/slack/interactions/",
    ] {
        let url = format!("{}/{path}{SECRET}?token={SECRET}", server.url);
        for request in [http.get(&url), http.post(&url).body(SECRET)] {
            request.bearer_auth(SECRET).send().await.unwrap();
        }
    }
    wait_for(&pool, run_id, "failed").await;
    let trace_id: String = sqlx::query_scalar("SELECT trace_id FROM runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let log = server.stop();

    let spans = collector.spans();
    let of_run = |name: &str, node: &str| {
        let found = spans.iter().find(|span| {
            span["name"] == name
                && attribute(span, "janusly.run_id") == run_id
                && attribute(span, "janusly.node_id") == node
        });
        found.unwrap_or_else(|| panic!("no {name} span for {node:?}"))
    };
    let request = spans
        .iter()
        .find(|span| attribute(span, "janusly.request_id") == "request-7")
        .expect("a request span");
    assert_eq!(request["name"], "POST /v1/start");
    assert_eq!(request["kind"], 2);
    assert_eq!(attribute(request, "http.route"), "/v1/start");
    assert_eq!(attribute(request, "http.response.status_code"), "200");

    let start = of_run("run.start", "");
    assert_eq!(start["parentSpanId"], request["spanId"]);
    let step = of_run("node.execute", "first");
    assert_eq!(step["status"]["code"], 1);
    assert_eq!(attribute(step, "janusly.node_type"), "noop");
    assert_eq!(attribute(step, "janusly.attempt"), "1");
    assert_eq!(of_run("node.execute", "refused")["status"]["code"], 2);
    for span in [start, step] {
        assert_eq!(attribute(span, "janusly.trace_id"), trace_id);
    }
    for parent in [request, step] {
        let inside = |span: &&Value| span["parentSpanId"] == parent["spanId"];
        let statement = spans.iter().filter(inside).find(|span| span["kind"] == 3);
        let name = statement.expect("a statement span")["name"].as_str();
        assert!(name.unwrap().starts_with("db."), "{name:?}");
    }

    let line = log
        .lines()
        .find(|line| line.contains("http request") && line.contains("request-7"));
    let line: Value = serde_json::from_str(line.expect("an access log line")).unwrap();
    let fields = &line["fields"];
    assert_eq!(fields["method"], "POST");
    assert_eq!(fields["pattern"], "POST /v1/start");
    assert_eq!(fields["status"], 200);
    assert!(fields["bytes"].is_u64() && fields["duration_ms"].is_u64());
    assert!(log.contains("GET /public/status/{token}"), "{log}");
    assert!(!log.contains("readyz"), "{log}");

    let sent = collector.text();
    assert!(sent.contains("replica-1"));
    for text in [&sent, &log] {
        assert!(!text.contains(SECRET), "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_that_leaves_is_reported_once_and_a_stream_is_not_aborted() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let _alone = ONE_SERVER.lock().await;
    let (collector, endpoint) = Collector::start().await;
    let server = Server::start(&[
        ("OTEL_EXPORTER", "otlp"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint),
        ("JANUSLY_ACCESS_LOG", "all"),
    ])
    .await;
    let workflow = json!({
        "dslVersion": "1.0", "id": format!("wf-{}", Uuid::new_v4()), "name": "Waits",
        "nodes": [{ "id": "ask", "type": "approval", "config": { "message": "Go on?" } }],
        "edges": [],
    });
    let started = call(
        &server,
        "/v1/start",
        "normal",
        json!({ "workflow": workflow }),
    )
    .await;
    let run_id = started["data"]["runId"].as_str().unwrap();

    let mut stream = get(&server, &format!("/runs/{run_id}/stream"), "stream")
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), 200);
    assert!(stream.chunk().await.unwrap().is_some());
    drop(stream);

    // The handler waits for this lock until the caller gives up.
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE runs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let left = get(&server, "/v1/runs", "left").timeout(Duration::from_millis(500));
    assert!(left.send().await.unwrap_err().is_timeout());
    tokio::time::sleep(Duration::from_millis(300)).await;
    lock.rollback().await.unwrap();
    sqlx::query("UPDATE runs SET status = 'cancelled' WHERE id = $1")
        .bind(run_id)
        .execute(&pool)
        .await
        .unwrap();
    let log = server.stop();

    let spans = collector.spans();
    for (id, status) in [("normal", Some(200)), ("stream", Some(200)), ("left", None)] {
        let lines: Vec<Value> = log
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .map(|mut line| line["fields"].take())
            .filter(|fields| fields["request_id"] == id)
            .collect();
        assert_eq!(lines.len(), 1, "{id}: {log}");
        let outcome = if status.is_some() {
            Value::Null
        } else {
            json!("aborted")
        };
        assert_eq!(lines[0]["outcome"], outcome, "{id}");
        assert_eq!(lines[0]["status"], json!(status), "{id}");

        let mine = |span: &&Value| attribute(span, "janusly.request_id") == id;
        let requests: Vec<&Value> = spans.iter().filter(mine).collect();
        assert_eq!(requests.len(), 1, "{id}");
        assert_eq!(requests[0]["status"]["message"], outcome, "{id}");
        let code = attribute(requests[0], "http.response.status_code");
        assert_eq!(
            code,
            status.map_or(String::new(), |code: i32| code.to_string())
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_shares_one_trace_id_with_its_subworkflows() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let _alone = ONE_SERVER.lock().await;
    let (collector, endpoint) = Collector::start().await;
    let server = Server::start(&[
        ("OTEL_EXPORTER", "otlp"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint),
        // The log filter must not hide spans.
        ("RUST_LOG", "off,[call]=error"),
    ])
    .await;
    let child = format!("wf-{}", Uuid::new_v4());
    let snapshot = json!({
        "dslVersion": "1.0", "id": &child, "name": "Child",
        "nodes": [{ "id": "only", "type": "noop", "config": {} }], "edges": [],
    });
    sqlx::query("INSERT INTO workflows (id, org_id, name) VALUES ($1, 'default', 'Child')")
        .bind(&child)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workflow_versions (id, org_id, workflow_id, version, dag_json) \
         VALUES ($1, 'default', $2, 1, $3)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&child)
    .bind(&snapshot)
    .execute(&pool)
    .await
    .unwrap();
    let step = |id: &str| json!({ "id": id, "type": "subworkflow", "config": { "workflowId": &child, "input": {} } });
    let workflow = json!({
        "dslVersion": "1.0", "id": format!("wf-{}", Uuid::new_v4()), "name": "Parent",
        "nodes": [step("one"), step("two")],
        "edges": [{ "from": "one", "to": "two" }],
    });
    let started = call(
        &server,
        "/v1/start",
        "start",
        json!({ "workflow": workflow }),
    )
    .await;
    let source = started["data"]["runId"].as_str().unwrap();
    wait_for(&pool, source, "succeeded").await;
    let replayed = call(
        &server,
        "/runs/replay-lab",
        "replay",
        json!({ "sourceRunId": source }),
    )
    .await;
    let replay = replayed["runId"].as_str();
    let replay = replay.unwrap_or_else(|| panic!("no replay started: {replayed}"));
    wait_for(&pool, replay, "succeeded").await;
    server.stop();

    let runs: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT id, trace_id FROM runs \
         WHERE id = $1 OR (parent_run_id = $1 AND parent_link_kind = 'subworkflow')",
    )
    .bind(replay)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(runs.len(), 3);
    let trace_id = runs[0].1.clone().expect("a trace id");
    let spans = collector.spans();
    let statement = |span: &Value| span["kind"] == 3;
    assert!(spans.iter().any(statement), "no statement span");
    for (run_id, id) in &runs {
        assert_eq!(id.as_ref(), Some(&trace_id));
        for name in ["run.start", "node.execute"] {
            let mine = |span: &&Value| {
                span["name"] == name && attribute(span, "janusly.run_id") == *run_id
            };
            let ids: Vec<String> = spans
                .iter()
                .filter(mine)
                .map(|span| attribute(span, "janusly.trace_id"))
                .collect();
            assert!(!ids.is_empty(), "no {name} span for {run_id}");
            assert!(ids.iter().all(|id| *id == trace_id), "{name}: {ids:?}");
        }
    }
}

/// The collector takes the connection and never answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_collector_that_hangs_delays_neither_requests_nor_shutdown() {
    if test_pool().await.is_none() {
        return;
    }
    let _alone = ONE_SERVER.lock().await;
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{SECRET}@{}", silent.local_addr().unwrap());
    let server = Server::start(&[
        ("OTEL_EXPORTER", "otlp"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "60000"),
        ("OTEL_BSP_MAX_QUEUE_SIZE", "8"),
        ("OTEL_BSP_MAX_EXPORT_BATCH_SIZE", "4"),
    ])
    .await;
    let started = Instant::now();
    for _ in 0..200 {
        let health = reqwest::get(format!("{}/health", server.url)).await;
        assert!(health.unwrap().status().is_success());
    }
    assert!(started.elapsed() < Duration::from_secs(30));
    silent.set_nonblocking(true).unwrap();
    assert!(silent.accept().is_ok(), "nothing was exported");
    let stopping = Instant::now();
    let log = server.stop();
    assert!(stopping.elapsed() < Duration::from_secs(20));
    assert!(!log.contains(SECRET), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_or_missing_setting_leaves_traces_off_and_the_server_up() {
    if test_pool().await.is_none() {
        return;
    }
    let _alone = ONE_SERVER.lock().await;
    let (collector, endpoint) = Collector::start().await;
    let wrong = format!("https://user:{SECRET}@collector.test");
    let cases = [
        (vec![], false),
        (vec![("OTEL_EXPORTER", "none")], false),
        (vec![("OTEL_EXPORTER", wrong.as_str())], true),
        (
            vec![
                ("OTEL_EXPORTER", "otlp"),
                ("OTEL_EXPORTER_OTLP_HEADERS", SECRET),
            ],
            true,
        ),
    ];
    for (mut settings, warns) in cases {
        settings.push(("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint));
        let server = Server::start(&settings).await;
        let refused = reqwest::get(format!("{}/v1/runs/{SECRET}?q={SECRET}", server.url)).await;
        assert!(refused.unwrap().status().is_client_error());
        let log = server.stop();
        assert_eq!(log.contains("traces are off"), warns, "{log}");
        assert!(log.contains("http request"), "failures are logged: {log}");
        assert!(!log.contains(SECRET), "{log}");
    }
    assert!(collector.spans().is_empty());
}
