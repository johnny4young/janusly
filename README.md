# Janusly

Janusly is the AI operator for business workflows. It combines workflow design,
execution, recovery, integrations, external agent governance, and operations in
one deployable runtime.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="website/public/screens/home-dark.jpg">
  <source media="(prefers-color-scheme: light)" srcset="website/public/screens/home.jpg">
  <img alt="Janusly Home showing live workflow runs, recovery queue, and agent governance" src="website/public/screens/home.jpg">
</picture>

## Agent Platform

Alongside business workflow execution, Janusly includes a governed Agent Platform
for coding and operational agents (**Claude Code**, **Codex**, and **Cursor**):

- **Agent Clients & Remote MCP with OAuth**: issue scoped, expiring credentials
  or browser-approved OAuth grants (`JANUSLY_MCP_HTTP_ENABLED=true`) with
  three-key write governance (server, organization, and agent ceiling). Wire
  Claude Code, Codex, and Cursor in one step (no literal tokens on disk) with
  `janusly mcp install --target claude-code,cursor,codex --url https://your-host`
  (add `--dry-run` to preview).
- **Hooks Bridge & Tool Gates**: `janusly hook config <claude-code|codex|cursor>`
  streams signed, redacted session telemetry to `/agent-sessions/events` and can
  hold gated tools (`--gate`) for a human decision in Home.
- **Observed Sessions to Workflow Drafts**: convert verified MCP tool sequences
  from an observed session into a reviewable workflow draft and open it in the
  Builder.
- **Publish Requests**: agent-proposed drafts carry outbound hosts, credential
  names, diffs, and qualification receipts for second-person human approval.

See [MCP](docs/mcp.md) and [agent platform architecture](docs/architecture/agent-platform.md).

## Architecture

Janusly ships as one `janusly` executable:

- the public HTTP API and React application listen on port `3001`;
- workflow execution and maintenance loops run in the same process;
- the internal metrics listener binds to `127.0.0.1:9464` by default;
- PostgreSQL 18 stores workflow, run, recovery, identity, audit, and rate-limit
  state;
- production sign-in uses an external Supabase Auth project; WorkOS SSO is
  optional and does not replace it, and local development needs neither;
- Ollama is optional and used only when self-hosted embeddings are enabled.

The React production bundle is embedded in the Go executable. Browser requests
use the same origin as the page. During development, Vite proxies API requests
to `127.0.0.1:3001`.

```text
/
├── cmd/                 executable entry points and generators
├── internal/            Go runtime
├── contract/            checked-in OpenAPI 3.1 document
├── web/                 standalone React application
├── e2e/                 executable-level Go tests
├── docs/                operator and architecture documentation
├── deploy/              observability configuration
├── scripts/             Bash development and E2E harnesses
├── go.mod
├── go.sum
├── Makefile
├── Dockerfile
└── docker-compose.yml
```

## Requirements

- Go 1.27.5
- PostgreSQL 18
- Node.js 26 LTS, 26.15.1 or newer (the line is in `.nvmrc`)
- pnpm 11.17.0, pinned in `web/package.json`; `npm install -g corepack@0.36.0 && corepack enable` provides it (Node 26 no longer bundles corepack)
- Docker with Compose v2 for the supported local database and image build

## Start locally

```bash
git clone https://github.com/johnny4young/janusly.git
cd janusly
make frontend-install
make dev
```

`make dev` starts the project database and applies the baseline migration
before launching the API and Vite.

Open <http://127.0.0.1:5173>. The Go API remains available at
<http://127.0.0.1:3001>.

Local PostgreSQL is published only at `127.0.0.1:15473`, not the shared default
port `5432`. To choose another host port, run
`make dev JANUSLY_POSTGRES_HOST_PORT=15474`; Make keeps Compose and its database
URL aligned. Containers still connect to `postgres:5432` on their private network.

Start with the
[PagerDuty on-call assurance walkthrough](docs/demos/pagerduty-on-call-assurance.md)
to exercise Janusly's provider-free intent compiler, exact capability binding,
governed workflow proposal, and isolated outcome-verification path. The local
qualification never contacts PagerDuty or an AI provider.

The database schema is a fresh-install baseline. Existing databases from any
other schema generation are not upgradeable. `make db-reset` refuses to remove
the Compose volume unless `CONFIRM=reset` is supplied.

## Run the container

### Quickstart (Docker only, no Go/Node toolchain)

Once a release image is published to GHCR (or using a locally built `JANUSLY_IMAGE`),
boot PostgreSQL 18, apply the baseline migration, and launch Janusly on loopback in
one command:

```bash
docker compose -f docker-compose.quickstart.yml up -d
```

Open <http://127.0.0.1:3001>. The quickstart file binds to `127.0.0.1` and enables
development auth/signing flags strictly for local evaluation; `JANUSLY_ENV=production`
remains fail-closed.

### Build and run from source

A new database must be migrated before the service starts:

```bash
docker compose up -d --wait postgres
docker compose run --rm janusly migrate
docker compose up -d janusly
```

The container binds `0.0.0.0`, so `docker compose up` needs
`JANUSLY_RESUME_TOKEN_SECRET` in `.env` (or `JANUSLY_ALLOW_DEV_SIGNING_SECRET=true`
for local development); `migrate` runs without it.

Open <http://127.0.0.1:3001>. Production should set `JANUSLY_ENV=production`,
inject exact Git commit/tree build arguments, and provide the required secrets,
including `SUPABASE_URL` and `SUPABASE_SERVICE_ROLE_KEY` at runtime. The sign-in
page embeds the public Supabase URL and key when the image is built: Compose
reads `VITE_SUPABASE_URL` and `VITE_SUPABASE_ANON_KEY` from `.env`, and a direct
`docker build` takes `VITE_SUPABASE_URL` and `JANUSLY_WEB_SUPABASE_PUBLISHABLE`.
See [development](docs/development.md), [local deployment](docs/local-deployment.md),
[Railway deployment and cost qualification](docs/railway.md), and
[configuration](docs/configuration.md).

## Common commands

| Command | Purpose |
| --- | --- |
| `make dev` | Run the Go runtime and Vite development server. |
| `make build` | Build the single production image. |
| `make artifact` | Produce `artifacts/janusly` and `manifest.json`. |
| `make supply-chain` | Build the image plus checksummed provenance metadata and an SPDX SBOM. |
| `make db-up` / `make db-down` | Start or stop the project PostgreSQL service. |
| `make db-reset CONFIRM=reset` | Remove only this Compose project's volumes. |
| `make migrate` | Apply the embedded PostgreSQL 18 baseline. |
| `make generate` | Regenerate SQLC and OpenAPI outputs. |
| `make lint` | Check Go formatting/lint and frontend lint/types. |
| `make test` | Run Go race tests and frontend unit/browser tests. |
| `make test-integration` | Run integration tests against PostgreSQL 18. |
| `make test-e2e` | Exercise the embedded React application and real API image. |
| `make test-e2e-full` | Opt-in full Playwright suite against a running `make dev` stack. |
| `make verify-fast` | Run lint, unit tests, and frontend checks without Docker. |
| `make verify` | Run the complete local acceptance ladder. |
| `make qualify-real-provider` | Explicit-cost Anthropic product check over 20 EN/ES cases; requires consent, a local key, and an external durable ledger. Up to four calls per case and 160 lifetime calls remain under one cumulative USD 6 ceiling. |

## Configuration

The core process settings are:

```dotenv
JANUSLY_DATABASE_URL=postgres://janusly:janusly-local@127.0.0.1:15473/janusly?sslmode=disable
JANUSLY_ENV=development
JANUSLY_PORT=3001
JANUSLY_INTERNAL_HOST=127.0.0.1
JANUSLY_INTERNAL_PORT=9464
JANUSLY_WORKER_CONCURRENCY=8
JANUSLY_API_POOL_SIZE=10
JANUSLY_WORKER_POOL_SIZE=0
JANUSLY_POLL_MS=250
JANUSLY_HTTP_TIMEOUT_MS=30000
JANUSLY_FEEDBACK_MEMORY_WORKERS=4
JANUSLY_FEEDBACK_MEMORY_QUEUE_CAPACITY=256
JANUSLY_FEEDBACK_MEMORY_TIMEOUT_MS=15000
```

Copy `.env.example` for identity (required in production) and optional AI,
storage, mail, and observability integrations. There is no frontend API URL
setting: production is same-origin.

## Database

`internal/migrate/sql/00001_baseline.sql` is the only schema baseline.
Migrations are embedded in the executable and recorded in
`janusly_schema_version`. `schema.sql` is generated from an empty PostgreSQL 18
database and is the input to SQLC.

```bash
make migrate
make generate
git diff -- schema.sql internal/store contract
```

## API and frontend

`contract/openapi.json` is the checked-in OpenAPI 3.1 contract for the
versioned `/v1` manifest. The full API additionally exposes health, identity,
workflows, runs, streaming events, recovery, MCP, integrations, and
administrative operations outside that document. The React client lives entirely in `/web` and
uses the shared HTTP origin in production.

Read [API](docs/api.md), [workflows](docs/workflows.md),
[nodes](docs/nodes.md), [MCP](docs/mcp.md), and the
[Moving off n8n 1.x guide](https://janusly.app/moving-off-n8n).

## Security posture

- Every tenant query is scoped by the resolved organization.
- Production rejects development authentication unless explicitly allowed.
- Outbound HTTP validates and pins DNS resolution to prevent rebinding.
- Tenant credentials are encrypted with an external root key or resolved from
  an operator-controlled allowlist.
- Human resume and browser session tokens use a dedicated HMAC secret.
- The internal listener stays loopback-only unless an operator deliberately
  exposes it to a protected collector network.

Report vulnerabilities according to [SECURITY.md](SECURITY.md).

## License

Janusly is dual-licensed under the [GNU AGPLv3 (`AGPL-3.0-only`)](LICENSE) and a [Commercial / Enterprise Edition License](COMMERCIAL-LICENSE.md) for organizations that cannot comply with AGPLv3 copyleft obligations or require Enterprise Edition capabilities.
