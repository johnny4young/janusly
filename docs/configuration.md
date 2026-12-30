# Configuration

Janusly reads process configuration from environment variables. The application
validates core values before opening listeners. Tenant-adjustable behavior lives
in `org_configs`; secrets never do.

See the [classified environment reference](environment-reference.md) for types,
defaults, ranges, precedence, restart scope, CLI/build inputs and unsupported
names. It distinguishes strict boot validation from feature-specific fallbacks.

## Core runtime

| Variable | Default | Meaning |
| --- | --- | --- |
| `JANUSLY_DATABASE_URL` | local `janusly` PostgreSQL URL on `127.0.0.1:15473` | PostgreSQL 18 connection string. Containers use the private `postgres:5432` endpoint. |
| `JANUSLY_ENV` | development | Set to `production` to enable the production security and readiness posture. |
| `JANUSLY_PORT` | `3001` | Public API and React listener. |
| `JANUSLY_HTTP_HOST` | every interface; `127.0.0.1` while development auth headers are accepted | Public listener bind address; only loopback (`127.0.0.1`, `::1`) or wildcard (`0.0.0.0`, `::`) is accepted. While development auth headers are accepted, a wildcard bind also needs `ALLOW_DEV_AUTH_HEADERS_ON_NETWORK=true`. |
| `ALLOW_DEV_AUTH_HEADERS_ON_NETWORK` | `false` | Exact `true` lets a process that accepts development auth headers listen on `0.0.0.0` or `::`. Only for a container whose port is published on host loopback. |
| `JANUSLY_INTERNAL_HOST` | `127.0.0.1` | Internal metrics listener; only loopback (`127.0.0.1`, `::1`) or wildcard (`0.0.0.0`, `::`) is accepted. |
| `JANUSLY_INTERNAL_PORT` | `9464` | Internal metrics and diagnostics port. |
| `RUST_LOG` | `info` | Filter for the structured JSON log (`debug`, `info`, `warn`, `error`, or per module). |
| `JANUSLY_START_RATE_LIMIT_PER_MIN` | `30000` | Per-organization cap on `POST /v1/start` per minute; a runaway-client guard, not a quota. |
| `JANUSLY_TRUSTED_PROXY` | `false` | When `true`, per-IP rate limits key on the last `X-Forwarded-For` hop, the one the proxy in front of Janusly wrote, instead of the socket peer. Earlier hops come from the client and are ignored; a hop that is not an IP falls back to the socket peer. Set it only when exactly one proxy sits in front of the process. |
| `JANUSLY_BROWSER_CONNECT_ORIGINS` | empty | Comma-separated explicit loopback HTTP origins added to browser CSP for local identity labs; non-loopback and non-HTTP values are ignored. |
| `JANUSLY_WORKER_CONCURRENCY` | `4` | Concurrent workflow task limit, range 1–64 (Compose sets `8`). |
| `JANUSLY_API_POOL_SIZE` | `10` | Public-request PostgreSQL pool size; integer range 1–100. |
| `JANUSLY_WORKER_POOL_SIZE` | `8` | Execution PostgreSQL pool size; integer range 2–64. |
| `JANUSLY_POLL_INTERVAL_MS` / `JANUSLY_POLL_MS` | `250` | Durable-queue fallback poll interval, minimum 50 ms (`rust/crates/janusly-server/src/main.rs` reads `JANUSLY_POLL_INTERVAL_MS`). |
| `JANUSLY_HTTP_TIMEOUT_MS` | `30000` | Outbound HTTP environment fallback; integer range 1..600000 ms; tenant overrides remain dynamic. |
| `JANUSLY_FEEDBACK_MEMORY_WORKERS` | `4` | Fixed workers for optional feedback-derived memory commits, range 1–32. |
| `JANUSLY_FEEDBACK_MEMORY_QUEUE_CAPACITY` | `256` | Waiting-task bound for optional feedback-derived memory, range 1–4096; saturation never rejects durable feedback. |
| `JANUSLY_FEEDBACK_MEMORY_TIMEOUT_MS` | `15000` | Per-task deadline for feedback-derived memory, range 1000–300000 ms. |

`JANUSLY_PORT` and `JANUSLY_INTERNAL_PORT` must differ. There are no alternate
names for these settings.

## Tenant-adjustable HTTP defaults

These numeric environment values must represent whole numbers. Blank/unset uses
the catalog default; surrounding whitespace is ignored. Nonblank malformed,
fractional, non-finite or out-of-range values reject API/MCP startup in every
mode with key/range-only errors, never the supplied value.

| Environment fallback | Tenant key | Default | Inclusive range |
| --- | --- | --- | --- |
| `JANUSLY_HTTP_TIMEOUT_MS` | `http.timeoutMs` | `30000` | 1–600000 ms |
| `JANUSLY_HTTP_MAX_RESPONSE_BYTES` | `http.maxResponseBytes` | `1000000` | 1–67108864 bytes |
| `JANUSLY_HTTP_MAX_REDIRECTS` | `http.maxRedirects` | `5` | 0–20 hops; zero disables redirects |
| `JANUSLY_HTTP_STREAM_PREVIEW_BYTES` | `http.streamPreviewBytes` | `65536` | 1024–1048576 bytes |

Precedence is valid tenant row → environment fallback → catalog default. A
validated workflow-node override can then replace the effective default but
cannot exceed platform ceilings. The process validates environment fallbacks
at boot, not the tenant rows: each execution claim resolves its tenant snapshot
through the same catalog. Tenant edits affect subsequent claims without a
restart; deployment environment changes require restarting the process. One
tenant's setting never becomes another tenant's default. Invalid legacy rows
fall through, while new fractional HTTP tenant writes are rejected, not rounded.

## Persistence payload limit

`JANUSLY_PERSIST_MAX_BYTES` is a process-only integer byte cap, default **256000**,
minimum **2**, maximum the platform signed integer. Invalid input rejects boot
without echoing it; changing the value requires restart. Engine events and all
audit producers share the immutable policy. Fixed state/recovery limits and
unbounded redacted replay snapshots keep their own rules. See
[engine persistence](architecture/engine-persistence.md#process-serialization-policy).

## External database tool pool budget

`JANUSLY_DB_TOOL_MAX_PROCESS_POOLS` is a process-wide integer in **1–500**,
default **25**. Blank/unset uses the default; a nonblank invalid value rejects
startup in development and production, naming the key/range without echoing the
value. Environment overrides the default; there is no tenant override. A change
requires a process restart and affects new work only after that restart.

API and MCP composition roots each construct one explicit external pool owner
and share it across their engine producers. It is separate from Janusly's API
and worker PostgreSQL pools. Each external pool is physically limited to one
connection; the per-organization limit remains five. Retired pools with active
leases still consume capacity until closed. Shutdown stops producers, drains
external leases, then closes control-plane pools. No environment read during
acquisition can change admission midway through a run, and no implicit global
cache is created by an unconfigured engine.

## Process reaper settings

These are process-wide integer millisecond settings, not `org_configs` keys.
Both the HTTP executable and stdio MCP entry point validate them before opening
a database connection or starting workers. Defaults and overrides are copied into
the engine at construction; changing environment variables requires a restart.
The periodic sweep and the scoped recovery drill use that same snapshot.

| Variable | Default | Range | Precedence / meaning |
| --- | ---: | --- | --- |
| `JANUSLY_REAPER_INTERVAL_MS` | `60000` | 1–9223372035854 ms | Sweep cadence; no tenant override. |
| `JANUSLY_REAPER_THRESHOLD_MS` | `3600000` | 1–9223372035854 ms | Requested stall age; effective threshold is the larger of this value and the floor. |
| `JANUSLY_REAPER_THRESHOLD_FLOOR_MS` | `900000` | 1–9223372035854 ms | Safety floor; an explicit override logs the floor and effective threshold. Lowering it can fail legitimate long-running nodes. |

The upper bound prevents duration overflow and reserves one second for the
historical drill's age margin; it is not a recommended operating threshold.
Long thresholds are not silently shortened to a drill-only 24-hour cap.
`JANUSLY_STALLED_NODE_THRESHOLD_MINUTES` was an undocumented drill-only fallback
that did not configure the production sweep. It is now rejected at boot with an
instruction to use `JANUSLY_REAPER_THRESHOLD_MS`, rather than reporting a drill
policy different from the actual worker policy.

Invalid validated core values fail startup with their variable name and accepted
range, never the supplied value. Unset or whitespace-only values use the documented
default. The validated core settings (ports, pools, concurrency, polling, default
HTTP defaults, feedback workers, reaper and persistence) are restart-scoped. This does **not**
freeze tenant configuration: organization settings continue through their
existing database → environment → default resolution at runtime.

### Configuration ownership categories

- **Public process:** validated boot values above; the executable owns their
  lifecycle. Other feature-specific process settings are described below.
- **Tenant override:** catalogued `org_configs` values and their documented
  environment fallback; do not capture these in an immutable boot snapshot.
- **Harness/test:** `JANUSLY_VERIFY_*`, `JANUSLY_E2E_*`, and qualification controls
  belong to their scripts, not to the product configuration surface. Harnesses
  may explicitly lower the public reaper floor only in isolated stacks.
- **Third party/platform:** `PATH`, `HOSTNAME`, `PG*`, and `OTEL_*` retain their
  library/platform ownership; they are not Janusly business settings.
- **Secret:** database URLs, provider credentials, token-signing and encryption
  keys are never included in configuration-validation error values. Their
  feature-specific checks and rotation rules remain separate from numeric knobs.

## Production requirements

When `JANUSLY_ENV=production`:

- the binary must contain valid commit and tree provenance;
- `JANUSLY_RESUME_TOKEN_SECRET` must be set (and `JANUSLY_ALLOW_DEV_SIGNING_SECRET` is refused; use `JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS` for zero-downtime rotation);
- `SUPABASE_URL` must be set or startup is refused; WorkOS alone does not satisfy
  this, and the only override is the `ALLOW_DEV_AUTH_HEADERS=true` case below;
- `SUPABASE_SERVICE_ROLE_KEY` is also required but not checked at startup:
  without it every Supabase session is rejected;
- development SSO bypass is refused;
- local-stack and integration-simulator gates are refused;
- development auth headers require explicit `ALLOW_DEV_AUTH_HEADERS=true` when
  no identity provider is configured, and are refused outright when Supabase
  is configured;
- fail-level workflow readiness issues reject a run before it is created.

Use `JANUSLY_CREDENTIAL_MASTER_KEY` or
`JANUSLY_CREDENTIAL_MASTER_KEY_FILE` to enable encrypted tenant credentials.
The key must decode to exactly 32 bytes and must be backed up separately from
the database.

## Authentication and identity

| Variable | Purpose |
| --- | --- |
| `SUPABASE_URL` | External Supabase project URL. Required in production. |
| `SUPABASE_SERVICE_ROLE_KEY` | Server-side Supabase verification key. Required in production. |
| `VITE_SUPABASE_URL` | Frontend build-time Supabase project URL. |
| `VITE_SUPABASE_ANON_KEY` | Frontend build-time public Supabase key. |
| `WORKOS_CLIENT_ID` | WorkOS project client identifier. |
| `WORKOS_API_KEY` | WorkOS server API key. |
| `WORKOS_WEBHOOK_SECRET` | WorkOS webhook verification secret. |
| `JANUSLY_SSO_CALLBACK_URL` | Registered WorkOS callback URL. |
| `JANUSLY_WEB_BASE_URL` | Public web origin used for SSO redirects and browser-session cookies. |
| `JANUSLY_SESSION_COOKIE_SECURE` | Force secure browser-session cookies. |
| `JANUSLY_API_SERVICE_TOKEN` | Service-to-service API token. |
| `JANUSLY_ADMIN_TOKEN` | Administrative command token. |

The frontend has no API URL variable. It calls the page origin in production.
`VITE_DOCS_URL` may provide an optional documentation link.

## AI and memory

| Variable | Purpose |
| --- | --- |
| `ANTHROPIC_API_KEY` | Anthropic completion credential. |
| `ANTHROPIC_MODEL` | Completion model identifier. |
| `JANUSLY_LLM_TIMEOUT_MS` | Timeout for one completion request. |
| `JANUSLY_LLM_MAX_RETRIES` | SDK retry count for ordinary completion requests. Evaluation runs force zero. |
| `JANUSLY_LLM_MAX_OUTPUT_UNITS` | Default output limit. |
| `JANUSLY_LLM_PRICE_<MODEL>` | Temporary positive finite USD-per-1M-token rates. A catalogued model accepts `input,output` and retains its known cache multipliers; an uncatalogued model requires `input,output,cache_write_5m,cache_read`. Append `@<threshold_tokens>:<rates>` to define an optional long-context tier applied when prompt tokens exceed the threshold (omitting `@...` applies flat pricing across all prompt sizes and clears any static tier). Malformed overrides fall back to the static catalog price for catalogued models and fail closed for uncatalogued models. The model token is uppercase with punctuation replaced by `_`. |
| `JANUSLY_AI_GENERATION_CANDIDATES` | Bounded candidate count for generation. |
| `JANUSLY_AGENT_WRITES_ENABLED` | Process kill switch for write-capable tools selected by `agent` or `multi_agent`. A write also requires tenant `ai.agentWriteConsent=true`, node `allowWriteTools=true`, and human approval on every incoming path. |
| `JANUSLY_LLM_SIMULATED_PROVIDERS` | Comma-separated completion providers routed to a simulator only after both local simulator gates are enabled. Currently the only recognized value is `anthropic`. |
| `JANUSLY_LLM_SIMULATOR_BASE_URL` | Explicit HTTP(S) endpoint for the Anthropic-compatible local simulator. A fully requested but invalid endpoint fails to the provider-free path; the simulator receives a fixed non-secret credential. |
| `JANUSLY_MEMORY_ENABLED` | Process-level memory gate. |
| `JANUSLY_FEEDBACK_MEMORY_WORKERS` | Bounded optional-memory worker count. |
| `JANUSLY_FEEDBACK_MEMORY_QUEUE_CAPACITY` | Bounded optional-memory waiting queue. |
| `JANUSLY_FEEDBACK_MEMORY_TIMEOUT_MS` | Deadline for one optional feedback-memory task. |
| `JANUSLY_EMBEDDING_MODEL` | Ollama embedding model; local default is `bge-m3`. |
| `OLLAMA_BASE_URL` | Ollama endpoint. |

AI paths must degrade to deterministic fallback results when the provider is
missing or unavailable. Tenant model, budget, and behavior settings belong in
the closed `org_configs` catalog. The root Compose service explicitly forwards
the process memory gate, bounded feedback-memory controls, and Ollama
model/endpoint variables; setting them in `.env` therefore changes the
application container rather than only the sibling Ollama service.
Real-provider calls fail closed before egress when the selected model has no
finite price in the static catalog or a server-only price override. This keeps
budget aggregation complete instead of treating unknown paid usage as zero;
measured cost includes uncached input, five-minute cache creation, cache reads,
and output tokens at their distinct rates.

`ai.budgetMonthlyUsd` is a pre-call guard over recorded completed usage, not an
atomic prepaid reservation. With policy `block`, Janusly stops admitting new
calls after recorded spend reaches the threshold; concurrent or already
in-flight calls may still settle above it. Use the separately bounded
qualification harness for an exact call/cost breaker during provider tests.

Settings shows this budget as an Off / Limit switch and a meter of the month's
spend against the limit. Off stores `0`. `GET /billing/budget` only measures
spend while a limit applies, so Off shows no spend figure. A workflow override
replaces the org budget for that workflow; set back to Org-wide it stores `0`
and the org budget applies again, so its row shows spend only while it has its
own limit. The API does not read back an override's warning and policy once it
stores `0`, so a new limit starts from the warning and policy governing the
workflow at that point. With the org budget Off, workflow limits still apply.

The catalog applies the same normalization to API writes and stored rows.
Operator guidance is capped at 8 KiB and rejects secret-like content;
`memory.allowedKinds`, `memory.retentionDaysByKind`, and
`recovery.slaPolicies` use closed identifiers and bounded numeric values.
Invalid legacy/direct-SQL rows fall through to the next safe configuration
layer instead of becoming effective. See [memory policy](memory-policy.md) for
the per-kind retention table.

## Integrations

Outbound safety and integration settings include:

- `JANUSLY_LOCAL_STACK=true` together with
  `JANUSLY_LOCAL_INTEGRATION_SIMULATOR=true` enables local provider simulators;
  either flag alone is inert, and both are refused in production
- `JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL`, the base URL used only after that
  double local gate
- `JANUSLY_LLM_SIMULATED_PROVIDERS=anthropic` plus
  `JANUSLY_LLM_SIMULATOR_BASE_URL`, the additional AI-specific binding. If
  Anthropic is not explicitly listed, the AI simulator configuration is inert;
  when it is listed, a missing/invalid URL fails closed without sending the
  real `ANTHROPIC_API_KEY`
- `ALLOW_PRIVATE_HTTP_TARGETS`
- `JANUSLY_HTTP_MAX_RESPONSE_BYTES`
- `JANUSLY_HTTP_MAX_REDIRECTS`
- `JANUSLY_HTTP_STREAM_PREVIEW_BYTES`

Outbound HTTP settings remain bounded even when configured per tenant or per
workflow node: response bodies are capped at 67,108,864 bytes (64 MiB), redirect
chains at 20 hops, and timeouts at 600,000 ms. Invalid legacy rows fall back defensively; invalid deployment environment
settings fail at boot and invalid new tenant/workflow writes are rejected.
- `JANUSLY_MCP_WRITES_ENABLED` (server-side write tools) and
  `JANUSLY_MCP_CLIENT_WRITES_ENABLED` (`mcp_tool` steps against external
  servers)
- `JANUSLY_MCP_PERMISSIONS`, a comma/space-separated explicit permission
  ceiling for the MCP server (`rust/crates/janusly-core/src/workflow.rs`);
  omission is read-only and write consent never expands this set
- `JANUSLY_MCP_HTTP_ENABLED=true` serves remote MCP at `/mcp` on the public
  port for agent client tokens; `JANUSLY_MCP_ALLOWED_HOSTS` adds `Host` values
  beyond loopback and the `JANUSLY_WEB_BASE_URL` host
- `JANUSLY_AGENT_TOKEN`, an agent client token (`jly_agent_*`); when set, the
  client's organization, capabilities, scope and its creator's live permissions
  replace `JANUSLY_ORG` and `JANUSLY_MCP_PERMISSIONS`
- `JANUSLY_PUBLIC_APP_URL` for shareable report links
- `JANUSLY_RETENTION_DEAD_LETTERS_DAYS` (org key `retention.deadLettersDays`,
  default 180, range 30..730) ages out settled dead letters (`replayed`,
  `resolved`) in the daily retention sweep; open dead letters never expire by
  age.
- `JANUSLY_RETENTION_ARCHIVE_RUN_EVENTS` exports expiring run events as
  JSONL to the object store before the retention sweep deletes them; rows
  are only deleted once their export is stored, so an unavailable store
  halts the drain instead of losing history
- `JANUSLY_MAILER_PROVIDER` (`resend`, `sendgrid`, `cloudflare`, `simulator`, `noop`) and `JANUSLY_MAILER_FROM`
- Org-scoped vault credentials (`email.credential` or per-step `credential` of kind `resend_api_key`, `sendgrid_api_key`, or `cloudflare_email_token`), with optional env fallbacks `RESEND_API_KEY`, `SENDGRID_API_KEY`, or `JANUSLY_CLOUDFLARE_EMAIL_API_TOKEN` (+ `email.cloudflareAccountId` / `JANUSLY_CLOUDFLARE_ACCOUNT_ID` for Cloudflare Email Service; a vault `cloudflare_email_token` needs the org's own `email.cloudflareAccountId`, because the operator's env account id only pairs with the env token). SendGrid and Cloudflare need an explicit `email.from` on a verified domain; only Resend and the simulator fall back to `onboarding@resend.dev`
- Member invitations email a link through this mailer when `JANUSLY_WEB_BASE_URL` is an absolute `http(s)` URL; the email names the organization, and a delivery failure never fails the invitation
- `JANUSLY_OBJECT_STORE_PROVIDER`
- `JANUSLY_OBJECT_STORE_BUCKET`, region, endpoint, and public base URL. A
  custom endpoint needs its scheme, as in `http://minio:9000`; while it is
  invalid, emails with attachments are refused with a 500
- `JANUSLY_OBJECT_STORE_LOCAL_DIR`; created on first use, with a
  `.janusly-store-id` file that identifies it. Keep that file: without it,
  retention cannot tell this folder from an unmounted volume or another disk, and
  stops deleting the files recorded there. While it is empty or damaged, or the
  folder or the file cannot be created or read, emails with attachments are
  refused with a 500. Several instances must share one folder, not the same path
  on separate disks
- standard AWS credential variables for S3-compatible storage; they need
  `s3:PutObject`, `s3:GetObject`, and `s3:DeleteObject`. Without the last one,
  retention cannot delete the files of expired runs and reports a failed pass.
  See [stored files](architecture/integrations.md#stored-files-and-retention)

Tenant credentials are created through the credential API. Environment-backed
credential references are restricted by the reserved namespace and optional
`JANUSLY_CREDENTIAL_ENV_ALLOWLIST`. Only `template_secret` credentials are
reachable from `{{secret.NAME}}` templates; see [Templates](templates.md).

## Observability

| Variable | Meaning |
| --- | --- |
| `JANUSLY_INSTANCE_ID` | Stable process instance label. |
| `JANUSLY_ACCESS_LOG` | `all`, `errors` (default: 4xx/5xx, aborted requests and requests over one second), or `off`. |
| `OTEL_EXPORTER` | Unset or `none` exports nothing (default); `console` prints every span to stdout (local use only); `otlp` exports over OTLP/HTTP. |
| `JANUSLY_DB_TRACING` | `off` leaves out the span of each PostgreSQL statement; they need an exporter in any case. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | OTLP/HTTP trace destination. |
| `OTEL_SERVICE_INSTANCE_ID` | Instance label of the spans; `JANUSLY_INSTANCE_ID` by default. |
| `ALERTMANAGER_CONFIG` | Optional path mounted by the local observability Compose stack instead of its non-secret webhook receiver. Use an absolute path for a configuration kept outside the repository. |

Prometheus metrics are served on the internal listener. Keep it on loopback
unless a collector runs on a private service network. In that case a wildcard
bind is allowed only when port `9464` has no public route or host mapping; the
same listener serves build identity (`/build`) and Prometheus metrics (`/metrics`).

See `.env.example` for a minimal copyable template and
[observability](observability.md) for collector configuration.
