SHELL := /bin/bash

COMPOSE_PROJECT_NAME ?= janusly
JANUSLY_POSTGRES_HOST_PORT ?= 15473
export JANUSLY_POSTGRES_HOST_PORT
COMPOSE := docker compose -p $(COMPOSE_PROJECT_NAME)
DB_URL ?= postgres://janusly:janusly-local@127.0.0.1:$(JANUSLY_POSTGRES_HOST_PORT)/janusly?sslmode=disable
PNPM ?= pnpm --ignore-workspace
IMAGE ?= janusly:local
GOLANGCI_LINT_MIN := 2.16.0
ARTIFACT_DIR ?= artifacts
GIT_COMMIT := $(shell git rev-parse HEAD 2>/dev/null || printf '%040d' 0)
GIT_TREE := $(shell git rev-parse 'HEAD^{tree}' 2>/dev/null || printf '%040d' 0)

.PHONY: dev build artifact supply-chain db-up db-down db-reset migrate generate lint test \
	test-integration test-ha test-ha-current-db test-route-parity test-ci test-e2e test-e2e-full verify verify-fast verify-current-db vuln deadcode frontend-install \
	frontend-audit frontend-build contract qualify-local qualify-local-selftest backup-local \
	restore-local recovery-local-selftest recovery-local-drill load-soak-local-selftest \
	qualify-oci-local qualify-private-metrics-local qualify-real-provider qualify-pagerduty pricing-check

dev: db-up migrate
	JANUSLY_DATABASE_URL='$(DB_URL)' PNPM='$(PNPM)' bash scripts/dev.sh

build:
	bash scripts/assert-clean-source.sh
	docker build \
		--build-arg JANUSLY_BUILD_COMMIT=$(GIT_COMMIT) \
		--build-arg JANUSLY_BUILD_TREE=$(GIT_TREE) \
		--build-arg JANUSLY_BUILD_ID=$$(git rev-parse --short HEAD) \
		-t '$(IMAGE)' .

artifact: frontend-build
	go run ./cmd/artifact -output-dir '$(ARTIFACT_DIR)'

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
	JANUSLY_DATABASE_URL='$(DB_URL)' go run ./cmd/api migrate

generate:
	go tool sqlc generate
	go run ./cmd/contract
	go run ./cmd/pricing
	cd web && node scripts/generate-api-types.mjs
	cd web && node scripts/generate-api-guards.mjs

contract:
	go run ./cmd/contract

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
	@unformatted=$$(gofmt -l $$(find cmd internal e2e -name '*.go' -type f)); \
		test -z "$$unformatted" || { echo "Go files need gofmt:"; echo "$$unformatted"; exit 1; }
	@have=$$(golangci-lint version --short 2>/dev/null); \
		test "$$(printf '%s\n%s\n' $(GOLANGCI_LINT_MIN) "$$have" | sort -V | head -n1)" = "$(GOLANGCI_LINT_MIN)" || { echo "golangci-lint >= $(GOLANGCI_LINT_MIN) is required (found: $${have:-none}); upgrade it"; exit 1; }
	golangci-lint run ./...
	cd web && $(PNPM) lint && $(PNPM) typecheck

vuln:
	go tool govulncheck ./...

deadcode:
	bash scripts/deadcode-check.test.sh
	bash scripts/deadcode-check.sh

test:
	$(MAKE) test-ci
	bash scripts/local-db-port.test.sh
	go test -race ./...
	cd web && $(PNPM) test && $(PNPM) test:scripts && $(PNPM) test:browser && $(PNPM) test:auth-e2e

# The same harness regressions the CI changes job runs.
test-ci:
	bash scripts/ci-contract.test.sh
	bash scripts/verify-isolated.test.sh
	bash scripts/test-e2e.test.sh
	PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts/agent-cycle

test-route-parity:
	go test -race -count=1 -timeout 5m ./internal/httpapi -run '^(TestEveryContractClientOperationMatchesAllSources|TestEveryWebPathResolvesToARegisteredRoute|TestEveryWebPathTraversesViteDevProxy|TestRouteParityAllowlistStaysHonest)$$' -v

# Local HA owns a fresh PostgreSQL project; CI supplies a dedicated service DB.
test-ha:
	bash scripts/verify-isolated.sh ha

test-ha-current-db:
	JANUSLY_DATABASE_URL='$(DB_URL)' go test -race -tags integration,ha -p 1 -count=1 -timeout 10m ./internal/engine -run '^TestHA' -v

test-integration:
	JANUSLY_DATABASE_URL='$(DB_URL)' go test -race -tags integration -p 1 -count=1 ./...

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
	bash scripts/pre-main-visual-local.test.sh
	bash scripts/qualification-local.test.sh
	bash scripts/load-soak-local.test.sh
	bash scripts/assert-clean-source.test.sh
	bash scripts/oci-railway-local.test.sh
	bash scripts/process-config.test.sh
	bash scripts/private-metrics-local.test.sh
	bash scripts/supply-chain-local.test.sh
	bash scripts/real-provider-local.test.sh
	bash scripts/pricing-check.test.sh

load-soak-local-selftest:
	bash scripts/load-soak-local.test.sh

qualify-local:
	CONFIRM='$(CONFIRM)' bash scripts/qualification-local.sh '$(or $(PROFILE),all)'

qualify-pagerduty:
	CONFIRM='$(CONFIRM)' bash scripts/qualification-local.sh pagerduty

qualify-visual-local:
	CONFIRM='$(CONFIRM)' bash scripts/pre-main-visual-local.sh '$(or $(PROFILE),all)'

qualify-oci-local:
	CONFIRM='$(CONFIRM)' IMAGE='$(IMAGE)' bash scripts/oci-railway-local.sh

qualify-private-metrics-local:
	CONFIRM='$(CONFIRM)' IMAGE='$(IMAGE)' bash scripts/private-metrics-local.sh

qualify-real-provider:
	bash scripts/real-provider-local.sh

# Opt-in and networked: compares the price catalog with the vendor page.
pricing-check:
	bash scripts/pricing-check.sh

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
	$(MAKE) deadcode
	go test -race ./...
	cd web && $(PNPM) test && $(PNPM) test:scripts

# Internal seam used by scripts/verify-isolated.sh after it has created and
# migrated a fresh PostgreSQL 18 database. Callers that opt into this target
# own the lifecycle and schema state of DB_URL.
verify-current-db:
	bash scripts/process-config.test.sh
	$(MAKE) recovery-local-selftest
	$(MAKE) schema COMPOSE_PROJECT_NAME=$(COMPOSE_PROJECT_NAME)
	$(MAKE) generate
	@git diff --exit-code -- schema.sql internal/store contract web/src/lib/llm-pricing.generated.ts web/src/lib/api-types.generated.ts web/src/lib/api-guards \
		&& test -z "$$(git status --porcelain -- web/src/lib/api-guards)" || { \
		echo "schema.sql or generated SQLC, OpenAPI, pricing, API-type or API-guard files drifted; run scripts/verify-isolated.sh schema and make generate, then commit the result."; \
		exit 1; \
	}
	$(MAKE) lint
	$(MAKE) deadcode
	$(MAKE) vuln
	$(MAKE) frontend-audit
	$(MAKE) test
	$(MAKE) test-integration
	$(MAKE) test-ha-current-db
	$(MAKE) frontend-build
	cd web && $(PNPM) bundle-check
	$(MAKE) test-e2e
	@git diff --exit-code || { echo "Verification modified tracked files."; exit 1; }
