#!/usr/bin/env bash
# Fixture-driven test for scripts/pr-size.sh: each case feeds a fixture file
# list from scripts/fixtures/pr-size and checks the summary line and exit code.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
fixtures="$here/fixtures/pr-size"
script="$here/pr-size.sh"

readonly TEST_EXCLUDE='(^|/)deno\.lock$|(^|/)fixtures/|\.min\.js$'
readonly OVERRIDE_LABEL='["size/emergency-override"]'

failures=0

# expect <name> <fixture> <exclude> <labels> <expected-line> <expected-exit>
expect() {
  local name="$1" fixture="$2" exclude="$3" labels="$4" expected="$5" want_rc="$6"
  local line rc=0
  line="$(PR_SIZE_EXCLUDE="$exclude" PR_LABELS="$labels" bash "$script" "$fixtures/$fixture")" || rc=$?
  if [ "$rc" -ne "$want_rc" ] || [ "$line" != "$expected" ]; then
    echo "FAIL $name"
    echo "  expected: rc=$want_rc line=$expected"
    echo "  actual:   rc=$rc line=$line"
    failures=$((failures + 1))
  else
    echo "ok $name"
  fi
}

expect "excluded paths stay out of both counts, deletions ignored" \
  mixed.json "$TEST_EXCLUDE" "[]" \
  "added=31 files=4 bucket=size/30 over_limit=0" 0

expect "empty exclusion list counts everything" \
  mixed.json "" "[]" \
  "added=1731 files=7 bucket=size/1000 over_limit=1" 1

expect "exactly 1000 added lines sits on the red line, not over" \
  at-the-red-line.json "" "[]" \
  "added=1000 files=2 bucket=size/1000 over_limit=0" 0

expect "one line past the red line fails without the override" \
  over-the-line.json "" "[]" \
  "added=1001 files=2 bucket=size/1000 over_limit=1" 1

expect "the emergency override label passes above the red line" \
  over-the-line.json "" "$OVERRIDE_LABEL" \
  "added=1001 files=2 bucket=size/1000 over_limit=1" 0

if [ "$failures" -gt 0 ]; then
  echo "$failures test(s) failed" >&2
  exit 1
fi
echo "all pr-size tests passed"
