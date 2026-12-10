"""Tests of suggestion-log-summary.py. Run: python3 -I scripts/test_suggestion_log_summary.py"""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
SCRIPT = SCRIPTS / "suggestion-log-summary.py"
SAMPLE = SCRIPTS / "testdata" / "suggestion-log"


def run(*args):
    return subprocess.run(
        [sys.executable, "-I", str(SCRIPT), *args],
        capture_output=True,
        text=True,
        check=False,
    )


def table_row(output, source):
    """The numbers of the table row of `source`."""
    for line in output.splitlines():
        if line.startswith(source + "  "):
            return [int(cell) for cell in line[len(source) :].split()]
    raise AssertionError(f"no row for {source!r} in:\n{output}")


class SummaryTest(unittest.TestCase):
    def test_counts_each_source(self):
        result = run("--dir", str(SAMPLE), "--since", "2026-12-08")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        out = result.stdout
        self.assertIn("29 events since 2026-12-08", out)
        # shown, applied, ignored, fixed differently, applied manually, gone, to dictionary,
        # rule off
        self.assertEqual(table_row(out, "AI check"), [3, 1, 1, 1, 0, 0, 0, 0])
        self.assertEqual(table_row(out, "AI check (hidden)"), [2, 1, 0, 0, 0, 0, 0, 0])
        self.assertEqual(table_row(out, "SpellCheck"), [3, 0, 0, 0, 1, 1, 1, 0])
        self.assertEqual(table_row(out, "AnA"), [1, 1, 0, 0, 0, 0, 0, 0])
        self.assertEqual(table_row(out, "AgreementRule"), [1, 0, 0, 0, 0, 0, 0, 1])
        self.assertEqual(table_row(out, "total"), [10, 3, 1, 1, 1, 1, 1, 1])

    def test_lists_the_ai_suggestions_that_were_fixed_differently_or_ignored(self):
        out = run("--dir", str(SAMPLE), "--since", "2026-12-08").stdout

        self.assertIn("sentence:   I guess you fix broke it, or the fixes", out)
        self.assertIn("suggestion: Replace with: “you fixed”", out)
        self.assertIn("reason:     The verb must be in the past tense.", out)
        self.assertIn("user wrote: your fix", out)
        self.assertIn("ignored  (com.tinyspeck.slackmacgap)", out)
        self.assertIn("sentence:   Let's grab lunch at noon tomorrow.", out)
        # Harper suggestions and applied AI suggestions are not in the list.
        self.assertNotIn("sentence:   Did you recieve the file?", out)
        self.assertNotIn("sentence:   I saw teh cat yesterday and we go home.", out)

    def test_summarizes_ai_checks_and_fix_all(self):
        out = run("--dir", str(SAMPLE), "--since", "2026-12-08").stdout

        self.assertIn(
            "AI checks: 8 sentences (correct 1, fixed 5, rejected 1, failed 1), median time 1142 ms",
            out,
        )
        self.assertIn("Fix all: 2 clicks (nothing_to_fix 1, written 1)", out)

    def test_fix_all_previews_are_not_counted_as_clicks(self):
        folder = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, folder)
        lines = [
            '{"time": "2026-12-10T10:00:00.000+01:00", "event": "fix_all", "app": "a", "outcome": "%s", "edits": []}'
            % outcome
            for outcome in ["preview_shown", "written", "preview_shown", "preview_cancelled"]
        ]
        (folder / "2026-12-10.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")

        out = run("--dir", str(folder)).stdout

        self.assertIn("Fix all: 2 clicks (preview_cancelled 1, written 1), 2 previews", out)

    def test_mode_counts_only_the_events_of_one_mode(self):
        folder = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, folder)
        shown = (
            '{"time": "2026-12-10T10:00:00.000+01:00", %s"event": "shown", "app": "a", '
            '"source": "llm", "rule": "LocalLlm", "sentence": "We goed.", "hidden": false}'
        )
        lines = [shown % "", shown % '"mode": "llm_only", ', shown % '"mode": "llm_only", ']
        (folder / "2026-12-10.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")

        everything = run("--dir", str(folder)).stdout
        llm_only = run("--dir", str(folder), "--mode", "llm_only").stdout
        rules = run("--dir", str(folder), "--mode", "rules").stdout

        self.assertIn("3 events in", everything)
        self.assertEqual(table_row(everything, "AI check"), [3, 0, 0, 0, 0, 0, 0, 0])
        self.assertIn("2 events in mode llm_only in", llm_only)
        self.assertEqual(table_row(llm_only, "AI check"), [2, 0, 0, 0, 0, 0, 0, 0])
        self.assertIn("1 events in mode rules in", rules)
        self.assertEqual(table_row(rules, "AI check"), [1, 0, 0, 0, 0, 0, 0, 0])
        self.assertNotEqual(run("--dir", str(folder), "--mode", "llm").returncode, 0)

    def test_since_limits_the_time_range(self):
        everything = run("--dir", str(SAMPLE)).stdout
        self.assertIn("31 events in", everything)
        self.assertEqual(table_row(everything, "SpellCheck"), [4, 1, 0, 0, 1, 1, 1, 0])

        nothing = run("--dir", str(SAMPLE), "--since", "2026-12-09").stdout
        self.assertIn("0 events since 2026-12-09", nothing)
        self.assertIn("(no suggestion events)", nothing)

    def test_bad_lines_are_skipped_with_a_warning(self):
        folder = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, folder)
        shutil.copy(SAMPLE / "2026-12-08.jsonl", folder / "2026-12-08.jsonl")
        with (folder / "2026-12-08.jsonl").open("a", encoding="utf-8") as file:
            file.write("not json\n")
            file.write('{"event": "shown"}\n')
            file.write("[1, 2]\n")
        (folder / "notes.txt").write_text("not a log file\n", encoding="utf-8")

        result = run("--dir", str(folder))

        self.assertEqual(result.returncode, 0)
        self.assertIn("29 events in", result.stdout)
        self.assertEqual(result.stderr.count("warning:"), 3)
        self.assertIn("2026-12-08.jsonl:30: skipped, not JSON", result.stderr)

    def test_bad_arguments_and_a_missing_folder_fail(self):
        self.assertNotEqual(run("--dir", str(SAMPLE), "--since", "8.12.2026").returncode, 0)

        result = run("--dir", str(SAMPLE / "missing"))
        self.assertEqual(result.returncode, 1)
        self.assertIn("No log folder", result.stderr)


if __name__ == "__main__":
    unittest.main()
