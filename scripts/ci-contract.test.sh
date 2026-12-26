#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/janusly-ci-test.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
bash -n "$root/scripts/ci-changes.sh" "$root/scripts/ci-gate.sh"
tcp_healthchecks=$(grep -Fc -- '--health-cmd "pg_isready -h 127.0.0.1 -p 5432 -U janusly -d janusly"' "$root/.github/workflows/ci.yml" || true)
[[ "$tcp_healthchecks" == 2 ]] || { printf 'CI PostgreSQL services must probe the final TCP listener\n' >&2; exit 1; }

check_go_version_sync() {
  local go_mod=$1 dockerfile=$2 readme=$3
  local mod_ver docker_ver readme_ver
  mod_ver=$(awk '
    /^toolchain go[0-9]+\.[0-9]+\.[0-9]+$/ { sub(/^toolchain go/, ""); toolchain = $0 }
    /^go [0-9]+\.[0-9]+\.[0-9]+$/ { directive = $2 }
    END { print (toolchain != "" ? toolchain : directive) }
  ' "$go_mod")
  docker_ver=$(awk '
    toupper($1) == "FROM" {
      idx = 2
      while (idx <= NF && $idx ~ /^--/) idx++
      img = $idx
      if (img ~ /^golang:/) {
        sub(/^golang:/, "", img)
        sub(/@.*/, "", img)
        sub(/-.*/, "", img)
        print img
        exit
      }
    }
  ' "$dockerfile")
  readme_ver=$(awk '/^- Go [0-9]+\.[0-9]+\.[0-9]+$/ { print $3; exit }' "$readme")
  [[ -n "$mod_ver" ]] || { printf 'missing Go version in %s\n' "$go_mod" >&2; return 1; }
  [[ "$docker_ver" == "$mod_ver" ]] || { printf 'Dockerfile Go version (%s) != go.mod toolchain (%s)\n' "$docker_ver" "$mod_ver" >&2; return 1; }
  [[ "$readme_ver" == "$mod_ver" ]] || { printf 'README Go version (%s) != go.mod toolchain (%s)\n' "$readme_ver" "$mod_ver" >&2; return 1; }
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

check_workflow_setup_go() {
  local wf_dir=$1 count
  count=$(find "$wf_dir" -maxdepth 1 -type f \( -name '*.yml' -o -name '*.yaml' \) -exec awk '
    function finish_step() {
      if (is_go) {
        if (job == "go-rc") {
          rc_steps++
          if (!has_ver) { print "RC_BAD_GO_VERSION:" step_file ":" step_line > "/dev/stderr"; bad = 1 }
        } else {
          count++
          if (!has_file) { print "MISSING_FILE:" step_file ":" step_line > "/dev/stderr"; bad = 1 }
        }
      }
      is_go = 0; has_file = 0; has_ver = 0
    }
    function finish_job() {
      finish_step()
      if (job == "go-rc" && !rc_advisory) { print "RC_NOT_ADVISORY:" job_file ":" job_line > "/dev/stderr"; bad = 1 }
      if (job == "go-rc" && !rc_steps) { print "RC_NO_SETUP_GO:" job_file ":" job_line > "/dev/stderr"; bad = 1 }
      job = ""; rc_advisory = 0; rc_steps = 0; in_needs = 0
    }
    FNR == 1 { finish_job(); step_ind = -1; in_jobs = 0 }
    /^jobs:[[:space:]]*$/ { in_jobs = 1; next }
    /^[^[:space:]#]/ { finish_job(); step_ind = -1; in_jobs = 0 }
    in_jobs && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ {
      finish_job()
      step_ind = -1
      job = $1
      sub(/:$/, "", job)
      job_file = FILENAME
      job_line = FNR
      next
    }
    in_jobs && job != "" && /^    [A-Za-z0-9_-]+:/ { in_needs = ($0 ~ /^    needs:/) }
    in_jobs && job == "go-rc" && /^    continue-on-error:[[:space:]]*true([[:space:]]|$)/ { rc_advisory = 1 }
    in_jobs && in_needs && !/^[[:space:]]*#/ && $0 ~ /(^|[^A-Za-z0-9_-])go-rc([^A-Za-z0-9_-]|$)/ {
      print "NEEDS_GO_RC:" job ":" FILENAME ":" FNR > "/dev/stderr"
      bad = 1
    }
    /^[[:space:]]*-[[:space:]]/ {
      match($0, /^[[:space:]]*/)
      if (step_ind < 0 || RLENGTH <= step_ind) { finish_step(); step_ind = RLENGTH; step_file = FILENAME; step_line = FNR }
    }
    /^[[:space:]]*(-[[:space:]]+)?uses:[[:space:]]*actions\/setup-go@/ { is_go = 1 }
    /^[[:space:]]*(-[[:space:]]+)?go-version-file:[[:space:]]*go\.mod([[:space:]]|$)/ { has_file = 1 }
    /^[[:space:]]*(-[[:space:]]+)?go-version:[[:space:]]*/ {
      if (job == "go-rc") {
        v = $0
        sub(/^[[:space:]]*(-[[:space:]]+)?go-version:[[:space:]]*/, "", v)
        gsub(/["\047[:space:]]/, "", v)
        if (v ~ /^[0-9]+\.[0-9]+\.[0-9]+-(rc\.[0-9]+|beta\.[0-9]+|0)$/) has_ver = 1
      } else {
        print "HARDCODED_GO_VERSION:" FILENAME ":" FNR > "/dev/stderr"
        bad = 1
      }
    }
    END {
      finish_job()
      if (bad) exit 1
      print count + 0
    }
  ' {} +) || return 1
  [[ "$count" -gt 0 ]] || { printf 'no setup-go steps found in %s\n' "$wf_dir" >&2; return 1; }
}

check_lint_floor() {
  local makefile=$1 workflow=$2 want have
  want=$(sed -n 's/^GOLANGCI_LINT_MIN := //p' "$makefile")
  have=$(awk '/golangci\/golangci-lint-action@/ { f = 1 } f && /^[[:space:]]*version:/ { sub(/^[^:]*:[[:space:]]*v?/, ""); print; exit }' "$workflow")
  [[ -n "$want" && "$want" == "$have" ]] || { printf 'Makefile GOLANGCI_LINT_MIN (%s) != workflow golangci-lint version (%s)\n' "$want" "$have" >&2; return 1; }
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

check_go_version_sync "$root/go.mod" "$root/Dockerfile" "$root/README.md"
check_node_version_sync "$root"
check_workflow_setup_go "$root/.github/workflows"
check_lint_floor "$root/Makefile" "$root/.github/workflows/ci.yml"
check_dependabot_node_ignores "$root/.github/dependabot.yml"
check_dockerfile_digests "$root/Dockerfile"
check_dockerfile_digests "$root/scripts/agent-cycle/Dockerfile"

# Negative and positive fixtures for Go-version sync, setup-go, and digest pinning.
mkdir -p "$tmp/contracts/wf"
printf 'module example.com/test\n\ngo 1.26.0\n\ntoolchain go1.26.12\n' > "$tmp/contracts/go.mod"
printf 'FROM golang:1.26.12-bookworm@sha256:%064d AS go-build\n' 0 > "$tmp/contracts/Dockerfile.ok"
printf 'FROM golang:1.27.5-bookworm@sha256:%064d AS go-build\n' 0 > "$tmp/contracts/Dockerfile.mismatch"
printf 'FROM golang:1.27.5-bookworm AS go-build\n' > "$tmp/contracts/Dockerfile.unpinned"
printf 'FROM node:26-bookworm@sha256:%064d AS web-deps\nFROM web-deps AS web-build\n' 0 > "$tmp/contracts/Dockerfile.multistage"
printf 'FROM web-deps AS web-build\n' > "$tmp/contracts/Dockerfile.forward_alias"
printf '## Requirements\n\n- Go 1.26.12\n' > "$tmp/contracts/README.ok"
printf '## Requirements\n\n- Go 1.26.11\n' > "$tmp/contracts/README.mismatch"

check_go_version_sync "$tmp/contracts/go.mod" "$tmp/contracts/Dockerfile.ok" "$tmp/contracts/README.ok"
if check_go_version_sync "$tmp/contracts/go.mod" "$tmp/contracts/Dockerfile.mismatch" "$tmp/contracts/README.ok" 2>/dev/null; then
  echo 'Dockerfile Go version mismatch passed' >&2; exit 1
fi
if check_go_version_sync "$tmp/contracts/go.mod" "$tmp/contracts/Dockerfile.ok" "$tmp/contracts/README.mismatch" 2>/dev/null; then
  echo 'README Go version mismatch passed' >&2; exit 1
fi
check_dockerfile_digests "$tmp/contracts/Dockerfile.multistage"
if check_dockerfile_digests "$tmp/contracts/Dockerfile.unpinned" 2>/dev/null; then
  echo 'unpinned FROM with AS passed' >&2; exit 1
fi
if check_dockerfile_digests "$tmp/contracts/Dockerfile.forward_alias" 2>/dev/null; then
  echo 'undeclared stage alias passed' >&2; exit 1
fi

good_step='  - uses: actions/setup-go@abc\n    with:\n      go-version-file: go.mod\n'
expect_setup_go_fail() {
  local label=$1 content=$2 ext=${3:-yml}
  rm -f "$tmp"/contracts/wf/*
  printf '%b' "steps:\n$good_step" > "$tmp/contracts/wf/ok.yml"
  printf '%b' "$content" > "$tmp/contracts/wf/case.$ext"
  if check_workflow_setup_go "$tmp/contracts/wf" 2>/dev/null; then
    echo "$label passed" >&2; exit 1
  fi
}
printf '%b' "steps:\n$good_step" > "$tmp/contracts/wf/ok.yml"
check_workflow_setup_go "$tmp/contracts/wf"
expect_setup_go_fail 'hardcoded go-version' 'steps:\n  - uses: actions/setup-go@abc\n    with:\n      go-version: 1.26.12\n'
expect_setup_go_fail 'setup-go without go-version-file' 'steps:\n  - uses: actions/setup-go@abc\n    with:\n      cache: true\n'
expect_setup_go_fail 'named setup-go without go-version-file' "steps:\n$good_step  - name: Go\n    uses: actions/setup-go@abc\n    with:\n      cache: true\n"
expect_setup_go_fail 'setup-go in .yaml without go-version-file' 'steps:\n  - uses: actions/setup-go@abc\n' yaml
expect_setup_go_fail 'go-rc without continue-on-error' 'jobs:\n  go-rc:\n    steps:\n      - uses: actions/setup-go@abc\n        with:\n          go-version: 1.28.0-rc.1\n'
expect_setup_go_fail 'gate including go-rc' 'jobs:\n  go-rc:\n    continue-on-error: true\n    steps:\n      - uses: actions/setup-go@abc\n        with:\n          go-version: 1.28.0-rc.1\n  gate:\n    needs: [changes, go-rc]\n'

expect_setup_go_fail 'gate block-list needs including go-rc' 'jobs:\n  go-rc:\n    continue-on-error: true\n    steps:\n      - uses: actions/setup-go@abc\n        with:\n          go-version: 1.28.0-rc.1\n  gate:\n    needs:\n      - changes\n      - go-rc\n'
expect_setup_go_fail 'another job needing go-rc' 'jobs:\n  go-rc:\n    continue-on-error: true\n    steps:\n      - uses: actions/setup-go@abc\n        with:\n          go-version: 1.28.0-rc.1\n  artifact:\n    needs: [changes, go-rc]\n'
expect_setup_go_fail 'go-rc without setup-go' 'jobs:\n  go-rc:\n    continue-on-error: true\n    steps:\n      - run: go test ./...\n'
expect_setup_go_fail 'go-rc with a release go-version' 'jobs:\n  go-rc:\n    continue-on-error: true\n    steps:\n      - uses: actions/setup-go@abc\n        with:\n          go-version: 1.27.5\n'
rm -f "$tmp"/contracts/wf/*
printf 'jobs:\n  backend:\n    steps:\n      - uses: actions/setup-go@abc\n        with:\n          go-version-file: go.mod\n  go-rc:\n    continue-on-error: true\n    steps:\n      - uses: actions/setup-go@abc\n        with:\n          go-version: 1.28.0-rc.1\n  gate:\n    needs: [changes, backend]\n' > "$tmp/contracts/wf/rc-ok.yml"
check_workflow_setup_go "$tmp/contracts/wf"

rm -f "$tmp"/contracts/wf/*
printf 'steps:\n  - run: true\n' > "$tmp/contracts/wf/none.yml"
if check_workflow_setup_go "$tmp/contracts/wf" 2>/dev/null; then
  echo 'workflows without setup-go passed' >&2; exit 1
fi

printf 'GOLANGCI_LINT_MIN := 2.16.0\n' > "$tmp/contracts/Makefile.ok"
printf 'GOLANGCI_LINT_MIN := 2.12.2\n' > "$tmp/contracts/Makefile.old"
printf 'steps:\n  - uses: golangci/golangci-lint-action@abc\n    with:\n      version: v2.16.0\n' > "$tmp/contracts/lint.yml"
check_lint_floor "$tmp/contracts/Makefile.ok" "$tmp/contracts/lint.yml"
if check_lint_floor "$tmp/contracts/Makefile.old" "$tmp/contracts/lint.yml" 2>/dev/null; then
  echo 'lint floor mismatch passed' >&2; exit 1
fi

printf 'module example.com/test\n\ngo 1.26.12\n' > "$tmp/contracts/go.notoolchain"
printf 'FROM golang:1.26.12@sha256:%064d AS go-build\n' 0 > "$tmp/contracts/Dockerfile.nosuffix"
check_go_version_sync "$tmp/contracts/go.notoolchain" "$tmp/contracts/Dockerfile.nosuffix" "$tmp/contracts/README.ok"

printf 'updates:\n  - package-ecosystem: "docker"\n    ignore:\n      - dependency-name: "node"\n  - package-ecosystem: "npm"\n    ignore:\n      - dependency-name: "@types/node"\n' > "$tmp/contracts/dependabot.ok"
printf 'updates:\n  - package-ecosystem: "docker"\n  - package-ecosystem: "npm"\n' > "$tmp/contracts/dependabot.bad"
check_dependabot_node_ignores "$tmp/contracts/dependabot.ok"
if check_dependabot_node_ignores "$tmp/contracts/dependabot.bad" 2>/dev/null; then
  echo 'dependabot without node ignores passed' >&2; exit 1
fi

# The fixture floor is made up, so a real floor bump never edits these cases.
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
expect_node_sync_fail 'README without a floor' README.md '- Go 1.26.12'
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
check_paths 'web=true go=false website=false product=true ' web/src/read.ts
check_paths 'web=false go=true website=false product=true ' internal/engine/worker.go
check_paths 'web=false go=false website=false product=false ' docs/guide.md README.md
check_paths 'web=false go=false website=false product=false ' .github/ISSUE_TEMPLATE/bug_report.yml .github/PULL_REQUEST_TEMPLATE.md .github/FUNDING.yml .github/SUPPORT.md
check_paths 'web=false go=false website=false product=false ' .github/centinela.json .github/workflows/centinela.yml .github/workflows/centinela-execute.yml
check_paths 'web=false go=false website=false product=false ' scripts/agent-cycle/cycle.py scripts/agent-cycle/fakes/claude
check_paths 'web=false go=false website=true product=false ' website/src/content/about.md
check_paths 'web=false go=false website=true product=false ' .github/workflows/website-check.yml
check_paths 'web=false go=false website=true product=false ' .github/workflows/deploy-website.yml
check_paths 'web=true go=true website=false product=true ' contract/openapi.json
check_paths 'web=true go=true website=false product=true ' internal/contract/routes.go
check_paths 'web=true go=true website=false product=true ' internal/grammar/testdata/shared_expression_cases.json
check_paths 'web=true go=true website=false product=true ' internal/httpapi/testdata/console-wire.json
check_paths 'web=true go=true website=true product=true ' scripts/test-e2e.sh
check_paths 'web=true go=true website=true product=true ' .github/workflows/ci.yml
check_paths 'web=true go=true website=true product=true ' unknown-input
check_paths 'web=true go=false website=true product=true ' web/src/read.ts website/package.json
check_paths 'web=true go=false website=false product=true ' $'web/src/line\nbreak.ts'
# Deletion and cross-owner rename must still run the lane of the removed input.
old=$(git rev-parse HEAD)
git rm -qr .
mkdir -p docs; printf 'fixture\n' > docs/moved.md
git add .; git -c commit.gpgsign=false commit -qm move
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
for web in true false; do for go in true false; do for website in true false; do
  product=false
  if [[ "$web" == true || "$go" == true ]]; then product=true; fi
  needs=$(jq -n --arg web "$web" --arg go "$go" --arg website "$website" --arg product "$product" '
    {changes:{result:"success",outputs:{web:$web,go:$go,website:$website,product:$product}}} +
    ({frontend:$web,"backend-checks":$go,backend:$go,integration:$go,ha:$go,parity:$product,"e2e-image":$product,e2e:$product,website:$website} |
      with_entries(.value = {result:(if .value == "true" then "success" else "skipped" end)}))')
  NEEDS_JSON="$needs" bash "$root/scripts/ci-gate.sh" >/dev/null
  for job in changes frontend backend-checks backend integration ha parity e2e-image e2e website; do
    for result in failure cancelled missing skipped success; do
      [[ $(jq -r --arg job "$job" '.[$job].result' <<< "$needs") == "$result" ]] && continue
      broken=$(jq --arg job "$job" --arg result "$result" '.[$job].result = $result' <<< "$needs")
      if NEEDS_JSON="$broken" bash "$root/scripts/ci-gate.sh" >/dev/null 2>&1; then
        echo "gate accepted $job=$result" >&2; exit 1
      fi
    done
  done
  for key in web go website product; do
    broken=$(jq --arg key "$key" 'del(.changes.outputs[$key])' <<< "$needs")
    if NEEDS_JSON="$broken" bash "$root/scripts/ci-gate.sh" >/dev/null 2>&1; then echo "missing $key passed" >&2; exit 1; fi
  done
  broken=$(jq '.changes.outputs.product = (if .changes.outputs.product == "true" then "false" else "true" end)' <<< "$needs")
  if NEEDS_JSON="$broken" bash "$root/scripts/ci-gate.sh" >/dev/null 2>&1; then echo 'inconsistent product passed' >&2; exit 1; fi
done; done; done
printf 'CI classification and fail-closed gate fixtures passed\n'
