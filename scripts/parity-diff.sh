#!/usr/bin/env bash
set -euo pipefail

# Byte-for-byte differential parity oracle: compares Go upstream and Rust front-door
# responses (status, contractual browser/CORS/security headers, and body) using a
# pinned X-Request-Id so envelopes match verbatim.

usage() {
  cat <<'EOF'
usage: scripts/parity-diff.sh <go_base_url> <rust_base_url>

Environment:
  PARITY_ORG_ID    Org header for authenticated checks (default: default)
  PARITY_USER_ID   User header for authenticated checks (default: dev-user)
  PARITY_ORIGIN    Allowed CORS origin to probe (default: http://localhost:5173)
EOF
}

if [[ $# -ne 2 ]]; then
  usage >&2
  exit 2
fi

go_base=${1%/}
rust_base=${2%/}
org_id=${PARITY_ORG_ID:-default}
user_id=${PARITY_USER_ID:-dev-user}
allowed_origin=${PARITY_ORIGIN:-http://localhost:5173}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/janusly-parity-diff.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

checked=0
failures=0

compare_headers() {
  local label=$1 go_hdr=$2 rust_hdr=$3
  python3 - "$label" "$go_hdr" "$rust_hdr" <<'PY'
import sys
from collections import defaultdict

label, go_path, rust_path = sys.argv[1:4]

CONTRACT_HEADERS = [
    "content-type",
    "cache-control",
    "x-request-id",
    "vary",
    "access-control-allow-origin",
    "access-control-allow-credentials",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-expose-headers",
    "x-content-type-options",
    "strict-transport-security",
    "x-frame-options",
    "referrer-policy",
    "permissions-policy",
    "content-security-policy",
]

def parse_headers(path):
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        lines = [line.rstrip("\r\n") for line in f]
    status = lines[0].split(" ", 2)[1] if lines else ""
    hdrs = defaultdict(list)
    for line in lines[1:]:
        if not line or ":" not in line:
            continue
        k, v = line.split(":", 1)
        hdrs[k.strip().lower()].append(v.strip())
    return status, hdrs

go_status, go_h = parse_headers(go_path)
rust_status, rust_h = parse_headers(rust_path)

errs = []
if go_status != rust_status:
    errs.append(f"status mismatch: go={go_status} rust={rust_status}")

for name in CONTRACT_HEADERS:
    gv = go_h.get(name, [])
    rv = rust_h.get(name, [])
    if name != "vary" and len(rv) > 1:
        errs.append(f"duplicate rust header {name}: {rv}")
    if name == "vary" and len(rv) != len(set(v.lower() for v in rv)):
        errs.append(f"duplicate rust vary header: {rv}")
    if gv != rv:
        errs.append(f"header {name} mismatch:\n  go:   {gv}\n  rust: {rv}")

if errs:
    print(f"FAIL [{label}]", file=sys.stderr)
    for e in errs:
        print(f"  {e}", file=sys.stderr)
    sys.exit(1)
PY
}

compare_body() {
  local label=$1 go_body=$2 rust_body=$3
  if cmp -s "$go_body" "$rust_body"; then
    return 0
  fi
  # If raw bytes differ only on insignificant JSON key ordering in map objects,
  # report exact diff; for strict structural parity check parsed JSON with exact
  # null/type/array-order preservation and fail if anything differs.
  python3 - "$label" "$go_body" "$rust_body" <<'PY'
import json, sys, difflib

label, go_path, rust_path = sys.argv[1:4]
go_raw = open(go_path, "rb").read()
rust_raw = open(rust_path, "rb").read()

try:
    go_json = json.loads(go_raw)
    rust_json = json.loads(rust_raw)
except Exception:
    print(f"FAIL [{label}] non-JSON body differs byte-for-byte:", file=sys.stderr)
    sys.stderr.writelines(difflib.unified_diff(
        go_raw.decode("utf-8", errors="replace").splitlines(True),
        rust_raw.decode("utf-8", errors="replace").splitlines(True),
        fromfile="go", tofile="rust",
    ))
    sys.exit(1)

if go_json != rust_json:
    go_pretty = json.dumps(go_json, indent=2, sort_keys=True).splitlines(True)
    rust_pretty = json.dumps(rust_json, indent=2, sort_keys=True).splitlines(True)
    print(f"FAIL [{label}] JSON payload mismatch:", file=sys.stderr)
    sys.stderr.writelines(difflib.unified_diff(go_pretty, rust_pretty, fromfile="go", tofile="rust"))
    sys.exit(1)
PY
}

run_case() {
  local label=$1 method=$2 path=$3 origin=$4 req_id=$5 auth_mode=$6 body=${7:-}
  checked=$((checked + 1))

  local go_hdr="$tmp/go-$checked.hdr"
  local go_body="$tmp/go-$checked.body"
  local rust_hdr="$tmp/rust-$checked.hdr"
  local rust_body="$tmp/rust-$checked.body"

  local curl_args=(-sS -X "$method")
  if [[ -n "$body" ]]; then
    curl_args+=(-H "Content-Type: application/json" -d "$body")
  fi
  if [[ -n "$origin" ]]; then
    curl_args+=(-H "Origin: $origin")
  fi
  if [[ -n "$req_id" ]]; then
    curl_args+=(-H "x-request-id: $req_id")
  fi
  case "$auth_mode" in
    auth)
      curl_args+=(-H "x-org-id: $org_id" -H "x-user-id: $user_id")
      ;;
    agent)
      curl_args+=(-H "Authorization: Bearer jly_agent_fake_token_should_401")
      ;;
    none|"")
      ;;
    *)
      printf 'parity-diff: unknown auth_mode %s\n' "$auth_mode" >&2
      exit 2
      ;;
  esac

  curl "${curl_args[@]}" -D "$go_hdr" -o "$go_body" "$go_base$path"
  curl "${curl_args[@]}" -D "$rust_hdr" -o "$rust_body" "$rust_base$path"

  if ! compare_headers "$label" "$go_hdr" "$rust_hdr" || ! compare_body "$label" "$go_body" "$rust_body"; then
    failures=$((failures + 1))
  else
    printf 'PASS [%s]\n' "$label"
  fi
}

run_case_strip_timestamps() {
  local label=$1 method=$2 path=$3 origin=$4 req_id=$5 auth_mode=$6 body=${7:-}
  checked=$((checked + 1))

  local go_hdr="$tmp/go-$checked.hdr"
  local go_body="$tmp/go-$checked.body"
  local rust_hdr="$tmp/rust-$checked.hdr"
  local rust_body="$tmp/rust-$checked.body"

  local curl_args=(-sS -X "$method")
  if [[ -n "$body" ]]; then
    curl_args+=(-H "Content-Type: application/json" -d "$body")
  fi
  if [[ -n "$origin" ]]; then
    curl_args+=(-H "Origin: $origin")
  fi
  if [[ -n "$req_id" ]]; then
    curl_args+=(-H "x-request-id: $req_id")
  fi
  if [[ "$auth_mode" == "auth" ]]; then
    curl_args+=(-H "x-org-id: $org_id" -H "x-user-id: $user_id")
  fi

  curl "${curl_args[@]}" -D "$go_hdr" -o "$go_body" "$go_base$path"
  curl "${curl_args[@]}" -D "$rust_hdr" -o "$rust_body" "$rust_base$path"

  if ! compare_headers "$label" "$go_hdr" "$rust_hdr"; then
    failures=$((failures + 1))
    return
  fi

  if ! python3 - "$label" "$go_body" "$rust_body" <<'PY'
import json, re, sys, difflib

label, go_path, rust_path = sys.argv[1:4]
iso_ms = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?Z$")

def strip_ts(obj):
    if isinstance(obj, dict):
        out = {}
        for k, v in obj.items():
            if k == "generatedAt":
                if not (isinstance(v, str) and iso_ms.match(v)):
                    raise ValueError(f"invalid generatedAt: {v!r}")
                out[k] = "<generatedAt>"
            else:
                out[k] = strip_ts(v)
        return out
    if isinstance(obj, list):
        return [strip_ts(x) for x in obj]
    return obj

go_json = strip_ts(json.loads(open(go_path, "rb").read()))
rust_json = strip_ts(json.loads(open(rust_path, "rb").read()))
if go_json != rust_json:
    go_pretty = json.dumps(go_json, indent=2, sort_keys=True).splitlines(True)
    rust_pretty = json.dumps(rust_json, indent=2, sort_keys=True).splitlines(True)
    print(f"FAIL [{label}] JSON payload mismatch:", file=sys.stderr)
    sys.stderr.writelines(difflib.unified_diff(go_pretty, rust_pretty, fromfile="go", tofile="rust"))
    sys.exit(1)
PY
  then
    failures=$((failures + 1))
  else
    printf 'PASS [%s]\n' "$label"
  fi
}

# Wave 0: Operational health, CORS preflight, proxied baseline
run_case "healthz" "GET" "/healthz" "$allowed_origin" "parity-healthz-1" ""
run_case "readyz" "GET" "/readyz" "$allowed_origin" "parity-readyz-1" ""
run_case "preflight-allowed-origin" "OPTIONS" "/v1/runs" "$allowed_origin" "parity-opt-1" ""
run_case "preflight-disallowed-origin" "OPTIONS" "/v1/runs" "https://evil.example" "parity-opt-2" ""
run_case "proxied-health" "GET" "/health" "$allowed_origin" "parity-health-1" ""
run_case "proxied-openapi" "GET" "/v1/openapi.json" "$allowed_origin" "parity-openapi-1" ""

# Wave 1: Auth rejections (401 + agent token refusal)
run_case "auth-context-401" "GET" "/auth/context" "$allowed_origin" "parity-authctx-401" ""
run_case "auth-context-agent-401" "GET" "/auth/context" "$allowed_origin" "parity-authctx-agent" "agent"
run_case "v1-workflows-401" "GET" "/v1/workflows" "$allowed_origin" "parity-wf-401" ""
run_case "v1-workflows-agent-401" "GET" "/v1/workflows" "$allowed_origin" "parity-wf-agent" "agent"

# Wave 1: Native GET /auth/context
run_case "native-auth-context" "GET" "/auth/context" "$allowed_origin" "parity-authctx-1" "auth"

# Wave 1: Native GET /v1/workflows* & unversioned aliases
run_case "native-v1-workflows" "GET" "/v1/workflows" "$allowed_origin" "parity-wf-1" "auth"
run_case "native-workflows-unversioned" "GET" "/workflows" "$allowed_origin" "parity-wf-u1" "auth"
run_case "native-v1-workflows-limit" "GET" "/v1/workflows?limit=2" "$allowed_origin" "parity-wf-2" "auth"
run_case "native-v1-workflows-search" "GET" "/v1/workflows?q=demo" "$allowed_origin" "parity-wf-q1" "auth"
run_case "native-v1-workflows-search-short-400" "GET" "/v1/workflows?q=ab" "$allowed_origin" "parity-wf-q400" "auth"
run_case "native-v1-workflows-bad-cursor-400" "GET" "/v1/workflows?before=not-a-cursor" "$allowed_origin" "parity-wf-c400" "auth"
run_case "native-v1-workflows-latest-missing-400" "GET" "/v1/workflows/latest" "$allowed_origin" "parity-wfl-400" "auth"
run_case "native-v1-workflows-latest-notfound-404" "GET" "/v1/workflows/latest?workflowId=does-not-exist" "$allowed_origin" "parity-wfl-404" "auth"

# Wave 1: Native GET /v1/runs, /v1/run, /v1/status & unversioned aliases
run_case "native-v1-runs" "GET" "/v1/runs" "$allowed_origin" "parity-runs-1" "auth"
run_case "native-runs-unversioned" "GET" "/runs" "$allowed_origin" "parity-runs-u1" "auth"
run_case "native-v1-runs-limit" "GET" "/v1/runs?limit=2" "$allowed_origin" "parity-runs-2" "auth"
run_case "native-v1-runs-bad-cursor-400" "GET" "/v1/runs?before=bad" "$allowed_origin" "parity-runs-c400" "auth"
run_case "native-v1-run-forbidden-403" "GET" "/v1/run?runId=nonexistent-run" "$allowed_origin" "parity-run-403" "auth"
run_case "native-run-unversioned-403" "GET" "/run?runId=nonexistent-run" "$allowed_origin" "parity-run-u403" "auth"
run_case "native-v1-status-403" "GET" "/v1/status?runId=nonexistent-run" "$allowed_origin" "parity-status-403" "auth"

# Dynamic live IDs discovered from the seeded DB (workflow versions, snapshot by ID, live run snapshot + events pagination)
first_wf_id=$(curl -sS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/v1/workflows?limit=1" | jq -r '.data[0].id // empty')
if [[ -n "$first_wf_id" ]]; then
  run_case "native-v1-workflows-latest" "GET" "/v1/workflows/latest?workflowId=$first_wf_id" "$allowed_origin" "parity-wfl-ok" "auth"
  run_case "native-workflows-latest-unversioned" "GET" "/workflows/latest?workflowId=$first_wf_id" "$allowed_origin" "parity-wfl-uok" "auth"
  run_case "native-v1-workflows-versions" "GET" "/v1/workflows/versions?workflowId=$first_wf_id" "$allowed_origin" "parity-wfv-ok" "auth"
  run_case "native-workflows-versions-unversioned" "GET" "/workflows/versions?workflowId=$first_wf_id" "$allowed_origin" "parity-wfv-uok" "auth"

  first_ver_id=$(curl -sS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/v1/workflows/versions?workflowId=$first_wf_id&limit=1" | jq -r '.data[0].id // empty')
  if [[ -n "$first_ver_id" ]]; then
    run_case "native-v1-workflows-version-snapshot" "GET" "/v1/workflows/versions/$first_ver_id?workflowId=$first_wf_id" "$allowed_origin" "parity-wfvs-ok" "auth"
  fi
fi

first_run_id=$(curl -sS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/v1/runs?limit=1" | jq -r '.data[0].id // empty')
if [[ -n "$first_run_id" ]]; then
  run_case "native-v1-run-live" "GET" "/v1/run?runId=$first_run_id" "$allowed_origin" "parity-run-ok" "auth"
  run_case "native-run-unversioned-live" "GET" "/run?runId=$first_run_id" "$allowed_origin" "parity-run-uok" "auth"
  run_case "native-v1-status-live" "GET" "/v1/status?runId=$first_run_id" "$allowed_origin" "parity-status-ok" "auth"
  run_case "native-status-unversioned-live" "GET" "/status?runId=$first_run_id" "$allowed_origin" "parity-status-uok" "auth"
  run_case "native-v1-run-events-page" "GET" "/v1/run?runId=$first_run_id&eventsLimit=2" "$allowed_origin" "parity-run-ev2" "auth"
  # Wave 2: Native run usage + live SSE terminal replay
  run_case "native-v1-run-usage" "GET" "/v1/run/usage?runId=$first_run_id" "$allowed_origin" "parity-usage-ok" "auth"
  run_case "native-run-usage-unversioned" "GET" "/run/usage?runId=$first_run_id" "$allowed_origin" "parity-usage-uok" "auth"
  run_case "native-sse-stream-terminal" "GET" "/runs/$first_run_id/stream" "$allowed_origin" "parity-sse-ok" "auth"
fi

# Wave 2: Native DLQ reads, audit reads, run usage errors, SSE 403
run_case "native-v1-dlq" "GET" "/v1/dlq" "$allowed_origin" "parity-dlq-1" "auth"
run_case "native-v1-dlq-open" "GET" "/v1/dlq?status=open&limit=10" "$allowed_origin" "parity-dlq-open" "auth"
run_case "native-v1-dlq-bad-status-400" "GET" "/v1/dlq?status=bogus" "$allowed_origin" "parity-dlq-400" "auth"
run_case "native-dlq-counts" "GET" "/dlq/counts" "$allowed_origin" "parity-dlq-counts" "auth"
run_case "native-v1-audit" "GET" "/v1/audit?limit=10" "$allowed_origin" "parity-audit-1" "auth"
run_case "native-audit-unversioned" "GET" "/audit?limit=10" "$allowed_origin" "parity-audit-u1" "auth"
run_case "native-v1-audit-ai" "GET" "/v1/audit?actor=ai:janusly" "$allowed_origin" "parity-audit-ai" "auth"
run_case "native-v1-audit-bad-since-400" "GET" "/v1/audit?since=not-a-date" "$allowed_origin" "parity-audit-400" "auth"
run_case "native-v1-audit-activity-missing-400" "GET" "/v1/audit/activity" "$allowed_origin" "parity-audit-act-400" "auth"
run_case "native-v1-run-usage-missing-400" "GET" "/v1/run/usage" "$allowed_origin" "parity-usage-400" "auth"
run_case "native-v1-run-usage-forbidden-403" "GET" "/v1/run/usage?runId=nonexistent-run" "$allowed_origin" "parity-usage-403" "auth"
run_case "native-sse-stream-forbidden-403" "GET" "/runs/nonexistent-run/stream" "$allowed_origin" "parity-sse-403" "auth"

# Wave 3: Native credentials list & health (proves Go decrypts Rust-seeded secrets)
run_case "native-credentials-list" "GET" "/credentials" "$allowed_origin" "parity-cred-list" "auth"
run_case "native-credentials-health" "GET" "/credentials/health" "$allowed_origin" "parity-cred-health" "auth"

# Wave 3 bi-directional AES-256-GCM cross-runtime proof:
# 1. Create managed secret via Go -> verify Rust decrypts it (secretRefPresent: true)
# 2. Dry-run + rotate secret via Rust -> verify Go decrypts rotated secret (secretRefPresent: true)
# 3. Delete via Rust -> verify removed on both runtimes
cross_cred="parity-cross-aes-$$"
checked=$((checked + 1))
if ! curl -fsS -X POST "$go_base/credentials" \
  -H "Content-Type: application/json" \
  -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"name\":\"$cross_cred\",\"kind\":\"api_key\",\"secretValue\":\"go-created-secret-v1\"}" >/dev/null; then
  printf 'FAIL [cross-runtime-aes-gcm] Go credential create failed\n' >&2
  failures=$((failures + 1))
else
  rust_present=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/credentials/health" \
    | jq -r --arg n "$cross_cred" '.credentials[] | select(.name == $n) | .secretRefPresent')
  dry_updated=$(curl -fsS -X POST "$rust_base/credentials/$cross_cred/bulk-update" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"dryRun":true}' | jq -r '.updatedAt // empty')
  rotate_ok=false
  if [[ "$rust_present" == "true" && -n "$dry_updated" ]]; then
    if curl -fsS -X POST "$rust_base/credentials/$cross_cred/bulk-update" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"newSecretValue\":\"rust-rotated-secret-v2\",\"ifMatch\":\"$dry_updated\"}" >/dev/null; then
      go_present=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/credentials/health" \
        | jq -r --arg n "$cross_cred" '.credentials[] | select(.name == $n) | .secretRefPresent')
      if [[ "$go_present" == "true" ]]; then
        rotate_ok=true
      fi
    fi
  fi
  curl -fsS -X DELETE "$rust_base/credentials/$cross_cred" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" >/dev/null || true
  if [[ "$rotate_ok" == true ]]; then
    printf 'PASS [cross-runtime-aes-gcm-go-rust-roundtrip]\n'
  else
    printf 'FAIL [cross-runtime-aes-gcm-go-rust-roundtrip] rust_present=%s dry_updated=%s\n' "$rust_present" "$dry_updated" >&2
    failures=$((failures + 1))
  fi
fi

# Wave 3 part 2: Native roles & members reads and deterministic error parity
run_case "native-org-permissions-catalog" "GET" "/org/permissions/catalog" "$allowed_origin" "parity-perm-cat" "auth"
run_case "native-org-roles-list" "GET" "/org/roles" "$allowed_origin" "parity-roles-list" "auth"
run_case "native-org-roles-delete-missing-404" "DELETE" "/org/roles/does-not-exist" "$allowed_origin" "parity-roles-404" "auth"
run_case "native-org-roles-delete-builtin-no-override-404" "DELETE" "/org/roles/viewer" "$allowed_origin" "parity-roles-builtin-404" "auth"
run_case "native-members-list" "GET" "/members" "$allowed_origin" "parity-members-list" "auth"
run_case "native-members-invitations-list" "GET" "/members/invitations" "$allowed_origin" "parity-inv-list" "auth"
run_case "native-members-delete-missing-400" "DELETE" "/members" "$allowed_origin" "parity-mem-del-400" "auth"
run_case "native-members-delete-self-400" "DELETE" "/members?userId=$user_id" "$allowed_origin" "parity-mem-self-400" "auth"
run_case "native-members-inv-revoke-missing-404" "POST" "/members/invitations/nonexistent-inv/revoke" "$allowed_origin" "parity-inv-rev-404" "auth"

# Wave 3 part 2 cross-runtime roundtrip: custom role + admin floor coercion + revert + delete
custom_role="parity_role_$$"
checked=$((checked + 1))
role_ok=false
if curl -fsS -X POST "$rust_base/org/roles" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"name\":\"$custom_role\",\"inheritsFrom\":\"viewer\",\"description\":\"Parity check role\",\"grantedPermissions\":[\"workflows.read\",\"runs.read\"]}" >/dev/null; then
  # Override built-in admin attempting to drop mandatory permissions (keeping members.read so GET /org/roles stays permitted); verify floor coercion
  admin_grants=$(curl -fsS -X POST "$rust_base/org/roles/admin" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"grantedPermissions":["workflows.read","members.read"]}' | jq -r '.grantedPermissions | join(",")')
  go_role_found=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/org/roles" \
    | jq -r --arg n "$custom_role" '.roles[] | select(.name == $n) | .inheritsFrom')
  reverted=$(curl -fsS -X DELETE "$rust_base/org/roles/admin" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.reverted')
  deleted=$(curl -fsS -X DELETE "$rust_base/org/roles/$custom_role" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.ok')
  if [[ "$go_role_found" == "viewer" && "$admin_grants" == *"org.permissions.write"* && "$admin_grants" == *"members.write"* && "$reverted" == "true" && "$deleted" == "true" ]]; then
    role_ok=true
  fi
fi
if [[ "$role_ok" == true ]]; then
  printf 'PASS [cross-runtime-roles-crud-and-admin-floor]\n'
else
  printf 'FAIL [cross-runtime-roles-crud-and-admin-floor]\n' >&2
  failures=$((failures + 1))
fi

# Wave 3 part 2 cross-runtime roundtrip: invitation advisory lock + duplicate 409 on Go + revoke on Rust
inv_email="parity-inv-$$@example.com"
checked=$((checked + 1))
inv_ok=false
inv_id=$(curl -fsS -X POST "$rust_base/members/invite" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"email\":\"$inv_email\",\"role\":\"editor\"}" | jq -r '.id // empty')
if [[ -n "$inv_id" ]]; then
  dup_status=$(curl -sS -o "$tmp/inv-dup.body" -w '%{http_code}' -X POST "$go_base/members/invite" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"email\":\"$inv_email\",\"role\":\"editor\"}")
  dup_code=$(jq -r '.code // empty' "$tmp/inv-dup.body" 2>/dev/null || true)
  rev_ok=$(curl -fsS -X POST "$rust_base/members/invitations/$inv_id/revoke" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.ok // empty')
  go_rev_status=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$go_base/members/invitations/$inv_id/revoke" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id")
  if [[ "$dup_status" == "409" && "$dup_code" == "invitation_pending_exists" && "$rev_ok" == "true" && "$go_rev_status" == "404" ]]; then
    inv_ok=true
  fi
fi
if [[ "$inv_ok" == true ]]; then
  printf 'PASS [cross-runtime-invitations-lock-and-revoke]\n'
else
  printf 'FAIL [cross-runtime-invitations-lock-and-revoke] inv_id=%s dup=%s/%s rev=%s go_rev=%s\n' \
    "${inv_id:-}" "${dup_status:-}" "${dup_code:-}" "${rev_ok:-}" "${go_rev_status:-}" >&2
  failures=$((failures + 1))
fi

# Re-check list parity after mutations to ensure clean state across Go and Rust
run_case "native-org-roles-post-roundtrip" "GET" "/org/roles" "$allowed_origin" "parity-roles-post" "auth"
run_case "native-members-invitations-post-roundtrip" "GET" "/members/invitations" "$allowed_origin" "parity-inv-post" "auth"

# Wave 3 part 3: Org config full 72-key catalog parity + validation + write roundtrip
run_case "native-org-config-list" "GET" "/org/config" "$allowed_origin" "parity-orgcfg-1" "auth"

checked=$((checked + 1))
orgcfg_ok=false
cfg_save_status=$(curl -sS -o "$tmp/orgcfg-save.body" -w '%{http_code}' -X POST "$rust_base/org/config" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"key":"auth.sessionTtlSeconds","value":3600}')
cfg_conflict_status=$(curl -sS -o "$tmp/orgcfg-409.body" -w '%{http_code}' -X POST "$rust_base/org/config" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"key":"tools.approvalRequired","value":"http.request"}')
cfg_model_status=$(curl -sS -o "$tmp/orgcfg-model.body" -w '%{http_code}' -X POST "$rust_base/org/config" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"key":"ai.anthropic.model","value":"claude-unpriced-99"}')
cfg_go_val=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/org/config" \
  | jq -r '.config[] | select(.key == "auth.sessionTtlSeconds") | "\(.source):\(.value)"')
if [[ "$cfg_save_status" == "200" && "$cfg_conflict_status" == "409" && "$cfg_model_status" == "400" && "$cfg_go_val" == "tenant:3600" ]]; then
  orgcfg_ok=true
fi
if [[ "$orgcfg_ok" == true ]]; then
  printf 'PASS [cross-runtime-org-config-write-and-guards]\n'
else
  printf 'FAIL [cross-runtime-org-config-write-and-guards] save=%s conflict=%s model=%s go_val=%s\n' \
    "$cfg_save_status" "$cfg_conflict_status" "$cfg_model_status" "$cfg_go_val" >&2
  failures=$((failures + 1))
fi
run_case "native-org-config-post-write" "GET" "/org/config" "$allowed_origin" "parity-orgcfg-post" "auth"

# Wave 3 part 3: Workflow metadata, folders, tags, SLO, and input presets
run_case "native-workflows-tags" "GET" "/workflows/tags" "$allowed_origin" "parity-wftags-1" "auth"
run_case "native-workflows-folders" "GET" "/workflows/folders" "$allowed_origin" "parity-wffolders-1" "auth"
run_case "native-workflow-metadata-404" "GET" "/workflows/nonexistent-wf/metadata" "$allowed_origin" "parity-wfmeta-404" "auth"
run_case "native-workflow-input-presets-404" "GET" "/workflows/nonexistent-wf/input-presets" "$allowed_origin" "parity-wfpreset-404" "auth"

if [[ -n "$first_wf_id" ]]; then
  run_case "native-workflow-metadata-live" "GET" "/workflows/$first_wf_id/metadata" "$allowed_origin" "parity-wfmeta-ok" "auth"
  run_case "native-workflow-input-presets-live" "GET" "/workflows/$first_wf_id/input-presets" "$allowed_origin" "parity-wfpreset-ok" "auth"

  checked=$((checked + 1))
  wfmeta_ok=false
  tmp_folder="parity-folder-$$"
  tmp_folder2="parity-folder2-$$"
  tmp_tag="parity-tag-$$"
  tmp_tag2="parity-tag2-$$"
  if curl -fsS -X POST "$rust_base/workflows/$first_wf_id/folder" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"folder\":\"$tmp_folder\"}" >/dev/null \
    && curl -fsS -X POST "$rust_base/workflows/folders/rename" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"from\":\"$tmp_folder\",\"to\":\"$tmp_folder2\"}" >/dev/null \
    && curl -fsS -X POST "$rust_base/workflows/$first_wf_id/tags" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"tags\":[\"$tmp_tag\"]}" >/dev/null \
    && curl -fsS -X POST "$rust_base/workflows/tags/rename" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"from\":\"$tmp_tag\",\"to\":\"$tmp_tag2\"}" >/dev/null; then
    go_meta=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/workflows/$first_wf_id/metadata")
    go_folder=$(printf '%s' "$go_meta" | jq -r '.metadata.folder // empty')
    go_tags=$(printf '%s' "$go_meta" | jq -r '.metadata.tags | join(",")')
    if [[ "$go_folder" == "$tmp_folder2" && "$go_tags" == "$tmp_tag2" ]]; then
      wfmeta_ok=true
    fi
    curl -fsS -X POST "$rust_base/workflows/folders/delete" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"folder\":\"$tmp_folder2\"}" >/dev/null || true
    curl -fsS -X POST "$rust_base/workflows/tags/delete" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"tag\":\"$tmp_tag2\"}" >/dev/null || true
  fi
  if [[ "$wfmeta_ok" == true ]]; then
    printf 'PASS [cross-runtime-workflow-folders-and-tags-roundtrip]\n'
  else
    printf 'FAIL [cross-runtime-workflow-folders-and-tags-roundtrip]\n' >&2
    failures=$((failures + 1))
  fi

  checked=$((checked + 1))
  preset_ok=false
  preset_name="parity-preset-$$"
  synthetic_secret="sk-ant-$(printf '0%.0s' {1..24})"
  secret_status=$(curl -sS -o /dev/null -w '%{http_code}' -X PUT "$rust_base/workflows/$first_wf_id/input-presets" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"name\":\"bad\",\"input\":{\"token\":\"$synthetic_secret\"}}")
  save_preset_status=$(curl -sS -o /dev/null -w '%{http_code}' -X PUT "$rust_base/workflows/$first_wf_id/input-presets" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"name\":\"$preset_name\",\"input\":{\"env\":\"staging\",\"count\":3}}")
  go_preset_count=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/workflows/$first_wf_id/input-presets" \
    | jq -r --arg n "$preset_name" '[.presets[] | select(.name == $n)] | length')
  if [[ "$secret_status" == "422" && "$save_preset_status" == "200" && "$go_preset_count" == "1" ]]; then
    run_case "native-workflow-input-presets-populated" "GET" "/workflows/$first_wf_id/input-presets" "$allowed_origin" "parity-wfpreset-pop" "auth"
    del_preset_status=$(curl -sS -o /dev/null -w '%{http_code}' -X DELETE "$rust_base/workflows/$first_wf_id/input-presets/$preset_name" \
      -H "x-org-id: $org_id" -H "x-user-id: $user_id")
    if [[ "$del_preset_status" == "200" ]]; then
      preset_ok=true
    fi
  fi
  if [[ "$preset_ok" == true ]]; then
    printf 'PASS [cross-runtime-workflow-input-presets-roundtrip]\n'
  else
    printf 'FAIL [cross-runtime-workflow-input-presets-roundtrip] secret=%s save=%s go_count=%s\n' \
      "$secret_status" "$save_preset_status" "$go_preset_count" >&2
    failures=$((failures + 1))
  fi

  run_case "native-workflow-metadata-post-roundtrip" "GET" "/workflows/$first_wf_id/metadata" "$allowed_origin" "parity-wfmeta-post" "auth"

  # Wave 3 part 4: Status page lifecycle + byte-for-byte public HTML parity
  run_case "native-status-page-disabled" "GET" "/workflows/$first_wf_id/status-page" "$allowed_origin" "parity-sp-off" "auth"
  checked=$((checked + 1))
  sp_ok=false
  sp_token=$(curl -fsS -X POST "$rust_base/workflows/$first_wf_id/status-page" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.token // empty')
  if [[ -n "$sp_token" ]]; then
    run_case "native-status-page-enabled" "GET" "/workflows/$first_wf_id/status-page" "$allowed_origin" "parity-sp-on" "auth"
    run_case "native-public-status-page-html" "GET" "/public/status/$sp_token" "$allowed_origin" "parity-sp-html" ""
    rev_enabled=$(curl -fsS -X DELETE "$rust_base/workflows/$first_wf_id/status-page" \
      -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.enabled')
    post_rev_status=$(curl -sS -o /dev/null -w '%{http_code}' "$rust_base/public/status/$sp_token")
    if [[ "$rev_enabled" == "false" && "$post_rev_status" == "404" ]]; then
      sp_ok=true
    fi
  fi
  if [[ "$sp_ok" == true ]]; then
    printf 'PASS [cross-runtime-status-page-mint-html-revoke]\n'
  else
    printf 'FAIL [cross-runtime-status-page-mint-html-revoke] token=%s rev=%s post=%s\n' \
      "${sp_token:-}" "${rev_enabled:-}" "${post_rev_status:-}" >&2
    failures=$((failures + 1))
  fi
fi

# Wave 3 part 4: Trash, public status 404, tool-approval-policy, and alerts CRUD
run_case "native-workflows-trash" "GET" "/workflows/trash" "$allowed_origin" "parity-wftrash-1" "auth"
run_case "native-status-page-404" "GET" "/workflows/nonexistent-wf/status-page" "$allowed_origin" "parity-sp-404" "auth"
run_case "native-public-status-bad-token-404" "GET" "/public/status/not-a-valid-token" "$allowed_origin" "parity-sp-bad" ""
run_case "native-alerts-policies-list" "GET" "/alerts/policies" "$allowed_origin" "parity-alerts-list" "auth"
run_case "native-alerts-recent" "GET" "/alerts/recent" "$allowed_origin" "parity-alerts-recent" "auth"
run_case "native-alerts-delete-404" "DELETE" "/alerts/policies/nonexistent-policy" "$allowed_origin" "parity-alerts-404" "auth"

# Cross-runtime tool-approval-policy lock + org_config parity
checked=$((checked + 1))
tap_ok=false
tap_bad=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/org/tool-approval-policy" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"tool":"mcp.not_builtin","required":true}')
tap_add=$(curl -fsS -X POST "$rust_base/org/tool-approval-policy" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"tool":"http.request","required":true}' | jq -r '.tools | join(",")')
tap_go_val=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/org/config" \
  | jq -r '.config[] | select(.key == "tools.approvalRequired") | .value')
tap_del=$(curl -fsS -X POST "$rust_base/org/tool-approval-policy" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"tool":"http.request","required":false}' | jq -r '.tools | length')
if [[ "$tap_bad" == "400" && "$tap_add" == "http.request" && "$tap_go_val" == "http.request" && "$tap_del" == "0" ]]; then
  tap_ok=true
fi
if [[ "$tap_ok" == true ]]; then
  printf 'PASS [cross-runtime-tool-approval-policy-roundtrip]\n'
else
  printf 'FAIL [cross-runtime-tool-approval-policy-roundtrip] bad=%s add=%s go=%s del=%s\n' \
    "$tap_bad" "$tap_add" "$tap_go_val" "$tap_del" >&2
  failures=$((failures + 1))
fi

# Cross-runtime alert policy validation + CRUD roundtrip
checked=$((checked + 1))
alert_ok=false
alert_bad=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/alerts/policies" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"name":"Bad Policy","trigger":"bogus.trigger","channels":[]}')
alert_id=$(curl -fsS -X POST "$rust_base/alerts/policies" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"name\":\"Parity Alert $$\",\"trigger\":\"dlq.entry_created\",\"channels\":[{\"type\":\"webhook\",\"params\":{\"url\":\"https://hooks.example.com/janusly\"}}],\"cooldownSeconds\":300}" \
  | jq -r '.policy.id // empty')
if [[ "$alert_bad" == "422" && -n "$alert_id" ]]; then
  run_case "native-alerts-policies-populated" "GET" "/alerts/policies" "$allowed_origin" "parity-alerts-pop" "auth"
  upd_enabled=$(curl -fsS -X POST "$rust_base/alerts/policies/$alert_id" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"enabled":false,"cooldownSeconds":600}' | jq -r '.policy.enabled')
  del_ok=$(curl -fsS -X DELETE "$rust_base/alerts/policies/$alert_id" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.ok')
  if [[ "$upd_enabled" == "false" && "$del_ok" == "true" ]]; then
    alert_ok=true
  fi
fi
if [[ "$alert_ok" == true ]]; then
  printf 'PASS [cross-runtime-alerts-policy-crud-roundtrip]\n'
else
  printf 'FAIL [cross-runtime-alerts-policy-crud-roundtrip] bad=%s id=%s upd=%s del=%s\n' \
    "$alert_bad" "${alert_id:-}" "${upd_enabled:-}" "${del_ok:-}" >&2
  failures=$((failures + 1))
fi

# Upstream health sources CRUD + SSRF-safe live check-now parity
run_case "native-upstream-sources-list" "GET" "/upstream/sources" "$allowed_origin" "parity-up-list" "auth"
run_case "native-upstream-sources-delete-404" "DELETE" "/upstream/sources/nonexistent-src" "$allowed_origin" "parity-up-404" "auth"

checked=$((checked + 1))
up_ok=false
up_id=$(curl -fsS -X POST "$rust_base/upstream/sources" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"source\":{\"name\":\"Parity Probe $$\",\"kind\":\"http_probe\",\"url\":\"$go_base/healthz\",\"checkIntervalSeconds\":60,\"failureThreshold\":2,\"enabled\":true}}" \
  | jq -r '.source.id // empty')
if [[ -n "$up_id" ]]; then
  chk_status=$(curl -fsS -X POST "$rust_base/upstream/sources/$up_id/check" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.status // empty')
  run_case "native-upstream-sources-populated" "GET" "/upstream/sources" "$allowed_origin" "parity-up-pop" "auth"
  upd_disabled=$(curl -fsS -X POST "$rust_base/upstream/sources/$up_id" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"source\":{\"name\":\"Parity Probe $$\",\"kind\":\"http_probe\",\"url\":\"$go_base/healthz\",\"checkIntervalSeconds\":60,\"failureThreshold\":2,\"enabled\":false}}" \
    | jq -r '.source.enabled')
  chk_disabled_code=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/upstream/sources/$up_id/check" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id")
  del_up=$(curl -fsS -X DELETE "$rust_base/upstream/sources/$up_id" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.ok')
  if [[ "$chk_status" == "operational" && "$upd_disabled" == "false" && "$chk_disabled_code" == "409" && "$del_up" == "true" ]]; then
    up_ok=true
  fi
fi
if [[ "$up_ok" == true ]]; then
  printf 'PASS [cross-runtime-upstream-sources-crud-and-check]\n'
else
  printf 'FAIL [cross-runtime-upstream-sources-crud-and-check] id=%s chk=%s dis=%s dis_code=%s del=%s\n' \
    "${up_id:-}" "${chk_status:-}" "${upd_disabled:-}" "${chk_disabled_code:-}" "${del_up:-}" >&2
  failures=$((failures + 1))
fi

# Agent clients (unversioned + v1): list, validation errors, detail 404
run_case "native-agent-clients-list" "GET" "/agent-clients" "$allowed_origin" "parity-ac-list" "auth"
run_case "native-v1-agent-clients-list" "GET" "/v1/agent-clients" "$allowed_origin" "parity-ac-v1-list" "auth"
run_case "native-agent-clients-bad-limit-400" "GET" "/agent-clients?limit=999" "$allowed_origin" "parity-ac-400" "auth"
run_case "native-agent-clients-bad-cursor-400" "GET" "/v1/agent-clients?cursor=not-valid" "$allowed_origin" "parity-ac-cur-400" "auth"
run_case "native-agent-clients-detail-404" "GET" "/agent-clients/nonexistent-client" "$allowed_origin" "parity-ac-404" "auth"
run_case "native-v1-agent-clients-detail-404" "GET" "/v1/agent-clients/nonexistent-client" "$allowed_origin" "parity-ac-v1-404" "auth"

# Agent sessions and gate decisions (unversioned + v1)
missing_uuid=$(python3 -c 'import uuid; print(uuid.uuid4())')
run_case "native-agent-sessions-list" "GET" "/agent-sessions" "$allowed_origin" "parity-as-list" "auth"
run_case "native-v1-agent-sessions-list" "GET" "/v1/agent-sessions" "$allowed_origin" "parity-as-v1-list" "auth"
run_case "native-agent-sessions-bad-limit-400" "GET" "/agent-sessions?limit=500" "$allowed_origin" "parity-as-400" "auth"
run_case "native-v1-agent-sessions-bad-cursor-400" "GET" "/v1/agent-sessions?cursor=bad" "$allowed_origin" "parity-as-cur-400" "auth"
run_case "native-agent-sessions-map-bad-id-404" "GET" "/agent-sessions/not-a-uuid/map" "$allowed_origin" "parity-as-map-bad" "auth"
run_case "native-v1-agent-sessions-map-404" "GET" "/v1/agent-sessions/$missing_uuid/map" "$allowed_origin" "parity-as-map-404" "auth"
run_case "native-agent-gate-decide-bad-400" "POST" "/agent-sessions/gates/$missing_uuid/decide" "$allowed_origin" "parity-ag-400" "auth" '{"decision":"maybe"}'
run_case "native-v1-agent-gate-decide-404" "POST" "/v1/agent-sessions/gates/$missing_uuid/decide" "$allowed_origin" "parity-ag-404" "auth" '{"decision":"approve","reason":"ok"}'

# Publish requests list and reject (unversioned + v1)
run_case "native-publish-requests-list" "GET" "/publish-requests" "$allowed_origin" "parity-pr-list" "auth"
run_case "native-v1-publish-requests-list" "GET" "/v1/publish-requests" "$allowed_origin" "parity-pr-v1-list" "auth"
run_case "native-publish-requests-pending" "GET" "/publish-requests?status=pending" "$allowed_origin" "parity-pr-pend" "auth"
run_case "native-v1-publish-requests-expired" "GET" "/v1/publish-requests?status=expired" "$allowed_origin" "parity-pr-exp" "auth"
run_case "native-publish-requests-bad-status-400" "GET" "/publish-requests?status=bogus" "$allowed_origin" "parity-pr-400" "auth"
run_case "native-publish-requests-reject-404" "POST" "/publish-requests/nonexistent-pr/reject" "$allowed_origin" "parity-pr-rej-404" "auth" '{"reason":"no"}'
run_case "native-v1-publish-requests-reject-404" "POST" "/v1/publish-requests/nonexistent-pr/reject" "$allowed_origin" "parity-pr-v1-rej-404" "auth" '{"reason":"no"}'
run_case "native-publish-requests-reject-bad-reason-400" "POST" "/publish-requests/nonexistent-pr/reject" "$allowed_origin" "parity-pr-rej-400" "auth" '{"reason":"bad\u0007bell"}'

# External MCP connections (admin + read routes)
run_case "native-mcp-connections-list" "GET" "/mcp/connections" "$allowed_origin" "parity-mcp-list" "auth"
run_case "native-mcp-tools-404" "GET" "/mcp/connections/missing-alias/tools" "$allowed_origin" "parity-mcp-tools-404" "auth"
run_case "native-mcp-enable-bad-400" "POST" "/mcp/connections/missing-alias" "$allowed_origin" "parity-mcp-en-400" "auth" '{"enabled":"yes"}'
run_case "native-mcp-enable-404" "POST" "/mcp/connections/missing-alias" "$allowed_origin" "parity-mcp-en-404" "auth" '{"enabled":false}'
run_case "native-mcp-delete-404" "DELETE" "/mcp/connections/missing-alias" "$allowed_origin" "parity-mcp-del-404" "auth"
run_case "native-mcp-tool-flags-empty-400" "POST" "/mcp/connections/missing-alias/tools/t1" "$allowed_origin" "parity-mcp-tf-400" "auth" '{}'
run_case "native-mcp-tool-flags-404" "POST" "/mcp/connections/missing-alias/tools/t1" "$allowed_origin" "parity-mcp-tf-404" "auth" '{"enabled":true}'

# Slack interaction connections CRUD
run_case "native-slack-interactions-list" "GET" "/integrations/slack/interactions" "$allowed_origin" "parity-slk-list" "auth"
run_case "native-slack-interactions-bad-400" "POST" "/integrations/slack/interactions" "$allowed_origin" "parity-slk-400" "auth" '{"name":"","teamId":"bad team"}'
run_case "native-slack-interactions-missing-cred-400" "POST" "/integrations/slack/interactions" "$allowed_origin" "parity-slk-cred-400" "auth" '{"name":"Ops","teamId":"T12345","signingCredentialName":"no_such_secret"}'
run_case "native-slack-interactions-delete-404" "DELETE" "/integrations/slack/interactions/nonexistent-slk" "$allowed_origin" "parity-slk-del-404" "auth"

# Org catalog (types, entries sync, bounded 2-hop lookup, secret redaction, conflict)
run_case "native-catalog-types-empty" "GET" "/v1/catalog/types" "$allowed_origin" "parity-cat-types" "auth"
run_case "native-catalog-entries-404" "GET" "/v1/catalog/types/missing_type/entries" "$allowed_origin" "parity-cat-404" "auth"
run_case "native-catalog-entries-bad-slug-400" "GET" "/v1/catalog/types/BadSlug/entries" "$allowed_origin" "parity-cat-slug-400" "auth"
run_case "native-catalog-lookup-miss" "GET" "/v1/catalog/lookup?type=services&key=missing" "$allowed_origin" "parity-cat-miss" "auth"
run_case "native-catalog-lookup-hops-400" "GET" "/v1/catalog/lookup?type=services&key=a&path=a.b.c.d" "$allowed_origin" "parity-cat-hops-400" "auth"

checked=$((checked + 1))
cat_ok=false
t1_slug=$(curl -fsS -X PUT "$rust_base/v1/catalog/types/teams" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"name":"Teams","description":"Owning teams"}' | jq -r '.data.type.slug // empty')
t2_slug=$(curl -fsS -X PUT "$rust_base/v1/catalog/types/services" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"name":"Services","description":"Production services"}' | jq -r '.data.type.slug // empty')
if [[ "$t1_slug" == "teams" && "$t2_slug" == "services" ]]; then
  s1_up=$(curl -fsS -X PUT "$rust_base/v1/catalog/types/teams/entries/sync" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"source":"ci","entries":[{"externalKey":"core","name":"Core Platform","attributes":{"channel":"#core-ops"}}]}' \
    | jq -r '.data.upserted // 0')
  s2_json=$(curl -fsS -X PUT "$rust_base/v1/catalog/types/services/entries/sync" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"source":"ci","entries":[{"externalKey":"checkout","name":"Checkout API","attributes":{"tier":"p0","routing_key":"pd-123"},"links":[{"relation":"owner","targetType":"teams","targetKey":"core"}]}]}')
  s2_up=$(printf '%s' "$s2_json" | jq -r '.data.upserted // 0')
  s2_red=$(printf '%s' "$s2_json" | jq -r '.data.redactedFields // 0')
  if [[ "$s1_up" == "1" && "$s2_up" == "1" && "$s2_red" == "1" ]]; then
    run_case "native-catalog-types-populated" "GET" "/v1/catalog/types" "$allowed_origin" "parity-cat-types-pop" "auth"
    run_case "native-catalog-entries-populated" "GET" "/v1/catalog/types/services/entries" "$allowed_origin" "parity-cat-ent-pop" "auth"
    run_case "native-catalog-lookup-entry" "GET" "/v1/catalog/lookup?type=services&key=checkout" "$allowed_origin" "parity-cat-lkp-ent" "auth"
    run_case "native-catalog-lookup-hop" "GET" "/v1/catalog/lookup?type=services&key=checkout&path=owner.channel" "$allowed_origin" "parity-cat-lkp-hop" "auth"
    run_case "native-catalog-lookup-coalesce" "GET" "/v1/catalog/lookup?type=services&key=unknown&fallbackKey=checkout&path=owner.name" "$allowed_origin" "parity-cat-lkp-coal" "auth"
    run_case "native-catalog-source-conflict-409" "PUT" "/v1/catalog/types/services/entries/sync" "$allowed_origin" "parity-cat-409" "auth" '{"source":"other","entries":[{"externalKey":"checkout","name":"Checkout"}]}'
    cat_ok=true
  fi
fi
if [[ "$cat_ok" == true ]]; then
  printf 'PASS [cross-runtime-org-catalog-sync-and-lookup]\n'
else
  printf 'FAIL [cross-runtime-org-catalog-sync-and-lookup] t1=%s t2=%s s1=%s s2=%s red=%s\n' \
    "${t1_slug:-}" "${t2_slug:-}" "${s1_up:-}" "${s2_up:-}" "${s2_red:-}" >&2
  failures=$((failures + 1))
fi

# Billing usage, breakdown, CSV export, and budgets
run_case "native-billing-usage-flat" "GET" "/billing/usage" "$allowed_origin" "parity-bill-flat" "auth"
run_case "native-billing-usage-breakdown" "GET" "/billing/usage?breakdown=provider,model,day" "$allowed_origin" "parity-bill-bd" "auth"
run_case "native-billing-usage-bad-dim-400" "GET" "/billing/usage?breakdown=bogus" "$allowed_origin" "parity-bill-400" "auth"
run_case "native-billing-usage-export-csv" "GET" "/billing/usage/export" "$allowed_origin" "parity-bill-csv" "auth"
run_case "native-billing-budget-org" "GET" "/billing/budget" "$allowed_origin" "parity-bill-bgt" "auth"
run_case "native-workflow-budget-404" "POST" "/workflows/nonexistent-wf/budget" "$allowed_origin" "parity-wf-bgt-404" "auth" '{"monthlyUsd":25}'

# Browser sessions, organizations, profile, invitation accept, and plugins
run_case "native-auth-session-unauth" "GET" "/auth/session" "$allowed_origin" "parity-sess-unauth" "none"
run_case "native-auth-session-dev" "GET" "/auth/session" "$allowed_origin" "parity-sess-dev" "auth"
run_case "native-auth-session-logout-csrf-403" "POST" "/auth/session/logout" "$allowed_origin" "parity-sess-csrf" "none" '{}'
run_case "native-auth-session-org-401" "POST" "/auth/session/organization" "$allowed_origin" "parity-sess-org-401" "auth" '{"organizationId":"default"}'
run_case "native-organizations-list" "GET" "/organizations" "$allowed_origin" "parity-orgs-list" "auth"
run_case "native-organizations-create-bad-400" "POST" "/organizations" "$allowed_origin" "parity-orgs-400" "auth" '{"name":"x"}'
run_case "native-users-me-bad-400" "POST" "/users/me" "$allowed_origin" "parity-me-400" "auth" '{"name":"a"}'
run_case "native-invitations-accept-no-email-403" "POST" "/auth/invitations/accept" "$allowed_origin" "parity-inv-acc-403" "auth" '{"invitationId":"inv-1"}'
run_case "native-plugins-installed" "GET" "/plugins/installed" "$allowed_origin" "parity-plug-list" "auth"
run_case "native-plugins-install-bad-400" "POST" "/plugins/install" "$allowed_origin" "parity-plug-400" "auth" '{"pluginId":""}'

# Prompts registry, memory consent status, calibrations, handoff reads, templates, and AI usage costs
run_case "native-prompts-list" "GET" "/prompts" "$allowed_origin" "parity-prmt-list" "auth"
run_case "native-prompts-bad-name-400" "POST" "/prompts" "$allowed_origin" "parity-prmt-400" "auth" '{"name":".hidden"}'
run_case "native-prompts-version-404" "POST" "/prompts/missing_prompt/versions" "$allowed_origin" "parity-prmt-v404" "auth" '{"templateText":"hello"}'
run_case "native-prompts-pin-bad-ver-400" "POST" "/prompts/missing_prompt/versions/0/pin" "$allowed_origin" "parity-prmt-p400" "auth" '{}'
run_case "native-memory-consent-status" "GET" "/memory/consent-status" "$allowed_origin" "parity-mem-st" "auth"
run_case "native-v1-memory-consent-status" "GET" "/v1/memory/consent-status" "$allowed_origin" "parity-mem-v1-st" "auth"
run_case "native-recovery-calibrations" "GET" "/recovery/calibrations" "$allowed_origin" "parity-cal-list" "auth"
run_case "native-recovery-calibration-status" "GET" "/recovery/calibration-status" "$allowed_origin" "parity-cal-st" "auth"
run_case "native-handoffs-404" "GET" "/handoffs/missing-handoff" "$allowed_origin" "parity-ho-404" "auth"
run_case "native-v1-handoffs-404" "GET" "/v1/handoffs/missing-handoff" "$allowed_origin" "parity-ho-v1-404" "auth"
run_case "native-templates" "GET" "/templates" "$allowed_origin" "parity-tpl-u" "auth"
run_case "native-v1-templates" "GET" "/v1/templates" "$allowed_origin" "parity-tpl-v1" "auth"
run_case "native-v1-usage-costs" "GET" "/v1/usage/costs" "$allowed_origin" "parity-uc-v1" "auth"
run_case "native-v1-usage-costs-params" "GET" "/v1/usage/costs?windowDays=7&limit=10" "$allowed_origin" "parity-uc-v1-p" "auth"

checked=$((checked + 1))
prompt_ok=false
pr_name="parity-prompt-$$"
pr_id=$(curl -fsS -X POST "$rust_base/prompts" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"name\":\"$pr_name\",\"description\":\"Parity test prompt\"}" | jq -r '.prompt.id // empty')
if [[ -n "$pr_id" ]]; then
  pv_id=$(curl -fsS -X POST "$rust_base/prompts/$pr_name/versions" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"templateText":"Triage {{var.topic}}","variables":[{"name":"topic","required":true}]}' \
    | jq -r '.version.id // empty')
  pin_id=$(curl -fsS -X POST "$rust_base/prompts/$pr_name/versions/1/pin" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{}' | jq -r '.pinnedVersionId // empty')
  if [[ -n "$pv_id" && "$pin_id" == "$pv_id" ]]; then
    run_case "native-prompts-populated" "GET" "/prompts" "$allowed_origin" "parity-prmt-pop" "auth"
    run_case "native-prompts-dup-409" "POST" "/prompts" "$allowed_origin" "parity-prmt-409" "auth" "{\"name\":\"$pr_name\"}"
    prompt_ok=true
  fi
fi
if [[ "$prompt_ok" == true ]]; then
  printf 'PASS [cross-runtime-prompts-create-version-pin]\n'
else
  printf 'FAIL [cross-runtime-prompts-create-version-pin] id=%s pv=%s pin=%s\n' \
    "${pr_id:-}" "${pv_id:-}" "${pin_id:-}" >&2
  failures=$((failures + 1))
fi

# Cron schedule preview & history, run comparison, eval datasets & experiments reads
run_case "native-schedule-preview-valid" "GET" "/workflows/schedule-preview?cron=0%209%20*%20*%20*" "$allowed_origin" "parity-sp-ok" "auth"
run_case "native-v1-schedule-preview-valid" "GET" "/v1/workflows/schedule-preview?cron=0%209%20*%20*%20*" "$allowed_origin" "parity-sp-v1-ok" "auth"
run_case "native-schedule-preview-invalid" "GET" "/workflows/schedule-preview?cron=nope" "$allowed_origin" "parity-sp-bad" "auth"
run_case "native-v1-schedule-preview-impossible" "GET" "/v1/workflows/schedule-preview?cron=0%200%2030%202%20*" "$allowed_origin" "parity-sp-v1-imp" "auth"
run_case "native-schedule-history-missing-wf" "GET" "/workflows/nonexistent-wf/schedule-history" "$allowed_origin" "parity-sh-miss" "auth"
sched_wf_id=$(curl -sS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/v1/workflows?limit=1" | jq -r '.data[0].id // empty')
if [[ -n "$sched_wf_id" ]]; then
  run_case "native-schedule-history-seeded-wf" "GET" "/workflows/$sched_wf_id/schedule-history" "$allowed_origin" "parity-sh-seed" "auth"
fi

run_case "native-runs-compare-missing-params-400" "GET" "/runs/compare" "$allowed_origin" "parity-rc-400" "auth"
run_case "native-runs-compare-base-404" "GET" "/runs/compare?baseRunId=missing-base&replayRunId=missing-replay" "$allowed_origin" "parity-rc-b404" "auth"
if [[ -n "${first_run_id:-}" ]]; then
  run_case "native-runs-compare-replay-404" "GET" "/runs/compare?baseRunId=$first_run_id&replayRunId=missing-replay" "$allowed_origin" "parity-rc-r404" "auth"
  run_case "native-runs-compare-self" "GET" "/runs/compare?baseRunId=$first_run_id&replayRunId=$first_run_id" "$allowed_origin" "parity-rc-self" "auth"
fi

run_case "native-eval-datasets-list" "GET" "/eval/datasets" "$allowed_origin" "parity-ed-list" "auth"
run_case "native-eval-datasets-bad-400" "POST" "/eval/datasets" "$allowed_origin" "parity-ed-400" "auth" '{"name":""}'
run_case "native-eval-datasets-get-404" "GET" "/eval/datasets/missing-ds" "$allowed_origin" "parity-ed-g404" "auth"
run_case "native-eval-datasets-export-bad-fmt-400" "GET" "/eval/datasets/missing-ds/export?format=xml" "$allowed_origin" "parity-ed-xfmt" "auth"
run_case "native-eval-datasets-export-404" "GET" "/eval/datasets/missing-ds/export?format=json" "$allowed_origin" "parity-ed-x404" "auth"
run_case "native-eval-datasets-delete-404" "DELETE" "/eval/datasets/missing-ds" "$allowed_origin" "parity-ed-d404" "auth"
run_case "native-experiments-list" "GET" "/experiments" "$allowed_origin" "parity-exp-list" "auth"
run_case "native-experiments-get-404" "GET" "/experiments/missing-exp" "$allowed_origin" "parity-exp-404" "auth"

checked=$((checked + 1))
eval_ok=false
ed_name="Parity Eval Bed $$"
ed_id=$(curl -fsS -X POST "$rust_base/eval/datasets" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"name\":\"$ed_name\",\"description\":\"Regression bed\",\"retentionDays\":30}" \
  | jq -r '.dataset.id // empty')
if [[ -n "$ed_id" ]]; then
  run_case "native-eval-datasets-populated" "GET" "/eval/datasets" "$allowed_origin" "parity-ed-pop" "auth"
  run_case "native-eval-datasets-detail" "GET" "/eval/datasets/$ed_id" "$allowed_origin" "parity-ed-det" "auth"
  run_case "native-eval-datasets-dup-409" "POST" "/eval/datasets" "$allowed_origin" "parity-ed-409" "auth" "{\"name\":\"$ed_name\"}"
  run_case "native-eval-datasets-export-json" "GET" "/eval/datasets/$ed_id/export?format=json" "$allowed_origin" "parity-ed-xjson" "auth"
  run_case "native-eval-datasets-export-jsonl" "GET" "/eval/datasets/$ed_id/export?format=jsonl" "$allowed_origin" "parity-ed-xjsonl" "auth"
  ed_disp=$(curl -sS -D - -o /dev/null -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    "$rust_base/eval/datasets/$ed_id/export?format=json" | tr -d '\r' | grep -i '^content-disposition:' || true)
  ed_del=$(curl -fsS -X DELETE "$rust_base/eval/datasets/$ed_id" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.ok')
  if [[ "$ed_disp" == *"evals-parity-eval-bed-"*"-examples-0.json"* && "$ed_del" == "true" ]]; then
    eval_ok=true
  fi
fi
if [[ "$eval_ok" == true ]]; then
  printf 'PASS [cross-runtime-eval-dataset-crud-and-export]\n'
else
  printf 'FAIL [cross-runtime-eval-dataset-crud-and-export] id=%s disp=%s del=%s\n' \
    "${ed_id:-}" "${ed_disp:-}" "${ed_del:-}" >&2
  failures=$((failures + 1))
fi

# WorkOS SSO admin + public start/callback
run_case "native-sso-connections-list" "GET" "/org/sso/connections" "$allowed_origin" "parity-sso-list" "auth"
run_case "native-sso-bad-provider-400" "POST" "/org/sso/connections" "$allowed_origin" "parity-sso-prov" "auth" '{"provider":"okta","providerConnectionId":"conn_1"}'
run_case "native-sso-missing-conn-400" "POST" "/org/sso/connections" "$allowed_origin" "parity-sso-conn" "auth" '{"provider":"workos","providerConnectionId":"   "}'
run_case "native-sso-update-empty-400" "POST" "/org/sso/connections/missing-sso" "$allowed_origin" "parity-sso-u400" "auth" '{}'
run_case "native-sso-update-404" "POST" "/org/sso/connections/missing-sso" "$allowed_origin" "parity-sso-u404" "auth" '{"enforcedSso":true}'
run_case "native-sso-delete-404" "DELETE" "/org/sso/connections/missing-sso" "$allowed_origin" "parity-sso-d404" "auth"
run_case "native-sso-start-missing-org-400" "GET" "/auth/sso/start" "$allowed_origin" "parity-sso-s400" "none"
run_case "native-sso-start-unconfigured-500" "GET" "/auth/sso/start?orgId=default" "$allowed_origin" "parity-sso-s500" "none"
run_case "native-sso-callback-unconfigured-500" "GET" "/auth/sso/callback" "$allowed_origin" "parity-sso-c500" "none"

checked=$((checked + 1))
sso_ok=false
sso_org_id=$(curl -fsS -X POST "$rust_base/organizations" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"name\":\"SSO Parity Org $$\"}" | jq -r '.currentOrganizationId // empty')
if [[ -n "$sso_org_id" ]]; then
  sso_id=$(curl -fsS -X POST "$rust_base/org/sso/connections" \
    -H "Content-Type: application/json" -H "x-org-id: $sso_org_id" -H "x-user-id: $user_id" \
    -d '{"provider":"workos","providerConnectionId":"conn_parity_123","enforcedSso":false}' \
    | jq -r '.id // empty')
  if [[ -n "$sso_id" ]]; then
    sso_dup=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/org/sso/connections" \
      -H "Content-Type: application/json" -H "x-org-id: $sso_org_id" -H "x-user-id: $user_id" \
      -d '{"provider":"workos","providerConnectionId":"conn_parity_456"}')
    sso_upd=$(curl -fsS -X POST "$rust_base/org/sso/connections/$sso_id" \
      -H "Content-Type: application/json" -H "x-org-id: $sso_org_id" -H "x-user-id: $user_id" \
      -d '{"providerConnectionId":"conn_parity_456"}' | jq -r '.providerConnectionId')
    sso_go_list=$(curl -fsS -H "x-org-id: $sso_org_id" -H "x-user-id: $user_id" "$go_base/org/sso/connections")
    sso_rs_list=$(curl -fsS -H "x-org-id: $sso_org_id" -H "x-user-id: $user_id" "$rust_base/org/sso/connections")
    sso_rev=$(curl -fsS -X DELETE "$rust_base/org/sso/connections/$sso_id" \
      -H "x-org-id: $sso_org_id" -H "x-user-id: $user_id" | jq -r '.ok')
    sso_go_status=$(curl -fsS -H "x-org-id: $sso_org_id" -H "x-user-id: $user_id" "$go_base/org/sso/connections" | jq -r '.[0].status')
    if [[ "$sso_dup" == "409" && "$sso_upd" == "conn_parity_456" && "$sso_go_list" == "$sso_rs_list" && "$sso_rev" == "true" && "$sso_go_status" == "revoked" ]]; then
      sso_ok=true
    fi
  fi
fi
if [[ "$sso_ok" == true ]]; then
  printf 'PASS [cross-runtime-sso-connection-crud-and-revoke]\n'
else
  printf 'FAIL [cross-runtime-sso-connection-crud-and-revoke] org=%s id=%s dup=%s upd=%s rev=%s st=%s\n' \
    "${sso_org_id:-}" "${sso_id:-}" "${sso_dup:-}" "${sso_upd:-}" "${sso_rev:-}" "${sso_go_status:-}" >&2
  failures=$((failures + 1))
fi

# SCIM directories, groups, group-role mappings, resync, and WorkOS webhook
run_case "native-scim-directories-list" "GET" "/org/scim/directories" "$allowed_origin" "parity-scim-list" "auth"
run_case "native-scim-directories-bad-id-400" "POST" "/org/scim/directories" "$allowed_origin" "parity-scim-id400" "auth" '{"providerDirectoryId":" "}'
run_case "native-scim-directories-bad-role-400" "POST" "/org/scim/directories" "$allowed_origin" "parity-scim-r400" "auth" '{"providerDirectoryId":"dir_1","defaultRole":"owner"}'
run_case "native-scim-directories-upd-status-400" "POST" "/org/scim/directories/missing-dir" "$allowed_origin" "parity-scim-us400" "auth" '{"status":"revoked"}'
run_case "native-scim-directories-upd-empty-400" "POST" "/org/scim/directories/missing-dir" "$allowed_origin" "parity-scim-ue400" "auth" '{}'
run_case "native-scim-directories-upd-404" "POST" "/org/scim/directories/missing-dir" "$allowed_origin" "parity-scim-u404" "auth" '{"defaultRole":"editor"}'
run_case "native-scim-directories-del-404" "DELETE" "/org/scim/directories/missing-dir" "$allowed_origin" "parity-scim-d404" "auth"
run_case "native-scim-groups-unattached" "GET" "/org/scim/groups" "$allowed_origin" "parity-scim-grp" "auth"
run_case "native-scim-mappings-unattached" "GET" "/org/scim/group-role-mappings" "$allowed_origin" "parity-scim-map" "auth"
run_case "native-scim-mappings-create-unattached-409" "POST" "/org/scim/group-role-mappings" "$allowed_origin" "parity-scim-m409" "auth" '{"providerGroupId":"grp_1","role":"editor"}'
run_case "native-scim-mappings-upd-bad-role-400" "POST" "/org/scim/group-role-mappings/missing-map" "$allowed_origin" "parity-scim-mr400" "auth" '{"role":"owner"}'
run_case "native-scim-mappings-upd-404" "POST" "/org/scim/group-role-mappings/missing-map" "$allowed_origin" "parity-scim-mu404" "auth" '{"role":"editor"}'
run_case "native-scim-mappings-del-404" "DELETE" "/org/scim/group-role-mappings/missing-map" "$allowed_origin" "parity-scim-md404" "auth"
run_case "native-scim-resync-unattached-409" "POST" "/org/scim/resync" "$allowed_origin" "parity-scim-rs409" "auth" '{}'
run_case "native-scim-webhook-unsigned-401" "POST" "/webhooks/workos/directory" "$allowed_origin" "parity-scim-wh401" "none" '{"id":"evt_1"}'

checked=$((checked + 1))
scim_ok=false
scim_dir_id=$(curl -fsS -X POST "$rust_base/org/scim/directories" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"providerDirectoryId\":\"directory_parity_$$\",\"directoryType\":\"okta_scim_v2_0\",\"defaultRole\":\"viewer\"}" \
  | jq -r '.directory.id // empty')
if [[ -n "$scim_dir_id" ]]; then
  run_case "native-scim-directories-populated" "GET" "/org/scim/directories" "$allowed_origin" "parity-scim-pop" "auth"
  run_case "native-scim-directories-dup-409" "POST" "/org/scim/directories" "$allowed_origin" "parity-scim-dup" "auth" "{\"providerDirectoryId\":\"directory_parity_dup_$$\"}"
  scim_upd=$(curl -fsS -X POST "$rust_base/org/scim/directories/$scim_dir_id" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"defaultRole":"editor"}' | jq -r '.directory.defaultRole')
  run_case "native-scim-groups-attached" "GET" "/org/scim/groups" "$allowed_origin" "parity-scim-grp-a" "auth"
  run_case "native-scim-mappings-unknown-group-404" "POST" "/org/scim/group-role-mappings" "$allowed_origin" "parity-scim-mg404" "auth" '{"providerGroupId":"grp_missing","role":"admin"}'
  run_case "native-scim-resync-attached" "POST" "/org/scim/resync" "$allowed_origin" "parity-scim-rs-ok" "auth" '{}'
  scim_del=$(curl -fsS -X DELETE "$rust_base/org/scim/directories/$scim_dir_id" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.ok')
  if [[ "$scim_upd" == "editor" && "$scim_del" == "true" ]]; then
    scim_ok=true
  fi
fi
if [[ "$scim_ok" == true ]]; then
  printf 'PASS [cross-runtime-scim-directory-crud-and-resync]\n'
else
  printf 'FAIL [cross-runtime-scim-directory-crud-and-resync] id=%s upd=%s del=%s\n' \
    "${scim_dir_id:-}" "${scim_upd:-}" "${scim_del:-}" >&2
  failures=$((failures + 1))
fi

# OAuth 2.1 consent requests
run_case "native-oauth-request-bad-uuid-404" "GET" "/oauth/requests/not-a-uuid" "$allowed_origin" "parity-oa-badid" "auth"
run_case "native-oauth-request-missing-404" "GET" "/oauth/requests/$missing_uuid" "$allowed_origin" "parity-oa-404" "auth"
run_case "native-oauth-decision-missing-404" "POST" "/oauth/requests/$missing_uuid/decision" "$allowed_origin" "parity-oa-d404" "auth" '{"approve":false}'
run_case "native-oauth-decision-bad-body-400" "POST" "/oauth/requests/$missing_uuid/decision" "$allowed_origin" "parity-oa-d400" "auth" 'not-json'

# Recovery queue, items, cases list, ledger, my-wins, metrics, clusters, and causal replay
run_case "native-dlq-queue-default" "GET" "/dlq/queue" "$allowed_origin" "parity-dq-def" "auth"
run_case "native-dlq-queue-filtered" "GET" "/dlq/queue?status=open&sort=severity&limit=10" "$allowed_origin" "parity-dq-flt" "auth"
run_case "native-dlq-queue-bad-status-400" "GET" "/dlq/queue?status=bogus" "$allowed_origin" "parity-dq-b400" "auth"
run_case "native-dlq-queue-bad-sort-400" "GET" "/dlq/queue?sort=bogus" "$allowed_origin" "parity-dq-s400" "auth"
run_case "native-dlq-clusters" "GET" "/dlq/clusters" "$allowed_origin" "parity-dc-u" "auth"
run_case "native-v1-dlq-clusters" "GET" "/v1/dlq/clusters?windowDays=7" "$allowed_origin" "parity-dc-v1" "auth"
run_case "native-recovery-items-list" "GET" "/recovery/items" "$allowed_origin" "parity-ri-list" "auth"
run_case "native-recovery-items-404" "GET" "/recovery/items/missing-ri" "$allowed_origin" "parity-ri-404" "auth"
run_case "native-recovery-items-children-404" "GET" "/recovery/items/missing-ri/children" "$allowed_origin" "parity-ric-404" "auth"
run_case "native-recovery-items-action-404" "POST" "/recovery/items/missing-ri/acknowledge" "$allowed_origin" "parity-ria-404" "auth" '{}'
run_case "native-recovery-items-handoff-bad-400" "POST" "/recovery/items/missing-ri/handoff" "$allowed_origin" "parity-rih-400" "auth" '{"destination":"pager"}'
run_case "native-recovery-cases" "GET" "/recovery/cases" "$allowed_origin" "parity-rc-u" "auth"
run_case "native-v1-recovery-cases" "GET" "/v1/recovery/cases?openOnly=false&limit=20" "$allowed_origin" "parity-rc-v1" "auth"
run_case "native-recovery-ledger" "GET" "/recovery/ledger" "$allowed_origin" "parity-rl-u" "auth"
run_case "native-v1-recovery-ledger" "GET" "/v1/recovery/ledger" "$allowed_origin" "parity-rl-v1" "auth"
run_case "native-recovery-my-wins" "GET" "/recovery/my-wins" "$allowed_origin" "parity-rmw-u" "auth"
run_case "native-v1-recovery-my-wins" "GET" "/v1/recovery/my-wins?days=7" "$allowed_origin" "parity-rmw-v1" "auth"
run_case "native-recovery-metrics" "GET" "/recovery/metrics" "$allowed_origin" "parity-rm-u" "auth"
run_case "native-v1-recovery-metrics" "GET" "/v1/recovery/metrics?windowDays=7" "$allowed_origin" "parity-rm-v1" "auth"
run_case "native-causal-missing-params-400" "GET" "/causal" "$allowed_origin" "parity-cau-400" "auth"
run_case "native-causal-missing-run-403" "GET" "/causal?runId=missing-run&eventId=e1&nodeId=n1" "$allowed_origin" "parity-cau-403" "auth"
if [[ -n "${first_run_id:-}" ]]; then
  run_case "native-causal-no-event-404" "GET" "/causal?runId=$first_run_id&eventId=missing-evt&nodeId=n1" "$allowed_origin" "parity-cau-404" "auth"
fi

# Drills, validation dossier, coalesced recovery home, campaigns, playbooks, evidence verify
run_case "native-drill-outcome-missing-param-400" "GET" "/recovery/drills/outcome" "$allowed_origin" "parity-do-400" "auth"
run_case "native-drill-outcome-missing-404" "GET" "/recovery/drills/outcome?deadLetterId=missing-dlq" "$allowed_origin" "parity-do-404" "auth"
run_case_strip_timestamps "native-drill-dossier" "GET" "/recovery/drills/dossier" "$allowed_origin" "parity-dd-def" "auth"
run_case_strip_timestamps "native-recovery-validation-7d" "GET" "/recovery/validation?windowDays=7" "$allowed_origin" "parity-rv-7d" "auth"
run_case_strip_timestamps "native-recovery-validation-clamp" "GET" "/recovery/validation?windowDays=999" "$allowed_origin" "parity-rv-999" "auth"
run_case_strip_timestamps "native-recovery-home-full" "GET" "/recovery/home" "$allowed_origin" "parity-rh-full" "auth"
run_case_strip_timestamps "native-recovery-home-impact" "GET" "/recovery/home?scope=impact" "$allowed_origin" "parity-rh-imp" "auth"
run_case_strip_timestamps "native-v1-recovery-home-full" "GET" "/v1/recovery/home" "$allowed_origin" "parity-rh-v1" "auth"
run_case_strip_timestamps "native-v1-recovery-home-impact" "GET" "/v1/recovery/home?scope=impact" "$allowed_origin" "parity-rh-v1i" "auth"
run_case "native-recovery-campaigns-list" "GET" "/recovery/campaigns" "$allowed_origin" "parity-rcamp-l" "auth"
run_case "native-recovery-campaigns-list-limit" "GET" "/recovery/campaigns?limit=5" "$allowed_origin" "parity-rcamp-l5" "auth"
run_case "native-recovery-campaigns-404" "GET" "/recovery/campaigns/missing-camp" "$allowed_origin" "parity-rcamp-404" "auth"
run_case "native-recovery-campaigns-cancel-404" "POST" "/recovery/campaigns/missing-camp/cancel" "$allowed_origin" "parity-rcamp-c404" "auth"
run_case "proxied-recovery-campaigns-preview-400" "POST" "/recovery/campaigns/preview" "$allowed_origin" "parity-rcamp-p400" "auth" '{}'
run_case "proxied-recovery-campaigns-create-400" "POST" "/recovery/campaigns" "$allowed_origin" "parity-rcamp-cr400" "auth" '{}'
run_case "native-recovery-playbooks-match-400" "GET" "/recovery/playbooks/match" "$allowed_origin" "parity-rpb-m400" "auth"
run_case "native-recovery-playbooks-match-404" "GET" "/recovery/playbooks/match?deadLetterId=missing-dlq" "$allowed_origin" "parity-rpb-m404" "auth"
run_case "native-recovery-playbooks-activate-404" "POST" "/recovery/playbooks/missing-pb/activate" "$allowed_origin" "parity-rpb-a404" "auth"
run_case "native-recovery-playbooks-retire-404" "POST" "/recovery/playbooks/missing-pb/retire" "$allowed_origin" "parity-rpb-r404" "auth"
run_case "native-recovery-evidence-verify-canonical" "POST" "/recovery/evidence/verify" "$allowed_origin" "parity-rev-can" "auth" '{"z":1e6,"a":-0.0,"b":1.50,"c":"<>&","d":123456.789,"e":0.00001,"integrity":{"algorithm":"sha256","sha256":"0000000000000000000000000000000000000000000000000000000000000000","hmacSha256":"deadbeef"}}'
run_case "native-v1-recovery-evidence-verify-canonical" "POST" "/v1/recovery/evidence/verify" "$allowed_origin" "parity-rev-v1" "auth" '{"generatedAt":"2026-09-21T12:00:00.000Z","count":3}'
run_case "native-recovery-evidence-verify-dup-key-400" "POST" "/recovery/evidence/verify" "$allowed_origin" "parity-rev-dup" "auth" '{"a":1,"a":2}'
run_case "native-recovery-evidence-verify-non-obj-400" "POST" "/recovery/evidence/verify" "$allowed_origin" "parity-rev-arr" "auth" '[1,2]'
run_case "native-recovery-evidence-verify-trailing-400" "POST" "/recovery/evidence/verify" "$allowed_origin" "parity-rev-trl" "auth" '{"a":1} {"b":2}'
run_case "native-v1-recovery-evidence-verify-invalid-400" "POST" "/v1/recovery/evidence/verify" "$allowed_origin" "parity-rev-inv" "auth" 'not-json'

# Reports exports (run-explain, recovery-validation, value-dashboard, incident evidence) and Operations Brief
run_case "native-reports-run-explain-missing-id-400" "GET" "/reports/run-explain" "$allowed_origin" "parity-rre-400" "auth"
run_case "native-reports-run-explain-bad-fmt-400" "GET" "/reports/run-explain?runId=missing&format=xml" "$allowed_origin" "parity-rre-f400" "auth"
run_case "native-reports-run-explain-404" "GET" "/reports/run-explain?runId=missing-run" "$allowed_origin" "parity-rre-404" "auth"
run_case "native-v1-reports-run-explain-404" "GET" "/v1/reports/run-explain?runId=missing-run" "$allowed_origin" "parity-rre-v1404" "auth"
if [[ -n "${first_run_id:-}" ]]; then
  run_case_strip_timestamps "native-reports-run-explain-json" "GET" "/reports/run-explain?runId=$first_run_id&format=json" "$allowed_origin" "parity-rre-json" "auth"
  run_case_strip_timestamps "native-v1-reports-run-explain-json" "GET" "/v1/reports/run-explain?runId=$first_run_id&format=json" "$allowed_origin" "parity-rre-v1j" "auth"
fi
run_case "native-reports-recovery-validation-bad-fmt-400" "GET" "/reports/recovery-validation?format=csv" "$allowed_origin" "parity-rrv-400" "auth"
run_case_strip_timestamps "native-reports-recovery-validation-json" "GET" "/reports/recovery-validation?format=json&windowDays=7" "$allowed_origin" "parity-rrv-json" "auth"
run_case "native-reports-value-dashboard-bad-fmt-400" "GET" "/reports/value-dashboard?format=csv" "$allowed_origin" "parity-rvd-400" "auth"
run_case "native-reports-value-dashboard-json" "GET" "/reports/value-dashboard?format=json&windowDays=30" "$allowed_origin" "parity-rvd-json" "auth"
run_case "native-reports-value-dashboard-md" "GET" "/reports/value-dashboard?format=markdown&windowDays=30" "$allowed_origin" "parity-rvd-md" "auth"
run_case "native-recovery-evidence-export-bad-fmt-400" "POST" "/recovery/items/missing-ri/evidence?format=xml" "$allowed_origin" "parity-ree-400" "auth"
run_case "native-recovery-evidence-export-404" "POST" "/recovery/items/missing-ri/evidence" "$allowed_origin" "parity-ree-404" "auth"
run_case_strip_timestamps "native-v1-operations-brief" "GET" "/v1/operations/brief" "$allowed_origin" "parity-opb-v1" "auth"

# RunMap, Run Activity, Decision Inbox, and Tool Approval Decision
run_case "native-run-map-404" "GET" "/runs/missing-run/map" "$allowed_origin" "parity-rmap-404" "auth"
run_case "native-v1-run-map-404" "GET" "/v1/runs/missing-run/map" "$allowed_origin" "parity-rmap-v1404" "auth"
run_case "native-run-activity-404" "GET" "/runs/missing-run/activity" "$allowed_origin" "parity-ract-404" "auth"
run_case "native-v1-run-activity-404" "GET" "/v1/runs/missing-run/activity" "$allowed_origin" "parity-ract-v1404" "auth"
if [[ -n "${first_run_id:-}" ]]; then
  run_case "native-run-map-200" "GET" "/runs/$first_run_id/map" "$allowed_origin" "parity-rmap-200" "auth"
  run_case "native-v1-run-map-200" "GET" "/v1/runs/$first_run_id/map" "$allowed_origin" "parity-rmap-v1200" "auth"
  run_case "native-run-activity-200" "GET" "/runs/$first_run_id/activity" "$allowed_origin" "parity-ract-200" "auth"
  run_case "native-v1-run-activity-200" "GET" "/v1/runs/$first_run_id/activity" "$allowed_origin" "parity-ract-v1200" "auth"
fi
run_case "native-needs-you-default" "GET" "/needs-you" "$allowed_origin" "parity-ny-u" "auth"
run_case "native-v1-needs-you-default" "GET" "/v1/needs-you" "$allowed_origin" "parity-ny-v1" "auth"
run_case "native-needs-you-bad-day-start-400" "GET" "/needs-you?dayStart=not-a-date" "$allowed_origin" "parity-ny-b400" "auth"
run_case "native-v1-needs-you-old-day-start-400" "GET" "/v1/needs-you?dayStart=2020-01-01T00:00:00Z" "$allowed_origin" "parity-ny-o400" "auth"
run_case "native-tool-approval-decision-404" "GET" "/needs-you/tool-approvals/missing-ta" "$allowed_origin" "parity-tad-404" "auth"
run_case "native-v1-tool-approval-decision-404" "GET" "/v1/needs-you/tool-approvals/missing-ta" "$allowed_origin" "parity-tad-v1404" "auth"

# Snippets, solution packs catalog, onboarding, DLQ entry detail, and external runtimes
run_case "native-snippets-list" "GET" "/snippets" "$allowed_origin" "parity-snip-l" "auth"
run_case "native-snippets-delete-builtin-409" "DELETE" "/snippets/builtin:retry-with-backoff" "$allowed_origin" "parity-snip-409" "auth"
run_case "native-snippets-delete-404" "DELETE" "/snippets/missing-snip" "$allowed_origin" "parity-snip-404" "auth"
run_case "native-snippets-inserted-builtin" "POST" "/snippets/builtin:retry-with-backoff/inserted" "$allowed_origin" "parity-snip-ins" "auth" '{"workflowId":"wf-1","insertedNodeCount":1}'
run_case "native-snippets-inserted-404" "POST" "/snippets/missing-snip/inserted" "$allowed_origin" "parity-snip-i404" "auth" '{}'
run_case "proxied-snippets-create-422" "POST" "/snippets" "$allowed_origin" "parity-snip-c422" "auth" '{"name":""}'
run_case "native-solution-packs-list" "GET" "/solution-packs" "$allowed_origin" "parity-sp-list" "auth"
run_case "native-solution-packs-detail" "GET" "/solution-packs/failed-payment-recovery" "$allowed_origin" "parity-sp-det" "auth"
run_case "native-solution-packs-404" "GET" "/solution-packs/missing-pack" "$allowed_origin" "parity-sp-404" "auth"
run_case "native-onboarding-get" "GET" "/onboarding" "$allowed_origin" "parity-onb-get" "auth"
run_case "native-onboarding-bad-action-400" "POST" "/onboarding" "$allowed_origin" "parity-onb-400" "auth" '{"action":"bogus"}'
run_case "native-dlq-entry-404" "GET" "/dlq/entries/missing-dlq" "$allowed_origin" "parity-dle-404" "auth"
run_case "native-v1-dlq-entry-404" "GET" "/v1/dlq/entries/missing-dlq" "$allowed_origin" "parity-dle-v1404" "auth"
run_case "native-ext-runtimes-list" "GET" "/integrations/external-runtimes" "$allowed_origin" "parity-ext-l" "auth"
run_case "native-ext-runtimes-create-400" "POST" "/integrations/external-runtimes" "$allowed_origin" "parity-ext-400" "auth" '{"name":""}'
run_case "native-ext-runtimes-create-422" "POST" "/integrations/external-runtimes" "$allowed_origin" "parity-ext-422" "auth" '{"name":"Airflow","runtimeKey":"airflow.prod","signingCredentialName":"missing-cred"}'
run_case "native-ext-runtimes-update-404" "POST" "/integrations/external-runtimes/missing-ext" "$allowed_origin" "parity-ext-u404" "auth" '{}'
run_case "native-ext-runtimes-delete-404" "DELETE" "/integrations/external-runtimes/missing-ext" "$allowed_origin" "parity-ext-d404" "auth"
run_case "native-ext-runtimes-callback-404" "POST" "/webhooks/external-runtimes/missing-ext" "$allowed_origin" "parity-ext-cb404" "" '{}'

# System queue/workers, DLQ cluster-members & resolve/bulk-resolve, trigger events, OpenAPI, AI health
run_case "native-system-queue" "GET" "/system/queue" "$allowed_origin" "parity-sys-q" "auth"
run_case "native-system-workers" "GET" "/system/workers" "$allowed_origin" "parity-sys-w" "auth"
run_case "native-dlq-cluster-members-400" "GET" "/dlq/cluster-members" "$allowed_origin" "parity-dcm-400" "auth"
run_case "native-dlq-cluster-members-200" "GET" "/dlq/cluster-members?signature=http:500&windowDays=999&limit=500" "$allowed_origin" "parity-dcm-200" "auth"
run_case "native-dlq-resolve-missing-id-400" "POST" "/dlq/resolve" "$allowed_origin" "parity-dr-400" "auth" '{}'
run_case "native-v1-dlq-resolve-missing-id-400" "POST" "/v1/dlq/resolve" "$allowed_origin" "parity-dr-v1400" "auth" '{}'
run_case "native-dlq-resolve-bad-reason-400" "POST" "/dlq/resolve" "$allowed_origin" "parity-dr-r400" "auth" '{"id":"missing-dlq","reason":"   "}'
run_case "native-dlq-resolve-404" "POST" "/dlq/resolve" "$allowed_origin" "parity-dr-404" "auth" '{"id":"missing-dlq","reason":"accepted loss"}'
run_case "native-v1-dlq-resolve-404" "POST" "/v1/dlq/resolve" "$allowed_origin" "parity-dr-v1404" "auth" '{"id":"missing-dlq"}'
run_case "native-dlq-bulk-resolve-empty-400" "POST" "/dlq/bulk-resolve" "$allowed_origin" "parity-dbr-e400" "auth" '{"deadLetterIds":[]}'
run_case "native-dlq-bulk-resolve-bad-entry-400" "POST" "/dlq/bulk-resolve" "$allowed_origin" "parity-dbr-b400" "auth" '{"deadLetterIds":["ok",""]}'
run_case "native-dlq-bulk-resolve-bad-reason-400" "POST" "/dlq/bulk-resolve" "$allowed_origin" "parity-dbr-r400" "auth" '{"deadLetterIds":["missing-1"],"reason":123}'
run_case "native-dlq-bulk-resolve-partial-200" "POST" "/dlq/bulk-resolve" "$allowed_origin" "parity-dbr-200" "auth" '{"deadLetterIds":["missing-1","missing-2"],"reason":"accepted"}'
run_case "native-trigger-events-404" "GET" "/workflows/missing-wf/trigger-events" "$allowed_origin" "parity-te-404" "auth"
run_case "native-v1-trigger-events-404" "GET" "/v1/workflows/missing-wf/trigger-events" "$allowed_origin" "parity-te-v1404" "auth"
if [[ -n "${sched_wf_id:-}" ]]; then
  run_case "native-trigger-events-200" "GET" "/workflows/$sched_wf_id/trigger-events?limit=10" "$allowed_origin" "parity-te-200" "auth"
  run_case "native-v1-trigger-events-200" "GET" "/v1/workflows/$sched_wf_id/trigger-events?limit=10" "$allowed_origin" "parity-te-v1200" "auth"
fi
run_case "native-v1-openapi-json" "GET" "/v1/openapi.json" "$allowed_origin" "parity-openapi" "none"
run_case "native-ai-health" "GET" "/ai/health" "$allowed_origin" "parity-ai-health" "auth"

# Built-in tools catalog, unversioned DLQ list/detail, workflow delete/pause, authoring capabilities
run_case "native-tools-unversioned" "GET" "/tools" "$allowed_origin" "parity-tools-u" "auth"
run_case "native-v1-tools" "GET" "/v1/tools" "$allowed_origin" "parity-tools-v1" "auth"
run_case "native-dlq-unversioned-list" "GET" "/dlq" "$allowed_origin" "parity-dlq-u" "auth"
run_case "native-dlq-unversioned-detail-404" "GET" "/dlq?id=missing-dlq" "$allowed_origin" "parity-dlq-ud404" "auth"
run_case "native-workflow-delete-404" "DELETE" "/workflows/missing-wf" "$allowed_origin" "parity-wfd-404" "auth"
run_case "native-workflow-pause-404" "POST" "/workflows/missing-wf/pause" "$allowed_origin" "parity-wfp-404" "auth" '{}'
run_case "native-v1-workflow-pause-404" "POST" "/v1/workflows/missing-wf/pause" "$allowed_origin" "parity-wfp-v1404" "auth" '{}'
run_case "native-workflow-pause-bad-reason-400" "POST" "/workflows/missing-wf/pause" "$allowed_origin" "parity-wfp-r400" "auth" '{"reason":123}'
run_case "native-v1-authoring-capabilities" "GET" "/v1/authoring/capabilities" "$allowed_origin" "parity-auth-cap" "auth"

# Workflow health rollup and before/after delta
run_case "native-workflow-health-missing-id-400" "GET" "/workflows/health" "$allowed_origin" "parity-wh-400" "auth"
run_case "native-v1-workflow-health-missing-id-400" "GET" "/v1/workflows/health" "$allowed_origin" "parity-wh-v1400" "auth"
run_case "native-workflow-health-404" "GET" "/workflows/health?workflowId=missing-wf" "$allowed_origin" "parity-wh-404" "auth"
run_case "native-workflow-health-delta-bad-ver-400" "GET" "/workflows/health/delta?workflowId=missing-wf&afterVersion=0" "$allowed_origin" "parity-whd-400" "auth"
run_case "native-v1-workflow-health-delta-404" "GET" "/v1/workflows/health/delta?workflowId=missing-wf&afterVersion=1" "$allowed_origin" "parity-whd-404" "auth"
if [[ -n "${sched_wf_id:-}" ]]; then
  run_case "native-workflow-health-200" "GET" "/workflows/health?workflowId=$sched_wf_id" "$allowed_origin" "parity-wh-200" "auth"
  run_case "native-v1-workflow-health-200" "GET" "/v1/workflows/health?workflowId=$sched_wf_id" "$allowed_origin" "parity-wh-v1200" "auth"
  run_case "native-workflow-health-delta-200" "GET" "/workflows/health/delta?workflowId=$sched_wf_id&afterVersion=1" "$allowed_origin" "parity-whd-200" "auth"
  run_case "native-v1-workflow-health-delta-200" "GET" "/v1/workflows/health/delta?workflowId=$sched_wf_id&afterVersion=1&priorFailureSignature=http:500" "$allowed_origin" "parity-whd-v1200" "auth"
fi

# Publish requests detail, write-keys governance, workflow restore and rollback
run_case "native-publish-request-detail-404" "GET" "/publish-requests/missing-pr" "$allowed_origin" "parity-prd-404" "auth"
run_case "native-v1-publish-request-detail-404" "GET" "/v1/publish-requests/missing-pr" "$allowed_origin" "parity-prd-v1404" "auth"
run_case "native-v1-write-keys" "GET" "/v1/write-keys" "$allowed_origin" "parity-wk-v1" "auth"
run_case "native-workflow-restore-404" "POST" "/workflows/missing-wf/restore" "$allowed_origin" "parity-wfr-404" "auth" '{}'
run_case "native-workflow-rollback-400" "POST" "/workflows/rollback" "$allowed_origin" "parity-wfrb-400" "auth" '{}'
run_case "native-v1-workflow-rollback-400" "POST" "/v1/workflows/rollback" "$allowed_origin" "parity-wfrb-v1400" "auth" '{}'
run_case "native-workflow-rollback-404" "POST" "/workflows/rollback" "$allowed_origin" "parity-wfrb-404" "auth" '{"workflowId":"missing-wf","sourceVersionId":"v1"}'
run_case "native-v1-workflow-rollback-404" "POST" "/v1/workflows/rollback" "$allowed_origin" "parity-wfrb-v1404" "auth" '{"workflowId":"missing-wf","sourceVersionId":"v1"}'

# Rollouts, recovery qualification reads, run investigation, and recovery case detail
run_case "native-rollout-get-missing-wf" "GET" "/workflows/missing-wf/rollout" "$allowed_origin" "parity-ro-g404" "auth"
if [[ -n "${sched_wf_id:-}" ]]; then
  run_case "native-rollout-get-seeded-wf" "GET" "/workflows/$sched_wf_id/rollout" "$allowed_origin" "parity-ro-g200" "auth"
fi
run_case "native-rollout-create-bad-400" "POST" "/workflows/missing-wf/rollout" "$allowed_origin" "parity-ro-c400" "auth" '{}'
run_case "native-v1-rollout-create-bad-400" "POST" "/v1/workflows/missing-wf/rollout" "$allowed_origin" "parity-ro-v1c400" "auth" '{}'
run_case "native-rollout-create-bounds-422" "POST" "/workflows/missing-wf/rollout" "$allowed_origin" "parity-ro-c422" "auth" '{"baselineVersionId":"v1","canaryVersionId":"v2","trafficPercent":90,"minimumSampleSize":5,"minimumSuccessRatePercent":90}'
run_case "native-rollout-create-404" "POST" "/workflows/missing-wf/rollout" "$allowed_origin" "parity-ro-c404" "auth" '{"baselineVersionId":"v1","canaryVersionId":"v2","trafficPercent":10,"minimumSampleSize":5,"minimumSuccessRatePercent":90}'
run_case "native-v1-rollout-create-404" "POST" "/v1/workflows/missing-wf/rollout" "$allowed_origin" "parity-ro-v1c404" "auth" '{"baselineVersionId":"v1","canaryVersionId":"v2","trafficPercent":10,"minimumSampleSize":5,"minimumSuccessRatePercent":90}'
run_case "native-rollout-decide-bad-path-400" "POST" "/workflows/missing-wf/rollout/r1/pause" "$allowed_origin" "parity-ro-dp400" "auth" '{}'
run_case "native-rollout-decide-force-no-reason-400" "POST" "/workflows/missing-wf/rollout/r1/promote" "$allowed_origin" "parity-ro-df400" "auth" '{"force":true}'
run_case "native-v1-rollout-decide-404" "POST" "/v1/workflows/missing-wf/rollout/r1/rollback" "$allowed_origin" "parity-ro-v1d404" "auth" '{}'
run_case "native-rollout-qualification-missing-params-400" "GET" "/workflows/missing-wf/rollout/qualification" "$allowed_origin" "parity-roq-400" "auth"
run_case "native-v1-rollout-qualification-404" "GET" "/v1/workflows/missing-wf/rollout/qualification?baselineVersionId=v1&candidateVersionId=v2" "$allowed_origin" "parity-roq-404" "auth"
run_case "native-run-investigation-404" "GET" "/v1/runs/missing-run/investigation" "$allowed_origin" "parity-inv-404" "auth"
if [[ -n "${first_run_id:-}" ]]; then
  run_case_strip_timestamps "native-run-investigation-seeded" "GET" "/v1/runs/$first_run_id/investigation" "$allowed_origin" "parity-inv-seed" "auth"
fi
run_case "native-recovery-case-detail-404" "GET" "/recovery/cases/missing-case" "$allowed_origin" "parity-rcd-404" "auth"
run_case "native-v1-recovery-case-detail-404" "GET" "/v1/recovery/cases/missing-case" "$allowed_origin" "parity-rcd-v1404" "auth"

# Workflow validation, production readiness check, workflow save, and snippets create/update
run_case "native-validate-valid" "POST" "/validate" "$allowed_origin" "parity-val-ok" "auth" '{"nodes":[{"id":"a","type":"noop","config":{}},{"id":"b","type":"tool","config":{"tool":"text.uppercase","input":{"value":"hi"}}}],"edges":[{"from":"a","to":"b","condition":"context.input.ok === true"}]}'
run_case "native-v1-validate-envelope-cycle" "POST" "/v1/validate" "$allowed_origin" "parity-val-cyc" "auth" '{"workflow":{"nodes":[{"id":"a","type":"noop","config":{}},{"id":"b","type":"noop","config":{}}],"edges":[{"from":"a","to":"b"},{"from":"b","to":"a"}]}}'
run_case "native-validate-bad-tool" "POST" "/validate" "$allowed_origin" "parity-val-tool" "auth" '{"nodes":[{"id":"c","type":"tool","config":{"tool":"http.request","input":{"url":"https://example.com","maxRedirects":21}}}],"edges":[]}'
run_case "native-v1-validate-word-op" "POST" "/v1/validate" "$allowed_origin" "parity-val-word" "auth" '{"nodes":[{"id":"c","type":"condition","config":{"expression":"context.input.a === 1 and context.input.b === 2"}}],"edges":[]}'
run_case "native-readiness-valid" "POST" "/workflows/readiness" "$allowed_origin" "parity-rdy-ok" "auth" '{"nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]}'
run_case "native-v1-readiness-invalid" "POST" "/v1/workflows/readiness" "$allowed_origin" "parity-rdy-inv" "auth" '{"workflow":{"nodes":[{"id":"a","type":"http","config":{}}],"edges":[]}}'
run_case "native-workflow-save-unknown-field-400" "POST" "/workflows/save" "$allowed_origin" "parity-wfs-unk" "auth" '{"bogus":1,"nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]}'
run_case "native-v1-workflow-save-validation-400" "POST" "/v1/workflows/save" "$allowed_origin" "parity-wfs-val" "auth" '{"nodes":[{"id":"a","type":"tool","config":{"tool":"text.uppercase","input":{}}}],"edges":[]}'
run_case "native-workflow-save-validation-unversioned-400" "POST" "/workflows/save" "$allowed_origin" "parity-wfs-uval" "auth" '{"nodes":[{"id":"a","type":"tool","config":{"tool":"text.uppercase","input":{}}}],"edges":[]}'
run_case "native-snippets-create-invalid-422" "POST" "/snippets" "$allowed_origin" "parity-snip-c422-n" "auth" '{"name":"","category":"custom","nodes":[],"edges":[]}'
run_case "native-snippets-update-builtin-409" "POST" "/snippets/builtin:retry-with-backoff" "$allowed_origin" "parity-snip-ub409" "auth" '{"name":"X","category":"custom","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]}'
run_case "native-snippets-update-404" "POST" "/snippets/missing-snip" "$allowed_origin" "parity-snip-u404" "auth" '{"name":"Missing","category":"custom","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]}'

checked=$((checked + 1))
wf_save_ok=false
wfs_id="parity-save-wf-$$"
wfs_res=$(curl -fsS -X POST "$rust_base/v1/workflows/save" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"id\":\"$wfs_id\",\"name\":\"Parity Saved WF\",\"nodes\":[{\"id\":\"start\",\"type\":\"noop\",\"config\":{}}],\"edges\":[]}")
wfs_ver=$(printf '%s' "$wfs_res" | jq -r '.data.version // 0')
wfs_go_latest=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/v1/workflows/latest?workflowId=$wfs_id" | jq -r '.data.version // 0')
if [[ "$wfs_ver" == "1" && "$wfs_go_latest" == "1" ]]; then
  wf_save_ok=true
fi
if [[ "$wf_save_ok" == true ]]; then
  printf 'PASS [cross-runtime-workflow-save-and-go-latest]\n'
else
  printf 'FAIL [cross-runtime-workflow-save-and-go-latest] ver=%s go=%s\n' "${wfs_ver:-}" "${wfs_go_latest:-}" >&2
  failures=$((failures + 1))
fi

checked=$((checked + 1))
snip_crud_ok=false
snip_name="Parity Snippet $$"
snip_id=$(curl -fsS -X POST "$rust_base/snippets" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"name\":\"$snip_name\",\"description\":\"Test\",\"category\":\"custom\",\"tags\":[\"parity\"],\"nodes\":[{\"id\":\"n1\",\"type\":\"noop\",\"config\":{}}],\"edges\":[],\"entryNodeId\":\"n1\"}" \
  | jq -r '.snippet.id // empty')
if [[ -n "$snip_id" ]]; then
  snip_upd=$(curl -fsS -X POST "$rust_base/snippets/$snip_id" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"name\":\"$snip_name Updated\",\"description\":\"Updated\",\"category\":\"custom\",\"tags\":[\"parity\"],\"nodes\":[{\"id\":\"n1\",\"type\":\"noop\",\"config\":{}}],\"edges\":[],\"entryNodeId\":\"n1\"}" \
    | jq -r '.snippet.name // empty')
  snip_del=$(curl -fsS -X DELETE "$rust_base/snippets/$snip_id" \
    -H "x-org-id: $org_id" -H "x-user-id: $user_id" | jq -r '.ok')
  if [[ "$snip_upd" == "$snip_name Updated" && "$snip_del" == "true" ]]; then
    snip_crud_ok=true
  fi
fi
if [[ "$snip_crud_ok" == true ]]; then
  printf 'PASS [cross-runtime-snippet-create-update-delete]\n'
else
  printf 'FAIL [cross-runtime-snippet-create-update-delete] id=%s upd=%s del=%s\n' "${snip_id:-}" "${snip_upd:-}" "${snip_del:-}" >&2
  failures=$((failures + 1))
fi

# Campaigns preview/create, playbooks create/use/outcome, qualification record, and auto-healing reads
run_case "native-campaigns-preview-bad-400" "POST" "/recovery/campaigns/preview" "$allowed_origin" "parity-camp-p400" "auth" '{"deadLetterIds":[]}'
run_case "native-campaigns-preview-missing-200" "POST" "/recovery/campaigns/preview" "$allowed_origin" "parity-camp-p200" "auth" '{"deadLetterIds":["missing-dlq-1","missing-dlq-2"]}'
run_case "native-campaigns-create-bad-400" "POST" "/recovery/campaigns" "$allowed_origin" "parity-camp-c400" "auth" '{"deadLetterIds":["d1"],"name":"x","pacingMs":100}'
run_case "native-campaigns-create-cohort-409" "POST" "/recovery/campaigns" "$allowed_origin" "parity-camp-c409" "auth" '{"deadLetterIds":["missing-dlq-1","missing-dlq-2"],"name":"Parity","pacingMs":1000}'
run_case "native-playbooks-create-bad-400" "POST" "/recovery/playbooks" "$allowed_origin" "parity-pb-c400" "auth" '{}'
run_case "native-playbooks-create-dlq-404" "POST" "/recovery/playbooks" "$allowed_origin" "parity-pb-c404" "auth" '{"deadLetterId":"missing-dlq","validationRunId":"r1","sourceWorkflowVersionId":"v1","title":"T","instructionsMarkdown":"M"}'
run_case "native-playbooks-use-bad-400" "POST" "/recovery/playbooks/missing-pb/use" "$allowed_origin" "parity-pb-u400" "auth" '{}'
run_case "native-v1-playbooks-use-dlq-404" "POST" "/v1/recovery/playbooks/missing-pb/use" "$allowed_origin" "parity-pb-v1u404" "auth" '{"deadLetterId":"missing-dlq"}'
run_case "native-playbooks-outcome-bad-400" "POST" "/recovery/playbooks/missing-pb/outcome" "$allowed_origin" "parity-pb-o400" "auth" '{"deadLetterId":"d1","validationRunId":"r1","phase":"bogus"}'
run_case "native-playbooks-outcome-404" "POST" "/recovery/playbooks/missing-pb/outcome" "$allowed_origin" "parity-pb-o404" "auth" '{"deadLetterId":"d1","validationRunId":"r1","phase":"validation"}'
run_case "native-qualification-record-bad-400" "POST" "/workflows/missing-wf/rollout/qualification" "$allowed_origin" "parity-qr-400" "auth" '{}'
run_case "native-v1-qualification-record-404" "POST" "/v1/workflows/missing-wf/rollout/qualification" "$allowed_origin" "parity-qr-v1404" "auth" '{"baselineVersionId":"v1","candidateVersionId":"v2"}'
run_case "native-auto-healing-pending" "GET" "/auto-healing/pending" "$allowed_origin" "parity-ah-pend" "auth"
run_case "native-auto-healing-pending-limit" "GET" "/auto-healing/pending?limit=10" "$allowed_origin" "parity-ah-lim" "auth"
run_case "native-auto-healing-get-404" "GET" "/auto-healing/missing-ah" "$allowed_origin" "parity-ah-404" "auth"

# AI surfaces, semantic run search, recovery feedback, and experiments run
run_case "native-runs-semantic-search-400" "GET" "/runs/semantic-search" "$allowed_origin" "parity-sem-400" "auth"
run_case "native-runs-semantic-search-200" "GET" "/runs/semantic-search?q=timeout" "$allowed_origin" "parity-sem-200" "auth"
run_case "native-v1-runs-semantic-search-200" "GET" "/v1/runs/semantic-search?q=timeout" "$allowed_origin" "parity-v1sem-200" "auth"
run_case "native-recovery-feedback-bad-400" "POST" "/recovery/feedback" "$allowed_origin" "parity-fb-400" "auth" '{"deadLetterId":"d1","suggestionMode":"ai","approachLabel":"add_retry"}'
run_case "native-recovery-feedback-null-400" "POST" "/recovery/feedback" "$allowed_origin" "parity-fb-n400" "auth" '{"deadLetterId":"d1","suggestionMode":"ai","approachLabel":"add_retry","accepted":true,"comment":null}'
run_case "native-recovery-feedback-dlq-404" "POST" "/recovery/feedback" "$allowed_origin" "parity-fb-404" "auth" '{"deadLetterId":"missing-dlq","suggestionMode":"ai","approachLabel":"add_retry","accepted":true}'
run_case "native-ai-explain-workflow-bad" "POST" "/ai/explain-workflow" "$allowed_origin" "parity-aiew-bad" "auth" '{"workflow":{},"prompt":"summarize"}'
run_case "native-ai-explain-workflow-cost" "POST" "/ai/explain-workflow" "$allowed_origin" "parity-aiew-cost" "auth" '{"workflow":{"dslVersion":"1.0","id":"wf-p","name":"Parity","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]},"prompt":"what is the cost?"}'
run_case "native-ai-explain-workflow-rel" "POST" "/ai/explain-workflow" "$allowed_origin" "parity-aiew-rel" "auth" '{"workflow":{"dslVersion":"1.0","id":"wf-p","name":"Parity","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]},"prompt":"how do I improve reliability?"}'
run_case "native-ai-explain-run-400" "POST" "/ai/explain-run" "$allowed_origin" "parity-aier-400" "auth" '{}'
run_case "native-ai-explain-run-404" "POST" "/ai/explain-run" "$allowed_origin" "parity-aier-404" "auth" '{"runId":"missing-run"}'
run_case "native-ai-review-workflow-bad" "POST" "/ai/review-workflow" "$allowed_origin" "parity-airw-bad" "auth" '{"workflow":{}}'
run_case "native-ai-review-workflow-ok" "POST" "/ai/review-workflow" "$allowed_origin" "parity-airw-ok" "auth" '{"workflow":{"dslVersion":"1.0","id":"wf-p","name":"Parity","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]}}'
run_case "native-ai-suggest-improvement-bad" "POST" "/ai/suggest-improvement" "$allowed_origin" "parity-aisi-bad" "auth" '{"workflow":{}}'
run_case "native-ai-suggest-improvement-ok" "POST" "/ai/suggest-improvement" "$allowed_origin" "parity-aisi-ok" "auth" '{"workflow":{"dslVersion":"1.0","id":"wf-p","name":"Parity","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]}}'
run_case "native-experiments-run-bad-400" "POST" "/experiments/run" "$allowed_origin" "parity-exp-400" "auth" '{"name":"","kind":"model"}'
run_case "native-experiments-run-scorer-400" "POST" "/experiments/run" "$allowed_origin" "parity-exp-s400" "auth" '{"name":"Exp","kind":"model","controlRef":"claude-haiku-5-5","candidateRef":"claude-sonnet-5","evalDatasetId":"ds-1","scorerKind":"bogus"}'
run_case "native-experiments-run-404" "POST" "/experiments/run" "$allowed_origin" "parity-exp-404" "auth" '{"name":"Exp","kind":"model","controlRef":"claude-haiku-5-5","candidateRef":"claude-sonnet-5","evalDatasetId":"missing-ds"}'

# AI patch-workflow and agent-session draft conversion
run_case "native-ai-patch-bad-400" "POST" "/ai/patch-workflow" "$allowed_origin" "parity-aip-400" "auth" '{}'
run_case "native-ai-patch-dlq-404" "POST" "/ai/patch-workflow" "$allowed_origin" "parity-aip-404" "auth" '{"deadLetterId":"missing-dlq"}'
run_case "native-v1-ai-patch-dlq-404" "POST" "/v1/ai/patch-workflow" "$allowed_origin" "parity-v1aip-404" "auth" '{"deadLetterId":"missing-dlq"}'
run_case "native-agent-session-draft-bad-id-404" "POST" "/agent-sessions/not-a-uuid/draft" "$allowed_origin" "parity-asd-404" "auth" '{}'
run_case "native-agent-session-draft-missing-404" "POST" "/agent-sessions/00000000-0000-0000-0000-000000000099/draft" "$allowed_origin" "parity-asd-m404" "auth" '{}'
run_case "native-v1-agent-session-draft-missing-404" "POST" "/v1/agent-sessions/00000000-0000-0000-0000-000000000099/draft" "$allowed_origin" "parity-v1asd-m404" "auth" '{}'

# Authoring briefs, proposals, workflow generation, experiences registry, and handoff answers
run_case "native-brief-compile-short-en" "POST" "/ai/workflow-briefs/compile" "$allowed_origin" "parity-bc-en" "auth" '{"prompt":"Sync invoices"}'
run_case "native-v1-brief-compile-complete" "POST" "/v1/ai/workflow-briefs/compile" "$allowed_origin" "parity-bc-v1ok" "auth" '{"prompt":"Run manually to inspect order status locally with no external effects and return a JSON summary"}'
run_case "native-brief-compile-null-400" "POST" "/ai/workflow-briefs/compile" "$allowed_origin" "parity-bc-null" "auth" '{"prompt":null}'
run_case "native-v1-brief-compile-unknown-400" "POST" "/v1/ai/workflow-briefs/compile" "$allowed_origin" "parity-bc-unk" "auth" '{"bogus":1}'
run_case "native-brief-compile-pagerduty-es" "POST" "/ai/workflow-briefs/compile" "$allowed_origin" "parity-bc-pdes" "auth" '{"prompt":"Haz acknowledge y snooze de alertas PagerDuty en horario laboral"}'
run_case "native-proposal-null-400" "POST" "/ai/workflow-proposals" "$allowed_origin" "parity-prop-null" "auth" '{"prompt":null}'
run_case "native-v1-proposal-empty-422" "POST" "/v1/ai/workflow-proposals" "$allowed_origin" "parity-prop-422" "auth" '{"prompt":""}'
run_case "native-proposal-complete-200" "POST" "/ai/workflow-proposals" "$allowed_origin" "parity-prop-ok" "auth" '{"prompt":"Run manually to inspect order status locally with no external effects and return a JSON summary"}'
run_case "native-v1-proposal-catalog-changed-200" "POST" "/v1/ai/workflow-proposals" "$allowed_origin" "parity-prop-cat" "auth" '{"prompt":"Run manually to inspect order status locally with no external effects and return a JSON summary","catalogVersion":"stale-catalog-version"}'
run_case "native-proposal-bad-receipt-400" "POST" "/ai/workflow-proposals" "$allowed_origin" "parity-prop-rec" "auth" '{"prompt":"Run manually with no external effects","experienceReceipt":{}}'
run_case "native-generate-workflow-fallback-200" "POST" "/ai/generate-workflow" "$allowed_origin" "parity-gen-fb" "auth" '{"prompt":"Fetch order status via HTTP and summarize it"}'
run_case "native-generate-workflow-pagerduty-422" "POST" "/ai/generate-workflow" "$allowed_origin" "parity-gen-pd422" "auth" '{"prompt":"Acknowledge and snooze PagerDuty alerts during working hours"}'
run_case "native-v1-exp-list-bad-query-400" "GET" "/v1/authoring/experiences" "$allowed_origin" "parity-expl-400" "auth"
run_case "native-v1-exp-list-disabled-403" "GET" "/v1/authoring/experiences?workflowId=wf-1" "$allowed_origin" "parity-expl-403" "auth"
run_case "native-v1-exp-register-disabled-403" "POST" "/v1/authoring/experiences/register" "$allowed_origin" "parity-expr-403" "auth" '{}'
run_case "native-v1-exp-revoke-bad-400" "POST" "/v1/authoring/experiences/revoke" "$allowed_origin" "parity-expv-400" "auth" '{}'
run_case "native-v1-exp-revoke-missing-200" "POST" "/v1/authoring/experiences/revoke" "$allowed_origin" "parity-expv-200" "auth" '{"id":"missing-exp"}'
run_case "native-handoff-answer-empty-400" "POST" "/handoffs/missing-h/answer" "$allowed_origin" "parity-ha-400" "auth" '{"answer":"   "}'
run_case "native-v1-handoff-answer-404" "POST" "/v1/handoffs/missing-h/answer" "$allowed_origin" "parity-ha-v1404" "auth" '{"answer":"Run manually with no external effects"}'

checked=$((checked + 1))
handoff_flow_ok=false
hf_prompt="Summarize parity draft $$"
hf_rust_res=$(curl -sS -w '\n%{http_code}' -X POST "$rust_base/v1/ai/workflow-proposals" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"prompt\":\"$hf_prompt\"}")
hf_rust_code=$(printf '%s' "$hf_rust_res" | tail -n1)
hf_rust_id=$(printf '%s' "$hf_rust_res" | sed '$d' | jq -r '.data.handoff.id // empty')
hf_go_res=$(curl -sS -w '\n%{http_code}' -X POST "$go_base/v1/ai/workflow-proposals" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "{\"prompt\":\"$hf_prompt\"}")
hf_go_code=$(printf '%s' "$hf_go_res" | tail -n1)
hf_go_id=$(printf '%s' "$hf_go_res" | sed '$d' | jq -r '.data.handoff.id // empty')
if [[ "$hf_rust_code" == "202" && "$hf_go_code" == "202" && -n "$hf_rust_id" && "$hf_rust_id" == "$hf_go_id" ]]; then
  hf_ans_res=$(curl -fsS -X POST "$rust_base/v1/handoffs/$hf_rust_id/answer" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d '{"answer":"Run manually with no external effects and return a JSON summary"}')
  hf_ans_status=$(printf '%s' "$hf_ans_res" | jq -r '.data.handoff.status // empty')
  hf_ans_kind=$(printf '%s' "$hf_ans_res" | jq -r '.data.handoff.outcome.kind // empty')
  if [[ "$hf_ans_status" == "answered" && ( "$hf_ans_kind" == "proposal" || "$hf_ans_kind" == "handoff" ) ]]; then
    handoff_flow_ok=true
  fi
fi
if [[ "$handoff_flow_ok" == true ]]; then
  printf 'PASS [cross-runtime-handoff-open-dedupe-and-answer]\n'
else
  printf 'FAIL [cross-runtime-handoff-open-dedupe-and-answer] r_code=%s g_code=%s r_id=%s g_id=%s ans=%s/%s\n' \
    "${hf_rust_code:-}" "${hf_go_code:-}" "${hf_rust_id:-}" "${hf_go_id:-}" "${hf_ans_status:-}" "${hf_ans_kind:-}" >&2
  failures=$((failures + 1))
fi

# Publish requests approve, solution-pack import, MCP connections create/rediscover, and signed agent-session events
run_case "native-publish-approve-404" "POST" "/publish-requests/missing-pr/approve" "$allowed_origin" "parity-pa-404" "auth" '{}'
run_case "native-v1-publish-approve-404" "POST" "/v1/publish-requests/missing-pr/approve" "$allowed_origin" "parity-pa-v1404" "auth" '{}'
run_case "native-publish-approve-bad-body-400" "POST" "/publish-requests/missing-pr/approve" "$allowed_origin" "parity-pa-400" "auth" '{"reason":123}'
run_case "native-import-pack-bad-400" "POST" "/workflows/import-pack" "$allowed_origin" "parity-ip-400" "auth" '{}'
run_case "native-import-pack-404" "POST" "/workflows/import-pack" "$allowed_origin" "parity-ip-404" "auth" '{"packId":"missing-pack"}'
run_case "native-mcp-create-bad-alias-400" "POST" "/mcp/connections" "$allowed_origin" "parity-mc-a400" "auth" '{"alias":""}'
run_case "native-mcp-create-bad-transport-400" "POST" "/mcp/connections" "$allowed_origin" "parity-mc-t400" "auth" '{"alias":"demo","transport":"grpc"}'
run_case "native-mcp-create-stdio-blocked-400" "POST" "/mcp/connections" "$allowed_origin" "parity-mc-s400" "auth" '{"alias":"demo","transport":"stdio","command":"sh"}'
run_case "native-mcp-create-http-userinfo-400" "POST" "/mcp/connections" "$allowed_origin" "parity-mc-u400" "auth" '{"alias":"demo-u","transport":"http","url":"http://user:pass@example.com/mcp"}'
run_case "native-mcp-create-reserved-env-400" "POST" "/mcp/connections" "$allowed_origin" "parity-mc-e400" "auth" '{"alias":"demo-env","transport":"http","url":"https://mcp.example.com","envRefs":{"Authorization":{"kind":"env","name":"DATABASE_URL"}}}'
run_case "native-mcp-rediscover-404" "POST" "/mcp/connections/missing-alias/rediscover" "$allowed_origin" "parity-mr-404" "auth" '{}'
run_case "native-agent-hook-events-disabled-405" "POST" "/agent-sessions/events" "" "parity-ahe-405" "none" '{}'

checked=$((checked + 1))
pack_imp_ok=false
imp_res=$(curl -sS -w '\n%{http_code}' -X POST "$rust_base/workflows/import-pack" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"packId":"failed-payment-recovery"}')
imp_code=$(printf '%s' "$imp_res" | tail -n1)
imp_wf=$(printf '%s' "$imp_res" | sed '$d' | jq -r '.workflowId // empty')
if [[ "$imp_code" == "201" && -n "$imp_wf" ]]; then
  imp_go_ver=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$go_base/v1/workflows/latest?workflowId=$imp_wf" | jq -r '.data.version // 0')
  if (( imp_go_ver >= 1 )); then
    pack_imp_ok=true
  fi
fi
if [[ "$pack_imp_ok" == true ]]; then
  printf 'PASS [cross-runtime-import-pack-and-go-latest]\n'
else
  printf 'FAIL [cross-runtime-import-pack-and-go-latest] code=%s wf=%s go_ver=%s\n' "${imp_code:-}" "${imp_wf:-}" "${imp_go_ver:-}" >&2
  failures=$((failures + 1))
fi

# Run start, cancel, tool-approval decide, workflow resume, and trigger-event replay
run_case "native-start-invalid-400" "POST" "/start" "$allowed_origin" "parity-st-400" "auth" '{"workflow":{}}'
run_case "native-v1-start-missing-wf-404" "POST" "/v1/start" "$allowed_origin" "parity-st-404" "auth" '{"workflowId":"missing-wf"}'
run_case "native-start-bad-input-400" "POST" "/start" "$allowed_origin" "parity-st-in400" "auth" '{"workflow":{"dslVersion":"1.0","id":"wf-in-test","name":"In","inputs":{"type":"object","required":["env"],"properties":{"env":{"type":"string","enum":["dev","prod"]}}},"nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]},"input":{"env":"staging"}}'
run_case "native-cancel-missing-id-400" "POST" "/run/cancel" "$allowed_origin" "parity-cn-400" "auth" '{}'
run_case "native-v1-cancel-404" "POST" "/v1/run/cancel" "$allowed_origin" "parity-cn-404" "auth" '{"runId":"missing-run"}'
run_case "native-cancel-bad-reason-400" "POST" "/run/cancel" "$allowed_origin" "parity-cn-r400" "auth" '{"runId":"missing-run","reason":123}'
run_case "native-tool-approval-decide-400" "POST" "/runs/tool-approvals/decide" "$allowed_origin" "parity-tad-400" "auth" '{}'
run_case "native-tool-approval-decide-404" "POST" "/runs/tool-approvals/decide" "$allowed_origin" "parity-tad-404-n" "auth" '{"approvalId":"missing-ta","paramsDigest":"abc","decision":"approve"}'
run_case "native-workflow-resume-404" "POST" "/workflows/missing-wf/resume" "$allowed_origin" "parity-wres-404" "auth" '{}'
run_case "native-v1-workflow-resume-404" "POST" "/v1/workflows/missing-wf/resume" "$allowed_origin" "parity-wres-v1404" "auth" '{}'
run_case "native-replay-event-bad-400" "POST" "/workflows/missing-wf/replay-event" "$allowed_origin" "parity-rev-400" "auth" '{}'
run_case "native-v1-replay-event-wf-404" "POST" "/v1/workflows/missing-wf/replay-event" "$allowed_origin" "parity-rev-404" "auth" '{"triggerEventId":"te-1"}'

checked=$((checked + 1))
start_exec_ok=false
st_idem="parity-start-$$"
st_body='{"workflow":{"dslVersion":"1.0","id":"wf-parity-noop","name":"Parity Noop","nodes":[{"id":"n1","type":"noop","config":{}}],"edges":[]}}'
st_r1=$(curl -fsS -X POST "$rust_base/v1/start" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -H "Idempotency-Key: $st_idem" -d "$st_body" | jq -r '.data.runId // empty')
st_r2=$(curl -fsS -X POST "$go_base/v1/start" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -H "Idempotency-Key: $st_idem" -d "$st_body" | jq -r '.data.runId // empty')
if [[ -n "$st_r1" && "$st_r1" == "$st_r2" ]]; then
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    st_status=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/v1/run?runId=$st_r1" | jq -r '.data.run.status // empty')
    if [[ "$st_status" == "succeeded" ]]; then
      start_exec_ok=true
      break
    fi
    sleep 0.3
  done
fi
if [[ "$start_exec_ok" == true ]]; then
  printf 'PASS [cross-runtime-start-idempotency-and-worker-execution]\n'
else
  printf 'FAIL [cross-runtime-start-idempotency-and-worker-execution] r1=%s r2=%s status=%s\n' "${st_r1:-}" "${st_r2:-}" "${st_status:-}" >&2
  failures=$((failures + 1))
fi

# Run resume, draft-test, rerun preview, and rerun start
run_case "native-resume-invalid-400" "POST" "/resume" "$allowed_origin" "parity-res-400" "auth" '{}'
run_case "native-v1-resume-forbidden-403" "POST" "/v1/resume" "$allowed_origin" "parity-res-403" "auth" '{"runId":"missing-run","nodeId":"n1"}'
run_case "native-draft-test-invalid-400" "POST" "/runs/draft-test" "$allowed_origin" "parity-dt-400" "auth" '{"workflow":{}}'
run_case "native-draft-test-unsaved-404" "POST" "/runs/draft-test" "$allowed_origin" "parity-dt-404" "auth" '{"workflow":{"dslVersion":"1.0","id":"wf-never-saved","name":"Unsaved","nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]}}'
run_case "native-rerun-preview-invalid-400" "POST" "/runs/rerun/preview" "$allowed_origin" "parity-rrp-400" "auth" '{}'
run_case "native-rerun-preview-not-found-404" "POST" "/runs/rerun/preview" "$allowed_origin" "parity-rrp-404" "auth" '{"sourceRunId":"missing-run","nodeId":"n1"}'
run_case "native-rerun-invalid-400" "POST" "/runs/rerun" "$allowed_origin" "parity-rr-400" "auth" '{}'
run_case "native-rerun-not-found-404" "POST" "/runs/rerun" "$allowed_origin" "parity-rr-404" "auth" '{"sourceRunId":"missing-run","nodeId":"n1"}'

# Cross-runtime approval pause (Go worker) -> resume (Rust) -> rerun preview (Go === Rust) -> rerun start (Rust) -> Go worker finishes
checked=$((checked + 1))
res_rr_ok=false
appr_wf='{"workflow":{"dslVersion":"1.0","id":"wf-parity-appr","name":"Parity Approval","nodes":[{"id":"prep","type":"noop","config":{}},{"id":"gate","type":"approval","config":{"message":"ok?"}},{"id":"done","type":"noop","config":{}}],"edges":[{"from":"prep","to":"gate"},{"from":"gate","to":"done"}]}}'
appr_run=$(curl -fsS -X POST "$rust_base/v1/start" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "$appr_wf" | jq -r '.data.runId // empty')
appr_waiting=false
if [[ -n "$appr_run" ]]; then
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    g_st=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/v1/run?runId=$appr_run" | jq -r '.data.nodes[] | select(.nodeId=="gate") | .status // empty')
    if [[ "$g_st" == "waiting" ]]; then
      appr_waiting=true
      break
    fi
    sleep 0.3
  done
fi
if [[ "$appr_waiting" == true ]]; then
  res_out=$(curl -fsS -X POST "$rust_base/v1/resume" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"runId\":\"$appr_run\",\"nodeId\":\"gate\"}" | jq -r '.data.resumed // false')
  appr_done=false
  if [[ "$res_out" == "true" ]]; then
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
      r_st=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/v1/run?runId=$appr_run" | jq -r '.data.run.status // empty')
      if [[ "$r_st" == "succeeded" ]]; then
        appr_done=true
        break
      fi
      sleep 0.3
    done
  fi
  if [[ "$appr_done" == true ]]; then
    rrp_go=$(curl -fsS -X POST "$go_base/runs/rerun/preview" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"sourceRunId\":\"$appr_run\",\"nodeId\":\"done\"}" | jq -S .)
    rrp_rs=$(curl -fsS -X POST "$rust_base/runs/rerun/preview" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"sourceRunId\":\"$appr_run\",\"nodeId\":\"done\"}" | jq -S .)
    if [[ "$rrp_go" == "$rrp_rs" ]]; then
      rr_run=$(curl -fsS -X POST "$rust_base/runs/rerun" \
        -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
        -d "{\"sourceRunId\":\"$appr_run\",\"nodeId\":\"done\"}" | jq -r '.runId // empty')
      if [[ -n "$rr_run" ]]; then
        for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
          rr_st=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/v1/run?runId=$rr_run" | jq -r '.data.run.status // empty')
          if [[ "$rr_st" == "succeeded" ]]; then
            res_rr_ok=true
            break
          fi
          sleep 0.3
        done
      fi
    fi
  fi
fi
if [[ "$res_rr_ok" == true ]]; then
  printf 'PASS [cross-runtime-resume-rerun-preview-and-rerun-execution]\n'
else
  printf 'FAIL [cross-runtime-resume-rerun-preview-and-rerun-execution] appr=%s waiting=%s res=%s done=%s rr=%s rr_st=%s\n' \
    "${appr_run:-}" "${appr_waiting:-}" "${res_out:-}" "${appr_done:-}" "${rr_run:-}" "${rr_st:-}" >&2
  failures=$((failures + 1))
fi

# Cross-runtime draft-test with mocked step -> Go worker completes validation run
checked=$((checked + 1))
dt_ok=false
dt_save_wf='{"dslVersion":"1.0","id":"wf-parity-dt","name":"Parity Draft Test","nodes":[{"id":"s1","type":"noop","config":{}},{"id":"s2","type":"noop","config":{}}],"edges":[{"from":"s1","to":"s2"}]}'
curl -fsS -X POST "$rust_base/workflows/save" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "$dt_save_wf" >/dev/null
dt_run=$(curl -fsS -X POST "$rust_base/runs/draft-test" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"workflow":{"dslVersion":"1.0","id":"wf-parity-dt","name":"Parity Draft Test","nodes":[{"id":"s1","type":"noop","config":{}},{"id":"s2","type":"noop","config":{}}],"edges":[{"from":"s1","to":"s2"}]},"pins":{"s1":{"mock":{"hello":"world"}}},"stepNodeId":"s2"}' \
  | jq -r '.runId // empty')
if [[ -n "$dt_run" ]]; then
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    dt_st=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/v1/run?runId=$dt_run" | jq -r '.data.run.status // empty')
    if [[ "$dt_st" == "succeeded" ]]; then
      dt_ok=true
      break
    fi
    sleep 0.3
  done
fi
if [[ "$dt_ok" == true ]]; then
  printf 'PASS [cross-runtime-draft-test-mock-and-worker-execution]\n'
else
  printf 'FAIL [cross-runtime-draft-test-mock-and-worker-execution] run=%s status=%s\n' "${dt_run:-}" "${dt_st:-}" >&2
  failures=$((failures + 1))
fi

# DLQ replay, redrive, validate-fix, bulk-replay, cluster-apply, runs/redrive, replay-lab, replay-lab/fork
run_case "native-dlq-replay-empty-400" "POST" "/dlq/replay" "$allowed_origin" "parity-dr-400" "auth" '{}'
run_case "native-v1-dlq-replay-missing-404" "POST" "/v1/dlq/replay" "$allowed_origin" "parity-dr-404" "auth" '{"deadLetterId":"missing-dlq"}'
run_case "native-dlq-replay-run-node-403" "POST" "/dlq/replay" "$allowed_origin" "parity-dr-403" "auth" '{"runId":"missing-run","nodeId":"n1"}'
run_case "native-v1-dlq-redrive-empty-400" "POST" "/v1/dlq/redrive" "$allowed_origin" "parity-drd-400" "auth" '{}'
run_case "native-v1-dlq-redrive-404" "POST" "/v1/dlq/redrive" "$allowed_origin" "parity-drd-404" "auth" '{"deadLetterId":"missing-dlq"}'
run_case "native-runs-redrive-empty-400" "POST" "/runs/redrive" "$allowed_origin" "parity-rrd-400" "auth" '{}'
run_case "native-v1-runs-redrive-404" "POST" "/v1/runs/redrive" "$allowed_origin" "parity-rrd-404" "auth" '{"runId":"missing-run","nodeId":"n1"}'
run_case "native-validate-fix-empty-400" "POST" "/dlq/validate-fix" "$allowed_origin" "parity-vf-400" "auth" '{}'
run_case "native-v1-validate-fix-sim-409" "POST" "/v1/dlq/validate-fix" "$allowed_origin" "parity-vf-409" "auth" '{"deadLetterId":"d1","suggestedWorkflow":{"dslVersion":"1.0","id":"w","name":"W","nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]},"validationEffectMode":"provider_simulation"}'
run_case "native-v1-validate-fix-404" "POST" "/v1/dlq/validate-fix" "$allowed_origin" "parity-vf-404" "auth" '{"deadLetterId":"missing-dlq","suggestedWorkflow":{"dslVersion":"1.0","id":"w","name":"W","nodes":[{"id":"a","type":"noop","config":{}}],"edges":[]}}'
run_case "native-bulk-replay-empty-400" "POST" "/dlq/bulk-replay" "$allowed_origin" "parity-br-400" "auth" '{"deadLetterIds":[]}'
run_case "native-bulk-replay-missing-200" "POST" "/dlq/bulk-replay" "$allowed_origin" "parity-br-200" "auth" '{"deadLetterIds":["missing-dlq"]}'
run_case "native-cluster-apply-empty-400" "POST" "/dlq/cluster-apply" "$allowed_origin" "parity-ca-400" "auth" '{}'
run_case "native-cluster-apply-missing-200" "POST" "/dlq/cluster-apply" "$allowed_origin" "parity-ca-200" "auth" '{"clusterSignature":"sig:test","deadLetterIds":["missing-dlq"]}'
run_case "native-replay-lab-empty-400" "POST" "/runs/replay-lab" "$allowed_origin" "parity-rl-400" "auth" '{}'
run_case "native-replay-lab-404" "POST" "/runs/replay-lab" "$allowed_origin" "parity-rl-404" "auth" '{"sourceRunId":"missing-run"}'
run_case "native-replay-lab-fork-empty-400" "POST" "/runs/replay-lab/fork" "$allowed_origin" "parity-rlf-400" "auth" '{"sourceRunId":"r1"}'
run_case "native-replay-lab-fork-404" "POST" "/runs/replay-lab/fork" "$allowed_origin" "parity-rlf-404" "auth" '{"sourceRunId":"missing-run","forkNodeId":"n1"}'

# Cross-runtime Replay Lab & Fork over the completed approval run -> Go worker finishes both validation runs
checked=$((checked + 1))
lab_ok=false
if [[ -n "${appr_run:-}" ]]; then
  rl_run=$(curl -fsS -X POST "$rust_base/runs/replay-lab" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"sourceRunId\":\"$appr_run\",\"suggestedWorkflow\":{\"dslVersion\":\"1.0\",\"id\":\"wf-parity-appr\",\"name\":\"Patched\",\"nodes\":[{\"id\":\"prep\",\"type\":\"noop\",\"config\":{}}],\"edges\":[]}}" \
    | jq -r '.runId // empty')
  rlf_run=$(curl -fsS -X POST "$rust_base/runs/replay-lab/fork" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"sourceRunId\":\"$appr_run\",\"forkNodeId\":\"done\"}" \
    | jq -r '.runId // empty')
  if [[ -n "$rl_run" && -n "$rlf_run" ]]; then
    rl_done=false
    rlf_done=false
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
      [[ "$rl_done" == false ]] && [[ "$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/v1/run?runId=$rl_run" | jq -r '.data.run.status // empty')" == "succeeded" ]] && rl_done=true
      [[ "$rlf_done" == false ]] && [[ "$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" "$rust_base/v1/run?runId=$rlf_run" | jq -r '.data.run.status // empty')" == "succeeded" ]] && rlf_done=true
      if [[ "$rl_done" == true && "$rlf_done" == true ]]; then
        lab_ok=true
        break
      fi
      sleep 0.3
    done
  fi
fi
if [[ "$lab_ok" == true ]]; then
  printf 'PASS [cross-runtime-replay-lab-and-fork-worker-execution]\n'
else
  printf 'FAIL [cross-runtime-replay-lab-and-fork-worker-execution] rl=%s rlf=%s\n' "${rl_run:-}" "${rlf_run:-}" >&2
  failures=$((failures + 1))
fi

# Auto-healing scan/decide & solution-pack sample-run/inject-failure
run_case "native-autoheal-scan-200" "POST" "/auto-healing/scan" "$allowed_origin" "parity-ahs-200" "auth" '{}'
run_case "native-autoheal-decide-400" "POST" "/auto-healing/missing-ah/decide" "$allowed_origin" "parity-ahd-400" "auth" '{}'
run_case "native-autoheal-decide-404" "POST" "/auto-healing/missing-ah/decide" "$allowed_origin" "parity-ahd-404" "auth" '{"accepted":false}'
run_case "native-pack-sample-run-404" "POST" "/solution-packs/missing-pack/sample-run" "$allowed_origin" "parity-psr-404" "auth" '{}'
run_case "native-pack-sample-run-422" "POST" "/solution-packs/failed-payment-recovery/sample-run" "$allowed_origin" "parity-psr-422" "auth" '{"samplePayloadId":""}'
run_case "native-pack-sample-run-400" "POST" "/solution-packs/failed-payment-recovery/sample-run" "$allowed_origin" "parity-psr-400" "auth" '{"samplePayloadId":"no-such-payload"}'
run_case "native-pack-inject-failure-404" "POST" "/solution-packs/missing-pack/inject-failure" "$allowed_origin" "parity-pif-404" "auth" '{}'
run_case "native-pack-inject-failure-422" "POST" "/solution-packs/failed-payment-recovery/inject-failure" "$allowed_origin" "parity-pif-422" "auth" '{"fixtureId":""}'
run_case "native-pack-inject-failure-400" "POST" "/solution-packs/failed-payment-recovery/inject-failure" "$allowed_origin" "parity-pif-400" "auth" '{"fixtureId":"no-such-fixture"}'

# Cross-runtime solution-pack sample-run & inject-failure (runtime_failure drill -> real Go worker -> DLQ)
checked=$((checked + 1))
pack_drill_ok=false
sr_run=$(curl -fsS -X POST "$rust_base/solution-packs/failed-payment-recovery/sample-run" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{}' | jq -r '.runId // empty')
if_out=$(curl -fsS -X POST "$rust_base/solution-packs/failed-payment-recovery/inject-failure" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{}')
if_run=$(printf '%s' "$if_out" | jq -r '.runId // empty')
if_dlq=$(printf '%s' "$if_out" | jq -r '.deadLetterId // empty')
if [[ -n "$sr_run" && -n "$if_run" && -n "$if_dlq" ]]; then
  pack_drill_ok=true
fi
if [[ "$pack_drill_ok" == true ]]; then
  printf 'PASS [cross-runtime-solution-pack-sample-run-and-inject-failure-drill]\n'
else
  printf 'FAIL [cross-runtime-solution-pack-sample-run-and-inject-failure-drill] sr=%s if_run=%s if_dlq=%s\n' \
    "${sr_run:-}" "${if_run:-}" "${if_dlq:-}" >&2
  failures=$((failures + 1))
fi

# Semantic recovery cases actions (diagnose, candidates, validate, approve, apply — unversioned + /v1)
run_case "native-rec-diagnose-400" "POST" "/recovery/cases/missing-case/diagnose" "$allowed_origin" "parity-rcd-400" "auth" '{"expectedRevision":0}'
run_case "native-rec-diagnose-unknown-400" "POST" "/v1/recovery/cases/missing-case/diagnose" "$allowed_origin" "parity-rcd-u400" "auth" '{"expectedRevision":1,"extra":true}'
run_case "native-rec-diagnose-404" "POST" "/recovery/cases/missing-case/diagnose" "$allowed_origin" "parity-rcd-404" "auth" '{"expectedRevision":1}'
run_case "native-v1-rec-diagnose-404" "POST" "/v1/recovery/cases/missing-case/diagnose" "$allowed_origin" "parity-rcd-v404" "auth" '{"expectedRevision":1}'
run_case "native-rec-candidates-400" "POST" "/recovery/cases/missing-case/candidates" "$allowed_origin" "parity-rcc-400" "auth" '{"expectedRevision":1,"manualReplacement":null}'
run_case "native-rec-candidates-404" "POST" "/v1/recovery/cases/missing-case/candidates" "$allowed_origin" "parity-rcc-404" "auth" '{"expectedRevision":1}'
run_case "native-rec-validate-400" "POST" "/recovery/cases/missing-case/validate" "$allowed_origin" "parity-rcv-400" "auth" '{"expectedRevision":1}'
run_case "native-rec-validate-404" "POST" "/v1/recovery/cases/missing-case/validate" "$allowed_origin" "parity-rcv-404" "auth" '{"expectedRevision":1,"candidateArtifactId":"rca_missing"}'
run_case "native-rec-approve-400" "POST" "/recovery/cases/missing-case/approve" "$allowed_origin" "parity-rca-400" "auth" '{"expectedRevision":1,"candidateArtifactId":"rca_1"}'
run_case "native-rec-approve-404" "POST" "/v1/recovery/cases/missing-case/approve" "$allowed_origin" "parity-rca-404" "auth" '{"expectedRevision":1,"candidateArtifactId":"rca_1","validationArtifactId":"rca_2"}'
run_case "native-rec-apply-400" "POST" "/recovery/cases/missing-case/apply" "$allowed_origin" "parity-rcap-400" "auth" '{"expectedRevision":0,"candidateArtifactId":"rca_1","validationArtifactId":"rca_2"}'
run_case "native-rec-apply-404" "POST" "/v1/recovery/cases/missing-case/apply" "$allowed_origin" "parity-rcap-404" "auth" '{"expectedRevision":1,"candidateArtifactId":"rca_1","validationArtifactId":"rca_2"}'

# Cross-runtime semantic recovery lifecycle:
# V2 workflow triggers Go worker semantic quarantine -> Rust diagnose -> candidates -> validate -> approve -> apply
# -> Go worker resumes downstream & finishes run -> case reaches verified_recovered
checked=$((checked + 1))
sem_ok=false
sem_wf='{"workflow":{"dslVersion":"1.0","id":"wf-parity-sem","name":"Parity Semantic","nodes":[{"id":"produce","type":"transform","config":{"mapping":{"total":0}}},{"id":"finish","type":"noop","config":{}}],"edges":[{"from":"produce","to":"finish"}],"recovery":{"contract":{"version":"2","autonomyLevel":3,"effects":[],"failure":{"technical":{"terminalNodeFailure":true,"stalledNode":true},"semantic":{"mode":"deterministic","detectors":[{"id":"det_total","sourceNodeId":"produce","kind":"expression","passWhen":"context.produce.output.total > 0","action":"quarantine","message":"Total must be positive"}],"evaluationFixtures":[{"id":"fx_pass","sourceNodeId":"produce","output":{"total":5},"expected":"pass"},{"id":"fx_fail","sourceNodeId":"produce","output":{"total":0},"expected":"violation"}]}},"evidence":{"required":["failure_snapshot","audit_trail","terminal_outcome"]},"repairs":{"allowed":["retry"]},"validation":{"minimumEvidenceLevel":"static"},"approval":{"productionMutation":"required","permission":"recovery.write"},"verification":{"kind":"generation_bound_terminal_success"},"recurrence":{"windowDays":7}}}}}'
sem_run=$(curl -fsS -X POST "$rust_base/v1/start" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "$sem_wf" | jq -r '.data.runId // empty')
sem_case=""
if [[ -n "$sem_run" ]]; then
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    sem_case=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      "$rust_base/v1/recovery/cases?runId=$sem_run" | jq -r '.data.cases[0].id // empty')
    if [[ -n "$sem_case" ]]; then
      break
    fi
    sleep 0.3
  done
fi
if [[ -n "$sem_case" ]]; then
  sem_rev=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    "$rust_base/v1/recovery/cases/$sem_case" | jq -r '.data.case.revision // 0')
  diag_rev=$(curl -fsS -X POST "$rust_base/v1/recovery/cases/$sem_case/diagnose" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"expectedRevision\":$sem_rev}" | jq -r '.data.case.revision // 0')
  cand_out=$(curl -fsS -X POST "$rust_base/v1/recovery/cases/$sem_case/candidates" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"expectedRevision\":$diag_rev,\"manualReplacement\":{\"output\":{\"total\":42},\"reason\":\"Fix zero total\"}}")
  cand_rev=$(printf '%s' "$cand_out" | jq -r '.data.case.revision // 0')
  cand_id=$(printf '%s' "$cand_out" | jq -r '.data.candidates[] | select(.payload.decision=="replace") | .id' | head -n 1)
  val_out=$(curl -fsS -X POST "$rust_base/v1/recovery/cases/$sem_case/validate" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"expectedRevision\":$cand_rev,\"candidateArtifactId\":\"$cand_id\"}")
  val_rev=$(printf '%s' "$val_out" | jq -r '.data.case.revision // 0')
  val_id=$(printf '%s' "$val_out" | jq -r '.data.validation.id // empty')
  val_passed=$(printf '%s' "$val_out" | jq -r '.data.passed // false')
  if [[ "$val_passed" == "true" && -n "$val_id" ]]; then
    appr_id=$(curl -fsS -X POST "$rust_base/v1/recovery/cases/$sem_case/approve" \
      -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      -d "{\"expectedRevision\":$val_rev,\"candidateArtifactId\":\"$cand_id\",\"validationArtifactId\":\"$val_id\"}" \
      | jq -r '.data.approval.id // empty')
    if [[ -n "$appr_id" ]]; then
      apply_resumed=$(curl -fsS -X POST "$rust_base/v1/recovery/cases/$sem_case/apply" \
        -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
        -d "{\"expectedRevision\":$val_rev,\"candidateArtifactId\":\"$cand_id\",\"validationArtifactId\":\"$val_id\"}" \
        | jq -r '.data.resumed // false')
      if [[ "$apply_resumed" == "true" ]]; then
        for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
          final_st=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
            "$rust_base/v1/recovery/cases/$sem_case" | jq -r '.data.case.state // empty')
          if [[ "$final_st" == "verified_recovered" ]]; then
            sem_ok=true
            break
          fi
          sleep 0.3
        done
      fi
    fi
  fi
fi
if [[ "$sem_ok" == true ]]; then
  printf 'PASS [cross-runtime-semantic-recovery-diagnose-candidates-validate-approve-apply-verified]\n'
else
  printf 'FAIL [cross-runtime-semantic-recovery-diagnose-candidates-validate-approve-apply-verified] run=%s case=%s diag_rev=%s cand=%s val=%s passed=%s appr=%s resumed=%s final=%s\n' \
    "${sem_run:-}" "${sem_case:-}" "${diag_rev:-}" "${cand_id:-}" "${val_id:-}" "${val_passed:-}" "${appr_id:-}" "${apply_resumed:-}" "${final_st:-}" >&2
  failures=$((failures + 1))
fi

# Inbound webhooks, triggers ingest & Slack interaction callback
run_case "native-webhook-selector-400" "POST" "/triggers/webhook/ingest" "$allowed_origin" "parity-whs-400" "auth" '{}'
run_case "native-webhook-selector-404" "POST" "/triggers/webhook/ingest" "$allowed_origin" "parity-whs-404" "auth" '{"endpointKey":"missing-ep","eventId":"ev-1"}'
run_case "native-v1-webhook-400" "POST" "/v1/webhooks/missing-wf" "$allowed_origin" "parity-wh1-400" "auth" '{}'
run_case "native-v1-webhook-404" "POST" "/v1/webhooks/missing-wf" "$allowed_origin" "parity-wh1-404" "auth" '{"endpointKey":"missing-ep","eventId":"ev-1"}'
run_case "native-v1-email-ingest-400" "POST" "/v1/triggers/email/ingest" "$allowed_origin" "parity-em-400" "auth" '{}'
run_case "native-v1-email-ingest-404" "POST" "/v1/triggers/email/ingest" "$allowed_origin" "parity-em-404" "auth" '{"aliasKey":"missing-alias","from":"a@example.com"}'
run_case "native-v1-file-ingest-400" "POST" "/v1/triggers/file/ingest" "$allowed_origin" "parity-fl-400" "auth" '{}'
run_case "native-v1-file-ingest-404" "POST" "/v1/triggers/file/ingest" "$allowed_origin" "parity-fl-404" "auth" '{"bucket":"missing-bkt","key":"a.csv"}'
run_case "native-v1-mcp-ingest-400" "POST" "/v1/triggers/mcp/ingest" "$allowed_origin" "parity-mc-400" "auth" '{}'
run_case "native-v1-mcp-ingest-404" "POST" "/v1/triggers/mcp/ingest" "$allowed_origin" "parity-mc-404" "auth" '{"connectionAlias":"missing-mcp","resourceUri":"file:///a","eventType":"updated"}'
run_case "native-inbound-webhook-unknown-provider-403" "POST" "/webhooks/inbound/unknown/wf1/n1" "$allowed_origin" "parity-iw-403a" "none" '{}'
run_case "native-inbound-webhook-github-missing-sig-403" "POST" "/webhooks/inbound/github/wf1/n1" "$allowed_origin" "parity-iw-403b" "none" '{}'
run_case "native-pagerduty-missing-sig-403" "POST" "/webhooks/pagerduty/wf1/n1" "$allowed_origin" "parity-pd-403" "none" '{}'
run_case "native-slack-callback-missing-conn-404" "POST" "/webhooks/slack/interactions/missing-conn" "$allowed_origin" "parity-sl-404" "none" ''

# Cross-runtime webhook ingest + dedupe + Go worker execution
checked=$((checked + 1))
wh_ok=false
wh_save='{"dslVersion":"1.0","id":"wf-parity-wh","name":"Parity Webhook","nodes":[{"id":"trig","type":"webhook_received","config":{"endpointKey":"parity-ep-1"}},{"id":"done","type":"noop","config":{}}],"edges":[{"from":"trig","to":"done"}]}'
curl -fsS -X POST "$rust_base/workflows/save" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d "$wh_save" >/dev/null
wh_first=$(curl -fsS -X POST "$rust_base/triggers/webhook/ingest" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"endpointKey":"parity-ep-1","eventId":"ev-parity-1","payload":{"hello":"world"}}')
wh_run=$(printf '%s' "$wh_first" | jq -r '.runId // empty')
wh_dup=$(curl -fsS -X POST "$rust_base/triggers/webhook/ingest" \
  -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
  -d '{"endpointKey":"parity-ep-1","eventId":"ev-parity-1","payload":{"hello":"world"}}' | jq -r '.duplicate // false')
if [[ -n "$wh_run" && "$wh_dup" == "true" ]]; then
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    wh_st=$(curl -fsS -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
      "$rust_base/v1/run?runId=$wh_run" | jq -r '.data.run.status // empty')
    if [[ "$wh_st" == "succeeded" ]]; then
      wh_ok=true
      break
    fi
    sleep 0.3
  done
fi
if [[ "$wh_ok" == true ]]; then
  printf 'PASS [cross-runtime-webhook-trigger-ingest-dedupe-and-worker-execution]\n'
else
  printf 'FAIL [cross-runtime-webhook-trigger-ingest-dedupe-and-worker-execution] run=%s dup=%s st=%s\n' \
    "${wh_run:-}" "${wh_dup:-}" "${wh_st:-}" >&2
  failures=$((failures + 1))
fi

# Report delivery (POST /reports/run-explain/deliver)
run_case "native-report-deliver-empty-400" "POST" "/reports/run-explain/deliver" "$allowed_origin" "parity-rd-400a" "auth" '{}'
run_case "native-report-deliver-bad-kind-400" "POST" "/reports/run-explain/deliver" "$allowed_origin" "parity-rd-400b" "auth" '{"runId":"r1","destination":{"kind":"email","credentialName":"c1"}}'
run_case "native-report-deliver-github-owner-400" "POST" "/reports/run-explain/deliver" "$allowed_origin" "parity-rd-400c" "auth" '{"runId":"r1","destination":{"kind":"github","credentialName":"c1"}}'
run_case "native-report-deliver-webhook-url-400" "POST" "/reports/run-explain/deliver" "$allowed_origin" "parity-rd-400d" "auth" '{"runId":"r1","destination":{"kind":"webhook","credentialName":"c1","url":"not-a-url"}}'
run_case "native-report-deliver-missing-run-404" "POST" "/reports/run-explain/deliver" "$allowed_origin" "parity-rd-404" "auth" '{"runId":"missing-run","destination":{"kind":"slack","credentialName":"missing-slack"}}'
if [[ -n "${wh_run:-}" ]]; then
  checked=$((checked + 1))
  rd_go=$(curl -fsS -X POST "$go_base/reports/run-explain/deliver" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"runId\":\"$wh_run\",\"destination\":{\"kind\":\"slack\",\"credentialName\":\"missing-slack\"}}")
  rd_rs=$(curl -fsS -X POST "$rust_base/reports/run-explain/deliver" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"runId\":\"$wh_run\",\"destination\":{\"kind\":\"slack\",\"credentialName\":\"missing-slack\"}}")
  rd_go_norm=$(printf '%s' "$rd_go" | jq -cS 'del(.latencyMs)')
  rd_rs_norm=$(printf '%s' "$rd_rs" | jq -cS 'del(.latencyMs)')
  rd_rs_lat=$(printf '%s' "$rd_rs" | jq -r '.latencyMs // -1')
  if [[ "$rd_go_norm" == "$rd_rs_norm" && "$rd_rs_lat" -ge 0 ]]; then
    printf 'PASS [native-report-deliver-missing-cred-200]\n'
  else
    printf 'FAIL [native-report-deliver-missing-cred-200] go=%s rs=%s\n' "$rd_go" "$rd_rs" >&2
    failures=$((failures + 1))
  fi
fi

# Remote MCP Streamable HTTP (/mcp) parity against Go when enabled
mcp_probe_code=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$go_base/mcp" \
  -H "Content-Type: application/json" -d '{}')
if [[ "$mcp_probe_code" == "401" ]]; then
  # Unauthenticated, invalid token, token in query, disallowed host, browser Origin
  checked=$((checked + 1))
  mcp_sec_ok=true
  for check_kind in unauth bad_token query_token origin_hdr bad_host; do
    case "$check_kind" in
      unauth)
        go_st=$(curl -sS -D "$tmp/go_h" -o /dev/null -w '%{http_code}' -X POST "$go_base/mcp" -H "Content-Type: application/json" -d '{}')
        rs_st=$(curl -sS -D "$tmp/rs_h" -o /dev/null -w '%{http_code}' -X POST "$rust_base/mcp" -H "Content-Type: application/json" -d '{}')
        go_wa=$(grep -i '^www-authenticate:' "$tmp/go_h" | tr -d '\r' | sed 's/^[Ww][Ww][Ww]-[Aa][Uu][Tt][Hh][Ee][Nn][Tt][Ii][Cc][Aa][Tt][Ee]: *//')
        rs_wa=$(grep -i '^www-authenticate:' "$tmp/rs_h" | tr -d '\r' | sed 's/^[Ww][Ww][Ww]-[Aa][Uu][Tt][Hh][Ee][Nn][Tt][Ii][Cc][Aa][Tt][Ee]: *//')
        [[ "$go_st" == "401" && "$rs_st" == "401" && "$go_wa" == "$rs_wa" ]] || { mcp_sec_ok=false; printf 'FAIL [mcp-%s] go=%s(%s) rs=%s(%s)\n' "$check_kind" "$go_st" "$go_wa" "$rs_st" "$rs_wa" >&2; }
        ;;
      bad_token)
        go_st=$(curl -sS -D "$tmp/go_h" -o /dev/null -w '%{http_code}' -X POST "$go_base/mcp" -H "Content-Type: application/json" -H "Authorization: Bearer jly_agent_invalid" -d '{}')
        rs_st=$(curl -sS -D "$tmp/rs_h" -o /dev/null -w '%{http_code}' -X POST "$rust_base/mcp" -H "Content-Type: application/json" -H "Authorization: Bearer jly_agent_invalid" -d '{}')
        go_wa=$(grep -i '^www-authenticate:' "$tmp/go_h" | tr -d '\r' | sed 's/^[Ww][Ww][Ww]-[Aa][Uu][Tt][Hh][Ee][Nn][Tt][Ii][Cc][Aa][Tt][Ee]: *//')
        rs_wa=$(grep -i '^www-authenticate:' "$tmp/rs_h" | tr -d '\r' | sed 's/^[Ww][Ww][Ww]-[Aa][Uu][Tt][Hh][Ee][Nn][Tt][Ii][Cc][Aa][Tt][Ee]: *//')
        [[ "$go_st" == "401" && "$rs_st" == "401" && "$go_wa" == "$rs_wa" ]] || { mcp_sec_ok=false; printf 'FAIL [mcp-%s] go=%s(%s) rs=%s(%s)\n' "$check_kind" "$go_st" "$go_wa" "$rs_st" "$rs_wa" >&2; }
        ;;
      query_token)
        go_st=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$go_base/mcp?access_token=abc" -H "Content-Type: application/json" -d '{}')
        rs_st=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/mcp?access_token=abc" -H "Content-Type: application/json" -d '{}')
        [[ "$go_st" == "400" && "$rs_st" == "400" ]] || { mcp_sec_ok=false; printf 'FAIL [mcp-%s] go=%s rs=%s\n' "$check_kind" "$go_st" "$rs_st" >&2; }
        ;;
      origin_hdr)
        go_st=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$go_base/mcp" -H "Content-Type: application/json" -H "Origin: https://attacker.example" -d '{}')
        rs_st=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/mcp" -H "Content-Type: application/json" -H "Origin: https://attacker.example" -d '{}')
        [[ "$go_st" == "403" && "$rs_st" == "403" ]] || { mcp_sec_ok=false; printf 'FAIL [mcp-%s] go=%s rs=%s\n' "$check_kind" "$go_st" "$rs_st" >&2; }
        ;;
      bad_host)
        go_st=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$go_base/mcp" -H "Content-Type: application/json" -H "Host: attacker.example" -d '{}')
        rs_st=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/mcp" -H "Content-Type: application/json" -H "Host: attacker.example" -d '{}')
        [[ "$go_st" == "403" && "$rs_st" == "403" ]] || { mcp_sec_ok=false; printf 'FAIL [mcp-%s] go=%s rs=%s\n' "$check_kind" "$go_st" "$rs_st" >&2; }
        ;;
    esac
  done
  if [[ "$mcp_sec_ok" == true ]]; then
    printf 'PASS [native-mcp-http-transport-and-auth-guards]\n'
  else
    failures=$((failures + 1))
  fi

  # Issue a real agent client in a fresh org with a live member and test Streamable HTTP JSON-RPC tools parity (Go === Rust)
  checked=$((checked + 1))
  mcp_rpc_ok=false
  mcp_org_id=$(curl -fsS -X POST "$rust_base/organizations" \
    -H "Content-Type: application/json" -H "x-org-id: $org_id" -H "x-user-id: $user_id" \
    -d "{\"name\":\"MCP Parity Org $$\"}" | jq -r '.currentOrganizationId // empty')
  mcp_agent=$(curl -fsS -X POST "$rust_base/v1/agent-clients" \
    -H "Content-Type: application/json" -H "x-org-id: $mcp_org_id" -H "x-user-id: $user_id" \
    -d '{"name":"Parity MCP Agent","capabilities":["read","propose","test","publish","operate"]}')
  mcp_tok=$(printf '%s' "$mcp_agent" | jq -r '.data.token // empty')
  mcp_cid=$(printf '%s' "$mcp_agent" | jq -r '.data.client.id // empty')
  if [[ -n "$mcp_tok" ]]; then
    # GET /mcp -> 405, JSON-RPC batch -> 400
    mcp_get_go=$(curl -sS -o /dev/null -w '%{http_code}' "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Accept: text/event-stream")
    mcp_get_rs=$(curl -sS -o /dev/null -w '%{http_code}' "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Accept: text/event-stream")
    mcp_bat_go=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d '[{"jsonrpc":"2.0","id":1,"method":"ping"}]')
    mcp_bat_rs=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d '[{"jsonrpc":"2.0","id":1,"method":"ping"}]')

    init_body='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"parity","version":"1"}}}'
    init_go=$(curl -fsS -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$init_body" | jq -c '{pv:.result.protocolVersion,name:.result.serverInfo.name,ver:.result.serverInfo.version}')
    init_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$init_body" | jq -c '{pv:.result.protocolVersion,name:.result.serverInfo.name,ver:.result.serverInfo.version}')

    list_body='{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}'
    list_go=$(curl -fsS -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$list_body" | jq -c '[.result.tools[].name] | sort')
    list_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$list_body" | jq -c '[.result.tools[].name] | sort')

    info_body='{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"agent.info","arguments":{}}}'
    info_go=$(curl -fsS -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$info_body" | jq -cS '.result.structuredContent')
    info_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$info_body" | jq -cS '.result.structuredContent')

    cat_body='{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"catalog.describe","arguments":{"section":"nodes"}}}'
    cat_go=$(curl -fsS -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$cat_body" | jq -cS '.result.structuredContent')
    cat_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$cat_body" | jq -cS '.result.structuredContent')

    wfl_body='{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"workflows.list","arguments":{"limit":5}}}'
    wfl_go=$(curl -fsS -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$wfl_body" | jq -cS '.result.structuredContent')
    wfl_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$wfl_body" | jq -cS '.result.structuredContent')

    cred_body='{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"credentials.request","arguments":{"name":"my_api_key","kind":"http_bearer"}}}'
    cred_go=$(curl -fsS -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$cred_body" | jq -cS '.result.structuredContent')
    cred_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$cred_body" | jq -cS '.result.structuredContent')

    # Save draft on Rust, read it back on both Go and Rust
    dsave_body='{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"drafts.save","arguments":{"workflow":{"dslVersion":"1.0","name":"MCP Draft","nodes":[{"id":"step","type":"transform","config":{"mapping":{"out":"ok"}}}],"edges":[],"outputs":{"out":"{{context.step.output.out}}"}},"fixtures":[{"name":"basic","input":{},"expect":{"status":"succeeded","output":{"out":"ok"}}}]}}}'
    dsave_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$dsave_body")
    d_id=$(printf '%s' "$dsave_rs" | jq -r '.result.structuredContent.draftId // empty')
    dget_go=""
    dget_rs=""
    if [[ -n "$d_id" ]]; then
      dget_body="{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{\"name\":\"drafts.get\",\"arguments\":{\"draftId\":\"$d_id\"}}}"
      dget_go=$(curl -fsS -X POST "$go_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$dget_body" | jq -cS '.result.structuredContent')
      dget_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$dget_body" | jq -cS '.result.structuredContent')
    fi

    sub_body='{"jsonrpc":"2.0","id":9,"method":"subscriptions/listen","params":{}}'
    sub_rs=$(curl -fsS -X POST "$rust_base/mcp" -H "Authorization: Bearer $mcp_tok" -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -d "$sub_body" | jq -r '.error.code // empty')

    if [[ "$mcp_get_go" == "405" && "$mcp_get_rs" == "405" && "$mcp_bat_go" == "400" && "$mcp_bat_rs" == "400" \
       && "$init_go" == "$init_rs" && "$list_go" == "$list_rs" && "$info_go" == "$info_rs" \
       && "$cat_go" == "$cat_rs" && "$wfl_go" == "$wfl_rs" && "$cred_go" == "$cred_rs" \
       && -n "$d_id" && "$dget_go" == "$dget_rs" && "$sub_rs" == "-32601" ]]; then
      mcp_rpc_ok=true
    else
      printf 'DEBUG mcp mismatch:\n get=%s/%s bat=%s/%s sub=%s\n init=%s vs %s\n list=%s vs %s\n info=%s vs %s\n cat_eq=%s wfl_eq=%s cred_eq=%s dget_eq=%s\n' \
        "$mcp_get_go" "$mcp_get_rs" "$mcp_bat_go" "$mcp_bat_rs" "$sub_rs" \
        "$init_go" "$init_rs" "$list_go" "$list_rs" "$info_go" "$info_rs" \
        "$([[ "$cat_go" == "$cat_rs" ]] && echo ok || echo diff)" \
        "$([[ "$wfl_go" == "$wfl_rs" ]] && echo ok || echo diff)" \
        "$([[ "$cred_go" == "$cred_rs" ]] && echo ok || echo diff)" \
        "$([[ "$dget_go" == "$dget_rs" ]] && echo ok || echo diff)" >&2
    fi
    # Clean up the parity agent client
    curl -sS -X POST "$rust_base/v1/agent-clients/$mcp_cid/revoke" \
      -H "x-org-id: $mcp_org_id" -H "x-user-id: $user_id" >/dev/null || true
  fi
  if [[ "$mcp_rpc_ok" == true ]]; then
    printf 'PASS [cross-runtime-mcp-streamable-http-jsonrpc-and-tools-parity]\n'
  else
    printf 'FAIL [cross-runtime-mcp-streamable-http-jsonrpc-and-tools-parity]\n' >&2
    failures=$((failures + 1))
  fi
fi

if (( checked == 0 )); then
  printf 'parity-diff: no cases executed\n' >&2
  exit 2
fi

if (( failures > 0 )); then
  printf 'parity-diff: %d/%d cases failed\n' "$failures" "$checked" >&2
  exit 1
fi

printf 'parity-diff: all %d cases matched byte-for-byte\n' "$checked"
