import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "pr_size.py"
FIXTURE_DIR = Path(__file__).resolve().parent / "fixtures" / "pr-size"
WORKFLOW = Path(__file__).resolve().parents[1] / ".github" / "workflows" / "pr-size.yml"


def workflow_exclude():
    # Production value is the only source of truth; a copy here would drift.
    matches = re.findall(r"^  PR_SIZE_EXCLUDE: '(.*)'\s*$", WORKFLOW.read_text(), re.MULTILINE)
    if len(matches) != 1:
        raise AssertionError(
            "expected exactly one workflow-level PR_SIZE_EXCLUDE in %s, found %d"
            % (WORKFLOW, len(matches)))
    return matches[0].replace("''", "'")


def script_label(name):
    matches = re.findall(r'^%s = "(.*)"$' % re.escape(name), SCRIPT.read_text(), re.MULTILINE)
    if len(matches) != 1:
        raise AssertionError(
            "expected exactly one %s in %s, found %d" % (name, SCRIPT, len(matches)))
    return matches[0]


def fixture(name):
    return json.loads((FIXTURE_DIR / name).read_text())


def over_line_entry():
    return [{"filename": "src/a.ts", "additions": 1500}]


def over_file_red_line_entries():
    return [{"filename": "src/moved%d.ts" % i, "additions": 74} for i in range(20)] + \
        [{"filename": "src/last.ts", "additions": 20}]


def run_gate(entries, labels="[]", exclude=None):
    with tempfile.TemporaryDirectory() as directory:
        files_path = Path(directory) / "files.json"
        files_path.write_text(json.dumps(entries))
        env = dict(os.environ, PR_LABELS=labels, GITHUB_OUTPUT=str(Path(directory) / "out.txt"))
        env["PR_SIZE_EXCLUDE"] = workflow_exclude() if exclude is None else exclude
        env.pop("GITHUB_STEP_SUMMARY", None)
        result = subprocess.run([sys.executable, str(SCRIPT), str(files_path)],
                                capture_output=True, text=True, env=env)
        output_path = Path(env["GITHUB_OUTPUT"])
        return result, output_path.read_text() if output_path.exists() else ""


class ExclusionTests(unittest.TestCase):
    def test_production_value_excludes_generated_and_vendored_paths(self):
        pattern = re.compile(workflow_exclude())
        excluded = ("deno.lock", "package-lock.json", "web/vendor/lib.js",
                    "third_party/helper.go", "app/dist/bundle.js", "app/build/out.js",
                    "coverage/lcov.info", "public/fixtures/sample.json",
                    "tests/testdata/input.txt", "web/viewer.min.js", "web/viewer.min.css",
                    "snapshot/state.snap", "gen/api.pb.go", "gen/api.pb.ts",
                    "anymatter_eval/scenarios/northlight-machine/roster.json")
        counted = ("src/app/main.ts", "src/lib/util.ts", "README.md", "scripts/pr_size.py",
                   "my-scenarios/x.json")
        for path in excluded:
            self.assertTrue(pattern.search(path), path)
        for path in counted:
            self.assertFalse(pattern.search(path), path)

    def test_mixed_fixture_counts_only_unexcluded_files(self):
        result, output = run_gate(fixture("mixed.json"))
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout.strip(), "added=31 files=4 bucket=size/30 over_limit=0 override=none")
        self.assertEqual(output, "label=size/30\n")


class BucketBoundaryTests(unittest.TestCase):
    def test_boundaries(self):
        for additions, label in ((0, "size/0"), (10, "size/10"), (30, "size/30"),
                                 (100, "size/100"), (400, "size/400"), (1000, "size/1000")):
            result, output = run_gate([{"filename": "src/a.ts", "additions": additions}])
            with self.subTest(additions=additions):
                self.assertEqual(result.returncode, 0)
                self.assertEqual(result.stdout.strip(),
                                 "added=%d files=1 bucket=%s over_limit=0 override=none" % (additions, label))
                self.assertEqual(output, "label=%s\n" % label)


class RedLineTests(unittest.TestCase):
    def test_added_lines_around_red_line(self):
        for additions, expected in ((999, 0), (1000, 0), (1001, 1)):
            result, _ = run_gate([{"filename": "src/a.ts", "additions": additions}])
            with self.subTest(additions=additions):
                self.assertEqual(result.returncode, expected)
                self.assertIn("over_limit=%d" % expected, result.stdout)

    def test_file_count_around_red_line(self):
        for file_count, expected in ((20, 0), (21, 1)):
            entries = [{"filename": "src/file%d.ts" % i, "additions": 1} for i in range(file_count)]
            result, _ = run_gate(entries)
            with self.subTest(files=file_count):
                self.assertEqual(result.returncode, expected)


class OverrideTests(unittest.TestCase):
    def test_override_label_rescues_an_over_line_pull_request(self):
        result, _ = run_gate(fixture("over-the-line.json"), labels='["%s"]' % script_label("OVERRIDE_LABEL"))
        self.assertEqual(result.returncode, 0)
        self.assertIn("over_limit=1", result.stdout)

    def test_empty_labels_do_not_rescue(self):
        result, _ = run_gate(fixture("over-the-line.json"), labels="")
        self.assertEqual(result.returncode, 1)

    def test_failure_message_pluralizes(self):
        result, _ = run_gate(fixture("over-the-line.json"))
        self.assertEqual(result.returncode, 1)
        self.assertIn("1001 added lines across 2 files", result.stderr)

    def test_override_label_rescues_lines_and_files(self):
        override = script_label("OVERRIDE_LABEL")
        result, _ = run_gate(over_file_red_line_entries(), labels='["%s"]' % override)
        self.assertEqual(result.returncode, 0)
        self.assertIn("added=1500 files=21 bucket=size/1000", result.stdout)
        self.assertIn("over_limit=1", result.stdout)
        self.assertIn("override=%s" % override, result.stdout)

    def test_override_label_takes_precedence_over_pure_move(self):
        override = script_label("OVERRIDE_LABEL")
        pure_move = script_label("PURE_MOVE_LABEL")
        result, _ = run_gate(over_file_red_line_entries(),
                             labels='["%s", "%s"]' % (override, pure_move))
        self.assertEqual(result.returncode, 0)
        self.assertIn("over_limit=1", result.stdout)
        self.assertIn("override=%s" % override, result.stdout)


class PureMoveTests(unittest.TestCase):
    def test_pure_move_label_exempts_added_lines(self):
        pure_move = script_label("PURE_MOVE_LABEL")
        entries = [{"filename": "src/moved%d.ts" % i, "additions": 300} for i in range(5)]
        result, _ = run_gate(entries, labels='["%s"]' % pure_move)
        self.assertEqual(result.returncode, 0)
        self.assertIn("added=1500 files=5 bucket=size/1000 over_limit=1", result.stdout)
        self.assertIn("override=%s" % pure_move, result.stdout)

    def test_pure_move_label_under_the_red_line(self):
        pure_move = script_label("PURE_MOVE_LABEL")
        entries = [{"filename": "src/small%d.ts" % i, "additions": 100} for i in range(5)]
        result, _ = run_gate(entries, labels='["%s"]' % pure_move)
        self.assertEqual(result.returncode, 0)
        self.assertIn("over_limit=0", result.stdout)
        self.assertIn("override=none", result.stdout)

    def test_unknown_label_fails_over_the_line(self):
        entries = over_line_entry()
        result, _ = run_gate(entries, labels='["size/unknown"]')
        self.assertEqual(result.returncode, 1)
        self.assertIn("over_limit=1", result.stdout)
        self.assertIn("override=none", result.stdout)

    def test_pure_move_label_does_not_lift_the_file_red_line(self):
        pure_move = script_label("PURE_MOVE_LABEL")
        result, _ = run_gate(over_file_red_line_entries(), labels='["%s"]' % pure_move)
        self.assertEqual(result.returncode, 1)
        self.assertIn("1500 added lines and 21 files", result.stderr)
        self.assertIn("override=none", result.stdout)

    def test_no_label_failure_reports_no_exemption(self):
        entries = over_line_entry()
        result, _ = run_gate(entries)
        self.assertEqual(result.returncode, 1)
        self.assertIn("override=none", result.stdout)


class InvalidInputTests(unittest.TestCase):
    def test_missing_fields_exit_2(self):
        result, _ = run_gate([{"additions": 1}])
        self.assertEqual(result.returncode, 2)
        self.assertIn("invalid input", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_missing_filename_and_additions_exit_2(self):
        result, _ = run_gate([{"filename": "src/a.ts"}])
        self.assertEqual(result.returncode, 2)
        self.assertNotIn("Traceback", result.stderr)

    def test_non_integer_additions_exit_2(self):
        for bad in ("many", 1.5):
            with self.subTest(additions=bad):
                result, _ = run_gate([{"filename": "src/a.ts", "additions": bad}])
                self.assertEqual(result.returncode, 2)
                self.assertNotIn("Traceback", result.stderr)

    def test_negative_additions_exit_2(self):
        result, _ = run_gate([{"filename": "src/a.ts", "additions": -3}])
        self.assertEqual(result.returncode, 2)
        self.assertIn("invalid input", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_malformed_pr_labels_exit_2(self):
        result, _ = run_gate([{"filename": "src/a.ts", "additions": 1}], labels="not-json")
        self.assertEqual(result.returncode, 2)
        self.assertIn("invalid input", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_non_array_pr_labels_exit_2(self):
        for bad in ('"size/pure-move"', "[1, 2]", "null", "[[1]]"):
            with self.subTest(labels=bad):
                result, _ = run_gate([{"filename": "src/a.ts", "additions": 1}], labels=bad)
                self.assertEqual(result.returncode, 2)
                self.assertIn("invalid input", result.stderr)
                self.assertNotIn("Traceback", result.stderr)


class EmptyInputTests(unittest.TestCase):
    def test_empty_file_list(self):
        result, output = run_gate([])
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout.strip(), "added=0 files=0 bucket=size/0 over_limit=0 override=none")
        self.assertEqual(output, "label=size/0\n")


if __name__ == "__main__":
    unittest.main()
