# Agent Notes — Janusly

Operational invariants only. Keep planning notes, task identifiers, and release
status out of source comments and user-facing documentation.

Janusly is the AI operator for business workflows. Use **Janusly** in all
user-facing copy.

## Repository shape

- Rust workspace: `rust/` (`janusly-core`, `janusly-db`, `janusly-server`),
  pinned by `rust/rust-toolchain.toml`, production executable name `janusly`.
- Static runtime assets: `assets/` (`templates.json`, `packs/`, `ai_generate_prompt.txt`).
- React frontend: `web/`; it is the only pnpm project.
- Marketing site: `website/` (janusly.app), a standalone npm Astro package
  deployed by `.github/workflows/deploy-website.yml`; never part of
  `make verify` or the product build.
- OpenAPI: `contract/openapi.json` (with shared contract fixtures in `contract/testdata/`).
- Database: PostgreSQL 18 only, one fresh baseline in
  `db/migrations/00001_baseline.sql`; `schema.sql` is regenerated from
  it by `scripts/verify-isolated.sh schema`, never edited by hand.
- Production: one executable serves API, React assets, workers, and maintenance.

Do not add root JavaScript workspaces, separate API/worker processes, alternate
database majors, schema upgrade bridges, or runtime-name aliases.

## Commands

Use the root Makefile:

```bash
make dev
make build
make artifact
make db-up
make migrate
make schema
make generate
make lint
make test
make test-integration
make test-e2e
make verify
```

Frontend commands must run from `/web`. In nested worktrees use
`pnpm --ignore-workspace` so a parent checkout cannot capture the project.
Website commands run from `/website` with npm (`npm run check`, `npm run build`).

## Runtime invariants

- `JANUSLY_ENV=production` is the only production gate.
- Public HTTP defaults to `:3001`; internal metrics default to
  `127.0.0.1:9464`.
- The serving path always mounts `WebDist` (`rust/crates/janusly-server/src/webdist.rs`) after API routes.
- Production browser requests are same-origin. Vite owns the development proxy.
- PostgreSQL is the durable queue and rate-limit state store. LISTEN/NOTIFY is a
  wake-up optimization; polling remains the fallback.
- API and execution use separate bounded PostgreSQL pools.
- Every background loop is supervised and drains before pools close.
- `make db-reset` must retain its explicit `CONFIRM=reset` guard and may only
  remove volumes belonging to the configured Compose project.

## Security invariants

- Route code consumes the centralized auth context and scopes every query by
  organization.
- Production requires verified build provenance and
  `JANUSLY_RESUME_TOKEN_SECRET`.
- `ALLOW_DEV_SSO_BYPASS` is always refused in production.
- Credential values never appear in list, health, log, audit, or error payloads.
- Outbound HTTP retains SSRF validation, redirect validation, DNS pinning,
  response byte limits, and timeouts.
- Write-capable tools remain gated by static capability metadata, tenant
  consent, and validation-mode suppression.
- AI calls must preserve deterministic fallback envelopes; telemetry failures
  may not break user requests.

## Third-party code and CI

- Never copy code from GPL or AGPL projects; read them for ideas only. Check
  the license before bringing in any third-party code, Cargo crate, npm package
  or asset.
- A temporary or diagnostic workflow, or a dispatch used as one, always sets
  `timeout-minutes`; one that fans out (a matrix, repeated runs) also sets
  `strategy.max-parallel: 2`. Keep probes on Linux runners: the account's five
  macOS runners are shared by every repository.

## Feature references

Read the relevant document before changing a feature:

- Development (run, test lanes, schema changes, qualification, gotchas):
  `docs/development.md`
- Release (what ships today, gates, first-release steps, open decisions):
  `docs/RELEASING.md`
- Change log of the 2026-09 program: `docs/changes/2026-09-improvement-program.md`

- Auth: `docs/architecture/auth-and-identity.md`
- AI: `docs/architecture/ai-pipeline.md`
- API: `docs/architecture/api-contract.md`
- Database: `docs/architecture/database-schema.md`
- Engine: `docs/architecture/run-model.md` and
  `docs/architecture/engine-persistence.md`
- Recovery: `docs/architecture/recovery.md`
- Scheduling: `docs/architecture/scheduler-and-crons.md`
- Integrations: `docs/architecture/integrations.md`
- MCP: `docs/architecture/mcp-client.md` and
  `docs/architecture/mcp-server.md`
- External agents (identity, remote MCP, publish gate, run map):
  `docs/architecture/agent-platform.md`
- Frontend: `docs/architecture/web-frontend.md`
- Observability: `docs/architecture/platform-services.md`

## Validation expectations

A change is incomplete until its relevant generated files and tests pass.
`make generate` must leave no drift. Database changes require a fresh
PostgreSQL 18 migration test and an idempotent second migration. Frontend work
requires lint, typecheck, unit/browser tests, and a production build. Runtime
or deployment work requires executable-level E2E coverage.

Do not push, merge, deploy, release, tag, or delete remote state without
explicit user authorization.
