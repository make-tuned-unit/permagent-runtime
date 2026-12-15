"""Check repair evidence using offline controls and optional archived submissions."""

import hashlib
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

if __package__:
    from . import polyglot_feedback as diagnostics
else:
    import polyglot_feedback as diagnostics


DATA = Path(__file__).resolve().parents[2] / "target/credibility"
ROOT = DATA / "polyglot/python/exercises/practice"
ARCHIVE = Path(__file__).resolve().parent / "results/polyglot-python-20261214"
TEST = """import unittest
from solution import answer
class Check(unittest.TestCase):
    def test_correct_value(self):
        self.assertEqual(
            answer(41),
            42,
        )
"""


def control(source, tests=TEST, count=1):
    pristine = ("solution", {"solution_test": tests}, count)
    with patch.object(diagnostics.grader, "_tests", return_value=pristine):
        return diagnostics.feedback(Path("solution"), source)


@unittest.skipUnless(sys.platform == "darwin", "requires macOS sandbox-exec")
class Evidence(unittest.TestCase):
    def test_positive_and_negative_controls(self):
        good = control("def answer(number): return number + 1")
        self.assertIn("1/1 tests, 0 failures, 0 errors", good)
        self.assertNotIn("test_correct_value", good)
        bad = control("def answer(number): return number - 1")
        for value in ("test_correct_value", "actual=40", "expected=42", "answer(41)"):
            self.assertIn(value, bad)
        reversed_test = TEST.replace("answer(41),\n            42,", "42, answer(41),")
        other = control("def answer(number): return 0", reversed_test)
        self.assertIn("expected=42, actual=0", other)

    def test_missing_imports_and_runtime_exceptions(self):
        missing = control("pass")
        self.assertIn("cannot import name 'answer'", missing)
        self.assertIn("Required exports: answer", missing)
        external = control("import absent_module")
        self.assertIn("No module named 'absent_module'", external)
        exception = control("def answer(number): raise ValueError('invalid value')")
        self.assertIn("test_correct_value: ValueError invalid value", exception)

    def test_never_return_stdout_or_traceback_paths(self):
        result = control("""
print('ignored output')
def answer(x):
    raise RuntimeError('at /tmp/untrusted/tree/solution.py in 0x1234abcd')
""")
        for unwanted in ["ignored output", "/tmp", "solution.py", "Traceback", "0x1234abcd"]:
            self.assertNotIn(unwanted, result)
        self.assertIn("RuntimeError", result)
        result = control("import os; os._exit(0)")
        self.assertIn("No valid unittest evidence", result)

    def test_bounded_deterministic_diagnostics(self):
        tests = "import unittest\nfrom solution import answer\nclass Many(unittest.TestCase):\n"
        for i in range(50):
            tests += f"    def test_number_{i:02} (self): self.assertEqual(answer({i}), {i})\n"
        source = "import random\ndef answer(x): return str(random.randint(1, 10**8)) * 900"
        first = control(source, tests, 50)
        self.assertIn("50/50 tests, 50 failures", first)
        self.assertLessEqual(len(first), 3500)
        self.assertEqual(first, control(source, tests, 50))

    def test_supervisor_limits_still_apply(self):
        with patch.object(diagnostics.sandbox, "_WALL_SECONDS", 0.3):
            self.assertEqual(control("while True: pass"), "Execution timed out.")
        with patch.object(diagnostics.sandbox, "_RSS_LIMIT", 32 * 1024 * 1024):
            self.assertEqual(control("import time; x = bytearray(48 << 20); time.sleep(1)"),
                             "Memory limit exceeded.")

    @unittest.skipUnless(ROOT.is_dir(), "Polyglot fixtures not installed")
    def test_compact_replay(self):
        if __package__:
            from .polyglot_pair import propose
        else:
            from polyglot_pair import propose

        rows = list(map(json.loads, (ARCHIVE / "answers.jsonl").read_bytes().splitlines()))
        repairs = list(map(json.loads, (ARCHIVE / "repair/answers.jsonl").read_bytes().splitlines()))
        archived = {r["task"]: r for r in repairs}
        compact = [r for r in rows if r["compact"]]
        self.assertEqual(len(compact), 34)
        self.assertEqual(len(archived), 34)
        self.assertEqual({r["task"] for r in compact}, set(archived))
        for row in compact:
            with self.subTest(exercise=row["task"]):
                path = ROOT / row["task"]
                source = propose.replacement(row["answer"])
                saved = archived[row["task"]]
                self.assertEqual(hashlib.sha256(source.encode()).hexdigest(), saved["first_source_sha256"])
                # A stalled test needs 2.5 CPU seconds to emit its named error.
                # Allow scheduling slack only in this diagnostic regression test.
                # The child CPU cap and the frozen replay command are unchanged.
                wall = diagnostics.sandbox._WALL_SECONDS
                if "TimeoutError test did not terminate" in saved["feedback"]:
                    wall = 20
                with patch.object(diagnostics.sandbox, "_WALL_SECONDS", wall):
                    text = diagnostics.feedback(path, source)
                    self.assertEqual(text, saved["feedback"])
                    self.assertEqual(text, diagnostics.feedback(path, source))
                self.assertTrue(text.startswith("Pristine unittest run"), text)
                self.assertLessEqual(len(text), 3500)
                self.assertNotIn(str(ROOT), text)
                self.assertNotIn("Traceback (most recent call last)", text)
                self.assertTrue("test_" in text or "module setup:" in text, text)


if __name__ == "__main__":
    unittest.main()
