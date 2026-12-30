#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
project=${JANUSLY_E2E_PROJECT:-janusly-e2e-${UID:-0}-$$}
# Below 32768: Linux may hand any higher port to an outgoing connection.
app_port=${JANUSLY_E2E_PORT:-23001}
postgres_port=${JANUSLY_E2E_POSTGRES_PORT:-25432}
internal_port=${JANUSLY_E2E_INTERNAL_PORT:-}
pnpm_command=${PNPM:-pnpm --ignore-workspace}
docker_bin=${JANUSLY_E2E_DOCKER_BIN:-docker}
skip_build=${JANUSLY_E2E_SKIP_BUILD:-false}
e2e_shard=${JANUSLY_E2E_SHARD:-}
only_experience=${JANUSLY_E2E_ONLY_EXPERIENCE:-false}
attempted=0
experience_spec=e2e/authoring-experience.spec.ts
experience_profiles=(review shadow off disabled)
experience_enabled=false
experience_mode=off
memory_enabled=false
zero_commit=0000000000000000000000000000000000000000
build_commit=$zero_commit
build_tree=$zero_commit
build_id=local
specs=(
  e2e/janusly-smoke.spec.ts
  e2e/guided-authoring.spec.ts
  e2e/durable-authoring.spec.ts
  e2e/text-search.spec.ts
  e2e/flows-table.spec.ts
  e2e/operator-velocity.spec.ts
  e2e/workflow-rollouts.spec.ts
  e2e/recovery-confidence-passport.spec.ts
  e2e/responsive.spec.ts
  e2e/usability-study-readiness.spec.ts
  e2e/credential-revoke.spec.ts
  e2e/agent-clients.spec.ts
  e2e/activity-workspace.spec.ts
  e2e/run-observability.spec.ts
  e2e/accessibility.spec.ts
  e2e/ai-efficiency-observability.spec.ts
  e2e/ai-studio-provider.spec.ts
  e2e/api-contract-v1.spec.ts
  e2e/approachable-ai-step.spec.ts
  e2e/approachable-authoring.spec.ts
  e2e/approachable-branch-rule.spec.ts
  e2e/approachable-human-form.spec.ts
  e2e/approachable-run-inputs.spec.ts
  e2e/approachable-tool-step.spec.ts
  e2e/auth-policy.spec.ts
  e2e/authoring-guidance.spec.ts
  e2e/bounded-waiting.spec.ts
  e2e/budget.spec.ts
  e2e/confirm-dialog-focus.spec.ts
  e2e/credential-rotation-focus.spec.ts
  e2e/css-system-contract.spec.ts
  e2e/demo-templates.spec.ts
  e2e/docs-capability.spec.ts
  e2e/external-runtime-shadow.spec.ts
  e2e/inbound-webhook-trigger.spec.ts
  e2e/loop-for-each.spec.ts
  e2e/prompt-drafting.spec.ts
  e2e/recovery-center.spec.ts
  e2e/recovery-drill-outcomes.spec.ts
  e2e/recovery-effectiveness.spec.ts
  e2e/recovery-exploration.spec.ts
  e2e/recovery-impact.spec.ts
  e2e/recovery-loop.spec.ts
  e2e/recovery-momentum.spec.ts
  e2e/replay-campaigns.spec.ts
  e2e/report-delivery.spec.ts
  e2e/run-explainability.spec.ts
  e2e/run-workspace.spec.ts
  e2e/settings-inventory.spec.ts
  e2e/solution-packs.spec.ts
  e2e/step-kind-change.spec.ts
  e2e/subworkflow-composition.spec.ts
  e2e/task-space-navigation.spec.ts
  e2e/technical-recovery-autonomy.spec.ts
  e2e/views.spec.ts
  e2e/web-control-plane-contract.spec.ts
  e2e/workflow.spec.ts
  e2e/workflow-data-contracts.spec.ts
  e2e/workflow-folders.spec.ts
  e2e/workflow-language.spec.ts
  e2e/workflow-tags.spec.ts
  e2e/workflow-trash.spec.ts
  e2e/compressed-assets.spec.ts
  e2e/publish-requests.spec.ts
  e2e/oauth-consent.spec.ts
  e2e/agent-sessions.spec.ts
)

usage() {
  cat <<'EOF'
usage: scripts/test-e2e.sh [selftest]

Runs the executable browser lane in a fresh, uniquely owned Compose project.
The harness refuses pre-existing project resources and never removes the
ordinary development project.
EOF
}

die() {
  printf 'test-e2e: %s\n' "$*" >&2
  exit 2
}

validate_port() {
  local name=$1 value=$2
  [[ "$value" =~ ^[0-9]+$ ]] || die "$name must be an integer"
  ((value >= 1024 && value <= 65535)) || die "$name must be in 1024..65535"
}

validate_configuration() {
  [[ "$project" =~ ^janusly-e2e-[a-z0-9][a-z0-9_-]*$ ]] ||
    die "JANUSLY_E2E_PROJECT must start with janusly-e2e- and use lowercase project characters"
  [[ "$project" != janusly-e2e ]] || die "refusing the historical shared E2E project"
  validate_port JANUSLY_E2E_PORT "$app_port"
  validate_port JANUSLY_E2E_POSTGRES_PORT "$postgres_port"
  [[ "$app_port" != "$postgres_port" ]] || die "application and PostgreSQL ports must differ"
  # Follow the application port so parallel lanes never share the metrics port.
  [[ -n "$internal_port" ]] || internal_port=$((app_port < 65535 ? app_port + 1 : app_port - 1))
  validate_port JANUSLY_E2E_INTERNAL_PORT "$internal_port"
  [[ "$internal_port" != "$app_port" && "$internal_port" != "$postgres_port" ]] ||
    die "internal metrics port must differ from the application and PostgreSQL ports"
  if [[ "$skip_build" != "true" && "$skip_build" != "false" ]]; then
    die "JANUSLY_E2E_SKIP_BUILD must be true or false"
  fi
  if [[ "$only_experience" != "true" && "$only_experience" != "false" ]]; then
    die "JANUSLY_E2E_ONLY_EXPERIENCE must be true or false"
  fi
  if [[ -n "$e2e_shard" ]]; then
    [[ "$only_experience" == "false" ]] || die "JANUSLY_E2E_SHARD and JANUSLY_E2E_ONLY_EXPERIENCE cannot both be set"
    [[ "$e2e_shard" =~ ^([1-9][0-9]*)/([1-9][0-9]*)$ ]] || die "JANUSLY_E2E_SHARD must be index/total (e.g. 1/3)"
    ((BASH_REMATCH[1] <= BASH_REMATCH[2])) || die "JANUSLY_E2E_SHARD index exceeds total"
  fi
}

resolve_build_identity() {
  # E2E may run against WIP, but only a clean checkout can truthfully claim
  # the current commit/tree. Ignore ambient build labels and source overrides.
  if JANUSLY_SOURCE_ROOT="$root" bash "$root/scripts/assert-clean-source.sh" >/dev/null 2>&1; then
    build_commit=$(git -C "$root" rev-parse --verify HEAD)
    build_tree=$(git -C "$root" rev-parse --verify 'HEAD^{tree}')
    build_id=$(git -C "$root" rev-parse --short HEAD)
  fi
}

# The lane must be hermetic and free: Compose auto-loads the repository
# .env, so a developer's real ANTHROPIC_API_KEY would otherwise reach the
# container, spend provider credits, and break the smoke spec that asserts
# the deterministic $0 fallback. Blank the credential for this stack only.
# The master key is a fixed throwaway for this isolated stack: without
# one the seeder's credential writes are refused, which would leave the
# documented first-run path untested.
e2e_master_key="e2e0000000000000000000000000000000000000000000000000000000000000"
e2e_signing_secret="e2e-throwaway-resume-token-secret-not-for-production"

compose() {
  COMPOSE_PROJECT_NAME="$project" \
  JANUSLY_HOST_PORT="$app_port" \
  JANUSLY_POSTGRES_HOST_PORT="$postgres_port" \
  JANUSLY_INTERNAL_HOST_PORT="$internal_port" \
  ALLOW_PRIVATE_HTTP_TARGETS=true \
  JANUSLY_CREDENTIAL_MASTER_KEY="$e2e_master_key" \
  JANUSLY_RESUME_TOKEN_SECRET="$e2e_signing_secret" \
  ANTHROPIC_API_KEY='' \
  JANUSLY_AUTHORING_EXPERIENCE_ENABLED="$experience_enabled" \
  JANUSLY_AUTHORING_EXPERIENCE_MODE="$experience_mode" \
  JANUSLY_MEMORY_ENABLED="$memory_enabled" \
  OLLAMA_BASE_URL=http://127.0.0.1:1 \
  JANUSLY_BUILD_COMMIT="$build_commit" \
  JANUSLY_BUILD_TREE="$build_tree" \
  JANUSLY_BUILD_ID="$build_id" \
    "$docker_bin" compose -p "$project" "$@"
}

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  if ((attempted)); then
    # CI uploads output/ on failure; the stack and its logs end with this trap.
    if ((status != 0)); then
      mkdir -p "$root/output/e2e"
      compose logs --no-color --timestamps >"$root/output/e2e/compose.log" 2>&1 || true
    fi
    compose down --volumes --remove-orphans >/dev/null 2>&1 || true
  fi
  exit "$status"
}

project_has_resources() {
  [[ -n $("$docker_bin" ps -aq --filter "label=com.docker.compose.project=$project") ]] ||
    [[ -n $("$docker_bin" volume ls -q --filter "label=com.docker.compose.project=$project") ]] ||
    [[ -n $("$docker_bin" network ls -q --filter "label=com.docker.compose.project=$project") ]]
}

verify_preloaded_image() {
  local preloaded_revision
  preloaded_revision=$("$docker_bin" image inspect \
    -f '{{with .Config.Labels}}{{index . "org.opencontainers.image.revision"}}{{end}}' "${IMAGE:-janusly:local}" 2>/dev/null) ||
    die "JANUSLY_E2E_SKIP_BUILD=true requires preloaded image ${IMAGE:-janusly:local}"
  # A clean checkout must test the binary built from it, not a stale tag.
  if [[ $build_commit != "$zero_commit" && $preloaded_revision != "$build_commit" ]]; then
    die "preloaded image ${IMAGE:-janusly:local} was built from ${preloaded_revision:-an unknown revision}, not $build_commit"
  fi
}

validate_configuration
resolve_build_identity
# One decision drives both the lanes below and the selftest report.
runs_main=true
if [[ "$only_experience" == "true" ]]; then
  runs_main=false
fi
runs_experience=true
if [[ -n "$e2e_shard" ]]; then
  runs_experience=false
fi
if [[ ${1:-} == selftest ]]; then
  [[ $# == 1 ]] || { usage >&2; die "unexpected arguments"; }
  jq -n --arg project "$project" --argjson appPort "$app_port" --argjson postgresPort "$postgres_port" \
    --argjson internalPort "$internal_port" \
    --arg commit "$build_commit" --arg tree "$build_tree" --arg id "$build_id" \
    --arg experienceSpec "$experience_spec" \
    --argjson profiles "$(jq -n --args '$ARGS.positional' "${experience_profiles[@]}")" \
    --argjson enabled "$experience_enabled" --arg mode "$experience_mode" --argjson memoryEnabled "$memory_enabled" \
    --arg shard "$e2e_shard" --argjson skipBuild "$skip_build" \
    --argjson runsMain "$runs_main" --argjson runsExperience "$runs_experience" \
    --args '{project:$project,ports:{application:$appPort,postgres:$postgresPort,internal:$internalPort},build:{commit:$commit,tree:$tree,id:$id},specs:$ARGS.positional,experience:{specs:[$experienceSpec],profiles:$profiles,baseline:{enabled:$enabled,mode:$mode,memoryEnabled:$memoryEnabled}},selection:{shard:$shard,skipBuild:$skipBuild,runsMain:$runsMain,runsExperience:$runsExperience}}' "${specs[@]}"
  exit 0
fi
if [[ ${1:-} == selftest-preloaded ]]; then
  [[ $# == 1 ]] || { usage >&2; die "unexpected arguments"; }
  verify_preloaded_image
  exit 0
fi
[[ $# == 0 ]] || { usage >&2; die "unexpected arguments"; }
command -v "$docker_bin" >/dev/null 2>&1 || die "docker is required"
project_has_resources && die "refusing pre-existing resources for project $project"
bash "$root/scripts/docker-context.test.sh"
if [[ $build_commit == "$zero_commit" ]]; then
  printf 'test-e2e: source is dirty or unverified; image will not claim the current commit\n' >&2
fi
trap cleanup EXIT INT TERM
attempted=1

cd "$root"
compose up -d --wait postgres
compose_run_flags=()
compose_up_flags=()
if [[ "$skip_build" == "true" ]]; then
  verify_preloaded_image
  compose_run_flags=(--pull=never)
  compose_up_flags=(--no-build --pull=never)
else
  compose build janusly
fi
compose run --rm ${compose_run_flags[@]+"${compose_run_flags[@]}"} janusly migrate
compose up -d ${compose_up_flags[@]+"${compose_up_flags[@]}"} janusly

origin="http://127.0.0.1:$app_port"
wait_ready() {
  for _ in $(seq 1 120); do
    if curl --fail --silent "$origin/healthz" >/dev/null; then
      break
    fi
    sleep 1
  done
  curl --fail --silent "$origin/healthz" >/dev/null
  curl --fail --silent -H 'x-org-id: default' -H 'x-user-id: dev-user' "$origin/ai/health" |
    jq -e '(.data // .).enabled == false' >/dev/null
}
wait_ready

# The seeder IS the documented first-run path; running it here means a
# regression in it fails CI instead of the next fresh install. Idempotent
# by design, so re-running against a warm stack is safe.
compose run --rm ${compose_run_flags[@]+"${compose_run_flags[@]}"} \
  -e JANUSLY_SEED_API="http://janusly:3001" \
  -e JANUSLY_SEED_ORG=default \
  janusly seed

cd "$root/web"
playwright=(./node_modules/.bin/playwright)
if [[ ! -x ${playwright[0]} ]]; then
  # Installation remains pnpm-owned; this fallback only preserves the
  # documented nested-worktree command when node_modules is not materialized.
  read -r -a playwright <<<"$pnpm_command exec playwright"
fi
if [[ $runs_main == true ]]; then
  shard_args=()
  if [[ -n "$e2e_shard" ]]; then
    shard_args=(--shard="$e2e_shard")
  fi
  PLAYWRIGHT_SKIP_WEB_SERVER=1 \
  JANUSLY_SMOKE=1 \
  JANUSLY_TEXT_SEARCH_E2E=1 \
  JANUSLY_E2E_PRIVATE_HTTP=1 \
  COMPOSE_PROJECT_NAME="$project" \
  JANUSLY_E2E_RUNTIME_BASE_URL="$origin" \
  E2E_API_URL="$origin" \
  E2E_UPSTREAM_HOST=host.docker.internal \
  E2E_UPSTREAM_BIND=0.0.0.0 \
    "${playwright[@]}" test "${specs[@]}" --project=chromium ${shard_args[@]+"${shard_args[@]}"}
fi

# Keep the default-off smoke lane separate from the opted-in history journeys.
# Each profile replaces only this harness's executable; PostgreSQL and all
# source registrations stay inside its uniquely owned Compose project.
if [[ $runs_experience == true ]]; then
  for profile in "${experience_profiles[@]}"; do
    compose stop janusly
    experience_enabled=true
    experience_mode=$profile
    memory_enabled=true
    if [[ $profile == disabled ]]; then
      experience_enabled=false
      experience_mode=review
    fi
    compose up -d --force-recreate ${compose_up_flags[@]+"${compose_up_flags[@]}"} janusly
    wait_ready
    PLAYWRIGHT_SKIP_WEB_SERVER=1 \
    JANUSLY_EXPERIENCE_E2E_PROFILE="$profile" \
    JANUSLY_E2E_RUNTIME_BASE_URL="$origin" \
    E2E_API_URL="$origin" \
      "${playwright[@]}" test "$experience_spec" --project=chromium --workers=1 --retries=0 \
        --output "../output/playwright/authoring-experience-$profile"
  done
fi
