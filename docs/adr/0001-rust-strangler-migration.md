# ADR 0001: Incremental Go-to-Rust Backend Migration (Strangler Fig)

- **Status:** Accepted
- **Date:** 2026-12-28
- **Scope:** `cmd/api`, `internal/`, `rust/`, `scripts/` (sibling harnesses)

## Context

Janusly's backend is a Go monolith (~141k non-test LOC across `internal/`, 92 OpenAPI operations in `contract/openapi.json`, 103 tables in PostgreSQL 18 via `schema.sql`, binary-level integration tests in `e2e/`, and 65 Playwright browser specs orchestrated by `scripts/test-e2e.sh`).

We want to migrate the backend incrementally to Rust (Axum + SQLx) to reduce memory footprint, tighten queue and streaming latency, and leverage Rust's ownership and type safety **without rewriting `web/`, altering `schema.sql`, breaking `contract/openapi.json`, or modifying existing CI/E2E gates**.

## Decision

Adopt the **Strangler Fig** pattern in six sequential waves:

1. **Isolated Cargo workspace under `rust/`:**
   - Crates: `janusly-core` (config, browser header/CORS/CSP policy, crypto/auth primitives, wire envelopes), `janusly-db` (SQLx pools, queries, `PgListener`), and `janusly-server` (Axum HTTP front-door, streaming reverse proxy, native routes).
   - Keeping Rust under `rust/` leaves Go build scripts, `go.mod`, `web/` (the sole pnpm workspace), `Dockerfile`, and `scripts/ci-contract.test.sh` untouched during coexistence.

2. **Axum front-door on the public port (`JANUSLY_PORT`, default `:3001`):**
   - The Go binary runs on loopback (`JANUSLY_GO_UPSTREAM_URL`, e.g., `http://127.0.0.1:13001`) while unported routes remain in Go.
   - Axum owns `WithBrowserHeaders` (CORS allowlists, `X-Request-Id` validation/propagation, `Vary: Origin`, HSTS in production, `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`, `Permissions-Policy`, and `Content-Security-Policy`) and strips upstream `access-control-*`, `vary`, and browser security headers from proxied Go responses so browsers never receive duplicate headers.
   - The reverse proxy streams HTTP/1.1 bodies without buffering or auto-decompressing, preserving SSE (`/runs/{runId}/stream`), remote MCP (`/mcp`), agent gate long-polls, and precompressed embedded SPA assets.

3. **Single database schema and immutable contract:**
   - PostgreSQL 18 and `internal/migrate/sql/00001_baseline.sql` / `schema.sql` remain the sole schema source of truth until Wave 6.
   - `contract/openapi.json`, `web/src/lib/api-guards/`, `e2e/`, and `scripts/test-e2e.sh` stay intact. Parity is verified via sibling harnesses (`scripts/parity-diff.sh` and `scripts/test-e2e-strangler.sh`).
   - `jsonb` columns travel as raw JSON (`RawValue`) so key order and numeric formatting stay untouched.

4. **Six migration waves:**
   - **Wave 0 (Front-door & operational health):** Axum proxy, exact `WithBrowserHeaders` parity, loopback dev-auth bind enforcement, native `/healthz` and `/readyz`, `cargo-deny` license gate, and sibling Strangler E2E / differential parity harnesses.
   - **Wave 1 (Auth/Crypto/RBAC + first 3 critical read families):** `tokenhmac` (`v1` HMAC-SHA256 with constant-time key rotation), `signedtoken`, `browsersession` + CSRF, Supabase HTTP verifier (`GET /auth/v1/user` with redirects disabled, 64 KiB cap, 20s cache, singleflight), `service-token`, `dev-headers`, `authpolicy`, dual-layer RBAC (`authz`), and native `GET /auth/context`, `GET /v1/workflows*`, and `GET /v1/runs` + `GET /v1/run` / `/v1/status`.
   - **Wave 2 (SSE & observability/recovery reads):** Native SSE hub driven directly by PostgreSQL `LISTEN janusly_run_events` (`PgListener` + 1s/15s poll fallback, no custom loopback publish bridge needed), plus DLQ, recovery, audit, usage, operations brief, needs-you, and catalog reads.
   - **Wave 3 (Mutations, Secret Store, Rate Limit, Triggers):** Envelope AES-256-GCM `secretstore` with cross-runtime decryption proof, `ratelimit` (`rate_limit_windows`), `audit`, workflow/rollout/member/role/credential/org-config mutations, SCIM, SSO, and webhooks. Any complex fallback decision runs fail-closed before taking locks or opening write transactions.
   - **Wave 4 (Agents, MCP, AI Authoring, SSRF-safe HTTP):** `ai`, `authoring`, `mcpserver` + OAuth + hooks + agent gates, `mcpclient`, and DNS-pinned SSRF-safe outbound HTTP.
   - **Wave 5 (Engine, Workers, Sweeps):** Cut over workers and the 12 supervised background loops in one clean switch (`JANUSLY_DISABLE_WORKERS=true` on Go, enabled on Rust) backed by separate API and worker SQLx pools, gated by `TestHA*` and binary E2E lifecycles.
   - **Wave 6 (Single-binary consolidation & Go retirement):** Embed `web/dist`, serve internal metrics/provenance on `:9464` with exact Prometheus family parity, port CLI subcommands (`migrate`, `readyz`, `provenance`, `hook`, `catalog`, `mcp`), update `Dockerfile`, and remove the Go runtime.

5. **Licensing hygiene (AGPL-3.0 + Commercial/EE):**
   - `rust/deny.toml` enforces permissive third-party crate licenses only (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unicode-3.0`), rejecting GPL/AGPL/LGPL/MPL/SSPL dependencies in CI.
   - TLS and cryptography use pure-Rust stacks (`rustls` + `webpki-roots`, RustCrypto) to avoid OpenSSL linkage and simplify static distroless builds.

## Consequences

- **Benefits:** Zero big-bang rewrite; every wave is independently verifiable and immediately reversible at the Axum router; existing OpenAPI guards and 65 Playwright specs guard every cutover; PostgreSQL `LISTEN/NOTIFY` eliminates custom cross-process event bridges.
- **Temporary trade-offs:** Waves 0–5 run two processes (Axum + Go) and two API database pools in dev/staging/Strangler-E2E; auth/config boundary logic is temporarily maintained in both runtimes until Wave 6.
- **Final invariant:** Wave 6 restores the single-executable production invariant required by `AGENTS.md`.
