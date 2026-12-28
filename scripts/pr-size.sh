#!/usr/bin/env bash
# Pull-request size accounting for the CI size gate (see .github/workflows/pr-size.yml).
#
# Usage: pr-size.sh <files.json>
#   <files.json> is the JSON array from repos/{owner}/{repo}/pulls/{n}/files.
#   PR_LABELS (optional) is a JSON array of the pull request's label names.
#   PR_SIZE_EXCLUDE (optional) is an extended regex of excluded file paths;
#   it lives in the workflow, so this script never owns the list.
#
# Counting rules:
#   - Additions of hand-written code count in full; deletions are ignored.
#   - Files matching PR_SIZE_EXCLUDE are left out of both the added-line
#     total and the changed-file count.
#   - Red line: 1000 added lines or 20 changed files.
#   - The emergency override label is named in pr-size.yml.
#
# Prints one "key=value" summary line and exits nonzero when the pull request
# crosses the red line without the override label. The bucket label name is
# written to GITHUB_OUTPUT as "label=<name>" when GITHUB_OUTPUT is set.
set -euo pipefail

readonly RED_LINE_ADDED=1000
readonly RED_LINE_FILES=20
readonly OVERRIDE_LABEL="size/emergency-override"

files_file="${1:?usage: pr-size.sh <files.json>}"
labels_json="${PR_LABELS:-[]}"

# Everything counts when no exclusion regex is set.
filter='if $re == "" then true else (.filename | test($re)) | not end'

line="$(jq -r --arg re "${PR_SIZE_EXCLUDE:-}" '
  (map(select('"$filter"'))) as $kept
  | ($kept | map(.additions) | add // 0) as $added
  | ($kept | length) as $files
  | (if $added >= 1000 then "size/1000"
     elif $added >= 400 then "size/400"
     elif $added >= 100 then "size/100"
     elif $added >= 30 then "size/30"
     elif $added >= 10 then "size/10"
     else "size/0" end) as $bucket
  | (if $added > '"$RED_LINE_ADDED"' or $files > '"$RED_LINE_FILES"' then 1 else 0 end) as $over
  | "added=\($added) files=\($files) bucket=\($bucket) over_limit=\($over)"
  ' "$files_file")"

echo "$line"
echo "$line" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"

bucket="$(sed -E 's/.*bucket=([^ ]+).*/\1/' <<< "$line")"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "label=$bucket" >> "$GITHUB_OUTPUT"
fi

added=$(sed -E 's/.*added=([0-9]+).*/\1/' <<< "$line")
files=$(sed -E 's/.*files=([0-9]+).*/\1/' <<< "$line")
over_limit=$(sed -E 's/.*over_limit=([0-9]+).*/\1/' <<< "$line")

override=0
if printf '%s' "$labels_json" | jq -e --arg l "$OVERRIDE_LABEL" 'index($l) != null' >/dev/null 2>&1; then
  override=1
fi

if [ "$over_limit" -eq 1 ] && [ "$override" -ne 1 ]; then
  echo "size check FAILED: ${added} added lines across ${files} files cross the red line (${RED_LINE_ADDED} added lines or ${RED_LINE_FILES} files); the ${OVERRIDE_LABEL} label is the documented override" >&2
  exit 1
fi
