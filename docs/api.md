# HTTP API

The canonical machine-readable contract is `contract/openapi.json` (embedded by
`rust/crates/janusly-server/src/routes/system_ops.rs` and served at
`/v1/openapi.json`, with shared fixtures in `contract/testdata/`). It covers
the versioned `/v1` manifest; the remaining surfaces below are served outside
that document and are described here and in the architecture notes. Regenerate
the frontend types and runtime guards from it with:

```bash
make generate
git diff -- contract/openapi.json web/src/lib/api-types.generated.ts web/src/lib/api-guards
```

## Transport

The public server defaults to `http://127.0.0.1:3001`. Production React calls
are same-origin. JSON responses on contracted `/v1` routes use:

```json
{
  "apiVersion": "v1",
  "requestId": "request-id",
  "data": {}
}
```

Errors use the same envelope with `error.code` and `error.message`.
`X-Request-Id` is returned for correlation. Request and response bodies are
validated by the Rust route handlers and contract tests.

## Authentication

Development without an external identity provider may use:

```http
x-org-id: default
x-user-id: dev-user
```

Production resolves an authenticated principal through Supabase, a WorkOS
browser session, or a service token. The organization hint selects scope but
does not grant membership. Route authorization combines minimum role and
closed-catalog permissions.

## Main surfaces

| Area | Representative routes |
| --- | --- |
| Health | `GET /healthz` (liveness), `GET /readyz` (database readiness), `GET /health` (safe operational summary) |
| Identity | `/auth/session`, `/identity`, `/members`, `/roles` |
| Workflows | `/v1/workflows`, `/workflows/save`, `/workflows/readiness` |
| Runs | `/v1/start` (accepts saved `workflowId` + optional `workflowVersionId`, or inline `workflow`), `/v1/run`, `/runs/:id/stream`, `/cancel`, `/resume` |
| Recovery | `/v1/dlq`, `/recovery/*`, `/ai/patch-workflow` |
| AI Studio | `/ai/generate-workflow`, `/ai/explain-workflow`, `/ai/explain-run` |
| Agent Platform | `/v1/agent-clients`, `/v1/agent-sessions`, `/v1/agent-sessions/:id/draft`, `/v1/publish-requests`, `/oauth/*`, `/mcp`, `/agent-sessions/events` |
| Integrations | `/credentials`, `/mcp/*`, `/webhooks/*`, `/upstream/*` |
| Operations | `/audit`, `/reports/*`, `/system/*`, `/billing/*` |

Use the OpenAPI document for exact schemas and status codes on `/v1` routes;
non-`/v1` surfaces are validated by the same contract registry but are not part
of the published document.

## Streaming

Run events use server-sent events over authenticated `fetch` plus
`ReadableStream`. Each event frame's `id` is the run's commit-ordered
sequence number; clients reconnect by sending the last one as `Last-Event-ID`.
An older `<iso>|<id>` cursor is still accepted. Clients must treat event
payloads as operational summaries, not hidden model reasoning.

## CORS and limits

`API_ALLOWED_ORIGINS` controls development cross-origin access. Production does
not require cross-origin access for the bundled frontend. The server enforces
bounded JSON bodies, request timeouts, per-organization rate limits, and route
permissions.

## Contract changes

- Add or modify route handlers in `rust/crates/janusly-server/src/routes/` and
  update `contract/openapi.json` (and fixtures in `contract/testdata/` as needed).
- Preserve tenant scoping and stable error codes.
- Run `make generate` and commit the updated OpenAPI manifest and generated web types/guards.
- Add unit and PostgreSQL 18 integration coverage.
- Update the React client and this documentation when operator behavior changes.
