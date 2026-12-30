import json
import os
import re
import sys

RED_LINE_ADDED = 1000
RED_LINE_FILES = 20
OVERRIDE_LABEL = "size/emergency-override"
PURE_MOVE_LABEL = "size/pure-move"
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
    # Garbage fails closed with exit 2, not a red-line verdict.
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


def parse_labels(text):
    try:
        labels = json.loads(text or "[]")
    except json.JSONDecodeError:
        # One exit site: a decode error falls through to the shape check below.
        labels = None
    if not isinstance(labels, list) or not all(isinstance(label, str) for label in labels):
        sys.exit(invalid_input("PR_LABELS is not a JSON array of label names"))
    return labels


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

    labels = parse_labels(os.environ.get("PR_LABELS"))

    # The file red line deliberately stays in force under the pure-move label.
    if over_limit and OVERRIDE_LABEL in labels:
        exemption = OVERRIDE_LABEL
    elif over_limit and PURE_MOVE_LABEL in labels and file_count <= RED_LINE_FILES:
        exemption = PURE_MOVE_LABEL
    else:
        exemption = None

    line = "added=%d files=%d bucket=%s over_limit=%d override=%s" % (
        added, file_count, bucket_label(added), over_limit,
        exemption if exemption is not None else "none")
    print(line)

    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_path:
        with open(summary_path, "a") as summary:
            summary.write(line + "\n")
    output_path = os.environ.get("GITHUB_OUTPUT")
    if output_path:
        with open(output_path, "a") as output:
            output.write("label=%s\n" % bucket_label(added))

    if over_limit and exemption is None:
        if PURE_MOVE_LABEL in labels:
            print(
                "size check FAILED: %d added %s and %d %s. The file red line is "
                "%d files. The %s label does not cover files. The %s label "
                "overrides everything."
                % (added, plural(added, "line"), file_count, plural(file_count, "file"),
                   RED_LINE_FILES, PURE_MOVE_LABEL, OVERRIDE_LABEL),
                file=sys.stderr)
        else:
            print(
                "size check FAILED: %d added %s across %d %s; the red line is "
                "%d added lines or %d files. The %s label overrides everything. "
                "The %s label exempts added lines only."
                % (added, plural(added, "line"), file_count, plural(file_count, "file"),
                   RED_LINE_ADDED, RED_LINE_FILES, OVERRIDE_LABEL, PURE_MOVE_LABEL),
                file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
