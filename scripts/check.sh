#!/usr/bin/env bash
# The checks CI runs on every push, to run before merging into main or pushing: formatting,
# clippy with warnings as errors (as both CI clippy jobs run it), the tests, and the helper
# scripts' linters where they are installed. The git hooks in .githooks call it.
#
#   scripts/check.sh            everything (the pre-push hook)
#   scripts/check.sh --quick    formatting and clippy, no tests (the pre-merge hook)
#
# From PowerShell: bash scripts/check.sh. It is a shell script so that git hooks can run it
# on every machine, Windows included, whatever PowerShell's execution policy says.
set -uo pipefail
cd "$(dirname "$0")/.."

quick=0
for a in "$@"; do
  case "$a" in
    --quick) quick=1 ;;
    -h | --help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "check.sh: unknown option $a (try --help)" >&2; exit 2 ;;
  esac
done

failed=()
started=$SECONDS
step() {
  local name=$1 t0=$SECONDS
  shift
  echo "== $name"
  if "$@"; then
    echo "   ok ($((SECONDS - t0)) s)"
  else
    echo "   FAILED ($((SECONDS - t0)) s): $*" >&2
    failed+=("$name")
  fi
}

step "format" cargo fmt --all --check
step "clippy (workspace)" cargo clippy --workspace --all-targets --features mssql -- -D warnings
step "clippy (monitor)" cargo clippy --features monitor,mssql --lib --bins --tests -- -D warnings
if [ "$quick" = 0 ]; then
  step "tests (workspace)" cargo test --workspace --features mssql
  step "tests (monitor)" cargo test --features monitor,mssql --lib --test monitor --test fuzz_smoke
fi

# the helper scripts: only files in git (not a virtualenv's), with the rules CI uses
mapfile -t sh_files < <(git ls-files '*.sh')
if command -v shellcheck >/dev/null 2>&1; then
  step "shellcheck" shellcheck -S warning "${sh_files[@]}"
else
  echo "== shellcheck: not installed here, skipped (CI runs it)"
fi
if command -v pwsh >/dev/null 2>&1 &&
  pwsh -NoProfile -Command 'exit [int]!(Get-Module -ListAvailable PSScriptAnalyzer)' 2>/dev/null; then
  step "PSScriptAnalyzer" pwsh -NoProfile -File scripts/lint-powershell.ps1
else
  echo "== PSScriptAnalyzer: not installed here, skipped (CI runs it)"
fi

echo
if [ ${#failed[@]} -gt 0 ]; then
  echo "check.sh: ${#failed[@]} failed ($(IFS=,; echo "${failed[*]}")) in $((SECONDS - started)) s" >&2
  exit 1
fi
echo "check.sh: all passed in $((SECONDS - started)) s"
