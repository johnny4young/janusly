#!/usr/bin/env bash
set -euo pipefail

# Standalone pure-Rust single-binary E2E verification: ZERO Go server running.
# Runs Rust `migrate`, boots `janusly-server` solo (API + web/dist SPA + 12 supervised
# background loops + internal /build & /metrics), verifies operational endpoints, and
# runs the full Playwright Chromium browser suite against the single Rust binary.

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
pnpm_command=${PNPM:-pnpm --ignore-workspace}
app_port=${JANUSLY_STANDALONE_PORT:-3001}
internal_port=${JANUSLY_STANDALONE_INTERNAL_PORT:-19464}
postgres_port=${JANUSLY_STANDALONE_POSTGRES_PORT:-25533}
project="janusly-rust-standalone-e2e-${UID:-0}-$$"
own_postgres=false

if [[ -n "${JANUSLY_DATABASE_URL:-}" ]]; then
  db_url="$JANUSLY_DATABASE_URL"
else
  own_postgres=true
  db_url="postgres://janusly:janusly-local@127.0.0.1:${postgres_port}/janusly?sslmode=disable"
fi

e2e_master_key="e2e0000000000000000000000000000000000000000000000000000000000000"
e2e_signing_secret="e2e-throwaway-resume-token-secret-not-for-production"

compose_pg() {
  COMPOSE_PROJECT_NAME="$project" \
  JANUSLY_POSTGRES_HOST_PORT="$postgres_port" \
    docker compose -p "$project" "$@"
}

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  kill "${rust_pid:-}" 2>/dev/null || true
  wait "${rust_pid:-}" 2>/dev/null || true
  if [[ "$own_postgres" == true ]]; then
    compose_pg down --volumes --remove-orphans >/dev/null 2>&1 || true
  fi
  exit "$status"
}
trap cleanup EXIT INT TERM

cd "$root"
if [[ "$own_postgres" == true ]]; then
  compose_pg up -d --wait postgres
fi

if [[ ! -f "$root/web/dist/index.html" ]]; then
  (cd "$root/web" && $pnpm_command run build)
fi

(
  cd "$root/rust"
  cargo build --bin janusly-server
)

# Apply migrations using the Rust binary directly (plus idempotent second migrate).
JANUSLY_DATABASE_URL="$db_url" "$root/rust/target/debug/janusly-server" migrate
JANUSLY_DATABASE_URL="$db_url" "$root/rust/target/debug/janusly-server" migrate

(
  cd "$root"
  JANUSLY_DATABASE_URL="$db_url" \
  JANUSLY_HTTP_HOST=127.0.0.1 \
  JANUSLY_PORT="$app_port" \
  JANUSLY_INTERNAL_HOST=127.0.0.1 \
  JANUSLY_INTERNAL_PORT="$internal_port" \
  JANUSLY_WEB_DIST_DIR="$root/web/dist" \
  ALLOW_PRIVATE_HTTP_TARGETS=true \
  JANUSLY_MCP_HTTP_ENABLED=true \
  JANUSLY_CREDENTIAL_MASTER_KEY="$e2e_master_key" \
  JANUSLY_RESUME_TOKEN_SECRET="$e2e_signing_secret" \
  ANTHROPIC_API_KEY='' \
  OLLAMA_BASE_URL=http://127.0.0.1:1 \
    exec "$root/rust/target/debug/janusly-server"
) &
rust_pid=$!

rust_origin="http://127.0.0.1:$app_port"
internal_origin="http://127.0.0.1:$internal_port"

for _ in $(seq 1 60); do
  if ! kill -0 "$rust_pid" 2>/dev/null; then
    printf 'test-e2e-standalone-rust: Rust server exited prematurely\n' >&2
    exit 1
  fi
  if curl --fail --silent "$rust_origin/readyz" >/dev/null; then
    break
  fi
  sleep 1
done

# Verify CLI readyz subcommand, /health, /build, /metrics, and SPA /
JANUSLY_HTTP_HOST=127.0.0.1 JANUSLY_PORT="$app_port" "$root/rust/target/debug/janusly-server" readyz
health_body=$(curl --fail --silent "$rust_origin/health")
[[ "$health_body" == *'"ok":true'* ]] || { printf 'unexpected /health: %s\n' "$health_body" >&2; exit 1; }
build_body=$(curl --fail --silent "$internal_origin/build")
[[ "$build_body" == *'"commit"'* ]] || { printf 'unexpected /build: %s\n' "$build_body" >&2; exit 1; }
metrics_body=$(curl --fail --silent "$internal_origin/metrics")
[[ "$metrics_body" == *'janusly_queue_depth'* ]] || { printf 'unexpected /metrics: %s\n' "$metrics_body" >&2; exit 1; }
spa_body=$(curl --fail --silent "$rust_origin/")
printf '%s' "$spa_body" | grep -qi '<!doctype html>' || { printf 'unexpected /: %s\n' "${spa_body:0:200}" >&2; exit 1; }

JANUSLY_SEED_API="$rust_origin" JANUSLY_SEED_ORG=default go run ./cmd/seed

cd "$root/web"
if [[ $# -gt 0 ]]; then
  specs=("$@")
else
  specs=(
    e2e/janusly-smoke.spec.ts
    e2e/api-contract-v1.spec.ts
    e2e/web-control-plane-contract.spec.ts
    e2e/credential-revoke.spec.ts
    e2e/credential-rotation-focus.spec.ts
    e2e/auth-policy.spec.ts
    e2e/workflow-folders.spec.ts
    e2e/workflow-tags.spec.ts
    e2e/workflow-trash.spec.ts
    e2e/agent-clients.spec.ts
    e2e/agent-sessions.spec.ts
    e2e/publish-requests.spec.ts
    e2e/settings-inventory.spec.ts
    e2e/budget.spec.ts
    e2e/memory-governance.spec.ts
    e2e/demo-templates.spec.ts
    e2e/oauth-consent.spec.ts
  )
fi

COMPOSE_PROJECT_NAME="$project" \
JANUSLY_SMOKE=1 \
JANUSLY_E2E_PRIVATE_HTTP=1 \
E2E_API_URL="$rust_origin" \
  $pnpm_command exec playwright test "${specs[@]}" --project=chromium
