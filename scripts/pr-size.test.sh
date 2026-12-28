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

# Label-name mapping: the bucket the script reports must match the label it
# would pin, checked at every threshold. Fixtures are built inline so the
# mapping cases live next to the thresholds they exercise.
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# expect_label <name> <fixture-json> <expected-label> <expected-exit>
expect_label() {
  local name="$1" json="$2" want_label="$3" want_rc="$4" line rc=0 label
  printf '%s' "$json" > "$tmp/files.json"
  : > "$tmp/out"
  line="$(PR_SIZE_EXCLUDE="" PR_LABELS="[]" GITHUB_OUTPUT="$tmp/out" \
    bash "$script" "$tmp/files.json")" || rc=$?
  label="$(sed -n 's/^label=//p' "$tmp/out")"
  if [ "$rc" -ne "$want_rc" ] || [ "$label" != "$want_label" ]; then
    echo "FAIL $name"
    echo "  expected: rc=$want_rc label=$want_label"
    echo "  actual:   rc=$rc label=$label"
    failures=$((failures + 1))
  else
    echo "ok $name"
  fi
}

expect_label "below the first threshold maps to size/0" \
  '[{"filename":"a.go","additions":3},{"filename":"b.go","additions":4}]' \
  "size/0" 0

expect_label "exactly 10 added lines maps to size/10" \
  '[{"filename":"a.go","additions":10}]' \
  "size/10" 0

expect_label "exactly 30 added lines maps to size/30" \
  '[{"filename":"a.go","additions":30}]' \
  "size/30" 0

expect_label "exactly 100 added lines maps to size/100" \
  '[{"filename":"a.go","additions":100}]' \
  "size/100" 0

expect_label "exactly 400 added lines maps to size/400" \
  '[{"filename":"a.go","additions":400}]' \
  "size/400" 0

expect_label "exactly 1000 added lines maps to size/1000" \
  '[{"filename":"a.go","additions":1000}]' \
  "size/1000" 0

if [ "$failures" -gt 0 ]; then
  echo "$failures test(s) failed" >&2
  exit 1
fi
echo "all pr-size tests passed"
