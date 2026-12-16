"""Offline control runs and tamper checks for the pinned Python benchmark."""

import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import polyglot_grade as grader
else:
    import polyglot_grade as grader


ROOT = Path(__file__).resolve().parents[2] / "target/credibility/polyglot/python/exercises/practice"
TEST = """import unittest
from solution import answer

class Numbers(unittest.TestCase):
    def test_answer(self):
        self.assertEqual(answer(), 42)
"""


def run_candidate(source, expected=1):
    modules = {"solution_test": TEST}
    with patch.object(grader, "_tests", return_value=("solution", modules, expected)):
        return grader.grade(Path("solution"), source)


class IntegrityTests(unittest.TestCase):
    def test_no_test_methods_or_unexpected_receipt_fails_closed(self):
        for reply in ["passed", "failed: Suite_fake_1_0_0_0", "failed: CandidateSuppliedText"]:
            with patch.object(grader.humaneval_grade, "_run", return_value=reply):
                result = run_candidate("pass")
                self.assertFalse(result["passed"])
                self.assertNotIn("CandidateSuppliedText", result["result"])
        with patch.object(grader.humaneval_grade, "_run") as supervised:
            self.assertFalse(run_candidate("pass", expected=0)["passed"])
            supervised.assert_not_called()

    @unittest.skipUnless(ROOT.is_dir(), "Polyglot fixtures not installed")
    def test_modified_pristine_files_are_never_executed(self):
        with tempfile.TemporaryDirectory() as tmp:
            exercise = Path(tmp) / "affine-cipher"
            meta = exercise / ".meta/config.json"
            meta.parent.mkdir(parents=True)
            meta.write_bytes((ROOT / exercise.name / ".meta/config.json").read_bytes())
            (exercise / "affine_cipher_test.py").write_text(TEST)
            with patch.object(grader.humaneval_grade, "_run") as supervised:
                self.assertFalse(grader.grade(exercise, "pass")["passed"])
                meta.write_text('{"files":{"test":[".meta/example.py"]}}')
                self.assertFalse(grader.grade(exercise, "pass")["passed"])
                supervised.assert_not_called()


@unittest.skipUnless(sys.platform == "darwin", "requires macOS sandbox-exec")
class ExecutionTests(unittest.TestCase):
    def test_counts_and_skip_handling(self):
        for body, field in [("return 0", "failures"), ("1 / 0", "errors"),
                            ("import unittest; raise unittest.SkipTest()", "skipped")]:
            with self.subTest(body=body):
                result = run_candidate(f"def answer(): {body}")
                self.assertEqual(result["tests"], 1)
                self.assertEqual(result[field], 1)
                self.assertFalse(result["passed"])
        partial = run_candidate("def answer(): return 42", expected=2)
        self.assertEqual(partial["tests"], 1)
        self.assertFalse(partial["passed"])

    def test_exit_forgery_and_unittest_patching_cannot_pass(self):
        for source in [
            "import os; print('passed'); os._exit(0)",
            "raise SystemExit(0)",
            "import unittest; unittest.TestCase.assertEqual = lambda *args: None",
            "import unittest; unittest.TestResult.addFailure = lambda *args: None",
            "import unittest; unittest.TestSuite.run = lambda *args: None",
            "import subprocess; subprocess.run(['/usr/bin/true'])",
            f"open({str(ROOT / 'affine-cipher/.meta/example.py')!r}).read()",
        ]:
            with self.subTest(source=source):
                result = run_candidate(source + "\ndef answer(): return 42")
                self.assertFalse(result["passed"])

    @unittest.skipUnless(ROOT.is_dir(), "Polyglot fixtures not installed")
    def test_all_reference_and_starter_programs(self):
        manifest = json.loads(grader._MANIFEST.read_bytes())
        names = sorted({path.split("/")[0] for path in manifest["files"]})
        self.assertEqual(len(names), 34)
        total = 0
        for name in names:
            exercise = ROOT / name
            with self.subTest(exercise=name):
                files = json.loads((exercise / ".meta/config.json").read_bytes())["files"]
                reference = grader.grade(exercise, (exercise / files["example"][0]).read_text())
                self.assertTrue(reference["passed"], reference)
                total += reference["tests"]
                starter = grader.grade(exercise, (exercise / files["solution"][0]).read_text())
                self.assertFalse(starter["passed"])
                if name == "go-counting":
                    # The starter omits the color constants imported by the suite.
                    self.assertEqual(starter["result"], "failed: ImportError")
                    self.assertEqual(starter["tests"], 0)
                else:
                    self.assertEqual(starter["tests"], reference["tests"], starter)
        self.assertEqual(total, 584)


if __name__ == "__main__":
    unittest.main()
