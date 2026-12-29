# Runtime boundaries

The `janusly` executable (`rust/crates/janusly-server/src/main.rs`) composes
configuration, provenance, migrations, PostgreSQL pools, Axum HTTP handlers,
workflow execution, maintenance loops, internal metrics, embedded web assets,
and graceful shutdown.

- `rust/crates/janusly-core`: pure domain models, workflow validation,
  expression/template grammar, signing, RBAC, authoring, recovery policy, and
  protocol rules.
- `rust/crates/janusly-db`: SQLx PostgreSQL 18 persistence boundary and
  organization-scoped repositories.
- `rust/crates/janusly-server`: Axum HTTP transport (`routes/`), centralized
  auth (`auth.rs`), durable workflow and recovery execution (`dag_engine.rs`,
  `run_engine.rs`, `semantic_recovery_engine.rs`), task and AI executors
  (`ai_executors.rs`, `ai_runtime.rs`, `integration_tools.rs`,
  `extended_tools.rs`, `mcp_client.rs`, `outbound_http.rs`), background
  supervision (`background_loops.rs`), internal metrics (`internal_server.rs`),
  migrations (`migrate.rs`), and embedded `WebDist` (`webdist.rs`).

The API and execution engine use separate PostgreSQL pools. Background loops are
supervised and stopped before pool shutdown. A task effect may not bypass the
executor safeguards or persist through HTTP route code directly.
