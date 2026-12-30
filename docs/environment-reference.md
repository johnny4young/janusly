# Environment reference

This is the classified reference for the application, its CLI/build inputs and
its local qualification boundaries. Read [Configuration](configuration.md) for
setup and production requirements. Values below are defaults and constraints
from source, **never values collected from a running process**.

## Reading the inventory

- **Process**: server/operator control. An environment change requires restarting
  the affected executable, even where a legacy helper reads it per operation.
  No tenant override exists unless the tenant table below explicitly lists one.
  Only entries marked *boot validation* share the strict aggregated
  `ServerConfig::load` gate (`rust/crates/janusly-core/src/config.rs`). Other
  rows state their actual fallback or feature-boundary behavior; this reference
  does not claim universal boot validation.
- **Tenant**: valid database row → environment fallback → catalog default. Tenant
  edits affect subsequent operations/claims without restart; in-flight snapshots
  remain unchanged. Deployment environment changes still require restart.
- **Secret**: authority-bearing material or its control/path; never log values,
  put them in `org_configs`, or forward them to browser builds. Inline master key
  wins over file, and the successful key is cached until restart. Rotation is
  decrypt-side: the primary in `JANUSLY_CREDENTIAL_MASTER_KEY*` encrypts every
  new write, and keys in `JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS*` still decrypt
  older rows. Nothing re-wraps existing rows, so keep a retired key until every
  credential it protected has been saved again. To avoid a window where an
  older replica cannot read a new write, first add the new key as a previous key
  on every replica, then promote it to primary.
- **Platform**, **Build**, **CLI**, **Harness** and **Unsupported** are separate
  owners, not extra business settings. Build inputs require a rebuild; CLI/harness
  inputs apply on the next invocation. Platform SDK configuration follows its SDK.

For numeric boot settings, empty/whitespace selects the default; invalid input
fails with a key/range-only error. A decimal range is inclusive. A string/path/URL
has no numeric range. Exact-`true` switches treat other values as false unless a
row explicitly says otherwise. Source paths below point to the Rust workspace
(`rust/crates/`), frontend (`web/`), website (`website/`), or `Dockerfile`.
Compose only forwards keys declared in its environment/build sections: adding a
key to the host `.env` does not automatically forward it into a container.

## Process, credentials, platform and command inputs

| Variable | Category | Type, default, accepted values and behavior | Source / owner |
| --- | --- | --- | --- |
| `JANUSLY_ENV` | Process | string; `development`; trimmed case-insensitive `production` enables production posture | `rust/crates/janusly-core/src/config.rs`; boot validation |
| `JANUSLY_PORT` | Process | integer; `3001`; 1–65535; must differ from internal port | `rust/crates/janusly-core/src/config.rs`; boot validation |
| `JANUSLY_HTTP_HOST` | Process | string; empty (every interface, or `127.0.0.1` while development auth headers are accepted); only `127.0.0.1`, `::1`, `0.0.0.0`, `::` | `rust/crates/janusly-core/src/config.rs`; boot validation |
| `JANUSLY_INTERNAL_PORT` | Process | integer; `9464`; 1–65535; must differ from public port | `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_INTERNAL_HOST` | Process | string; `127.0.0.1`; only `127.0.0.1`, `::1`, `0.0.0.0`, `::` | `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_WORKER_CONCURRENCY` | Process | integer; `4` (Compose sets `8`); clamped to 1–64 | `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_API_POOL_SIZE` | Process | integer; `10`; 1–100 | `rust/crates/janusly-core/src/config.rs`; boot validation |
| `JANUSLY_WORKER_POOL_SIZE` | Process | integer; `8`; clamped to 2–64 | `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_POLL_INTERVAL_MS` / `JANUSLY_POLL_MS` | Process | integer milliseconds; `250`; minimum `50` (`main.rs` reads `JANUSLY_POLL_INTERVAL_MS`) | `rust/crates/janusly-server/src/main.rs`, `docker-compose.yml` |
| `JANUSLY_DB_TOOL_MAX_PROCESS_POOLS` | Process | integer; `25`; 1–500; separate external pool budget forwarded by Compose | `docker-compose.yml`, `rust/crates/janusly-server/src/extended_tools.rs` |
| `JANUSLY_PERSIST_MAX_BYTES` | Process | integer bytes; `256000`; 2–maximum platform signed integer; explicit column caps still win | `docker-compose.yml`, `rust/crates/janusly-core/src/evidence.rs` |
| `JANUSLY_REAPER_INTERVAL_MS` | Process | integer milliseconds; `60000`; 1–9223372035854 | `docker-compose.yml`, `rust/crates/janusly-server/src/background_loops.rs` |
| `JANUSLY_REAPER_THRESHOLD_MS` | Process | integer milliseconds; `3600000`; 1–9223372035854; effective age is max(threshold, floor) | `docker-compose.yml`, `rust/crates/janusly-server/src/background_loops.rs` |
| `JANUSLY_REAPER_THRESHOLD_FLOOR_MS` | Process | integer milliseconds; `900000`; 1–9223372035854; explicit lowering is logged | `docker-compose.yml`, `rust/crates/janusly-server/src/background_loops.rs` |
| `JANUSLY_FEEDBACK_MEMORY_WORKERS` | Process | integer; `4`; 1–32 | `docker-compose.yml`, `rust/crates/janusly-server/src/background_loops.rs` |
| `JANUSLY_FEEDBACK_MEMORY_QUEUE_CAPACITY` | Process | integer; `256`; 1–4096 | `docker-compose.yml`, `rust/crates/janusly-server/src/background_loops.rs` |
| `JANUSLY_FEEDBACK_MEMORY_TIMEOUT_MS` | Process | integer milliseconds; `15000`; 1000–300000 | `docker-compose.yml`, `rust/crates/janusly-server/src/background_loops.rs` |
| `RUST_LOG` | Process | `tracing-subscriber` filter; `info`; debug/info/warn/error, or per module | `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_ACCESS_LOG` | Process | enum; `errors`; all/errors/off; none aliases off; unknown → errors, which includes aborted requests and requests of one second or more | `docker-compose.yml`, `rust/crates/janusly-server/src/telemetry.rs` |
| `JANUSLY_DB_TRACING` | Process | off/false leaves out the PostgreSQL statement spans; other/unset follows `OTEL_EXPORTER` | `rust/crates/janusly-server/src/telemetry.rs` |
| `OTEL_EXPORTER` | Platform | enum; empty/none → no export; console or otlp; unknown → warning without the value, and no export; application selector, not SDK standard | `docker-compose.yml`, `rust/crates/janusly-server/src/telemetry.rs` |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, `OTEL_EXPORTER_OTLP_ENDPOINT` | Platform | http(s) URL; the first is used as given, the second gets `/v1/traces`; default `http://localhost:4318/v1/traces`; invalid → warning, and no export | `docker-compose.yml`, `rust/crates/janusly-server/src/telemetry.rs` |
| `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, `OTEL_EXPORTER_OTLP_HEADERS` | Secret | comma-separated `name=value` with percent-encoded values; may contain credentials; never logged; invalid → warning, and no export | `rust/crates/janusly-server/src/telemetry.rs` |
| `OTEL_EXPORTER_OTLP_TRACES_TIMEOUT`, `OTEL_EXPORTER_OTLP_TIMEOUT` | Platform | integer milliseconds; `10000`; invalid → default | `rust/crates/janusly-server/src/telemetry.rs` |
| `OTEL_SERVICE_INSTANCE_ID` | Platform | string; empty → the instance label of `target_info`; instance label of the spans | `rust/crates/janusly-server/src/telemetry.rs` |
| `JANUSLY_START_RATE_LIMIT_PER_MIN` | Process | positive integer; `30000`; invalid/nonpositive → default | `rust/crates/janusly-server/src/routes/run_lifecycle.rs` |
| `JANUSLY_QUEUE_LAG_WARN_SECONDS` | Process | integer seconds; `60`; 1–86400; invalid → default | `rust/crates/janusly-core/src/system_ops.rs` |
| `JANUSLY_MAINTENANCE_QUEUE_LAG_WARN_SECONDS` | Process | integer seconds; `300`; 1–86400; invalid → default | `rust/crates/janusly-core/src/system_ops.rs` |
| `JANUSLY_MEMORY_PURGE_DELAY_HOURS` | Process | integer hours; `168`; 0–720; invalid → default; controls revocation grace, not per-kind retention | `rust/crates/janusly-server/src/background_loops.rs`, `routes/prompts.rs` |
| `JANUSLY_SESSION_COOKIE_SECURE` | Process | boolean strings true/false; unset/other → HTTPS scheme of `JANUSLY_WEB_BASE_URL` | `rust/crates/janusly-core/src/browsersession.rs` |
| `API_ALLOWED_ORIGINS` | Process | comma-separated exact origins; unset → localhost and 127.0.0.1 ports 5173/5174 outside production, none in production; the `JANUSLY_WEB_BASE_URL` origin is always allowed; wildcard accepted only outside production | `rust/crates/janusly-core/src/headers.rs` |
| `JANUSLY_BROWSER_CONNECT_ORIGINS` | Process | comma-separated origins; empty; only explicit loopback HTTP origins extend browser CSP; others ignored | `rust/crates/janusly-core/src/headers.rs` |
| `JANUSLY_TRUSTED_PROXY` | Process | exact `true` keys per-IP limits on the last X-Forwarded-For hop (validated as an IP, else the socket peer); default false; only behind exactly one proxy | `rust/crates/janusly-core/src/mcp_protocol.rs`, `rust/crates/janusly-server/src/routes/mcp_http.rs`, `routes/status_page.rs` |
| `ALLOW_PRIVATE_HTTP_TARGETS` | Process | exact `true` permits private outbound targets; default false; does not disable other SSRF/redirect/DNS/byte guards | `rust/crates/janusly-server/src/outbound_http.rs`, `mcp_client.rs` |
| `ALLOW_DEV_AUTH_HEADERS_ON_NETWORK` | Process | exact `true` lets a process that accepts development auth headers listen on `0.0.0.0` or `::`; otherwise boot refuses that bind | `rust/crates/janusly-core/src/config.rs`; boot validation |
| `ALLOW_DEV_AUTH_HEADERS` | Process | exact `true` enables dev headers; unset/false still auto-allows them outside production when Supabase is absent; production with configured Supabase refuses true; without Supabase production requires explicit true | `rust/crates/janusly-core/src/config.rs`, `rust/crates/janusly-server/src/auth.rs` |
| `ALLOW_DEV_SSO_BYPASS` | Process | exact `true`; default false; refused in production, including evaluator defense in depth | `rust/crates/janusly-server/src/auth.rs` |
| `JANUSLY_REQUIRE_EVAL_COVERAGE` | Process | exact `true`; default false; adds readiness coverage checks | `rust/crates/janusly-server/src/routes/workflow_health.rs`, `routes/mcp_http.rs`, `routes/ai_surfaces.rs` |
| `JANUSLY_AGENT_WRITES_ENABLED` | Process | exact `true`; default false; also needs tenant consent, workflow opt-in and dominating approval | `rust/crates/janusly-core/src/workflow.rs` |
| `JANUSLY_MCP_WRITES_ENABLED` | Process | exact `true`; default false; also needs tenant consent and explicit permission | `rust/crates/janusly-core/src/mcp_protocol.rs`, `orgconfig.rs`, `workflow.rs` |
| `JANUSLY_MCP_CLIENT_WRITES_ENABLED` | Process | exact `true`; default false; also needs tenant client-write consent | `rust/crates/janusly-core/src/orgconfig.rs`, `workflow.rs` |
| `JANUSLY_AUTHORING_EXPERIENCE_ENABLED` | Process | strict true/false; default false; registry also requires tenant opt-in and `workflow_vector` memory consent | `rust/crates/janusly-server/src/routes/authoring.rs` |
| `JANUSLY_AUTHORING_EXPERIENCE_MODE` | Process | strict off/shadow/review; default off; independent registry and tenant gates remain required | `rust/crates/janusly-server/src/routes/authoring.rs` |
| `JANUSLY_MEMORY_ENABLED` | Process | exact `true`; default false; also needs tenant memory consent | `rust/crates/janusly-server/src/ai_runtime.rs`, `routes/authoring.rs` |
| `JANUSLY_AUTO_HEALING_ENABLED` | Process | exact `true`; default false; also needs tenant auto-healing consent; proposals remain operator-applied | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/run_engine.rs` |
| `JANUSLY_CIRCUIT_BREAKER_ENABLED` | Process | enabled unless exact `false`; workflow opt-out and workflow/tenant thresholds remain independent | `rust/crates/janusly-server/src/alerts.rs` |
| `JANUSLY_MCP_PERMISSIONS` | Process | comma/whitespace-separated permission names; omitted → built-in read-only set | `rust/crates/janusly-core/src/workflow.rs` |
| `JANUSLY_MCP_HTTP_ENABLED` | Process | exact `true`/`false`; default false; serves remote MCP at `/mcp` for agent tokens only; production also needs an `https` `JANUSLY_WEB_BASE_URL` | `rust/crates/janusly-core/src/oauth.rs`, `rust/crates/janusly-server/src/main.rs`, `routes/mod.rs` |
| `JANUSLY_MCP_ALLOWED_HOSTS` | Process | comma/whitespace-separated bare host names; empty; `Host` values `/mcp` answers besides loopback and the host of `JANUSLY_WEB_BASE_URL` | `rust/crates/janusly-core/src/mcp_protocol.rs` |
| `JANUSLY_OAUTH_ALLOWED_REDIRECT_HOSTS` | Process | comma-separated lowercase host names; empty (allows any `https` redirect host); when set, non-loopback `https` OAuth redirect URIs must match one of these hosts at registration, authorization and consent, so a client registered before the list changed stops receiving codes | `rust/crates/janusly-core/src/oauth.rs` |
| `JANUSLY_ORG` | Process | string; `default`; organization scope for local agent/CLI invocations | `rust/crates/janusly-server/src/routes/workflow_lifecycle.rs` |
| `JANUSLY_AGENT_TOKEN` | Secret | `jly_agent_` token; unset; authenticates as that agent client and its organization, re-checked on every call | `rust/crates/janusly-server/src/routes/workflow_lifecycle.rs`, `routes/agent_hooks.rs` |
| `JANUSLY_SSO_CALLBACK_URL` | Process | URL string; empty; required by WorkOS SSO flows; must match provider registration | `rust/crates/janusly-server/src/routes/sso.rs` |
| `JANUSLY_WEB_BASE_URL` | Process | URL string; empty; browser-session secure-cookie fallback and SSO return origin; with remote MCP enabled it is also the OAuth issuer, and without it remote MCP takes static agent tokens only | `rust/crates/janusly-core/src/browsersession.rs`, `headers.rs`, `oauth.rs`, `rust/crates/janusly-server/src/routes/sso.rs` |
| `JANUSLY_PUBLIC_APP_URL` | Process | URL string; empty; optional report-link prefix; no provider discovery or implicit deployment | `rust/crates/janusly-server/src/routes/reports.rs` |
| `JANUSLY_OBJECT_STORE_BUCKET` | Process | string; empty; required to select S3 storage; the credentials need `s3:DeleteObject` for retention | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/objectstore.rs` |
| `JANUSLY_OBJECT_STORE_REGION` | Process | string; `us-east-1`; SigV4 region | `rust/crates/janusly-server/src/objectstore.rs` |
| `JANUSLY_OBJECT_STORE_ENDPOINT` | Process | URL string; empty → AWS endpoint; explicit endpoint uses path-style addressing | `rust/crates/janusly-server/src/objectstore.rs` |
| `JANUSLY_OBJECT_STORE_PUBLIC_BASE_URL` | Process | URL string; empty → presigned GET; optional public/CDN prefix | `rust/crates/janusly-server/src/objectstore.rs` |
| `JANUSLY_OBJECT_STORE_LOCAL_DIR` | Process | directory path; empty; local provider requires it; paths remain tenant-scoped; keep the `.janusly-store-id` file in it | `rust/crates/janusly-server/src/objectstore.rs`, `routes/trigger_ingest.rs` |
| `JANUSLY_OBJECT_STORE_PRESIGN_TTL_SECONDS` | Process | integer seconds; `3600`; 1–604800; invalid → default | `rust/crates/janusly-server/src/objectstore.rs` |
| `JANUSLY_LOCAL_STACK` | Process | exact `true`; default false; must be paired with integration simulator gate; rejected in production | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/ai_runtime.rs` |
| `JANUSLY_LOCAL_INTEGRATION_SIMULATOR` | Process | exact `true`; default false; must be paired with `JANUSLY_LOCAL_STACK`; rejected in production | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/ai_runtime.rs` |
| `JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL` | Process | URL string; empty; only consulted behind both local gates | `rust/crates/janusly-server/src/extended_tools.rs`, `integration_tools.rs` |
| `JANUSLY_LLM_SIMULATED_PROVIDERS` | Process | comma-separated provider names; empty; only anthropic recognized, after both local gates | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/ai_runtime.rs` |
| `JANUSLY_LLM_SIMULATOR_BASE_URL` | Process | HTTP(S) URL; empty; requested simulator with invalid URL disables provider rather than leaking a live key | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/ai_runtime.rs` |
| `JANUSLY_SHEET_RATE_LIMIT_PER_MIN` | Process | positive integer; `60`; invalid → default; no catalog tenant override | `rust/crates/janusly-server/src/extended_tools.rs` |
| `JANUSLY_PAGERDUTY_RATE_LIMIT_PER_MIN` | Process | positive integer; `120`; invalid → default; no catalog tenant override | `rust/crates/janusly-server/src/extended_tools.rs` |
| `JANUSLY_DATABASE_URL` | Secret | PostgreSQL 18 DSN; local janusly DB on `127.0.0.1:15473`; boot connects/probes; may contain a password | `rust/crates/janusly-core/src/config.rs`, `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_RESUME_TOKEN_SECRET` | Secret | opaque signing secret; required in production and on non-loopback listeners unless `JANUSLY_ALLOW_DEV_SIGNING_SECRET=true` in dev; signs browser sessions, SSO state, human-form resume tokens, tool-approval digests, and recovery evidence HMACs | `rust/crates/janusly-core/src/tokenhmac.rs`, `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS` | Secret | comma- or newline-separated previous signing secrets accepted during zero-downtime rotation; empty; rejected at startup if `JANUSLY_RESUME_TOKEN_SECRET` is empty; new signatures always use the primary secret | `rust/crates/janusly-core/src/tokenhmac.rs`, `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_ALLOW_DEV_SIGNING_SECRET` | Process | exact `true`; default false; allows the development fallback signing secret on non-loopback listeners outside production; always refused in production | `rust/crates/janusly-core/src/tokenhmac.rs`, `rust/crates/janusly-server/src/main.rs` |
| `JANUSLY_CREDENTIAL_MASTER_KEY` | Secret | 32-byte key encoded as base64 or 64 hex digits; empty; inline wins over file; loaded key is cached | `rust/crates/janusly-core/src/secretstore.rs` |
| `JANUSLY_CREDENTIAL_MASTER_KEY_FILE` | Secret | path to encoded 32-byte key; empty; only used without inline key; back up separately from database | `rust/crates/janusly-core/src/secretstore.rs` |
| `JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS` | Secret | comma/whitespace-separated previous 32-byte master keys (base64 or 64 hex) accepted for decryption during zero-downtime key rotation; empty; new writes always use `JANUSLY_CREDENTIAL_MASTER_KEY` | `rust/crates/janusly-core/src/secretstore.rs` |
| `JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS_FILE` | Secret | path to newline/comma-separated previous 32-byte master keys; empty; only used without `JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS` | `rust/crates/janusly-core/src/secretstore.rs` |
| `JANUSLY_CREDENTIAL_ENV_ALLOWLIST` | Secret | comma-separated exact names/PREFIX_*; empty → reserved-namespace restriction only; reserved always wins | `rust/crates/janusly-core/src/secretstore.rs`, `hookwire.rs` |
| `JANUSLY_API_SERVICE_TOKEN` | Secret | opaque token; empty disables this service-token credential; never a browser build value | `rust/crates/janusly-server/src/auth.rs` |
| `SUPABASE_SERVICE_ROLE_KEY` | Secret | server key; empty; required with `SUPABASE_URL`; not checked at startup, empty rejects every Supabase session; never expose to browser | `rust/crates/janusly-server/src/auth.rs` |
| `WORKOS_API_KEY` | Secret | server API key; empty; WorkOS client requires its companion client ID | `rust/crates/janusly-server/src/routes/sso.rs` |
| `WORKOS_WEBHOOK_SECRET` | Secret | signature secret; empty causes signed-directory events to fail verification | `rust/crates/janusly-server/src/routes/scim.rs` |
| `ANTHROPIC_API_KEY` | Secret | provider key; empty → deterministic AI fallback; local simulator never receives this value; `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_CUSTOM_HEADERS`, profile and federation settings are ignored | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/ai_runtime.rs` |
| `RESEND_API_KEY` | Secret | provider key env fallback when `email.credential` / step `credential` is unset; empty leaves requested Resend provider unavailable/noop | `rust/crates/janusly-server/src/extended_tools.rs` |
| `SENDGRID_API_KEY` | Secret | provider key env fallback when `email.credential` / step `credential` is unset; empty leaves requested SendGrid provider unavailable/noop | `rust/crates/janusly-server/src/extended_tools.rs` |
| `JANUSLY_CLOUDFLARE_EMAIL_API_TOKEN` | Secret | Cloudflare Email Sending API token env fallback when `email.credential` / step `credential` is unset; prefer org-scoped vault credential (`cloudflare_email_token`) | `rust/crates/janusly-server/src/extended_tools.rs` |
| `AWS_ACCESS_KEY_ID` | Secret | S3 signing identifier; empty fails S3 credential check; treat as credential metadata | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/objectstore.rs` |
| `AWS_SECRET_ACCESS_KEY` | Secret | S3 signing key; empty fails S3 credential check | `rust/crates/janusly-core/src/orgconfig.rs`, `rust/crates/janusly-server/src/objectstore.rs` |
| `SUPABASE_URL` | Platform | URL string; empty; server identity-provider endpoint; required in production unless `ALLOW_DEV_AUTH_HEADERS=true` | `rust/crates/janusly-core/src/config.rs`, `rust/crates/janusly-server/src/auth.rs` |
| `WORKOS_CLIENT_ID` | Platform | string; empty; companion to `WORKOS_API_KEY` | `rust/crates/janusly-server/src/routes/sso.rs` |
| `JANUSLY_INSTANCE_ID` | Platform | string; empty → generated `janusly-<uuid>` identity; stable instance label | `rust/crates/janusly-server/src/main.rs` |
| `HOSTNAME` | Platform | platform hostname; external deployment/instance metadata | deployment tooling |
| `PATH` | Platform | platform executable search path; the only inherited default environment entry of MCP children | `rust/crates/janusly-server/src/mcp_client.rs` |
| `JANUSLY_SEED_API` | CLI | URL; `http://127.0.0.1:3001`; target API for `janusly seed` (`make seed`) | `rust/crates/janusly-server/src/seed.rs` |
| `JANUSLY_SEED_ORG` | CLI | string; `demo-org`; target org for `janusly seed` (`make seed`) | `rust/crates/janusly-server/src/seed.rs` |
| `JANUSLY_URL` | CLI | URL; no default; base server URL for client hook/catalog/MCP commands (`https` unless a loopback IP literal) | client CLI / hook bridge |
| `JANUSLY_TOKEN` | CLI | secret; no default; bearer token used by catalog sync when `--token` and `--token-file` are omitted | client CLI |
| `JANUSLY_TOKEN_FILE` | CLI | path; no default; file holding the bearer token for catalog sync, preferred over `JANUSLY_TOKEN` | client CLI |
| `JANUSLY_ORG_ID` | CLI | string; no default; `x-org-id` scope header for catalog sync | client CLI |
| `JANUSLY_USER_ID` | CLI | string; no default; optional `x-user-id` scope header for catalog sync | client CLI |
| `JANUSLY_AGENT_TOKEN` | CLI | secret; no default; the hooks bridge's report-only agent token, sent only as the bearer and signing key; applies on the next hook invocation | `rust/crates/janusly-core/src/hookwire.rs` |
| `JANUSLY_MCP_TOKEN` | CLI | secret; no default; the Remote MCP agent token referenced for Claude Code and Codex; never written literally to config files; read by the client at startup | remote MCP client config |
| `JANUSLY_MCP_AUTH` | CLI | secret; no default; the same Remote MCP token for Cursor (`${env:JANUSLY_MCP_AUTH}`), named without `_TOKEN` because Cursor on macOS/Linux may not expand `_TOKEN`, `_KEY` or `_SECRET` names; never written literally to config files; read by the client at startup | remote MCP client config |
| `JANUSLY_HOOK_GATE_SECONDS` | CLI | integer seconds; 120; 0–540; how long a gated tool call waits for a person before handing it back to the agent's own prompt; keep the `PreToolUse` hook timeout above it | `rust/crates/janusly-core/src/hookwire.rs` |
| `JANUSLY_AGENT_TOKEN_FILE` | CLI | path; no default; file holding the hook's agent token, preferred over `JANUSLY_AGENT_TOKEN`; applies on the next hook invocation | client hook bridge |
| `JANUSLY_BUILD_ID` | Build | string; build-time display identity; omitted → date+Git shortSHA or dev | `web/vite.config.ts`, `Dockerfile`; rebuild, not restart |
| `JANUSLY_BUILD_COMMIT` | Build | 40-hex Git commit injected at build; production provenance gate | `Dockerfile`, `Makefile`, `rust/crates/janusly-server/src/internal_server.rs`; rebuild, not restart |
| `JANUSLY_BUILD_TREE` | Build | 40-hex Git tree injected at build; production provenance gate | `Dockerfile`, `Makefile`, `rust/crates/janusly-server/src/internal_server.rs`; rebuild, not restart |
| `JANUSLY_EMBED_WEB_DIST_DIR` | Build | directory path to built `web/dist` embedded into `janusly` at compile time | `Dockerfile`, `Makefile`, `rust/crates/janusly-server/build.rs`, `webdist.rs`; rebuild, not restart |
| `JANUSLY_WEB_DIST_DIR` | Process | optional runtime override directory for static web assets ahead of compile-time embedded `web/dist` | `rust/crates/janusly-server/src/webdist.rs` |
| `VITE_SUPABASE_URL` | Build | public URL; empty → no browser Supabase client | `web/src/auth.ts`, `Dockerfile`; rebuild, not restart |
| `VITE_SUPABASE_ANON_KEY` | Build | public publishable/anon key; never use a server role key; a direct `docker build` passes it as `JANUSLY_WEB_SUPABASE_PUBLISHABLE` | `web/src/auth.ts`, `Dockerfile`; rebuild, not restart |
| `VITE_DOCS_URL` | Build | optional credential-free HTTP(S) docs URL; invalid/empty hides the link | `web/src/docs-link.ts`; rebuild, not restart |
| `PUBLIC_CF_ANALYTICS_TOKEN` | Build | optional public Cloudflare Web Analytics token, website only | `website/src/layouts/Base.astro`; rebuild, not restart |
| `JANUSLY_STALLED_NODE_THRESHOLD_MINUTES` | Unsupported | unsupported; use `JANUSLY_REAPER_THRESHOLD_MS` | Not an operator-tunable capability |
| `JANUSLY_MCP_STDIO_ALLOWED_COMMANDS` | Unsupported | unsupported legacy spelling; actual tenant fallback is `JANUSLY_MCP_ALLOWED_COMMANDS` | Not an operator-tunable capability |
| `JANUSLY_OLLAMA_TIMEOUT_MS` | Unsupported | unsupported; embedding call deadline is fixed at 10s | Not an operator-tunable capability |
| `JANUSLY_AUTO_HEALING_AUTO_APPLY` | Unsupported | unsupported; no process reader or automatic-apply implementation | Not an operator-tunable capability |
| `JANUSLY_RUNTIME_DRILL_MISSING_SECRET` | Unsupported | reserved negative-probe name; must remain unset, otherwise runtime drill refuses to run | Not an operator-tunable capability |

## Tenant environment fallbacks

The closed source of truth is `rust/crates/janusly-core/src/orgconfig.rs`; its
JSON catalog is also exposed through the authenticated organization
configuration surface.
The table includes every `EnvKeys` entry, not all tenant keys. Permission/consent
keys without an environment fallback cannot be opted into globally.

New tenant writes use catalog validation; invalid stored rows fall through.
Non-HTTP numeric fallbacks accept finite numeric syntax and floor fractional
values unless the catalog permits fractions (`ai.budgetMonthlyUsd`). HTTP
fallbacks require whole numbers and reject invalid deployment values at boot.
Other invalid environment fallbacks revert to the catalog default; they are not
silently promoted to valid tenant writes. Boolean fallbacks accept exact
`true`/`false`. String validators and allowed values are catalog-owned.

| Variable | Category | Tenant key | Type | Catalog default | Inclusive range / allowed values |
| --- | --- | --- | --- | --- | --- |
| `JANUSLY_AI_GENERATION_CANDIDATES` | Tenant | `ai.generationCandidates` | number | `1` | 1..5 |
| `ANTHROPIC_MODEL` | Tenant | `ai.anthropic.model` | string | `"claude-haiku-5-5"` | catalog validator |
| `JANUSLY_LLM_TIMEOUT_MS` | Tenant | `ai.timeoutMs` | number | `30000` | 1..600000 |
| `JANUSLY_LLM_MAX_RETRIES` | Tenant | `ai.maxRetries` | number | `2` | 0..10 |
| `JANUSLY_LLM_MAX_OUTPUT_UNITS` | Tenant | `ai.maxOutputUnits` | number | `4096` | 256..16384 |
| `AI_PROMPT_MAX_CHARS` | Tenant | `ai.promptMaxChars` | number | `4000` | 1..65536 |
| `AI_RATE_LIMIT_PER_MIN` | Tenant | `ai.rateLimitPerMin` | number | `30` | 1..10000 |
| `JANUSLY_AI_BUDGET_MONTHLY_USD` | Tenant | `ai.budgetMonthlyUsd` | number | `0` | 0..unbounded |
| `JANUSLY_AI_BUDGET_WARN_PERCENT` | Tenant | `ai.budgetWarnPercent` | number | `80` | 0..100 |
| `JANUSLY_AI_BUDGET_EXCEEDED_POLICY` | Tenant | `ai.budgetExceededPolicy` | string | `"warn"` | warn, block |
| `JANUSLY_HTTP_TIMEOUT_MS` | Tenant | `http.timeoutMs` | number | `30000` | 1..600000 |
| `JANUSLY_HTTP_MAX_RESPONSE_BYTES` | Tenant | `http.maxResponseBytes` | number | `1000000` | 1..67108864 |
| `JANUSLY_HTTP_MAX_REDIRECTS` | Tenant | `http.maxRedirects` | number | `5` | 0..20 |
| `JANUSLY_HTTP_STREAM_PREVIEW_BYTES` | Tenant | `http.streamPreviewBytes` | number | `65536` | 1024..1048576 |
| `JANUSLY_MAILER_PROVIDER` | Tenant | `email.provider` | string | `"noop"` | resend, sendgrid, cloudflare, simulator, noop |
| `JANUSLY_MAILER_FROM` | Tenant | `email.from` | string | `"onboarding@resend.dev"` | catalog validator |
| `JANUSLY_CLOUDFLARE_ACCOUNT_ID` | Tenant | `email.cloudflareAccountId` | string | `""` | catalog validator |
| `JANUSLY_EMAIL_RATE_LIMIT_PER_MIN` | Tenant | `email.rateLimitPerMin` | number | `100` | 1..unbounded |
| `JANUSLY_REQUIRE_SAVED_WORKFLOW` | Tenant | `runs.requireSavedWorkflow` | boolean | `false` | catalog validator |
| `JANUSLY_MAX_SUBWORKFLOW_DEPTH` | Tenant | `subworkflow.maxDepth` | number | `5` | 1..unbounded |
| `JANUSLY_STREAM_MAX_SUBSCRIPTIONS` | Tenant | `runs.streamMaxSubscriptions` | number | `50` | 1..1000 |
| `JANUSLY_MCP_CLIENT_RATE_LIMIT_PER_MIN` | Tenant | `mcp.clientRateLimitPerMin` | number | `60` | 1..unbounded |
| `JANUSLY_MCP_ALLOWED_COMMANDS` | Tenant | `mcp.clientCommandAllowlist` | string | `""` | catalog validator |
| `JANUSLY_MCP_STDIO_MAX_LIFETIME_MS` | Tenant | `mcp.stdioMaxLifetimeMs` | number | `600000` | 60000..3600000 |
| `JANUSLY_MCP_STDIO_MAX_STDERR_BYTES` | Tenant | `mcp.stdioMaxStderrBytes` | number | `65536` | 1024..1048576 |
| `JANUSLY_MCP_STDIO_MAX_VM_KB` | Tenant | `mcp.stdioMaxVmKb` | number | `524288` | 131072..4194304 |
| `JANUSLY_SLACK_RATE_LIMIT_PER_MIN` | Tenant | `slack.rateLimitPerMin` | number | `60` | 1..unbounded |
| `JANUSLY_GITHUB_RATE_LIMIT_PER_MIN` | Tenant | `github.rateLimitPerMin` | number | `60` | 1..unbounded |
| `JANUSLY_WEBHOOK_RATE_LIMIT_PER_MIN` | Tenant | `webhook.rateLimitPerMin` | number | `120` | 1..unbounded |
| `JANUSLY_PDF_RATE_LIMIT_PER_MIN` | Tenant | `pdf.rateLimitPerMin` | number | `30` | 1..unbounded |
| `JANUSLY_DB_TOOL_RATE_LIMIT_PER_MIN` | Tenant | `db.rateLimitPerMin` | number | `60` | 1..unbounded |
| `JANUSLY_HTTP_RATE_LIMIT_PER_MIN` | Tenant | `http.rateLimitPerMin` | number | `600` | 1..60000 |
| `JANUSLY_OBJECT_STORE_PROVIDER` | Tenant | `objectstore.provider` | string | `"noop"` | s3, local, noop |
| `JANUSLY_EMBEDDING_MODEL` | Tenant | `memory.embeddingModel` | string | `""` | catalog validator |
| `OLLAMA_BASE_URL` | Tenant | `memory.embeddingBaseUrl` | string | `""` | catalog validator |
| `JANUSLY_RETENTION_RUN_EVENTS_DAYS` | Tenant | `retention.runEventsDays` | number | `90` | 7..365 |
| `JANUSLY_RETENTION_ARCHIVE_RUN_EVENTS` | Tenant | `retention.archiveRunEvents` | boolean | `false` | catalog validator |
| `JANUSLY_RETENTION_AUDIT_LOGS_DAYS` | Tenant | `retention.auditLogsDays` | number | `365` | 30..730 |
| `JANUSLY_RETENTION_USAGE_EVENTS_DAYS` | Tenant | `retention.usageEventsDays` | number | `90` | 30..365 |
| `JANUSLY_RETENTION_DEAD_LETTERS_DAYS` | Tenant | `retention.deadLettersDays` | number | `180` | 30..730 |
| `JANUSLY_RETENTION_RUNS_DAYS` | Tenant | `retention.runsDays` | number | `180` | 30..730 |
| `JANUSLY_RETENTION_RECOVERY_FEEDBACK_DAYS` | Tenant | `retention.recoveryFeedbackDays` | number | `180` | 30..365 |
| `JANUSLY_RETENTION_MEMORY_ENTRIES_DAYS` | Tenant | `retention.memoryEntriesDays` | number | `0` | 0..730 |
| `JANUSLY_RETENTION_DELETED_WORKFLOWS_DAYS` | Tenant | `retention.deletedWorkflowsDays` | number | `30` | 1..365 |

Important consumer distinctions:

- An explicit empty `mcp.clientCommandAllowlist` tenant value denies all stdio
  commands, even with a nonempty `JANUSLY_MCP_ALLOWED_COMMANDS`. Remove the tenant
  override to inherit the environment; an empty string is not inheritance.
- Empty `memory.embeddingModel` resolves to `bge-m3`; empty
  `memory.embeddingBaseUrl` resolves to `http://ollama:11434`. An explicit empty
  tenant string is valid and selects that built-in consumer default, rather than
  inheriting a nonempty environment value. Tenant URLs get outbound SSRF/DNS
  checks; operator infrastructure URLs are trusted separately. Embedding timeout
  is fixed at ten seconds, not configurable via `JANUSLY_OLLAMA_TIMEOUT_MS`.
- `mcp.stdioMaxVmKb` / `JANUSLY_MCP_STDIO_MAX_VM_KB` is reserved metadata, **not an
  enforced child memory limit**. Current controls are allowlisted command/env,
  lifetime, capped stderr and the container memory limit.
- `autoHealing.autoApply` is reserved and currently has no effect. Validated
  proposals still require explicit operator application. There is no active
  `JANUSLY_AUTO_HEALING_AUTO_APPLY` process gate.
- `subworkflow.maxDepth` has no catalog upper bound, but lineage walking has a
  separate 100-level safety bound. Raising the setting does not remove it.
- `objectstore.provider=local` requires a directory; S3 requires bucket and keys.
  Missing capabilities degrade to unavailable/noop, not successful durable storage.
- Email's resolved catalog default is `noop`, with sender `onboarding@resend.dev`.
  An explicit tool input sender takes precedence. Provider selection still checks
  its credential and simulator gates; setting a provider name does not enable it.
- `pdf.rateLimitPerMin` has a catalog default of 30, despite the tool's defensive
  fallback of 60. The catalog wins in production. DB's fallback is explicitly
  `JANUSLY_DB_TOOL_RATE_LIMIT_PER_MIN`, not a generated `JANUSLY_DB_RATE_LIMIT_PER_MIN`.
- Retention works per organization. Deleted workflow fallback helpers do not
  replace the bounded catalog resolution; open DLQ rows never expire merely by age.
- `retention.usageEventsDays` (`JANUSLY_RETENTION_USAGE_EVENTS_DAYS`) never
  purges `usage_events` rows of the current calendar month, because the monthly
  AI budget counts them. With a 30-day window, usage from the first day of a
  31-day month stays until that month ends.
- `retention.recoveryFeedbackDays` (`JANUSLY_RETENTION_RECOVERY_FEEDBACK_DAYS`)
  purges expired raw `recovery_feedback` rows by `created_at` while honoring
  per-row `hold_until` legal holds; historical `recovery_feedback_health`
  freshness aggregates persist after raw feedback rows are purged.
- `retention.memoryEntriesDays` (`JANUSLY_RETENTION_MEMORY_ENTRIES_DAYS`) is an
  optional org-level `created_at` ceiling on `memory_entries`: `0`, the default,
  sets none, and `7..730` applies one. The retention sweep always deletes rows
  past their frozen per-kind `retain_until`; with a ceiling, whichever fires
  first wins. Rows with an active `hold_until` legal hold are exempt.

## Dynamic names and non-configuration literals

| Name family | Category | Resolution and limits | Source / owner |
| --- | --- | --- | --- |
| `JANUSLY_LLM_PRICE_<NORMALIZED_MODEL>` | Process | Optional positive finite USD-per-million rates; known model accepts `input,output` or four rates; unknown model requires all four including cache-write/cache-read. Append `@<threshold-tokens>:<rates>` for an optional long-context tier applied when prompt tokens exceed the threshold (omitting `@...` applies flat pricing and clears any static tier). Invalid override falls back to static price if known, otherwise paid calls fail before egress. Never an automatic budget authorization. | `rust/crates/janusly-core/src/ai.rs` |
| `JANUSLY_CRED_*` and operator-approved secret references | Secret | Dynamic credential names, not a finite list of product knobs. Reserved namespaces always win; allowlist supports exact names and PREFIX_* globs. MCP child receives only PATH plus explicitly resolved references. | `rust/crates/janusly-core/src/secretstore.rs`, `rust/crates/janusly-server/src/mcp_client.rs` |
| `JANUSLY_<FAMILY>_RATE_LIMIT_PER_MIN` | Process | Dynamic fallback after missing catalog key. Current extra families are SHEET (60) and PAGERDUTY (120), positive integers. Catalogued families use their explicit table entries, not guessed aliases. | `rust/crates/janusly-server/src/extended_tools.rs`, tool call sites |
| `HOME`, `NODE_ENV`, `DATABASE_URL`, `REDIS_URL`, `OPENAI_API_KEY` | Platform | Reserved credential-reference names, not supported Janusly database/provider aliases. Their presence in a blocklist is not evidence that the application reads them as configuration. | `rust/crates/janusly-core/src/secretstore.rs` |
| `PG*`, `POSTGRES_*`, `OTEL_*`, hosting-provider variables | Platform | PostgreSQL/collector/library/hosting configuration, not tenant settings. This does not promise all SDK variables are implemented by Janusly adapters. In particular the direct S3 signer uses the two listed AWS keys, not an implicit AWS credential chain. Direct Anthropic calls in `ai_runtime.rs` ignore `ANTHROPIC_OPEN_TELEMETRY*`. | PostgreSQL 18, OTLP HTTP tooling, deployment tooling |

The literal drift check is deliberately only a coverage alarm. It checks that
production Rust environment literals are classified here; it does not infer
active readers from comments, declarations, examples or counts. Dynamic readers
above were checked at their callers. Catalog table defaults/ranges match
`rust/crates/janusly-core/src/orgconfig.rs`. This reference does not introduce
a second runtime registry.

## Harness and deployment-only inputs

These names control scripts or builds, not the deployed Rust configuration object.
Their source scripts are authoritative for validation, defaults and destructive
operation gates; follow [Development](development.md) and the linked runbooks.
Never pass a harness switch as evidence that production is qualified.

| Input family / entry points | Category | Owner and operational boundary |
| --- | --- | --- |
| `COMPOSE_PROJECT_NAME`, `JANUSLY_POSTGRES_HOST_PORT`, `JANUSLY_HOST_PORT`, `PORT`, `IMAGE` | Harness | `Makefile`, `docker-compose.yml`, `scripts/dev.sh`; container/host wiring. `janusly` still reads `JANUSLY_PORT`, not `PORT`. DB reset retains `CONFIRM=reset` and configured-project scope. |
| `JANUSLY_VERIFY_*`, `JANUSLY_SOURCE_ROOT` | Harness | `scripts/verify-isolated.sh`, `scripts/assert-clean-source.sh`; fresh owned DB, clean source, isolated ports/tool overrides. |
| `JANUSLY_E2E_*`, `E2E_*`, `PLAYWRIGHT_*`, `JANUSLY_SMOKE`, `JANUSLY_TEXT_SEARCH_E2E` | Harness | `scripts/test-e2e.sh`, `web/playwright.config.ts`, `web/e2e/`; owned stack, provider-free seed, browser/runtime targets. |
| `JANUSLY_RECOVERY_*` | Harness | `scripts/postgres-local-recovery.sh`; backup/restore source/database selection and explicit reset gates. |
| `JANUSLY_OCI_*`, `JANUSLY_PRIVATE_METRICS_*` | Harness | `scripts/oci-railway-local.sh`, `scripts/private-metrics-local.sh`; local executable/container and privileged listener qualification only. |
| `JANUSLY_SHUTDOWN_DRAIN_SECONDS`, `ALLOW_PRIVATE_DB_TARGETS` | Runtime | Graceful background drain timeout (`1..300`, default `30`) and explicit opt-in for private/loopback customer Postgres DSNs (in addition to `ALLOW_PRIVATE_HTTP_TARGETS`). |
| `JANUSLY_BUILDKIT_SBOM_GENERATOR`, `JANUSLY_SYFT_IMAGE`, `JANUSLY_SUPPLY_CHAIN_SELFTEST`, `SUPPLY_CHAIN_DIR`, `ARTIFACT_DIR` | Build | `scripts/supply-chain-local.sh`, artifact/build targets; provenance and SBOM tooling, not tenant/runtime controls. |
| `PNPM`, `RUSTUP_TOOLCHAIN`, `CARGO_HOME`, `CARGO_TARGET_DIR`, `CI`, `GITHUB_*`, `TZ` | Platform | Toolchain, CI and test process inputs. Test fixtures use synthetic values; they are not application settings. |
| `ALERTMANAGER_CONFIG`, collector `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | Platform | `deploy/observability/`, OTLP HTTP SDK; operator-managed external configuration. Endpoints/configuration may contain sensitive material. |

The website is a standalone npm/Astro deployment. Its analytics/build inputs and
Cloudflare deploy credentials belong to that workflow, never the product pnpm
build or `make verify`. A public analytics token is not an API credential.
