#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
pnpm_command=${PNPM:-pnpm --ignore-workspace}

if [ -f "$root/.env" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in ''|'#'*) continue ;; esac
    key=${line%%=*}
    value=${line#*=}
    case "$key" in *[!A-Za-z0-9_]*|'') continue ;; esac
    if [ -z "$(eval "printf %s \"\${$key+x}\"")" ]; then
      case "$value" in
        \"*\") value=${value#\"}; value=${value%\"} ;;
        \'*\') value=${value#\'}; value=${value%\'} ;;
      esac
      export "$key=$value"
    fi
  done < "$root/.env"
fi

if [ -z "${JANUSLY_CREDENTIAL_MASTER_KEY:-}" ] && [ -z "${JANUSLY_CREDENTIAL_MASTER_KEY_FILE:-}" ]; then
  dev_key_file="$root/.dev/credential-master-key"
  if [ ! -s "$dev_key_file" ]; then
    mkdir -p "$root/.dev"
    umask_prev=$(umask); umask 177
    openssl rand -hex 32 > "$dev_key_file" 2>/dev/null \
      || od -vAn -N32 -tx1 /dev/urandom | tr -d ' \n' > "$dev_key_file"
    umask "$umask_prev"
  fi
  export JANUSLY_CREDENTIAL_MASTER_KEY_FILE="$dev_key_file"
fi

public_port=${JANUSLY_PORT:-3001}
go_port=${JANUSLY_GO_UPSTREAM_PORT:-13001}

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  kill "${rust_pid:-}" "${go_pid:-}" "${web_pid:-}" 2>/dev/null || true
  wait "${rust_pid:-}" "${go_pid:-}" "${web_pid:-}" 2>/dev/null || true
  exit "$status"
}
trap cleanup EXIT INT TERM

export JANUSLY_HTTP_HOST="${JANUSLY_HTTP_HOST:-127.0.0.1}"

(cd "$root" && exec env JANUSLY_HTTP_HOST=127.0.0.1 JANUSLY_PORT="$go_port" go run ./cmd/api) &
go_pid=$!

(cd "$root/rust" && exec env JANUSLY_PORT="$public_port" JANUSLY_GO_UPSTREAM_URL="http://127.0.0.1:$go_port" cargo run -p janusly-server) &
rust_pid=$!

(cd "$root/web" && exec $pnpm_command dev --host 127.0.0.1) &
web_pid=$!

printf 'Janusly Rust front-door: http://127.0.0.1:%s\n' "$public_port"
printf 'Janusly Go upstream:     http://127.0.0.1:%s\n' "$go_port"
printf 'Janusly web:             http://127.0.0.1:5173\n'

while :; do
  for pid in "$go_pid" "$rust_pid" "$web_pid"; do
    if ! kill -0 "$pid" 2>/dev/null; then
      set +e
      wait "$pid"
      status=$?
      set -e
      exit "$status"
    fi
  done
  sleep 1
done
