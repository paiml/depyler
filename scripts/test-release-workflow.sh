#!/usr/bin/env bash
# test-release-workflow.sh — deterministic verifier for .github/workflows/release.yml
#
# Extracts and executes the real step scripts from .github/workflows/release.yml:
#   - Static hygiene: no clean-room-gate.yml, no cargo publish/package (R311b F4 / infra#2776),
#     no ubuntu-latest, pinned checkout with fetch-depth: 0, no ${{ inputs.* }} in run:,
#     main-CI filters preserved (.event != "pull_request", .app.slug == "github-actions").
#   - Tag validation step: accepts stable vX.Y.Z; rejects nightly*, build-*, prereleases,
#     workspace-prefixed tags, and empty tags.
#   - Cargo.toml version verification step: matches [workspace.package] + crates/depyler/Cargo.toml.
#   - DP-5 Latest step (stub gh): newest -> --latest=true, first -> --latest=true,
#     older -> --latest=false, rerun older -> --latest=false, non-stable ignored -> --latest=true.
#
# Usage:
#   scripts/test-release-workflow.sh [--workflow PATH] [--repo-root DIR]
#   scripts/test-release-workflow.sh --self-test
#
# Exit codes:
#   0  all assertions passed
#   1  assertion failure (or self-test failed)
#   2  usage error, missing workflow, or anti-vacuity failure
set -euo pipefail

WORK_TMP=''

cleanup_tmp() {
  if [ -n "$WORK_TMP" ] && [ -d "$WORK_TMP" ]; then
    rm -rf "${WORK_TMP:?}"
  fi
}

usage() {
  printf 'usage: %s [--workflow PATH] [--repo-root DIR] | --self-test\n' "$0" >&2
  exit 2
}

# Extract the `run: |` script body for a named step (10-space indented block).
extract_step_script() {
  local wf="$1"
  local step_name="$2"
  local out_file="$3"

  awk -v target="$step_name" '
    BEGIN { found_step = 0; in_run = 0; lines = 0 }
    !found_step && index($0, "- name: " target) > 0 {
      found_step = 1
      next
    }
    found_step && !in_run && /^[[:space:]]+run:[[:space:]]*\|[[:space:]]*$/ {
      in_run = 1
      next
    }
    found_step && !in_run && /^[[:space:]]+- name:/ {
      exit 3
    }
    in_run {
      if ($0 == "") {
        print ""
        lines++
        next
      }
      if (substr($0, 1, 10) == "          ") {
        print substr($0, 11)
        lines++
        next
      }
      exit 0
    }
    END {
      if (!found_step || !in_run || lines == 0) {
        exit 3
      }
    }
  ' "$wf" > "$out_file"
}

run_tag_case() {
  local script_file="$1"
  local mode="$2"
  local candidate="$3"
  local want_rc="$4"
  local want_ver="$5"
  local out_file="$WORK_TMP/github_output"
  local rc=0

  : > "$out_file"
  if [[ "$mode" == 'workflow_dispatch' ]]; then
    if env EVENT_NAME='workflow_dispatch' INPUT_TAG="$candidate" GITHUB_REF_NAME='' GITHUB_OUTPUT="$out_file" \
      bash "$script_file" >/dev/null 2>&1; then
      rc=0
    else
      rc=$?
    fi
  else
    if env EVENT_NAME='push' INPUT_TAG='' GITHUB_REF_NAME="$candidate" GITHUB_OUTPUT="$out_file" \
      bash "$script_file" >/dev/null 2>&1; then
      rc=0
    else
      rc=$?
    fi
  fi

  if [ "$want_rc" -eq 0 ]; then
    if [ "$rc" -ne 0 ]; then
      printf 'FAIL tag-case [%s %s]: expected exit 0, got %d\n' "$mode" "$candidate" "$rc" >&2
      return 1
    fi
    if ! grep -qxF "tag=$candidate" "$out_file" || ! grep -qxF "version=$want_ver" "$out_file"; then
      printf 'FAIL tag-case [%s %s]: unexpected GITHUB_OUTPUT\n' "$mode" "$candidate" >&2
      return 1
    fi
  else
    if [ "$rc" -eq 0 ]; then
      printf 'FAIL tag-case [%s %s]: expected non-zero exit, got 0\n' "$mode" "$candidate" >&2
      return 1
    fi
  fi
  return 0
}

run_version_step() {
  local repo_root="$1"
  local script_file="$2"
  local candidate_ver="$3"
  local out_file="$4"
  (cd "$repo_root" && TAG_VER="$candidate_ver" GITHUB_OUTPUT="$out_file" bash "$script_file") >/dev/null 2>&1
}

run_latest_case() {
  local script_file="$1"
  local label="$2"
  local candidate="$3"
  local released_list="$4"
  local exists_flag="$5"
  local expected_call="$6"

  local case_dir="$WORK_TMP/latest-$label"
  local stub_bin="$case_dir/bin"
  local log_file="$case_dir/gh.log"
  local view_rc=1
  if [ "$exists_flag" -eq 1 ]; then
    view_rc=0
  fi

  mkdir -p "$stub_bin" || { printf 'FAIL latest-case [%s]: mkdir failed\n' "$label" >&2; return 1; }
  : > "$log_file" || { printf 'FAIL latest-case [%s]: log init failed\n' "$label" >&2; return 1; }
  install -m 0755 /dev/stdin "$stub_bin/gh" <<'EOF' || { printf 'FAIL latest-case [%s]: install gh stub failed\n' "$label" >&2; return 1; }
#!/usr/bin/env bash
case "${2:-}" in
  list) printf '%s' "$STUB_RELEASED" ;;
  view) exit "$STUB_VIEW_RC" ;;
  *) printf '%s\n' "$*" >> "$STUB_LOG" ;;
esac
EOF

  if ! env PATH="$stub_bin:$PATH" TAG="$candidate" STUB_RELEASED="$released_list" \
    STUB_VIEW_RC="$view_rc" STUB_LOG="$log_file" bash "$script_file" >/dev/null 2>&1; then
    printf 'FAIL latest-case [%s]: step exited non-zero\n' "$label" >&2
    return 1
  fi

  local actual=''
  actual="$(< "$log_file")"
  if [[ "$actual" != "$expected_call" ]]; then
    printf 'FAIL latest-case [%s]:\n  expected: %s\n  actual:   %s\n' "$label" "$expected_call" "$actual" >&2
    return 1
  fi
  return 0
}

run_r283_case() {
  local script_file="$1"
  local label="$2"
  local is_ancestor="$3"
  local ci_runs_json="$4"
  local gate_checks_json="$5"
  local expected_rc="$6"

  local case_dir="$WORK_TMP/r283-$label"
  local origin_dir="$case_dir/origin.git"
  local work_dir="$case_dir/work"
  local stub_bin="$case_dir/bin"
  mkdir -p "$origin_dir" "$stub_bin" || { printf 'FAIL r283-case [%s]: mkdir failed\n' "$label" >&2; return 1; }

  git init --bare "$origin_dir" >/dev/null 2>&1 || { printf 'FAIL r283-case [%s]: git init --bare failed\n' "$label" >&2; return 1; }
  git -C "$origin_dir" symbolic-ref HEAD refs/heads/main || { printf 'FAIL r283-case [%s]: symbolic-ref failed\n' "$label" >&2; return 1; }
  git clone "$origin_dir" "$work_dir" >/dev/null 2>&1 || { printf 'FAIL r283-case [%s]: git clone failed\n' "$label" >&2; return 1; }
  git -C "$work_dir" config user.email 'test@example.com' || { printf 'FAIL r283-case [%s]: git config email failed\n' "$label" >&2; return 1; }
  git -C "$work_dir" config user.name 'test' || { printf 'FAIL r283-case [%s]: git config name failed\n' "$label" >&2; return 1; }
  printf 'v1\n' > "$work_dir/f.txt" || { printf 'FAIL r283-case [%s]: write f.txt failed\n' "$label" >&2; return 1; }
  git -C "$work_dir" add f.txt || { printf 'FAIL r283-case [%s]: git add failed\n' "$label" >&2; return 1; }
  git -C "$work_dir" commit -m 'init' >/dev/null 2>&1 || { printf 'FAIL r283-case [%s]: git commit failed\n' "$label" >&2; return 1; }
  git -C "$work_dir" push origin HEAD:refs/heads/main >/dev/null 2>&1 || { printf 'FAIL r283-case [%s]: git push main failed\n' "$label" >&2; return 1; }

  if [[ "$is_ancestor" == 'no' ]]; then
    git -C "$work_dir" checkout -b side >/dev/null 2>&1 || { printf 'FAIL r283-case [%s]: checkout side failed\n' "$label" >&2; return 1; }
    printf 'side\n' > "$work_dir/side.txt" || { printf 'FAIL r283-case [%s]: write side.txt failed\n' "$label" >&2; return 1; }
    git -C "$work_dir" add side.txt || { printf 'FAIL r283-case [%s]: git add side failed\n' "$label" >&2; return 1; }
    git -C "$work_dir" commit -m 'unmerged' >/dev/null 2>&1 || { printf 'FAIL r283-case [%s]: git commit side failed\n' "$label" >&2; return 1; }
  fi

  local tag_sha=''
  tag_sha="$(git -C "$work_dir" rev-parse HEAD)" || { printf 'FAIL r283-case [%s]: rev-parse HEAD failed\n' "$label" >&2; return 1; }
  local runs_payload="${ci_runs_json//__SHA__/$tag_sha}"
  local checks_payload="${gate_checks_json//__SHA__/$tag_sha}"

  install -m 0755 /dev/stdin "$stub_bin/gh" <<'EOF' || { printf 'FAIL r283-case [%s]: install gh stub failed\n' "$label" >&2; return 1; }
#!/usr/bin/env bash
set -euo pipefail
case "$*" in
  *"/actions/runs"*) printf '%s\n' "$STUB_CI_RUNS" ;;
  *"/check-runs"*) printf '%s\n' "$STUB_GATE_CHECKS" ;;
  *) exit 1 ;;
esac
EOF

  local actual_rc=0
  if (cd "$work_dir" && env PATH="$stub_bin:$PATH" GITHUB_REPOSITORY='paiml/depyler' TAG='v4.1.3' \
    STUB_CI_RUNS="$runs_payload" STUB_GATE_CHECKS="$checks_payload" bash "$script_file" >/dev/null 2>&1); then
    actual_rc=0
  else
    actual_rc=$?
  fi

  if [ "$actual_rc" -ne "$expected_rc" ]; then
    printf 'FAIL r283-case [%s]: expected rc=%d, got rc=%d\n' "$label" "$expected_rc" "$actual_rc" >&2
    return 1
  fi
  return 0
}

check_static_hygiene() {
  local wf="$1"
  awk '
    BEGIN {
      bad_gate = 0; bad_cargo = 0; bad_ubuntu = 0
      in_checkout = 0; checkout_count = 0; bad_checkout = 0; step_depth = 0
    }
    function finish_checkout() {
      if (in_checkout) {
        if (!step_depth) bad_checkout = 1
        in_checkout = 0
        step_depth = 0
      }
    }
    /^[[:space:]]*#/ { next }
    /^[[:space:]]*-[[:space:]]+/ { finish_checkout() }
    /uses:[[:space:]]*actions\/checkout@/ {
      checkout_count++
      if ($0 !~ /actions\/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1/) {
        bad_checkout = 1
      } else {
        in_checkout = 1
        step_depth = 0
      }
    }
    in_checkout && /fetch-depth:[[:space:]]*0([[:space:]]|#|$)/ { step_depth = 1 }
    /clean-room-gate\.yml/ { bad_gate = 1 }
    /cargo[[:space:]]+(publish|package)/ { bad_cargo = 1 }
    /ubuntu-latest/ { bad_ubuntu = 1 }
    END {
      finish_checkout()
      rc = 0
      if (bad_gate) { print "FAIL static: deleted clean-room-gate.yml reference found" > "/dev/stderr"; rc = 1 }
      if (bad_cargo) { print "FAIL static: cargo publish/package forbidden in tag release workflow (R311b F4 / infra#2776)" > "/dev/stderr"; rc = 1 }
      if (bad_ubuntu) { print "FAIL static: ubuntu-latest runner is forbidden" > "/dev/stderr"; rc = 1 }
      if (checkout_count < 1 || bad_checkout) { print "FAIL static: every actions/checkout step must be pinned to v7.0.1 SHA with fetch-depth: 0 in the same step" > "/dev/stderr"; rc = 1 }
      exit rc
    }
  ' "$wf"
}

verify_workflow() {
  local wf="$1"
  local repo_root="$2"
  local fail_count=0

  if [ ! -f "$wf" ] || [ ! -r "$wf" ]; then
    printf 'FAIL: workflow not found or unreadable: %s\n' "$wf" >&2
    return 2
  fi

  WORK_TMP="$(mktemp -d)"
  if [ -z "$WORK_TMP" ] || [ ! -d "$WORK_TMP" ]; then
    printf 'FAIL: could not create temp dir\n' >&2
    return 2
  fi
  trap cleanup_tmp EXIT

  # 1. Static workflow hygiene assertions
  check_static_hygiene "$wf" || fail_count=$((fail_count+1))

  # Extract the four executable steps (anti-vacuity: every step must exist and be non-empty)
  local tag_sh="$WORK_TMP/step-tag.sh"
  local ci_sh="$WORK_TMP/step-ci.sh"
  local ver_sh="$WORK_TMP/step-ver.sh"
  local latest_sh="$WORK_TMP/step-latest.sh"

  if ! extract_step_script "$wf" 'Resolve and validate release tag' "$tag_sh"; then
    printf 'FAIL extract: missing step "Resolve and validate release tag"\n' >&2
    return 2
  fi
  if ! extract_step_script "$wf" 'Verify tagged SHA is on main and passed clean-room CI' "$ci_sh"; then
    printf 'FAIL extract: missing step "Verify tagged SHA is on main and passed clean-room CI"\n' >&2
    return 2
  fi
  if ! extract_step_script "$wf" 'Verify tag matches Cargo.toml version' "$ver_sh"; then
    printf 'FAIL extract: missing step "Verify tag matches Cargo.toml version"\n' >&2
    return 2
  fi
  if ! extract_step_script "$wf" 'Ensure GitHub Release exists and is Latest' "$latest_sh"; then
    printf 'FAIL extract: missing step "Ensure GitHub Release exists and is Latest"\n' >&2
    return 2
  fi

  # Ensure zero ${{ inputs.* }} direct interpolation in any extracted run: block
  if awk '/\$\{\{[[:space:]]*inputs\./ { found = 1 } END { exit !found }' "$tag_sh" "$ci_sh" "$ver_sh" "$latest_sh"; then
    printf 'FAIL static: direct ${{ inputs.* }} interpolation found in run: block\n' >&2
    fail_count=$((fail_count+1))
  fi

  # Ensure main CI lookup keeps pull_request and github-actions filters
  if ! grep -qF '.event != "pull_request"' "$ci_sh"; then
    printf 'FAIL static: main CI lookup missing .event != "pull_request" filter\n' >&2
    fail_count=$((fail_count+1))
  fi
  if ! grep -qF '.app.slug == "github-actions"' "$ci_sh"; then
    printf 'FAIL static: gate check-run lookup missing .app.slug == "github-actions" filter\n' >&2
    fail_count=$((fail_count+1))
  fi

  # 2. Tag validation step tests
  run_tag_case "$tag_sh" 'push' 'v4.1.3' 0 '4.1.3' || fail_count=$((fail_count+1))
  run_tag_case "$tag_sh" 'workflow_dispatch' 'v10.2.0' 0 '10.2.0' || fail_count=$((fail_count+1))
  run_tag_case "$tag_sh" 'workflow_dispatch' 'nightly' 1 '' || fail_count=$((fail_count+1))
  run_tag_case "$tag_sh" 'push' 'nightly-20261207-abc1234' 1 '' || fail_count=$((fail_count+1))
  run_tag_case "$tag_sh" 'workflow_dispatch' 'build-foo' 1 '' || fail_count=$((fail_count+1))
  run_tag_case "$tag_sh" 'push' 'v4.2.0-rc.1' 1 '' || fail_count=$((fail_count+1))
  run_tag_case "$tag_sh" 'push' 'v-depyler-4.1.3' 1 '' || fail_count=$((fail_count+1))
  run_tag_case "$tag_sh" 'workflow_dispatch' '' 1 '' || fail_count=$((fail_count+1))

  # 2b. Behavioral R283 step tests (ancestor-of-main + main ci.yml + github-actions gate check)
  local ok_runs='{"workflow_runs":[{"path":".github/workflows/ci.yml","head_sha":"__SHA__","head_branch":"main","event":"push","status":"completed","conclusion":"success"}]}'
  local pr_runs='{"workflow_runs":[{"path":".github/workflows/ci.yml","head_sha":"__SHA__","head_branch":"main","event":"pull_request","status":"completed","conclusion":"success"}]}'
  local fail_runs='{"workflow_runs":[{"path":".github/workflows/ci.yml","head_sha":"__SHA__","head_branch":"main","event":"push","status":"completed","conclusion":"failure"}]}'
  local ok_gate='{"check_runs":[{"name":"gate","head_sha":"__SHA__","app":{"slug":"github-actions"},"status":"completed","conclusion":"success"}]}'
  local fail_gate='{"check_runs":[{"name":"gate","head_sha":"__SHA__","app":{"slug":"github-actions"},"status":"completed","conclusion":"failure"}]}'
  local wrong_app_gate='{"check_runs":[{"name":"gate","head_sha":"__SHA__","app":{"slug":"third-party"},"status":"completed","conclusion":"success"}]}'
  run_r283_case "$ci_sh" 'pass' 'yes' "$ok_runs" "$ok_gate" 0 || fail_count=$((fail_count+1))
  run_r283_case "$ci_sh" 'not-ancestor' 'no' "$ok_runs" "$ok_gate" 1 || fail_count=$((fail_count+1))
  run_r283_case "$ci_sh" 'pr-event-only' 'yes' "$pr_runs" "$ok_gate" 1 || fail_count=$((fail_count+1))
  run_r283_case "$ci_sh" 'ci-failed' 'yes' "$fail_runs" "$ok_gate" 1 || fail_count=$((fail_count+1))
  run_r283_case "$ci_sh" 'gate-failed' 'yes' "$ok_runs" "$fail_gate" 1 || fail_count=$((fail_count+1))
  run_r283_case "$ci_sh" 'gate-wrong-app' 'yes' "$ok_runs" "$wrong_app_gate" 1 || fail_count=$((fail_count+1))

  # 3. Cargo.toml version match step tests (against actual repo Cargo.toml)
  local current_ver=''
  current_ver="$(awk '
    /^\[workspace\.package\][[:space:]]*$/ { in_ws = 1; next }
    /^\[/ { in_ws = 0 }
    in_ws && /^version[[:space:]]*=/ {
      line = $0
      sub(/^version[[:space:]]*=[[:space:]]*"/, "", line)
      sub(/".*/, "", line)
      print line
      exit
    }
  ' "$repo_root/Cargo.toml")"
  if [ -z "$current_ver" ]; then
    printf 'FAIL version: could not extract [workspace.package] version from %s/Cargo.toml\n' "$repo_root" >&2
    fail_count=$((fail_count+1))
  else
    local ver_out="$WORK_TMP/ver_output"
    : > "$ver_out"
    if ! run_version_step "$repo_root" "$ver_sh" "$current_ver" "$ver_out"; then
      printf 'FAIL version: matching version %s was rejected\n' "$current_ver" >&2
      fail_count=$((fail_count+1))
    fi
    if run_version_step "$repo_root" "$ver_sh" '99.99.99' "$ver_out"; then
      printf 'FAIL version: mismatched version 99.99.99 was accepted\n' >&2
      fail_count=$((fail_count+1))
    fi
  fi

  # 3b. Synthetic crates/depyler/Cargo.toml version cases (matching WS_VER)
  local ver_case=''
  for ver_case in \
    'crate-explicit-match:version = "4.1.3":0' \
    'crate-workspace-dot:version.workspace = true:0' \
    'crate-mismatch:version = "0.0.1":1' \
    'crate-inline-workspace:version = { workspace = true }:0' \
    'crate-missing-version:# no version key:1'; do
    local vc_name="${ver_case%%:*}"
    local vc_rest="${ver_case#*:}"
    local vc_line="${vc_rest%:*}"
    local vc_exp="${vc_rest##*:}"
    local vc_dir="$WORK_TMP/ver-$vc_name"
    local vc_out="$vc_dir/gh_out"
    mkdir -p "$vc_dir/crates/depyler" || { fail_count=$((fail_count+1)); continue; }
    printf '[workspace.package]\nversion = "4.1.3"\n' > "$vc_dir/Cargo.toml"
    printf '[package]\nname = "depyler"\n%s\n' "$vc_line" > "$vc_dir/crates/depyler/Cargo.toml"
    : > "$vc_out"
    local vc_rc=0
    if run_version_step "$vc_dir" "$ver_sh" '4.1.3' "$vc_out"; then vc_rc=0; else vc_rc=1; fi
    if [ "$vc_rc" -ne "$vc_exp" ]; then
      printf 'FAIL version-crate [%s]: expected rc=%d, got rc=%d\n' "$vc_name" "$vc_exp" "$vc_rc" >&2
      fail_count=$((fail_count+1))
    fi
  done

  # 4. DP-5 Latest step tests
  local nl=$'\n'
  run_latest_case "$latest_sh" 'newest' 'v4.2.0' "v4.1.3${nl}v4.0.0${nl}" 0 \
    'release create v4.2.0 --latest=true --title v4.2.0 --generate-notes' || fail_count=$((fail_count+1))
  run_latest_case "$latest_sh" 'first' 'v1.0.0' '' 0 \
    'release create v1.0.0 --latest=true --title v1.0.0 --generate-notes' || fail_count=$((fail_count+1))
  run_latest_case "$latest_sh" 'older' 'v4.1.2' "v4.1.3${nl}" 0 \
    'release create v4.1.2 --latest=false --title v4.1.2 --generate-notes' || fail_count=$((fail_count+1))
  run_latest_case "$latest_sh" 'rerun-older' 'v4.1.2' "v4.1.3${nl}v4.1.2${nl}" 1 \
    'release edit v4.1.2 --draft=false --latest=false --prerelease=false' || fail_count=$((fail_count+1))
  run_latest_case "$latest_sh" 'ignore-non-stable' 'v4.1.3' "nightly${nl}v5.0.0-rc.1${nl}" 1 \
    'release edit v4.1.3 --draft=false --latest=true --prerelease=false' || fail_count=$((fail_count+1))

  cleanup_tmp
  trap - EXIT

  if [ "$fail_count" -ne 0 ]; then
    printf 'test-release-workflow: FAILED (%d failure(s))\n' "$fail_count" >&2
    return 1
  fi
  printf 'test-release-workflow: ALL checks passed (static + 8 tag + 6 R283 + 2 version + 5 DP-5 Latest)\n'
  return 0
}

run_self_test() {
  local repo_root="$1"
  local real_wf="$repo_root/.github/workflows/release.yml"
  local mut_tmp=''
  local fail_count=0
  local rc=0

  mut_tmp="$(mktemp -d)"
  if [ -z "$mut_tmp" ] || [ ! -d "$mut_tmp" ]; then
    printf 'self-test: failed to create temp dir\n' >&2
    return 2
  fi

  # Baseline: unmodified release.yml MUST pass before testing mutants
  rc=0
  if bash "$0" --workflow "$real_wf" --repo-root "$repo_root" >/dev/null 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -ne 0 ]; then
    printf 'FAIL self-test [baseline-real-workflow]: expected exit 0, got %d\n' "$rc" >&2
    rm -rf "${mut_tmp:?}"
    return 1
  fi
  printf 'PASS self-test [baseline-real-workflow]: unmodified release.yml passed\n'

  # Mutant 1: break --latest="$LATEST" by hardcoding --latest=true
  sed 's/--latest="\$LATEST"/--latest=true/g' "$real_wf" > "$mut_tmp/mut-latest.yml"
  rc=0
  if bash "$0" --workflow "$mut_tmp/mut-latest.yml" --repo-root "$repo_root" >/dev/null 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -eq 0 ]; then
    printf 'FAIL self-test [mutant-hardcode-latest]: expected failure, got exit 0\n' >&2
    fail_count=$((fail_count+1))
  else
    printf 'PASS self-test [mutant-hardcode-latest]: killed (exit %d)\n' "$rc"
  fi

  # Mutant 2: accept prerelease tags in regex
  sed 's/\^v(\[0-9\]+\\\.\[0-9\]+\\\.\[0-9\]+)\$/^v([0-9]+\\.[0-9]+\\.[0-9]+.*)$/' "$real_wf" > "$mut_tmp/mut-prerelease.yml"
  rc=0
  if bash "$0" --workflow "$mut_tmp/mut-prerelease.yml" --repo-root "$repo_root" >/dev/null 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -eq 0 ]; then
    printf 'FAIL self-test [mutant-allow-prerelease]: expected failure, got exit 0\n' >&2
    fail_count=$((fail_count+1))
  else
    printf 'PASS self-test [mutant-allow-prerelease]: killed (exit %d)\n' "$rc"
  fi

  # Mutant 3: inject cargo package step (R311b F4 violation, portable without GNU sed)
  { cat "$real_wf"; printf '\n      - run: cargo package --locked\n'; } > "$mut_tmp/mut-cargo-pkg.yml"
  rc=0
  if bash "$0" --workflow "$mut_tmp/mut-cargo-pkg.yml" --repo-root "$repo_root" >/dev/null 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -eq 0 ]; then
    printf 'FAIL self-test [mutant-cargo-package]: expected failure, got exit 0\n' >&2
    fail_count=$((fail_count+1))
  else
    printf 'PASS self-test [mutant-cargo-package]: killed (exit %d)\n' "$rc"
  fi

  # Mutant 4: missing workflow (anti-vacuity -> exit 2)
  rc=0
  if bash "$0" --workflow "$mut_tmp/does-not-exist.yml" --repo-root "$repo_root" >/dev/null 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -ne 2 ]; then
    printf 'FAIL self-test [anti-vacuity-missing-wf]: expected exit 2, got %d\n' "$rc" >&2
    fail_count=$((fail_count+1))
  else
    printf 'PASS self-test [anti-vacuity-missing-wf]: exit 2\n'
  fi

  # Mutant 5: break R283 ancestor check
  sed 's/! git merge-base --is-ancestor/false \&\& ! git merge-base --is-ancestor/' "$real_wf" > "$mut_tmp/mut-r283.yml"
  rc=0
  if bash "$0" --workflow "$mut_tmp/mut-r283.yml" --repo-root "$repo_root" >/dev/null 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -eq 0 ]; then
    printf 'FAIL self-test [mutant-skip-r283-ancestor]: expected failure, got exit 0\n' >&2
    fail_count=$((fail_count+1))
  else
    printf 'PASS self-test [mutant-skip-r283-ancestor]: killed (exit %d)\n' "$rc"
  fi

  # Mutant 6: comment out fetch-depth: 0 (must not satisfy static check)
  sed 's/fetch-depth: 0/# fetch-depth: 0/' "$real_wf" > "$mut_tmp/mut-commented-depth.yml"
  rc=0
  if bash "$0" --workflow "$mut_tmp/mut-commented-depth.yml" --repo-root "$repo_root" >/dev/null 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -eq 0 ]; then
    printf 'FAIL self-test [mutant-commented-fetch-depth]: expected failure, got exit 0\n' >&2
    fail_count=$((fail_count+1))
  else
    printf 'PASS self-test [mutant-commented-fetch-depth]: killed (exit %d)\n' "$rc"
  fi

  rm -rf "${mut_tmp:?}"

  if [ "$fail_count" -ne 0 ]; then
    printf 'test-release-workflow: self-test FAILED (%d case(s))\n' "$fail_count" >&2
    return 1
  fi
  printf 'test-release-workflow: baseline + all 6 self-test mutant kills passed\n'
  return 0
}

main() {
  local mode='verify'
  local wf=''
  local repo_root=''

  while [ $# -gt 0 ]; do
    case "$1" in
      --self-test)
        mode='self-test'
        shift
        ;;
      --workflow)
        [ $# -ge 2 ] || usage
        wf="$2"
        shift 2
        ;;
      --repo-root)
        [ $# -ge 2 ] || usage
        repo_root="$2"
        shift 2
        ;;
      -h|--help)
        usage
        ;;
      *)
        printf 'test-release-workflow: unknown argument: %s\n' "$1" >&2
        usage
        ;;
    esac
  done

  if [ -z "$repo_root" ]; then
    local script_dir
    script_dir="$(cd "$(dirname "$0")" && pwd)"
    repo_root="${script_dir%/*}"
  fi

  if [ -z "$wf" ]; then
    wf="$repo_root/.github/workflows/release.yml"
  fi

  if [[ "$mode" == 'self-test' ]]; then
    run_self_test "$repo_root"
    return $?
  fi

  verify_workflow "$wf" "$repo_root"
}

main "$@"
