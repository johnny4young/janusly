# Contributing to Janusly

Thank you for your interest in contributing to Janusly.

## Prerequisites

- **Go 1.27.5** (matches `go.mod`)
- **Node.js 26 LTS** (`>=26.15.1`, line pinned in `.nvmrc`)
- **pnpm 11.17.0** (pinned in `web/package.json`; install via `npm install -g corepack@0.36.0 && corepack enable`)
- **Docker with Compose v2** (for PostgreSQL 18 and E2E tests)
- **`golangci-lint >= 2.16.0`** (built with Go 1.27, required by `make lint`)

## Local Setup

```bash
git clone https://github.com/johnny4young/janusly.git
cd janusly
make frontend-install
make dev
```

To populate your local workspace with sample workflows and runs while `make dev` is running:

```bash
go run ./cmd/seed
```

Read [AGENTS.md](AGENTS.md) for repository invariants and [docs/development.md](docs/development.md) for the complete test ladder and schema workflow.

## Making Changes

1. Branch from `main`.
2. Keep pull requests focused on one concern (bug fix, refactor, tests, docs, or CI).
3. Follow [Conventional Commits](https://www.conventionalcommits.org/) in English for commit messages and PR titles (for example `fix(engine): ...`, `test(httpkit): ...`, `docs(demos): ...`).
4. If you change SQL queries (`internal/store/queries/`), OpenAPI routes (`internal/contract/`), pricing, or the database baseline (`internal/migrate/sql/00001_baseline.sql`):
   - Regenerate `schema.sql` with `scripts/verify-isolated.sh schema` (never hand-edit `schema.sql`).
   - Run `make generate` and commit any updated generated files so CI sees zero drift.
5. For frontend changes in `web/`, run commands from `web/` (use `pnpm --ignore-workspace` inside nested worktrees) and include Before/After screenshots in the PR description for visual or layout changes.
6. Never copy code from GPL or AGPL third-party projects; verify dependency licenses before adding new Go modules or npm packages.

## Verification Before Opening a PR

Run the fast verification loop locally:

```bash
make verify-fast
```

For database, engine, runtime, or deployment changes, run the isolated full suite:

```bash
make verify
```

## Licensing & Contribution Grant

Janusly is dual-licensed under [GNU AGPLv3](LICENSE) and a [Commercial / Enterprise Edition License](COMMERCIAL-LICENSE.md).

As stated in [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md), by submitting a contribution to Janusly you grant the copyright holder a perpetual, worldwide, non-exclusive, royalty-free license under the MIT License to use, redistribute, and relicense your contribution as part of Janusly (including under AGPLv3 and commercial or Enterprise Edition licenses).

## Code of Conduct

Participation in this project is governed by our [Code of Conduct](CODE_OF_CONDUCT.md).
