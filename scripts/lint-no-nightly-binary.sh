#!/usr/bin/env bash
# lint-no-nightly-binary.sh — falsifier banning stale nightly binary release publishing
# (R297).
#
# Scans `.github/workflows/`, `.github/actions/`, and `scripts/` under a repository root
# and fails if any file re-introduces nightly binary build/prerelease/install/tag rules:
#   - `tag_name: nightly` / `TAG="nightly-..."` (GitHub Release actions / tag assignment)
#   - `gh release (create|upload|edit|delete) ... nightly`
#   - `releases/tags/nightly` or `releases/download/nightly`
#   - `refs/tags/nightly` or `git/ref(s)/tags/nightly`
#   - `-nightly-(linux|darwin|macos|windows|x86_64|aarch64)` binary artifact names
#   - `nightly binary built is hard requirement` (even in comments)
#
# Explicitly ALLOWED:
#   - `dtolnay/rust-toolchain@nightly`, `cargo +nightly`, `rustup toolchain install nightly`
#   - `NIGHTLY-NNN` spec/ticket IDs (e.g., `NIGHTLY-001`)
#   - Normal tagged release workflows (`v*`) and nightly benchmark/Miri workflows
#
# Usage:
#   scripts/lint-no-nightly-binary.sh [--root DIR]
#   scripts/lint-no-nightly-binary.sh --self-test
#
# Exit codes:
#   0  clean (at least 1 workflow scanned, 0 violations)
#   1  violation found (or self-test failed)
#   2  usage error, missing workflow directory, unreadable file, or anti-vacuity (0 files)
set -euo pipefail

SELF_BASENAME='lint-no-nightly-binary.sh'
SELF_TEST_TMP=''

cleanup_self_test() {
  if [ -n "$SELF_TEST_TMP" ] && [ -d "$SELF_TEST_TMP" ]; then
    rm -rf "${SELF_TEST_TMP:?}"
  fi
}

usage() {
  printf 'usage: %s [--root DIR] | --self-test\n' "$0" >&2
  exit 2
}

scan_file() {
  local file="$1"
  if [ ! -f "$file" ] || [ ! -r "$file" ]; then
    printf 'lint-no-nightly-binary: unreadable file: %s\n' "$file" >&2
    return 2
  fi

  awk -v file="$file" '
    BEGIN { bad = 0; buf = ""; start_nr = 0 }
    function check_line(raw, ln,   low, args, names) {
      low = tolower(raw)
      if (low ~ /nightly[ \t]+binary[ \t]+built[ \t]+is[ \t]+hard[ \t]+requirement/) {
        printf "FAIL %s:%d: stale nightly-binary hard-requirement claim (R297)\n", file, ln > "/dev/stderr"
        bad = 1
      }
      if (low ~ /^[ \t]*#/) {
        return
      }
      if (low ~ /(^|[ \t{,"\047_])(tag_name|automatic_release_tag|tag)["\047]?[ \t]*[:=][ \t]*["\047]?nightly([-_.$"\047 \t#,};)|&]|$)/ ||
          low ~ /git[ \t]+tag[ \t](.*[ \t])?["\047]?nightly([-_.$"\047 \t;)|&]|$)/) {
        printf "FAIL %s:%d: nightly release tag_name is banned (R297)\n", file, ln > "/dev/stderr"
        bad = 1
      }
      # Release prose (--notes/--title) may say "nightly"; a tag argument may not.
      args = low
      gsub(/[ \t](--notes-file|--notes|--title|-f|-n|-t)[ \t=]+("[^"]*"|\047[^\047]*\047|[^ \t]+)/, " ", args)
      if (args ~ /gh[ \t]+release[ \t]+(create|upload|edit|delete)[ \t](.*[ \t])?["\047]?nightly([-_.$"\047 \t;)|&]|$)/) {
        printf "FAIL %s:%d: nightly binary gh release command is banned (R297)\n", file, ln > "/dev/stderr"
        bad = 1
      }
      if (low ~ /releases\/(tags|download)\/nightly([-_.\/"\047 \t;)|&]|$)/) {
        printf "FAIL %s:%d: nightly release URL/API path is banned (R297)\n", file, ln > "/dev/stderr"
        bad = 1
      }
      if (low ~ /(refs\/tags\/nightly|git\/refs?\/tags\/nightly)([\/"\047 \t\^\{;)|&]|$)/) {
        printf "FAIL %s:%d: nightly git tag ref manipulation is banned (R297)\n", file, ln > "/dev/stderr"
        bad = 1
      }
      # Upstream Rust toolchain archives and rustup toolchain paths are not our binaries.
      names = low
      gsub(/(^|[\/ \t"\047=])(rust|rustc|cargo|rust-std|clippy|rustfmt|miri)-nightly-(x86_64|aarch64)-(unknown|apple|pc)-/, " -", names)
      gsub(/toolchains\/nightly-(x86_64|aarch64)-(unknown|apple|pc)-/, "toolchains/ok-", names)
      if (low !~ /^[ \t]*(restore-)?keys?:/ && names ~ /(-|\/)nightly-(linux|darwin|macos|windows|x86_64|aarch64)/) {
        printf "FAIL %s:%d: nightly binary artifact naming is banned (R297)\n", file, ln > "/dev/stderr"
        bad = 1
      }
    }
    {
      line = $0
      sub(/\r$/, "", line)
      if (buf == "" && line ~ /^[ \t]*#/) {
        check_line(line, NR)
        next
      }
      if (buf == "") {
        start_nr = NR
      } else {
        sub(/^[ \t]+/, "", line)
        line = buf " " line
      }
      if (line ~ /\\[ \t]*$/) {
        sub(/\\[ \t]*$/, "", line)
        buf = line
        next
      }
      buf = ""
      check_line(line, start_nr)
    }
    END {
      if (buf != "") {
        check_line(buf, start_nr)
      }
      exit bad
    }
  ' "$file"
}

scan_root() {
  local root="$1"
  local wf_dir="$root/.github/workflows"
  local scripts_dir="$root/scripts"
  local wf_scanned=0
  local script_scanned=0
  local violation_count=0
  local rc=0
  local f=''
  local base=''

  if [ ! -d "$wf_dir" ]; then
    printf 'lint-no-nightly-binary: workflows directory not found: %s\n' "$wf_dir" >&2
    return 2
  fi

  while IFS= read -r f; do
    [ -n "$f" ] || continue
    wf_scanned=$((wf_scanned+1))
    rc=0
    scan_file "$f" || rc=$?
    if [ "$rc" -eq 1 ]; then
      violation_count=$((violation_count+1))
    fi
    if [ "$rc" -ge 2 ]; then
      return 2
    fi
  done < <(find "$wf_dir" -maxdepth 1 \( -type f -o -type l \) \( -name '*.yml' -o -name '*.yaml' \) | LC_ALL=C sort)

  if [ "$wf_scanned" -eq 0 ]; then
    printf 'lint-no-nightly-binary: anti-vacuity failure: 0 workflow files found in %s\n' "$wf_dir" >&2
    return 2
  fi

  # Composite actions can publish releases too.
  if [ -d "$root/.github/actions" ]; then
    while IFS= read -r f; do
      [ -n "$f" ] || continue
      rc=0
      scan_file "$f" || rc=$?
      if [ "$rc" -eq 1 ]; then
        violation_count=$((violation_count+1))
      fi
      if [ "$rc" -ge 2 ]; then
        return 2
      fi
    done < <(find "$root/.github/actions" -type f | LC_ALL=C sort)
  fi

  if [ -d "$scripts_dir" ]; then
    local self_exact="$scripts_dir/$SELF_BASENAME"
    while IFS= read -r f; do
      [ -n "$f" ] || continue
      if [[ "$f" == "$self_exact" ]]; then
        continue
      fi
      script_scanned=$((script_scanned+1))
      rc=0
      scan_file "$f" || rc=$?
      if [ "$rc" -eq 1 ]; then
        violation_count=$((violation_count+1))
      fi
      if [ "$rc" -ge 2 ]; then
        return 2
      fi
    done < <(find "$scripts_dir" -type f | LC_ALL=C sort)
  fi

  printf 'lint-no-nightly-binary: scanned %d workflow(s) and %d script(s), %d failing file(s)\n' \
    "$wf_scanned" "$script_scanned" "$violation_count"
  if [ "$violation_count" -gt 0 ]; then
    return 1
  fi
  return 0
}

run_self_test() {
  local fail_count=0
  local rc=0

  SELF_TEST_TMP="$(mktemp -d)"
  if [ -z "$SELF_TEST_TMP" ] || [ ! -d "$SELF_TEST_TMP" ]; then
    printf 'self-test: failed to create temporary directory\n' >&2
    return 2
  fi
  trap cleanup_self_test EXIT

  assert_case() {
    local name="$1"
    local want="$2"
    local target="$3"
    rc=0
    if scan_root "$target" >/dev/null 2>&1; then
      rc=0
    else
      rc=$?
    fi
    if [ "$rc" -ne "$want" ]; then
      printf 'FAIL self-test [%s]: expected exit %s, got %s\n' "$name" "$want" "$rc" >&2
      fail_count=$((fail_count+1))
    else
      printf 'PASS self-test [%s]: exit %s\n' "$name" "$rc"
    fi
  }

  # 1. Clean tree: rust-toolchain@nightly + NIGHTLY-001 + tagged release -> exit 0
  mkdir -p "$SELF_TEST_TMP/clean/.github/workflows" "$SELF_TEST_TMP/clean/scripts"
  cat > "$SELF_TEST_TMP/clean/.github/workflows/miri.yml" <<'EOF'
name: Miri
on:
  schedule:
    - cron: '0 4 * * *'
jobs:
  miri:
    runs-on: [self-hosted, clean-room, X64]
    steps:
      - uses: dtolnay/rust-toolchain@nightly
        with:
          components: miri
      - run: cargo +nightly miri test --lib
EOF
  cat > "$SELF_TEST_TMP/clean/.github/workflows/release.yml" <<'EOF'
name: Release
on:
  push:
    tags: ['v*']
jobs:
  release:
    runs-on: [self-hosted, clean-room, X64, release]
    steps:
      # Spec ref: NIGHTLY-001 (allowed spec ID)
      - run: gh release upload "$GITHUB_REF_NAME" archive.tar.gz
EOF
  cat > "$SELF_TEST_TMP/clean/scripts/ok.sh" <<'EOF'
#!/usr/bin/env bash
# Ticket: NIGHTLY-001
echo "ok"
EOF
  assert_case 'clean-toolchain-and-spec-id-passes' 0 "$SELF_TEST_TMP/clean"

  # 2. tag_name: nightly -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-tag/.github/workflows"
  printf 'jobs:\n  r:\n    steps:\n      - uses: softprops/action-gh-release@v3\n        with:\n          tag_name: nightly\n' \
    > "$SELF_TEST_TMP/bad-tag/.github/workflows/nightly.yml"
  assert_case 'bad-tag-name-nightly' 1 "$SELF_TEST_TMP/bad-tag"

  # 3. gh release delete nightly -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-delete/.github/workflows"
  printf 'jobs:\n  r:\n    steps:\n      - run: gh release delete nightly --yes --cleanup-tag\n' \
    > "$SELF_TEST_TMP/bad-delete/.github/workflows/nightly.yml"
  assert_case 'bad-gh-release-delete' 1 "$SELF_TEST_TMP/bad-delete"

  # 4. gh release create nightly -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-create/.github/workflows"
  printf 'jobs:\n  r:\n    steps:\n      - run: gh release create nightly artifacts/*\n' \
    > "$SELF_TEST_TMP/bad-create/.github/workflows/nightly.yml"
  assert_case 'bad-gh-release-create' 1 "$SELF_TEST_TMP/bad-create"

  # 5. gh release upload nightly -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-upload/.github/workflows"
  printf 'jobs:\n  r:\n    steps:\n      - run: gh release upload nightly bin.tar.gz --clobber\n' \
    > "$SELF_TEST_TMP/bad-upload/.github/workflows/nightly.yml"
  assert_case 'bad-gh-release-upload' 1 "$SELF_TEST_TMP/bad-upload"

  # 6. gh release edit nightly -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-edit/.github/workflows"
  printf 'jobs:\n  r:\n    steps:\n      - run: gh release edit nightly --prerelease\n' \
    > "$SELF_TEST_TMP/bad-edit/.github/workflows/nightly.yml"
  assert_case 'bad-gh-release-edit' 1 "$SELF_TEST_TMP/bad-edit"

  # 7. releases/tags/nightly -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-tags-url/.github/workflows"
  printf 'jobs:\n  r:\n    steps:\n      - run: gh api repos/org/repo/releases/tags/nightly\n' \
    > "$SELF_TEST_TMP/bad-tags-url/.github/workflows/nightly.yml"
  assert_case 'bad-releases-tags-nightly' 1 "$SELF_TEST_TMP/bad-tags-url"

  # 8. releases/download/nightly -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-dl-url/.github/workflows" "$SELF_TEST_TMP/bad-dl-url/scripts"
  printf 'name: CI\non: push\n' > "$SELF_TEST_TMP/bad-dl-url/.github/workflows/ci.yml"
  printf '#!/usr/bin/env bash\ncurl -fsSL https://github.com/paiml/x/releases/download/nightly/tool.tar.gz\n' \
    > "$SELF_TEST_TMP/bad-dl-url/scripts/install.sh"
  assert_case 'bad-releases-download-nightly' 1 "$SELF_TEST_TMP/bad-dl-url"

  # 9. -nightly-linux- artifact naming -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-artifact/.github/workflows"
  printf 'jobs:\n  b:\n    steps:\n      - run: cp target/release/app staged/app-nightly-linux-x86_64\n' \
    > "$SELF_TEST_TMP/bad-artifact/.github/workflows/nightly.yml"
  assert_case 'bad-nightly-linux-artifact' 1 "$SELF_TEST_TMP/bad-artifact"

  # 10. Stale hard-requirement claim in scripts/ -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-req/.github/workflows" "$SELF_TEST_TMP/bad-req/scripts"
  printf 'name: CI\non: push\n' > "$SELF_TEST_TMP/bad-req/.github/workflows/ci.yml"
  printf '#!/usr/bin/env bash\n# nightly binary built is hard requirement\n' \
    > "$SELF_TEST_TMP/bad-req/scripts/check.sh"
  assert_case 'bad-hard-requirement-script' 1 "$SELF_TEST_TMP/bad-req"

  # 11. Anti-vacuity: empty .github/workflows/ -> exit 2
  mkdir -p "$SELF_TEST_TMP/empty/.github/workflows"
  assert_case 'anti-vacuity-zero-workflows' 2 "$SELF_TEST_TMP/empty"

  # 12. Missing .github/workflows/ -> exit 2
  mkdir -p "$SELF_TEST_TMP/missing"
  assert_case 'missing-workflows-dir' 2 "$SELF_TEST_TMP/missing"

  # 13-15. Suffixed tags, dated nightly tags (depyler retired style), and composite actions -> exit 1
  mkdir -p "$SELF_TEST_TMP/bad-suffix/.github/workflows"
  printf '          tag_name: nightly-20261207\n' \
    > "$SELF_TEST_TMP/bad-suffix/.github/workflows/r.yml"
  assert_case 'bad-suffixed-tag-name' 1 "$SELF_TEST_TMP/bad-suffix"

  mkdir -p "$SELF_TEST_TMP/bad-dated-var/.github/workflows"
  printf '          TAG="nightly-20261207-abcdef0"\n' \
    > "$SELF_TEST_TMP/bad-dated-var/.github/workflows/nightly.yml"
  assert_case 'bad-dated-nightly-tag-var' 1 "$SELF_TEST_TMP/bad-dated-var"

  mkdir -p "$SELF_TEST_TMP/bad-flag/.github/workflows"
  printf '      - run: gh release create --prerelease "nightly-latest" bin\n' \
    > "$SELF_TEST_TMP/bad-flag/.github/workflows/r.yml"
  assert_case 'bad-flag-before-tag' 1 "$SELF_TEST_TMP/bad-flag"

  mkdir -p "$SELF_TEST_TMP/bad-action/.github/workflows" "$SELF_TEST_TMP/bad-action/.github/actions/pub"
  printf 'name: CI\non: push\n' > "$SELF_TEST_TMP/bad-action/.github/workflows/ci.yml"
  printf '    - run: gh release upload nightly bin\n' \
    > "$SELF_TEST_TMP/bad-action/.github/actions/pub/action.yml"
  assert_case 'bad-composite-action' 1 "$SELF_TEST_TMP/bad-action"

  # 16. Release prose and Rust toolchain archives -> exit 0
  mkdir -p "$SELF_TEST_TMP/prose/.github/workflows"
  printf '      - run: gh release create v1.0.0 --notes "replaces nightly builds"\n      - run: curl -O https://static.rust-lang.org/dist/rust-nightly-x86_64-unknown-linux-gnu.tar.xz\n' \
    > "$SELF_TEST_TMP/prose/.github/workflows/r.yml"
  assert_case 'prose-and-toolchain-archive-pass' 0 "$SELF_TEST_TMP/prose"

  # 17-27. Other ordinary publish forms -> exit 1 each
  local n=0 line=''
  for line in '          tag: nightly' '          automatic_release_tag: "nightly"' \
    '  - run: gh api repos/o/r/releases -f tag_name=nightly' \
    "  - run: curl -d '{\"tag_name\":\"nightly\"}' u" '  - run: git tag -f nightly' \
    '  - run: curl -O u/releases/download/nightly-2026-12-07/x' \
    '  - run: cp x dist/nightly-linux-x86_64.tar.gz' \
    '          release_tag_name: nightly' '  - run: cp x dist/cargo-nightly-linux' \
    '  - run: cp x myapp-rust-nightly-x86_64-unknown-linux-gnu' \
    '  - run: cp x dist/rust-nightly-x86_64-unknown-nightly-linux'; do
    n=$((n+1))
    mkdir -p "$SELF_TEST_TMP/form$n/.github/workflows"
    printf '%s\n' "$line" > "$SELF_TEST_TMP/form$n/.github/workflows/r.yml"
    assert_case "bad-publish-form-$n" 1 "$SELF_TEST_TMP/form$n"
  done

  # 28. Notes files and cache keys -> exit 0
  mkdir -p "$SELF_TEST_TMP/notes/.github/workflows"
  printf '  - run: gh release create v1.0.0 -F nightly.md\n  - run: gh release create v1.0.1 --notes-file nightly.md\n          key: toolchain-nightly-linux-x86\n' \
    > "$SELF_TEST_TMP/notes/.github/workflows/r.yml"
  assert_case 'notes-file-and-cache-key-pass' 0 "$SELF_TEST_TMP/notes"

  # 29. Backslash-continued gh release create -> exit 1
  mkdir -p "$SELF_TEST_TMP/cont/.github/workflows"
  printf '  - run: |\n      gh release create \\\n        nightly artifacts/*\n' \
    > "$SELF_TEST_TMP/cont/.github/workflows/r.yml"
  assert_case 'backslash-continued-gh-release-nightly' 1 "$SELF_TEST_TMP/cont"

  # 30. Shell terminators after nightly (; and )) -> exit 1
  mkdir -p "$SELF_TEST_TMP/semi/.github/workflows"
  printf '  - run: gh release delete nightly; true\n' > "$SELF_TEST_TMP/semi/.github/workflows/r.yml"
  assert_case 'shell-terminator-semicolon' 1 "$SELF_TEST_TMP/semi"
  mkdir -p "$SELF_TEST_TMP/subsh/.github/workflows"
  printf '  - run: (gh release delete nightly)\n' > "$SELF_TEST_TMP/subsh/.github/workflows/r.yml"
  assert_case 'shell-terminator-subshell' 1 "$SELF_TEST_TMP/subsh"

  # 31. Rustup nightly toolchain path -> exit 0
  mkdir -p "$SELF_TEST_TMP/rustup/.github/workflows"
  printf '  - run: export PATH="$HOME/.rustup/toolchains/nightly-x86_64-unknown-linux-gnu/bin:$PATH"\n' \
    > "$SELF_TEST_TMP/rustup/.github/workflows/r.yml"
  assert_case 'rustup-toolchain-path-pass' 0 "$SELF_TEST_TMP/rustup"

  # 32. Subdirectory script sharing self basename is NOT exempt -> exit 1
  mkdir -p "$SELF_TEST_TMP/subself/.github/workflows" "$SELF_TEST_TMP/subself/scripts/sub"
  printf 'name: ok\n' > "$SELF_TEST_TMP/subself/.github/workflows/ci.yml"
  printf 'gh release create nightly\n' > "$SELF_TEST_TMP/subself/scripts/sub/$SELF_BASENAME"
  assert_case 'subdir-same-basename-not-exempt' 1 "$SELF_TEST_TMP/subself"

  cleanup_self_test
  trap - EXIT

  if [ "$fail_count" -ne 0 ]; then
    printf 'lint-no-nightly-binary: self-test FAILED (%d case(s))\n' "$fail_count" >&2
    return 1
  fi
  printf 'lint-no-nightly-binary: all self-test cases passed\n'
  return 0
}

main() {
  local mode='scan'
  local root=''

  while [ $# -gt 0 ]; do
    case "$1" in
      --self-test)
        mode='self-test'
        shift
        ;;
      --root)
        [ $# -ge 2 ] || usage
        root="$2"
        shift 2
        ;;
      -h|--help)
        usage
        ;;
      *)
        printf 'lint-no-nightly-binary: unknown argument: %s\n' "$1" >&2
        usage
        ;;
    esac
  done

  if [[ "$mode" == 'self-test' ]]; then
    run_self_test
    return $?
  fi

  if [ -z "$root" ]; then
    local script_dir
    script_dir="$(cd "$(dirname "$0")" && pwd)"
    root="${script_dir%/*}"
  fi

  scan_root "$root"
}

main "$@"
