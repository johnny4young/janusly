# Platform services

The Janusly executable owns public HTTP, React assets, run streaming, workflow
execution, maintenance, and metrics.

Run streaming is SSE delivered through authenticated `fetch` and
`ReadableStream`. Events are read from durable PostgreSQL state and notification
channels, with bounded reconnect cursors.

The internal listener exposes Prometheus metrics and verified build identity on
`127.0.0.1:9464` by default. Public health returns only safe bounded status.
When a separate collector runs on a managed platform, bind the listener to
`0.0.0.0` only inside that platform's private service network and publish no
host/public route for `9464`. Peers able to reach it belong to the privileged
operator plane.

Alert rules and the bundled Grafana dashboard name only metric families
scraped from the exact executable during E2E. Node execution latency is
reported in seconds and carries only the bounded `node_type` catalog label.

Request, run and step traces are opt-in, and failed or slow requests reach the
access log. Both show route patterns, never paths. The exporter has its own
bounded queue, so a collector that does not answer cannot slow a request, a run
or shutdown. See [observability](../observability.md#traces).

## Runtime pools and background supervision

The single-binary Rust runtime maintains separate bounded `SQLx` PostgreSQL
pools for API requests and workflow execution workers. Every background loop
runs under `BackgroundSupervisor`, receives immediate shutdown signaling on
`SIGINT`/`SIGTERM`, and drains up to `JANUSLY_SHUTDOWN_DRAIN_SECONDS` (default
30s) before remaining handles are aborted and pools close.

Rate limits and workflow queue state are PostgreSQL-backed so multiple Janusly
instances share one durable view. A store error keeps the documented fail-open
traffic posture while emitting degradation evidence.

Three request buckets sit in front of the most abusable entry points and share
that same store: `POST /v1/start` at 30,000 per minute per organization by
default (`JANUSLY_START_RATE_LIMIT_PER_MIN`; a runaway-client cap, not a quota),
`GET /auth/sso/start` at 60 per minute per client address, and the
unauthenticated `GET /public/status/{token}` at 60 per minute per client
address. An exhausted bucket answers `429 rate_limited` with a `Retry-After`
header. The client address is the socket peer, or with `JANUSLY_TRUSTED_PROXY`
the last `X-Forwarded-For` hop when it parses as an IP. Public status pages are additionally served from a 60-second
in-memory snapshot per token, so a scan costs at most one query set per
minute per page. In production the browser header set also carries
`Strict-Transport-Security`.

Recovery feedback is the durable primary operation. Its optional memory side
effect is owned by `V1Server`, not by request goroutines: a fixed worker pool
(four by default) reads a bounded process queue (256 by default), and every task
has a 15-second deadline. The task itself checks that memory is enabled, so a
slow check never delays the response. Only a check that reaches the task
deadline counts as a failed task; a failed settings read, including one that
reaches the 5-second lock limit of the API pool, means memory is off and is not
logged. A full or closed queue drops only that optional side
effect; the durable feedback row and successful response remain intact. Logs
contain a closed reason and sampled aggregate count, never tenant, operator,
panic, provider, or memory content. The executable supplies validated process
settings to the single `NewV1HandlerWithOptions` construction path; invalid
memory bounds abort boot rather than returning a nominal fallback handler.
The process retains the context-aware shutdown callback and drains it before
closing PostgreSQL pools.

The internal listener publishes accepted, dropped, failed, active, queue-depth,
and duration metrics under `janusly_feedback_memory_*`. Shutdown first closes
HTTP intake, then drains accepted tasks. If the five-minute drain deadline is
reached, it cancels active work and explicitly discards queued work, joining all
owned workers before PostgreSQL pools close.

Both pools carry PostgreSQL session limits on every connection: a statement
timeout of 15 seconds on the API pool and 60 seconds on the execution pool
(whose batched retention deletes and index-backed sweeps legitimately run
longer than any request), a lock timeout of 5 seconds on the API pool and 30
seconds on the execution pool (completion transactions serialize per run on
an advisory lock, so a fan-in queues its siblings behind one another by
design), and a 30-second idle-in-transaction timeout. A runaway statement
therefore cancels on the server instead of holding a connection and its locks
until the client gives up. The migration connection is separate and
deliberately unbounded. When an outcome transaction (complete, fail, retry,
waiting) is cancelled by a lock wait, loses a deadlock or serialization
decision, or loses its connection, the worker replays it up to six times over
roughly eight seconds — the transaction is a compare-and-swap on the node
status, so a replay can never apply twice — and counts each replay in
`janusly_outcome_persist_retries_total{op}`. Only a permanent error leaves the
node `running` for the stalled-node reaper.

Each process heartbeat uses one boot-unique instance identity. PostgreSQL keeps
the detailed instance/build/concurrency rows for platform telemetry, while the
tenant-admin `/system/workers` route returns only `healthy`, `degraded`, or
`unhealthy`; global replica topology never crosses the tenant boundary.

### Weekly digest

An admin turns the opt-in weekly operations digest on with
`digest.weeklyEnabled` through `POST /org/config`. One leased `org_digest_state`
batch per organization keeps it safe across replicas. Each recipient is recorded
as `unconfirmed` before the message leaves, so no message is sent twice:

| What happens | Recipient | Organization |
|---|---|---|
| Accepted | recorded | goes on, at most 50 per pass |
| Unknown: 5xx, no answer, or a timeout, also while connecting | stays `unconfirmed`, skipped this week | stops; next try after 2, 4, 8, then every 16 hours while unknowns follow each other |
| Refused: 403 or any other 4xx | given back | goes on, but stops after three in a row; next hourly pass starts three recipients further on |
| Held: no mailer, a connection that was refused, 408, 429, a limit, tool approval | given back | stops; next hourly pass |
| Account refused: 401 or 402 | given back | stops; next try after 6 hours |
| Turned off | the rest is not sent | stops; goes on if turned on again |
| Crash, shutdown or end of the pass | one in flight stays `unconfirmed` | goes on after the 5-minute lease |
| Everybody recorded | cleared | closes; due 167 hours after the last message |
| Nobody to mail | none | stays open; next hourly pass |
| Still open 167 hours after the last message | cleared, a warning logs how many were not reached | starts the next week |

`last_error` says why a batch waits, or how many deliveries of a closed one are
unknown, without addresses.

The totals cover the last seven days up to the moment of sending, on the
database clock. They count finished runs and compute the success rate like the
recovery dashboard: cancelled runs count, replays and tests do not. Custom roles inheriting `admin` are recipients, and large
recipient sets are continued in bounded batches instead of silently truncated.
Digests may use half of `email.rateLimitPerMin`, at least one message, and count
against the whole limit like any other mail, so workflows keep the rest. An
organization that reaches a limit continues in a later pass.
