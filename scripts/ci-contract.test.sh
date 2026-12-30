#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/janusly-ci-test.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
bash -n "$root/scripts/ci-changes.sh" "$root/scripts/ci-gate.sh"
tcp_healthchecks=$(grep -Fc -- '--health-cmd "pg_isready -h 127.0.0.1 -p 5432 -U janusly -d janusly"' "$root/.github/workflows/ci.yml" || true)
[[ "$tcp_healthchecks" -ge 1 ]] || { printf 'CI PostgreSQL services must probe the final TCP listener\n' >&2; exit 1; }

check_rust_version_sync() {
  local toolchain=$1 dockerfile=$2 readme=$3
  local tc_ver docker_ver readme_ver
  tc_ver=$(sed -nE 's/^channel[[:space:]]*=[[:space:]]*"([0-9]+\.[0-9]+\.[0-9]+)"/\1/p' "$toolchain" | head -n1)
  docker_ver=$(awk '
    toupper($1) == "FROM" {
      idx = 2
      while (idx <= NF && $idx ~ /^--/) idx++
      img = $idx
      if (img ~ /^rust:/) {
        sub(/^rust:/, "", img)
        sub(/@.*/, "", img)
        sub(/-.*/, "", img)
        print img
        exit
      }
    }
  ' "$dockerfile")
  readme_ver=$(awk '/^- Rust [0-9]+\.[0-9]+\.[0-9]+$/ { print $3; exit }' "$readme")
  [[ -n "$tc_ver" ]] || { printf 'missing Rust version in %s\n' "$toolchain" >&2; return 1; }
  [[ "$docker_ver" == "$tc_ver" ]] || { printf 'Dockerfile Rust version (%s) != rust-toolchain.toml (%s)\n' "$docker_ver" "$tc_ver" >&2; return 1; }
  [[ "$readme_ver" == "$tc_ver" ]] || { printf 'README Rust version (%s) != rust-toolchain.toml (%s)\n' "$readme_ver" "$tc_ver" >&2; return 1; }
}

# The README holds the floor; the manifests, the lockfile and the images must agree with it.
check_node_version_sync() {
  local dir=$1 line floor f got
  line=$(<"$dir/.nvmrc")
  [[ "$line" =~ ^[0-9]+$ ]] || { printf '.nvmrc must name a Node line, got %s\n' "$line" >&2; return 1; }
  got=$(<"$dir/web/.node-version")
  [[ "$got" == "$line" ]] || { printf 'web/.node-version (%s) != .nvmrc (%s)\n' "$got" "$line" >&2; return 1; }
  floor=$(sed -nE "s/^- Node\\.js $line LTS, ($line\\.[0-9]+\\.[0-9]+) or newer.*/\\1/p" "$dir/README.md")
  [[ "$floor" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { printf 'README.md must state one Node %s floor, got (%s)\n' "$line" "$floor" >&2; return 1; }
  for f in web/package.json website/package.json website/package-lock.json; do
    got=$(jq -r '(.packages[""] // .).engines.node // ""' "$dir/$f")
    [[ "$got" == ">=$floor <$((line + 1))" ]] || { printf '%s engines.node (%s) != >=%s <%s\n' "$f" "$got" "$floor" "$((line + 1))" >&2; return 1; }
    got=$(jq -r '(.packages[""] // .).devDependencies["@types/node"] // ""' "$dir/$f")
    [[ "${got#^}" == "$line".* ]] || { printf '%s @types/node (%s) is not on line %s\n' "$f" "$got" "$line" >&2; return 1; }
  done
  for f in Dockerfile scripts/agent-cycle/Dockerfile; do
    got=$(awk 'toupper($1) == "FROM" {
      i = 2; while (i <= NF && $i ~ /^--/) i++
      if ($i ~ /^node:/) { sub(/^node:/, "", $i); sub(/[.@-].*/, "", $i); print $i }
    }' "$dir/$f" | sort -u)
    [[ "$got" == "$line" ]] || { printf '%s Node images (%s) are not all on line %s\n' "$f" "$got" "$line" >&2; return 1; }
  done
}

check_dependabot_node_ignores() {
  local file=$1 eco ignored
  for eco in docker:node npm:@types/node; do
    local want
    want=$(grep -Fc -- "package-ecosystem: \"${eco%%:*}\"" "$file" || true)
    ignored=$(grep -Fc -- "dependency-name: \"${eco#*:}\"" "$file" || true)
    [[ "$want" -gt 0 && "$ignored" == "$want" ]] || {
      printf 'dependabot %s entries (%s) must each ignore %s (%s)\n' "${eco%%:*}" "$want" "${eco#*:}" "$ignored" >&2
      return 1
    }
  done
}

check_dockerfile_digests() {
  local dockerfile=$1
  awk '
    toupper($1) == "FROM" {
      idx = 2
      while (idx <= NF && $idx ~ /^--/) idx++
      img = $idx
      if (!(tolower(img) in stages)) {
        external++
        if (!match(img, /@sha256:[0-9a-f]+$/) || RLENGTH != 72) {
          printf "unpinned FROM in %s:%d: %s\n", FILENAME, FNR, img > "/dev/stderr"
          bad = 1
        }
      }
      if (toupper($(idx + 1)) == "AS" && $(idx + 2) != "") {
        stages[tolower($(idx + 2))] = 1
      }
    }
    END {
      if (bad || external == 0) exit 1
    }
  ' "$dockerfile"
}

check_rust_version_sync "$root/rust/rust-toolchain.toml" "$root/Dockerfile" "$root/README.md"
check_node_version_sync "$root"
check_dependabot_node_ignores "$root/.github/dependabot.yml"
check_dockerfile_digests "$root/Dockerfile"
check_dockerfile_digests "$root/scripts/agent-cycle/Dockerfile"

# Negative and positive fixtures for Rust-version sync and digest pinning.
mkdir -p "$tmp/contracts"
printf '[toolchain]\nchannel = "1.101.0"\n' > "$tmp/contracts/rust-toolchain.toml"
printf 'FROM rust:1.101.0-trixie@sha256:%064d AS rust-build\n' 0 > "$tmp/contracts/Dockerfile.ok"
printf 'FROM rust:1.95.0-trixie@sha256:%064d AS rust-build\n' 0 > "$tmp/contracts/Dockerfile.mismatch"
printf 'FROM rust:1.101.0-trixie AS rust-build\n' > "$tmp/contracts/Dockerfile.unpinned"
printf 'FROM node:26-bookworm@sha256:%064d AS web-deps\nFROM web-deps AS web-build\n' 0 > "$tmp/contracts/Dockerfile.multistage"
printf 'FROM web-deps AS web-build\n' > "$tmp/contracts/Dockerfile.forward_alias"
printf '## Requirements\n\n- Rust 1.101.0\n' > "$tmp/contracts/README.ok"
printf '## Requirements\n\n- Rust 1.95.0\n' > "$tmp/contracts/README.mismatch"

check_rust_version_sync "$tmp/contracts/rust-toolchain.toml" "$tmp/contracts/Dockerfile.ok" "$tmp/contracts/README.ok"
if check_rust_version_sync "$tmp/contracts/rust-toolchain.toml" "$tmp/contracts/Dockerfile.mismatch" "$tmp/contracts/README.ok" 2>/dev/null; then
  echo 'Dockerfile Rust version mismatch passed' >&2; exit 1
fi
if check_rust_version_sync "$tmp/contracts/rust-toolchain.toml" "$tmp/contracts/Dockerfile.ok" "$tmp/contracts/README.mismatch" 2>/dev/null; then
  echo 'README Rust version mismatch passed' >&2; exit 1
fi
check_dockerfile_digests "$tmp/contracts/Dockerfile.multistage"
if check_dockerfile_digests "$tmp/contracts/Dockerfile.unpinned" 2>/dev/null; then
  echo 'unpinned FROM with AS passed' >&2; exit 1
fi
if check_dockerfile_digests "$tmp/contracts/Dockerfile.forward_alias" 2>/dev/null; then
  echo 'undeclared stage alias passed' >&2; exit 1
fi

printf 'updates:\n  - package-ecosystem: "docker"\n    ignore:\n      - dependency-name: "node"\n  - package-ecosystem: "npm"\n    ignore:\n      - dependency-name: "@types/node"\n' > "$tmp/contracts/dependabot.ok"
printf 'updates:\n  - package-ecosystem: "docker"\n  - package-ecosystem: "npm"\n' > "$tmp/contracts/dependabot.bad"
check_dependabot_node_ignores "$tmp/contracts/dependabot.ok"
if check_dependabot_node_ignores "$tmp/contracts/dependabot.bad" 2>/dev/null; then
  echo 'dependabot without node ignores passed' >&2; exit 1
fi

write_node_tree() {
  local dir=$1 manifest='"engines":{"node":">=26.1.0 <27"},"devDependencies":{"@types/node":"^26.1.0"}'
  rm -rf "$dir"
  mkdir -p "$dir/web" "$dir/website" "$dir/scripts/agent-cycle"
  printf '26\n' | tee "$dir/.nvmrc" > "$dir/web/.node-version"
  printf -- '- Node.js 26 LTS, 26.1.0 or newer\n' > "$dir/README.md"
  printf '{%s}\n' "$manifest" | tee "$dir/web/package.json" > "$dir/website/package.json"
  printf '{"packages":{"":{%s}}}\n' "$manifest" > "$dir/website/package-lock.json"
  printf 'FROM node:26-trixie AS deps\nFROM deps AS build\n' | tee "$dir/Dockerfile" > "$dir/scripts/agent-cycle/Dockerfile"
}
expect_node_sync_fail() {
  local label=$1 file=$2 content=$3 err
  write_node_tree "$tmp/contracts/node"
  printf '%s\n' "$content" > "$tmp/contracts/node/$file"
  if err=$(check_node_version_sync "$tmp/contracts/node" 2>&1); then echo "$label passed" >&2; exit 1; fi
  [[ "$err" == "$file "* ]] || { printf '%s failed for another reason: %s\n' "$label" "$err" >&2; exit 1; }
}
stale='"engines":{"node":">=26.0.0 <27"},"devDependencies":{"@types/node":"^26.1.0"}'
write_node_tree "$tmp/contracts/node"
check_node_version_sync "$tmp/contracts/node"
expect_node_sync_fail 'stale web/.node-version' web/.node-version 24
expect_node_sync_fail 'README without a floor' README.md '- Rust 1.101.0'
expect_node_sync_fail 'README on another line' README.md '- Node.js 24 LTS, 26.1.0 or newer'
expect_node_sync_fail 'web engines drift' web/package.json "{$stale}"
expect_node_sync_fail 'website engines drift' website/package.json "{$stale}"
expect_node_sync_fail 'website lockfile engines drift' website/package-lock.json "{\"packages\":{\"\":{$stale}}}"
expect_node_sync_fail '@types/node on another line' web/package.json '{"engines":{"node":">=26.1.0 <27"},"devDependencies":{"@types/node":"24.1.0"}}'
expect_node_sync_fail 'agent-cycle image on another line' scripts/agent-cycle/Dockerfile 'FROM node:24-trixie-slim'
expect_node_sync_fail 'one Node stage on another line' Dockerfile $'FROM node:26-trixie AS deps\nFROM node:24-trixie AS build'

git init -q "$tmp/repo"
cd "$tmp/repo"
git config user.name 'CI fixture'
git config user.email 'ci-fixture@example.invalid'
git -c commit.gpgsign=false commit --allow-empty -qm baseline
base=$(git rev-parse HEAD)

check_paths() {
  local expected=$1 path actual
  shift
  git rm -qr --ignore-unmatch .
  for path in "$@"; do mkdir -p "$(dirname "$path")"; printf 'fixture\n' > "$path"; done
  git add .
  git -c commit.gpgsign=false commit --allow-empty -qm fixture
  actual=$(bash "$root/scripts/ci-changes.sh" "$base" "$(git rev-parse HEAD)" | tr '\n' ' ')
  [[ "$actual" == "$expected" ]] || { printf 'classification: %s != %s\n' "$actual" "$expected" >&2; exit 1; }
}
check_paths 'web=true rust=false website=false product=true ' web/src/read.ts
check_paths 'web=false rust=true website=false product=true ' rust/crates/janusly-server/src/dag_engine.rs
check_paths 'web=false rust=true website=false product=true ' db/migrations/00001_baseline.sql
check_paths 'web=false rust=false website=false product=false ' docs/guide.md README.md
check_paths 'web=false rust=false website=false product=false ' scripts/agent-cycle/cycle.py scripts/agent-cycle/fakes/claude
check_paths 'web=false rust=false website=true product=false ' website/src/content/about.md
check_paths 'web=false rust=false website=true product=false ' .github/workflows/website-check.yml
check_paths 'web=false rust=false website=true product=false ' .github/workflows/deploy-website.yml
check_paths 'web=true rust=true website=false product=true ' contract/openapi.json
check_paths 'web=true rust=true website=false product=true ' contract/testdata/shared_expression_cases.json
check_paths 'web=true rust=true website=false product=true ' contract/testdata/console-wire.json
check_paths 'web=true rust=true website=false product=true ' assets/templates.json
check_paths 'web=true rust=true website=true product=true ' scripts/test-e2e.sh
check_paths 'web=true rust=true website=true product=true ' .github/workflows/ci.yml
check_paths 'web=true rust=true website=true product=true ' unknown-input
check_paths 'web=true rust=false website=true product=true ' web/src/read.ts website/package.json
check_paths 'web=true rust=false website=false product=true ' $'web/src/line\nbreak.ts'
# Deletion and cross-owner rename must still run the lane of the removed input.
old=$(git rev-parse HEAD)
git rm -qr .
mkdir -p docs; printf 'fixture\n' > docs/moved.md
git add .; git -c commit.gpgsign=false commit --allow-empty -qm move
actual=$(bash "$root/scripts/ci-changes.sh" "$old" "$(git rev-parse HEAD)")
grep -qx 'web=true' <<< "$actual"
head=$(git rev-parse HEAD)
for missing in '' 0000000000000000000000000000000000000000; do
  [[ $(bash "$root/scripts/ci-changes.sh" "$missing" "$head" | grep -c '=true') == 4 ]]
done
[[ $(bash "$root/scripts/ci-changes.sh" "$head" "$head" | grep -c '=false') == 4 ]]
if bash "$root/scripts/ci-changes.sh" "$base" bad-head >/dev/null 2>&1; then echo 'invalid head passed' >&2; exit 1; fi

# A diff execution error must not be mistaken for an empty diff.
real_git=$(command -v git)
mkdir "$tmp/bin"
cat > "$tmp/bin/git" <<'GIT'
#!/usr/bin/env bash
if [[ $1 == diff ]]; then exit 9; fi
exec "$CI_FIXTURE_REAL_GIT" "$@"
GIT
chmod +x "$tmp/bin/git"
if CI_FIXTURE_REAL_GIT="$real_git" PATH="$tmp/bin:$PATH" bash "$root/scripts/ci-changes.sh" "$base" "$head" >/dev/null 2>&1; then
  echo 'git diff failure passed' >&2; exit 1
fi

# Exercise every flag combination and every failing/skipped/missing lane result.
for web in true false; do for rust in true false; do for website in true false; do
  product=false
  if [[ "$web" == true || "$rust" == true ]]; then product=true; fi
  needs=$(jq -n --arg web "$web" --arg rust "$rust" --arg website "$website" --arg product "$product" '
    {changes:{result:"success",outputs:{web:$web,rust:$rust,website:$website,product:$product}}} +
    ({frontend:$web,"backend-checks":$rust,backend:$rust,integration:$rust,"e2e-image":$product,e2e:$product,website:$website} |
      with_entries(.value = {result:(if .value == "true" then "success" else "skipped" end)}))')
  NEEDS_JSON="$needs" bash "$root/scripts/ci-gate.sh" >/dev/null
  for job in changes frontend backend-checks backend integration e2e-image e2e website; do
    for result in failure cancelled missing skipped success; do
      [[ $(jq -r --arg job "$job" '.[$job].result' <<< "$needs") == "$result" ]] && continue
      broken=$(jq --arg job "$job" --arg result "$result" '.[$job].result = $result' <<< "$needs")
      if NEEDS_JSON="$broken" bash "$root/scripts/ci-gate.sh" >/dev/null 2>&1; then
        echo "gate accepted $job=$result" >&2; exit 1
      fi
    done
  done
  for key in web rust website product; do
    broken=$(jq --arg key "$key" 'del(.changes.outputs[$key])' <<< "$needs")
    if NEEDS_JSON="$broken" bash "$root/scripts/ci-gate.sh" >/dev/null 2>&1; then echo "missing $key passed" >&2; exit 1; fi
  done
  broken=$(jq '.changes.outputs.product = (if .changes.outputs.product == "true" then "false" else "true" end)' <<< "$needs")
  if NEEDS_JSON="$broken" bash "$root/scripts/ci-gate.sh" >/dev/null 2>&1; then echo 'inconsistent product passed' >&2; exit 1; fi
done; done; done
printf 'CI classification and fail-closed gate fixtures passed\n'
