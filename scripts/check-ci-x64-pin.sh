#!/usr/bin/env bash
# Regression guard: verify .github/workflows/ci.yml pins sovereign-ci.yml to a
# 40-char commit SHA and passes X64 in runs_on so clean-room jobs never land on
# ARM64 runners lacking a linux/arm64/v8 manifest.
set -euo pipefail

check_ci_yml() {
  local file="$1"
  if [ ! -f "$file" ]; then
    printf 'check-ci-x64-pin: missing workflow file: %s\n' "$file" >&2
    return 2
  fi
  if ! grep -Eq '^[[:space:]]*uses:[[:space:]]*paiml/\.github/\.github/workflows/sovereign-ci\.yml@[0-9a-f]{40}[[:space:]]*$' "$file"; then
    printf 'check-ci-x64-pin: %s must pin sovereign-ci.yml to a 40-hex commit SHA (no mutable ref or trailing comment)\n' "$file" >&2
    return 1
  fi
  if ! grep -Eq '^[[:space:]]*runs_on:[[:space:]]*'\''\["self-hosted","clean-room","X64"\]'\''[[:space:]]*$' "$file"; then
    printf 'check-ci-x64-pin: %s must set runs_on to ["self-hosted","clean-room","X64"]\n' "$file" >&2
    return 1
  fi
  return 0
}

run_self_test() {
  local tmp
  tmp=$(mktemp -d)
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" RETURN

  cat >"$tmp/good.yml" <<'EOF'
jobs:
  ci:
    uses: paiml/.github/.github/workflows/sovereign-ci.yml@63b915eb1073a5dea780ed10a08d3204b6bd27ea
    with:
      repo: depyler
      runs_on: '["self-hosted","clean-room","X64"]'
EOF
  check_ci_yml "$tmp/good.yml" || { printf 'FAIL self-test [good]\n' >&2; return 1; }

  cat >"$tmp/mutable.yml" <<'EOF'
jobs:
  ci:
    uses: paiml/.github/.github/workflows/sovereign-ci.yml@main
    with:
      runs_on: '["self-hosted","clean-room","X64"]'
EOF
  if check_ci_yml "$tmp/mutable.yml" 2>/dev/null; then
    printf 'FAIL self-test [mutable ref not rejected]\n' >&2
    return 1
  fi

  cat >"$tmp/no-x64.yml" <<'EOF'
jobs:
  ci:
    uses: paiml/.github/.github/workflows/sovereign-ci.yml@63b915eb1073a5dea780ed10a08d3204b6bd27ea
    with:
      runs_on: '["self-hosted","clean-room"]'
EOF
  if check_ci_yml "$tmp/no-x64.yml" 2>/dev/null; then
    printf 'FAIL self-test [missing X64 not rejected]\n' >&2
    return 1
  fi

  local rc=0
  check_ci_yml "$tmp/missing.yml" 2>/dev/null || rc=$?
  if [ "$rc" -ne 2 ]; then
    printf 'FAIL self-test [missing file want rc=2, got %s]\n' "$rc" >&2
    return 1
  fi

  printf 'check-ci-x64-pin: self-test 4/4 PASS\n'
}

if [ "${1:-}" = "--self-test" ]; then
  run_self_test
  exit 0
fi

target="${1:-.github/workflows/ci.yml}"
check_ci_yml "$target"
printf 'check-ci-x64-pin: PASS (%s)\n' "$target"
