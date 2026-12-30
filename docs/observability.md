# Observability

Janusly exposes metrics and build identity on one internal listener. The default
address is `127.0.0.1:9464`; it is not part of the public API.

## Metrics

Important series include:

- `janusly_queue_depth` (labeled by `state`, including `queued`, `waiting`, and `active`)
- `janusly_queue_wait_seconds` (histogram from durable eligibility to claim;
  retry backoff is excluded)
- `janusly_runs_terminal_total`
- `janusly_rate_limit_degraded_buckets`
- workflow task duration, retry, and failure metrics
- `janusly_sweep_pass_seconds`,
  `janusly_sweep_last_success_timestamp_seconds`, and
  `janusly_sweep_failures_total`, labeled from a closed catalog of the ten
  supervised maintenance loops (including the immediate-then-daily confidence
  calibration fit)
- `janusly_retention_failures_total{table}` and
  `janusly_retention_orgs_skipped`: data retention table failures and the
  organizations with a failed or skipped table in the last pass. An
  organization that archives run events without an object store shows up here
  and in one Warn per pass, but does not fail the retention sweep.
  `table="stored_objects"` counts passes that could not delete the files of
  expired runs, for example without the `s3:DeleteObject` permission
- `janusly_http_requests_total{pattern,status}` and
  `janusly_http_request_seconds{pattern}`: the RED series of the public
  listener, labeled by the registered route pattern (requests outside the
  gated route table share `other`; long-lived streams are counted but not
  timed)
- `janusly_db_pool_connections{pool,state}`,
  `janusly_db_pool_acquires_total{pool,outcome}` and
  `janusly_db_pool_acquire_wait_seconds_total{pool}` from `sqlx::PgPool` for
  the `api` and `worker` pools (`rust/crates/janusly-server/src/internal_server.rs`
  exposes `janusly_db_pool_connections{pool,state}` for `size` and `idle`,
  along with `target_info`, `janusly_rate_limit_degraded_buckets`,
  `janusly_queue_depth`, `janusly_dead_letters_open`,
  `janusly_sweep_runs_total`, and `janusly_sweep_failures_total`)
- `janusly_dead_letters{status}`: the production recovery queue by status
- `janusly_ai_cost_usd_total{provider,model}` and
  `janusly_ai_tokens_total{provider,model,kind}` from every recorded AI call
  (counter vectors: the families appear with the first recorded call, which
  is why the shipped dashboard does not reference them)
- `target_info` with service and instance identity

Failed and slow requests (every request with `JANUSLY_ACCESS_LOG=all`)
write one structured access-log line (`http request`) carrying method,
path, pattern, status, bytes, duration and the request id that
`X-Request-Id` returned to the caller; `/health` and `/readyz` probes are
left out. `JANUSLY_LOG_LEVEL` sets the log floor.

The public `/health` response exposes only bounded safe status: `ok` is a
constant liveness marker, and the rate-limiter and queue fields are the
bounded public projections. Readiness (a live database) is `/readyz`.
Detailed operational state and Prometheus output stay on protected surfaces.

## Traces

Every public request runs under one server span named by its route pattern
(`other` outside the gated table) carrying method, path, status and the
request id, and every pooled statement runs under one client span named
after its SQLx query (`janusly-db`); node executions keep their
`node.execute` span. Without a configured exporter the global tracer is a
no-op and the spans cost nothing.

`OTEL_EXPORTER` accepts:

- unset or `none`: no export (the default — the spans are opened but the
  global tracer is a no-op);
- `console` for local structured trace output on stdout — ask for it by
  name and only locally: it writes one JSON document per span, one per
  request and per SQL statement, which under a container log driver becomes
  a serialized write on the hot path;
- `otlp` for OTLP/HTTP export.

`JANUSLY_DB_TRACING` (`on` | `off`) overrides whether the per-statement
PostgreSQL spans are attached; by default they follow `OTEL_EXPORTER`.
`JANUSLY_ACCESS_LOG` (`all` | `errors` | `off`, default `errors`) decides
which requests reach the access log: by default failures (4xx, 5xx) and slow
requests (over one second), each with its request id.

Use `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` for an explicit trace endpoint and
`OTEL_SERVICE_INSTANCE_ID` for stable instance labeling.

Outbound Anthropic calls go through Janusly's own HTTP client in
`rust/crates/janusly-server/src/ai_runtime.rs` (ignoring
`ANTHROPIC_OPEN_TELEMETRY*` environment variables) so LLM telemetry stays
under Janusly's own span scope and redaction boundaries.

## Local stack

```bash
docker compose -f deploy/observability/compose.local.yml up -d
```

The stack contains Alloy, Prometheus, Alertmanager, Tempo, and Grafana. Alloy scrapes
`host.docker.internal:9464`. On platforms where a container cannot reach the
host loopback listener, set `JANUSLY_INTERNAL_HOST=0.0.0.0` only while the
collector network is protected. The root application Compose file already uses
that container-internal bind while publishing `9464` only on host loopback; the
standalone process default remains `127.0.0.1`.

Local endpoints:

- Grafana: <http://127.0.0.1:3000>
- Prometheus: <http://127.0.0.1:9090>
- Alertmanager: <http://127.0.0.1:9093>
- Tempo: <http://127.0.0.1:3200>
- Alloy: <http://127.0.0.1:12345>

## Grafana Cloud

Copy `deploy/observability/cloud.env.example` to the ignored `cloud.env`, fill
the Cloud metrics and trace credentials, then run:

```bash
docker compose \
  --env-file deploy/observability/cloud.env \
  -f deploy/observability/compose.cloud.yml up -d
```

Set `JANUSLY_METRICS_ADDRESS` when the runtime is not reachable at
`host.docker.internal:9464`.

## Railway private collector

Use `deploy/observability/alloy/railway.alloy` for a separate Alloy service.
Set Janusly `JANUSLY_INTERNAL_HOST=0.0.0.0`, but publish only port `3001`; set
Alloy `JANUSLY_METRICS_ADDRESS` to the Janusly private DNS address on `9464`.
The internal listener includes build identity (`/build`) in addition to
Prometheus metrics (`/metrics`), so it is part of the privileged operator plane
and must not have a public domain. `make qualify-private-metrics-local CONFIRM=reset
IMAGE=janusly:qualification` proves the equivalent container-network boundary
without contacting Grafana Cloud.

## Alerting

`deploy/observability/prometheus/rules.yml` alerts on missing runtime metrics,
eligible queue-wait latency, terminal/task failures,
degraded rate limiting, repeated sweep failures, and sweep liveness grouped by
cadence. The never-ran rule waits for the slowest hourly loop plus margin and
counts each scrape instance independently, so startup and multiple replicas do
not create false pages. Every alert links to the
[operator response runbook](runbooks/alerts.md) for safe diagnosis, mitigation,
rollback and escalation. Dashboard and alert metric families are checked against
a scrape from the exact executable by the executable E2E suite.

The local Prometheus sends firing rules to Alertmanager; rules without this hop
only turn red in a UI. The checked-in receiver is deliberately a loopback-host
webhook (`http://host.docker.internal:5001/alerts`) rather than a credentialed
mail or chat destination. Run a local receiver there for development, or point
`ALERTMANAGER_CONFIG` at a separate configuration file carrying the production
receiver. Alertmanager does not interpolate environment variables inside its
YAML, so replacing the mounted file is the supported secret boundary.

Alerts group by `alertname` and `severity`. A critical alert suppresses its
warning sibling, and `JanuslyMetricsMissing` suppresses derivative symptom
alerts while the target cannot be observed. Validate a replacement before use:

```bash
docker run --rm \
  -v "$PWD/deploy/observability/alertmanager:/config:ro" \
  --entrypoint /bin/amtool \
  prom/alertmanager:v0.33.1@sha256:9e082985f56f4c8c9f724e18f2288c6708f472e56a5286b8863d080434ea065d \
  check-config /config/alertmanager.yml
```
