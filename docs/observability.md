# Observability

Janusly exposes metrics and build identity on one internal listener. The default
address is `127.0.0.1:9464`; it is not part of the public API.

## Metrics

Important series include:

- `janusly_queue_depth{state}`: `pending`, `queued`, `retry_backoff`, `running`
  and `waiting` rows. `queued` counts only steps that a worker may take now; a
  step that waits for its next attempt is `retry_backoff`, and `waiting` is one
  parked on a person, a timer or a child run
- `janusly_queue_wait_seconds` (histogram from durable eligibility to claim;
  retry backoff is excluded)
- `janusly_runs_terminal_total{status}` and
  `janusly_node_completions_total{outcome}`: every label value starts at zero, so
  `increase()` sees the first failure
- `janusly_rate_limit_degraded_buckets`
- `workflow_queue_waiting_jobs` (eligible rows that no worker took yet)
- `workflow_queue_active_jobs`
- workflow task duration, retry, and failure metrics
- `janusly_sweep_pass_seconds`,
  `janusly_sweep_last_success_timestamp_seconds`, and
  `janusly_sweep_failures_total`, labeled from a closed catalog of the eleven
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
- `janusly_db_pool_connections{pool,state}`: `acquired`, `idle` and `max` for
  the `api` and `worker` pools. SQLx does not count acquires, so
  `janusly_db_pool_acquires_total` is not exported and the
  `JanuslyDBPoolStarved` alert never fires; watch `acquired` against `max`
- `janusly_dead_letters{status}`: the production recovery queue by status
- `target_info` with service and instance identity

The queue and dead-letter series come from three database queries that share a
limit of two seconds. When the database is slower than that, a scrape leaves
them out and still returns the rest.

The process writes structured JSON logs; `RUST_LOG` sets the filter (`info` by
default). AI cost and token use are in the product's usage pages, not in
Prometheus.

Failed and slow requests write one access-log line (`http request`) with the
method, the route pattern, the status, the response size when it is known, the
duration and the request id that `X-Request-Id` returned to the caller. The line
has the route pattern (`GET /public/status/{token}`) and never the path or the
query, which can hold a token; a request outside the route table shows `other`.
The `/health`, `/healthz` and `/readyz` probes are left out. `JANUSLY_ACCESS_LOG`
is `errors` by default (4xx, 5xx, aborted requests and requests of one second or
more), `all` or `off`.

A request that ends without a response, because the caller left or the handler
panicked, has `outcome: aborted` instead of a status, in the line and on the span.
A stream is reported when it opens, so a client that leaves it is not aborted.

A panic is logged with its location and thread, never with its message, which
can carry a secret. If `RUST_LOG` hides that line, it goes to stderr as text.
Only a panic inside a workflow step also logs its text, with the secrets the
step resolved redacted.

The public `/health` response exposes only bounded safe status: `ok` is a
constant liveness marker, and the rate-limiter and queue fields are the
bounded public projections. Readiness (a live database) is `/readyz`.
Detailed operational state and Prometheus output stay on protected surfaces.

## Traces

Traces are off by default and cost nothing then. `OTEL_EXPORTER` accepts:

- unset or `none`: no export;
- `console`: one JSON document per span on stdout, for local use only;
- `otlp`: OTLP/HTTP with the JSON encoding, which every OTLP/HTTP receiver
  accepts. Send it to a collector on a trusted network.

| Span | Kind | Attributes |
| --- | --- | --- |
| route pattern, or `other` | server | `http.request.method`, `http.route`, `http.response.status_code`, `janusly.request_id` |
| `run.start` | internal | `janusly.run_id`, `janusly.org_id`, `janusly.workflow_version_id`, `janusly.trace_id` |
| `node.execute` | internal | `janusly.run_id`, `janusly.node_id`, `janusly.node_type`, `janusly.attempt`, `janusly.trace_id` |
| `db.SELECT` and the other verbs | client | `db.system` |

A span never has a path, a query string, a header, SQL text or an error message;
a failed step has its error code only. Spans do have the organization id and the
step id, which is the one the workflow author chose, so do not put personal data
in step ids if the collector belongs to someone else. Statement spans exist only inside a request
or a step, and `JANUSLY_DB_TRACING=off` leaves them out.

The trace id on the run page is `runs.trace_id`. Janusly creates it for each
root run, which includes replays, forks, sandbox runs and drills, and every
subworkflow run keeps it. It is not the OpenTelemetry trace id: a
request and each step are separate traces. To find a run, search for the copied
value, for example `{ span.janusly.trace_id = "<id>" }` in Tempo. Janusly does not
read an incoming `traceparent` header and does not send one.

`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is used as given;
`OTEL_EXPORTER_OTLP_ENDPOINT` gets `/v1/traces`. The matching `_HEADERS` and
`_TIMEOUT` variables work, and so do `OTEL_RESOURCE_ATTRIBUTES`,
`OTEL_TRACES_SAMPLER` and `OTEL_BSP_*`. `JANUSLY_INSTANCE_ID` sets the instance
label of `target_info` and of the spans; `OTEL_SERVICE_INSTANCE_ID` overrides it
for the spans.

Export runs on its own thread behind a bounded queue. When the collector is down
or slow, spans are dropped without a retry, requests and runs do not wait, the
first failure is logged, and shutdown waits two seconds at most. `RUST_LOG`
filters the log only, so it never hides a span. A wrong setting
logs `traces are off` with the name of the variable, and the server starts.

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
