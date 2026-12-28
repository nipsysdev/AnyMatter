import json
import os
import re
import sys

RED_LINE_ADDED = 1000
RED_LINE_FILES = 20
OVERRIDE_LABEL = "size/emergency-override"
BUCKET_THRESHOLDS = (10, 30, 100, 400, 1000)


def bucket_label(added):
    label = "size/0"
    for threshold in BUCKET_THRESHOLDS:
        if added >= threshold:
            label = "size/%d" % threshold
    return label


def plural(count, word):
    return word if count == 1 else word + "s"


def validate(entries):
    # The API never sends negatives; fail closed on garbage with a distinct code.
    if not isinstance(entries, list):
        sys.exit(invalid_input("file list is not a JSON array"))
    for entry in entries:
        if not isinstance(entry, dict) or "filename" not in entry or "additions" not in entry:
            sys.exit(invalid_input("entry missing filename or additions"))
        additions = entry["additions"]
        if isinstance(additions, bool) or not isinstance(additions, int) or additions < 0:
            sys.exit(invalid_input("additions is not a non-negative integer"))


def invalid_input(reason):
    print("invalid input: %s" % reason, file=sys.stderr)
    return 2


def main():
    if len(sys.argv) != 2:
        print("usage: pr_size.py <files.json>", file=sys.stderr)
        sys.exit(2)
    with open(sys.argv[1]) as files_file:
        entries = json.load(files_file)
    validate(entries)

    exclude = os.environ.get("PR_SIZE_EXCLUDE", "")
    excluded = re.compile(exclude) if exclude else None
    kept = [e for e in entries if not (excluded and excluded.search(e["filename"]))]
    added = sum(e["additions"] for e in kept)
    file_count = len(kept)
    over_limit = 1 if added > RED_LINE_ADDED or file_count > RED_LINE_FILES else 0

    line = "added=%d files=%d bucket=%s over_limit=%d" % (
        added, file_count, bucket_label(added), over_limit)
    print(line)

    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_path:
        with open(summary_path, "a") as summary:
            summary.write(line + "\n")
    output_path = os.environ.get("GITHUB_OUTPUT")
    if output_path:
        with open(output_path, "a") as output:
            output.write("label=%s\n" % bucket_label(added))

    labels = json.loads(os.environ.get("PR_LABELS") or "[]")
    if over_limit and OVERRIDE_LABEL not in labels:
        print(
            "size check FAILED: %d added %s across %d %s; the red line is "
            "%d added lines or %d files; the %s label is the documented override"
            % (added, plural(added, "line"), file_count, plural(file_count, "file"),
               RED_LINE_ADDED, RED_LINE_FILES, OVERRIDE_LABEL),
            file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
