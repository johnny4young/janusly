//! Deterministic demo org seeder (`janusly seed`), driven purely through the
//! public HTTP API with dev headers so seeded state matches product contracts.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use reqwest::Method;
use serde_json::{Value, json};
use url::Url;

fn env_or(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

struct SeedClient {
    http: reqwest::Client,
    base: Url,
    org_id: String,
    user_id: String,
}

impl SeedClient {
    fn new(base_url: &str, org_id: String, user_id: String) -> Result<Self, String> {
        let base = Url::parse(base_url).map_err(|e| format!("invalid JANUSLY_SEED_API: {e}"))?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("build seed http client: {e}"))?;
        Ok(Self {
            http,
            base,
            org_id,
            user_id,
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), String> {
        let url = self
            .base
            .join(path)
            .map_err(|e| format!("seed url join {path}: {e}"))?;
        let mut req = self
            .http
            .request(method, url)
            .header("x-org-id", &self.org_id)
            .header("x-user-id", &self.user_id)
            .header("accept", "application/json");
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json")
                .body(b.to_string());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("seed: API call failed at {}: {e}", self.base))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("seed: read response body: {e}"))?;
        let decoded = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))
        };
        Ok((status, decoded))
    }

    async fn must(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, String> {
        let (status, decoded) = self.call(method, path, body).await?;
        if !(200..=299).contains(&status) {
            return Err(format!("seed: call {path} failed: {status} {decoded}"));
        }
        Ok(decoded)
    }

    async fn ensure_workflow(&self, id: &str, doc: Value) -> Result<(), String> {
        let query = format!("/v1/workflows/latest?workflowId={}", urlencoding_simple(id));
        let (status, _) = self.call(Method::GET, &query, None).await?;
        if status == 200 {
            println!("  workflow {id} already present");
            return Ok(());
        }
        self.must(Method::POST, "/workflows/save", Some(&doc))
            .await?;
        println!("  workflow {id} saved");
        Ok(())
    }

    async fn start_saved(&self, workflow_id: &str, input: Option<Value>) -> Result<String, String> {
        let query = format!(
            "/v1/workflows/latest?workflowId={}",
            urlencoding_simple(workflow_id)
        );
        let latest = self.must(Method::GET, &query, None).await?;
        let doc = latest
            .get("data")
            .and_then(|d| d.get("dagJson"))
            .cloned()
            .filter(|v| !v.is_null())
            .ok_or_else(|| format!("seed: no dagJson for {workflow_id}: {latest}"))?;
        let mut body = json!({ "workflow": doc });
        if let Some(inp) = input
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("input".to_owned(), inp);
        }
        let decoded = self.must(Method::POST, "/v1/start", Some(&body)).await?;
        let run_id = decoded
            .get("runId")
            .and_then(Value::as_str)
            .or_else(|| {
                decoded
                    .get("data")
                    .and_then(|d| d.get("runId"))
                    .and_then(Value::as_str)
            })
            .ok_or_else(|| format!("seed: no runId in {decoded}"))?;
        Ok(run_id.to_owned())
    }
}

fn urlencoding_simple(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub async fn run_seed_cli() -> Result<(), String> {
    let api_base = env_or("JANUSLY_SEED_API", "http://127.0.0.1:3001");
    let org = env_or("JANUSLY_SEED_ORG", "demo-org");
    let client = SeedClient::new(&api_base, org.clone(), "seed".to_owned())?;

    println!("seeding {api_base} as org \"{org}\"");

    // 1. Dummy credentials (create-if-missing by name).
    let (_, creds_val) = client.call(Method::GET, "/credentials", None).await?;
    let mut existing: HashSet<String> = HashSet::new();
    if let Some(arr) = creds_val.as_array() {
        for row in arr {
            if let Some(name) = row.get("name").and_then(Value::as_str) {
                existing.insert(name.to_owned());
            }
        }
    }
    for (name, kind) in [("demo-slack", "slack"), ("demo-webhook", "webhook_secret")] {
        if existing.contains(name) {
            println!("  credential {name} already present");
            continue;
        }
        let payload = json!({
            "name": name,
            "kind": kind,
            "secretValue": format!("demo-secret-{name}"),
        });
        let (status, decoded) = client
            .call(Method::POST, "/credentials", Some(&payload))
            .await?;
        if !(200..=299).contains(&status) {
            let err = decoded.get("error").cloned().unwrap_or(Value::Null);
            println!("  credential {name} skipped: {status} {err}");
        } else {
            println!("  credential {name} created");
        }
    }

    // 2. Deterministic workflows.
    client
        .ensure_workflow(
            "demo-child",
            json!({
                "id": "demo-child",
                "name": "Demo · child enrichment",
                "dslVersion": "1.0",
                "nodes": [{
                    "id": "enrich",
                    "type": "transform",
                    "config": { "mapping": { "enriched": "{{context.input.value}}-ok" } }
                }],
                "edges": [],
                "outputs": { "result": "{{context.enrich.output.enriched}}" }
            }),
        )
        .await?;

    client
        .ensure_workflow(
            "demo-pipeline",
            json!({
                "id": "demo-pipeline",
                "name": "Demo · order pipeline",
                "dslVersion": "1.0",
                "nodes": [
                    {
                        "id": "shape",
                        "type": "transform",
                        "config": { "mapping": { "total": "{{context.input.total}}" } }
                    },
                    {
                        "id": "tag",
                        "type": "tool",
                        "config": {
                            "tool": "text.uppercase",
                            "input": { "value": "order {{context.input.total}}" }
                        }
                    },
                    { "id": "done", "type": "noop", "config": {} }
                ],
                "edges": [
                    { "from": "shape", "to": "tag" },
                    { "from": "tag", "to": "done" }
                ]
            }),
        )
        .await?;

    client
        .ensure_workflow(
            "demo-parent",
            json!({
                "id": "demo-parent",
                "name": "Demo · parent with subworkflow",
                "dslVersion": "1.0",
                "nodes": [
                    {
                        "id": "call",
                        "type": "subworkflow",
                        "config": { "workflowId": "demo-child", "input": { "value": "42" } }
                    },
                    {
                        "id": "after",
                        "type": "transform",
                        "config": { "mapping": { "got": "{{context.call.output.result}}" } }
                    }
                ],
                "edges": [{ "from": "call", "to": "after" }]
            }),
        )
        .await?;

    client
        .ensure_workflow(
            "demo-report",
            json!({
                "id": "demo-report",
                "name": "Demo · nightly report",
                "dslVersion": "1.0",
                "nodes": [
                    {
                        "id": "tick",
                        "type": "schedule",
                        "config": { "cronExpression": "0 3 * * *" }
                    },
                    { "id": "build", "type": "noop", "config": {} }
                ],
                "edges": [{ "from": "tick", "to": "build" }]
            }),
        )
        .await?;

    client
        .ensure_workflow(
            "demo-flaky-ingest",
            json!({
                "id": "demo-flaky-ingest",
                "name": "Demo · flaky ingest",
                "dslVersion": "1.0",
                "nodes": [{
                    "id": "fetch",
                    "type": "http",
                    "config": {
                        "url": "https://demo-ingest.invalid/feed",
                        "retry": { "maxAttempts": 1 }
                    }
                }],
                "edges": []
            }),
        )
        .await?;

    // 3. Runs: top up only when the org looks empty (idempotent-by-count).
    let (_, runs_page) = client.call(Method::GET, "/v1/runs?limit=50", None).await?;
    let run_count = runs_page
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if run_count >= 6 {
        println!("  runs already populated ({run_count}) — skipping");
    } else {
        let mut started: Vec<String> = Vec::with_capacity(6);
        for i in 0..3 {
            started.push(
                client
                    .start_saved(
                        "demo-pipeline",
                        Some(json!({ "total": format!("{}", 100 + i) })),
                    )
                    .await?,
            );
        }
        started.push(client.start_saved("demo-parent", None).await?);
        for _ in 0..2 {
            started.push(client.start_saved("demo-flaky-ingest", None).await?);
        }
        println!(
            "  started {} runs; waiting for terminal states…",
            started.len()
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        for id in &started {
            loop {
                let query = format!("/v1/status?runId={}", urlencoding_simple(id));
                let (_, status_body) = client.call(Method::GET, &query, None).await?;
                let status = status_body
                    .get("data")
                    .and_then(|d| d.get("run"))
                    .and_then(|r| r.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if matches!(status, "succeeded" | "failed" | "cancelled") {
                    break;
                }
                if Instant::now() > deadline {
                    println!("  run {id} did not settle in time (continuing)");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }

    // 4. Summary.
    let (_, dlq) = client.call(Method::GET, "/v1/dlq", None).await?;
    let dlq_count = dlq
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let (_, items_page) = client.call(Method::GET, "/recovery/items", None).await?;
    let incident_count = items_page
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    println!("seed complete: org \"{org}\" — dlq rows {dlq_count}, incidents {incident_count}");
    println!("open the web with x-org-id {org} to browse the populated views");
    Ok(())
}
