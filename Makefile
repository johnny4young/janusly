SHELL := /bin/bash

COMPOSE_PROJECT_NAME ?= janusly
JANUSLY_POSTGRES_HOST_PORT ?= 15473
export JANUSLY_POSTGRES_HOST_PORT
COMPOSE := docker compose -p $(COMPOSE_PROJECT_NAME)
DB_URL ?= postgres://janusly:janusly-local@127.0.0.1:$(JANUSLY_POSTGRES_HOST_PORT)/janusly?sslmode=disable
PNPM ?= pnpm --ignore-workspace
IMAGE ?= janusly:local
ARTIFACT_DIR ?= artifacts
GIT_COMMIT := $(shell git rev-parse HEAD 2>/dev/null || printf '%040d' 0)
GIT_TREE := $(shell git rev-parse 'HEAD^{tree}' 2>/dev/null || printf '%040d' 0)
GIT_ID := $(shell git rev-parse --short HEAD 2>/dev/null || printf local)

.PHONY: dev build artifact supply-chain db-up db-down db-reset migrate seed generate lint test \
	test-integration test-ci test-e2e test-e2e-full verify verify-fast verify-current-db \
	frontend-install frontend-audit frontend-build schema qualify-local-selftest backup-local \
	restore-local recovery-local-selftest recovery-local-drill qualify-oci-local \
	qualify-private-metrics-local

dev: db-up migrate
	JANUSLY_DATABASE_URL='$(DB_URL)' PNPM='$(PNPM)' bash scripts/dev.sh

build:
	bash scripts/assert-clean-source.sh
	docker build \
		--build-arg JANUSLY_BUILD_COMMIT=$(GIT_COMMIT) \
		--build-arg JANUSLY_BUILD_TREE=$(GIT_TREE) \
		--build-arg JANUSLY_BUILD_ID=$(GIT_ID) \
		-t '$(IMAGE)' .

artifact: frontend-build
	mkdir -p '$(ARTIFACT_DIR)'
	(cd rust && \
	JANUSLY_EMBED_WEB_DIST_DIR="$$PWD/../web/dist" \
	JANUSLY_BUILD_COMMIT='$(GIT_COMMIT)' \
	JANUSLY_BUILD_TREE='$(GIT_TREE)' \
	JANUSLY_BUILD_ID='$(GIT_ID)' \
		cargo build --release --locked --bin janusly)
	cp rust/target/release/janusly '$(ARTIFACT_DIR)/janusly'

supply-chain:
	SUPPLY_CHAIN_DIR='$(ARTIFACT_DIR)/supply-chain' IMAGE='$(IMAGE)' bash scripts/supply-chain-local.sh

db-up:
	$(COMPOSE) up -d --wait postgres

db-down:
	$(COMPOSE) down --remove-orphans

db-reset:
	@test "$(CONFIRM)" = "reset" || { \
		echo "Refusing to remove the $(COMPOSE_PROJECT_NAME) database volume."; \
		echo "Re-run with: make db-reset CONFIRM=reset"; \
		exit 2; \
	}
	$(COMPOSE) down --volumes --remove-orphans

migrate:
	cd rust && JANUSLY_DATABASE_URL='$(DB_URL)' cargo run --bin janusly -- migrate

seed:
	cd rust && cargo run --bin janusly -- seed

generate:
	cd web && node scripts/generate-api-types.mjs
	cd web && node scripts/generate-api-guards.mjs

# schema.sql is generated from a freshly migrated database, never edited by
# hand. The Compose project must already hold one: scripts/verify-isolated.sh
# creates it for `make verify`, and `scripts/verify-isolated.sh schema` runs
# only this step for a developer who changed the baseline.
schema:
	@test -n "$(COMPOSE_PROJECT_NAME)" || { echo "make schema needs COMPOSE_PROJECT_NAME of a migrated Compose project; run scripts/verify-isolated.sh schema"; exit 1; }
	bash scripts/schema-dump.sh $(COMPOSE_PROJECT_NAME)

frontend-install:
	cd web && $(PNPM) install --frozen-lockfile

frontend-build:
	cd web && $(PNPM) build

frontend-audit:
	cd web && $(PNPM) audit:ci

lint:
	cd rust && cargo fmt --all -- --check
	cd rust && cargo clippy --workspace --all-targets -- -D warnings
	cd web && $(PNPM) lint && $(PNPM) typecheck

test:
	$(MAKE) test-ci
	bash scripts/local-db-port.test.sh
	cd rust && cargo test --workspace --lib --bins --test server_http --test outbound_http_ssrf --test panic_output
	cd web && $(PNPM) test && $(PNPM) test:scripts && $(PNPM) test:browser && $(PNPM) test:auth-e2e

# The same harness regressions the CI changes job runs.
test-ci:
	bash scripts/ci-contract.test.sh
	bash scripts/verify-isolated.test.sh
	bash scripts/test-e2e.test.sh
	PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts/agent-cycle

test-integration:
	cd rust && JANUSLY_DATABASE_URL='$(DB_URL)' cargo test --test dag_engine_e2e --test dag_engine_guards --test retention --test schema_gate --test telemetry --test trigger_submitter
	cd rust && JANUSLY_DATABASE_URL='$(DB_URL)' cargo test -p janusly-server --lib -- --ignored

test-e2e:
	PNPM='$(PNPM)' bash scripts/test-e2e.sh

# Opt-in: the full Playwright suite (tenant isolation, security, recovery,
# accessibility, ...). Requires the dev stack from `make dev` on :3001;
# Playwright starts its own Vite server against it.
test-e2e-full:
	cd web && $(PNPM) exec playwright test --project=chromium

qualify-local-selftest:
	bash scripts/verify-isolated.test.sh
	bash scripts/test-e2e.test.sh
	bash scripts/assert-clean-source.test.sh
	bash scripts/process-config.test.sh

qualify-oci-local:
	CONFIRM='$(CONFIRM)' IMAGE='$(IMAGE)' bash scripts/oci-railway-local.sh

qualify-private-metrics-local:
	CONFIRM='$(CONFIRM)' IMAGE='$(IMAGE)' bash scripts/private-metrics-local.sh

recovery-local-selftest:
	bash scripts/postgres-local-recovery.test.sh
	bash scripts/postgres-local-recovery.drill.test.sh

recovery-local-drill:
	@CONFIRM='$(CONFIRM)' bash scripts/postgres-local-recovery.drill.sh

backup-local:
	@bash scripts/postgres-local-recovery.sh backup '$(or $(OUTPUT),output/backups/$$(date -u +%Y%m%dT%H%M%SZ))'

restore-local:
	@CONFIRM='$(CONFIRM)' bash scripts/postgres-local-recovery.sh restore '$(INPUT)'

verify:
	bash scripts/verify-isolated.sh

# Fast local feedback loop without Docker E2E or full PG integration.
verify-fast:
	$(MAKE) test-ci
	$(MAKE) lint
	cd rust && cargo test --workspace --lib --bins --test server_http --test outbound_http_ssrf --test panic_output
	cd web && $(PNPM) test && $(PNPM) test:scripts

# Internal seam used by scripts/verify-isolated.sh after it has created and
# migrated a fresh PostgreSQL 18 database. Callers that opt into this target
# own the lifecycle and schema state of DB_URL.
verify-current-db:
	bash scripts/process-config.test.sh
	$(MAKE) recovery-local-selftest
	$(MAKE) schema COMPOSE_PROJECT_NAME=$(COMPOSE_PROJECT_NAME)
	$(MAKE) generate
	@git diff --exit-code -- schema.sql contract web/src/lib/api-types.generated.ts web/src/lib/api-guards \
		&& test -z "$$(git status --porcelain -- web/src/lib/api-guards)" || { \
		echo "schema.sql or generated API-type / API-guard files drifted; run scripts/verify-isolated.sh schema and make generate, then commit the result."; \
		exit 1; \
	}
	$(MAKE) lint
	$(MAKE) frontend-audit
	$(MAKE) test
	$(MAKE) test-integration
	$(MAKE) frontend-build
	cd web && $(PNPM) bundle-check
	$(MAKE) test-e2e
	@git diff --exit-code || { echo "Verification modified tracked files."; exit 1; }
