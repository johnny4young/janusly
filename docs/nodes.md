# Workflow task types

The task grammar is defined in `rust/crates/janusly-core/src/workflow.rs`,
rendered by `rust/crates/janusly-core/src/grammar.rs`, and executed by
`rust/crates/janusly-core/src/dag_exec.rs` and
`rust/crates/janusly-server/src/dag_engine.rs` (with `ai_executors.rs`,
`integration_tools.rs`, and `extended_tools.rs`).

## Core types

| Type | Purpose |
| --- | --- |
| `noop` | Deterministic pass-through task. |
| `transform` | Build an output object from templates. |
| `condition` | Choose downstream paths with the bounded expression grammar. |
| `router` | Select a candidate path with deterministic routing policy. |
| `loop` | Map data or execute a bounded per-item tool call. |
| `http` | Call an HTTP endpoint through the shared SSRF-safe client, with optional first-class `auth` (`bearer` or `api_key_header` referencing an `http_credential` or `template_secret` and optional `allowedHosts` pinning). |
| `tool` | Invoke a registered integration tool. |
| `mcp_tool` | Invoke a tenant-configured external MCP tool. |
| `ai` | Produce bounded model output with fallback. |
| `agent` | Run a bounded planner/tool loop. |
| `multi_agent` | Run bounded specialist agents sequentially or in parallel. |
| `approval` | Pause until an authorized operator resumes the run. |
| `human_form` | Pause for schema-validated structured input. |
| `schedule` | Register a workflow schedule. |
| `trigger` | Define event-driven entry behavior (`webhook_received` supports both authenticated API `endpointKey` ingestion and signed inbound providers `github` / `generic_hmac` via `POST /webhooks/inbound/{provider}/{workflowId}/{nodeId}` with vault-backed `webhookCredential` and optional `allowedEvents`; all trigger nodes support optional `dedupeKeyExpr` and `dedupeWindowSeconds` for resource-scoped deduplication). |
| `subworkflow` | Start a bounded child workflow. |

## Tool results

A `tool` node's `resultPolicy` decides what an unsuccessful result envelope
(`ok: false`) does. `require_ok` fails the node, so the failure reaches the
dead-letter queue and recovery. `envelope` passes the result downstream for a
later step to branch on `result.ok`. Write-side tools, including a non-GET
`http.request`, default to `require_ok`; read-side tools default to `envelope`.
Any other value is rejected when the workflow is saved.

## Universal safeguards

- Task configuration is validated before a workflow can be saved.
- Retries and timeouts are bounded.
- Write effects are suppressed during validation replay.
- Persisted payloads are size-bounded and redact secret-shaped values.
- Loop work has item, concurrency, and failure-budget limits.
- Waiting tasks use signed, purpose-bound tokens and compare-and-set completion.
- HTTP and MCP network requests retain DNS and redirect policy through every
  connection attempt.
