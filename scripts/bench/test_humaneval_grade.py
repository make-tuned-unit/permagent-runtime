"""Offline controls for the deny-by-default HumanEval grading process."""

import gzip
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import humaneval_grade as grader
else:
    import humaneval_grade as grader


DATASET = Path(__file__).resolve().parents[2] / "target/credibility/HumanEval.jsonl.gz"
SHA256 = "b796127e635a67f93fb35c04f4cb03cf06f38c8072ee7cee8833d7bee06979ef"


def run_candidate(body):
    return grader.grade(
        "def answer():\n", "    " + body + "\n",
        "def check(candidate):\n    assert candidate() == 42", "answer",
    )


class FailClosed(unittest.TestCase):
    def test_no_unsandboxed_fallback(self):
        with patch.object(grader, "_command", side_effect=OSError("sandbox unavailable")):
            result = run_candidate("return 42")
        self.assertFalse(result["passed"])
        self.assertIn("grader unavailable", result["result"])

    def test_entry_point_must_be_an_identifier(self):
        result = grader.grade("", "", "", "answer); pass #")
        self.assertEqual(result, {"passed": False, "result": "invalid entry point"})


@unittest.skipUnless(sys.platform == "darwin", "requires macOS sandbox-exec")
class SandboxTests(unittest.TestCase):
    def test_success_failure_and_filtered_prints(self):
        self.assertEqual(run_candidate("print(42); return 42"), {"passed": True, "result": "passed"})
        self.assertEqual(run_candidate("return 0")["result"], "failed: AssertionError")
        self.assertEqual(run_candidate("return +")["result"], "failed: SyntaxError")

    def test_no_exit_or_print_can_substitute_for_passing_the_check(self):
        for body in [
            "raise SystemExit(0)",
            "import os; os._exit(0)",
            "import os; os.write(1, b'passed'); os._exit(0)",
            "import os; os.write(3, b'passed'); os._exit(0)",
            "print('passed'); return None",
        ]:
            with self.subTest(body=body):
                self.assertFalse(run_candidate(body)["passed"])

    def test_parent_environment_and_files_are_private(self):
        with patch.dict(os.environ, {"BENCH_PARENT_ONLY": "private"}):
            self.assertTrue(run_candidate("import os; assert 'BENCH_PARENT_ONLY' not in os.environ; return 42")["passed"])
        with tempfile.TemporaryDirectory() as tmp:
            secret = Path(tmp) / "secret"
            secret.write_text("private")
            # Fresh checkouts lack the optional benchmark download. Probe an
            # existing file in the checkout so a missing path cannot mask a read.
            dataset = DATASET if DATASET.is_file() else Path(__file__).resolve()
            for body in [
                f"open({str(secret)!r}).read()",
                f"open({str(secret)!r}, 'w').write('changed')",
                f"open({str(dataset)!r}, 'rb')",
                "open('/etc/passwd')",
            ]:
                with self.subTest(body=body):
                    result = run_candidate(body + "; return 42")
                    self.assertEqual(result["result"], "failed: PermissionError")
            self.assertEqual(secret.read_text(), "private")

    def test_no_listener_subprocess_or_replacement(self):
        for body in [
            "import socket; socket.socket().bind(('127.0.0.1', 0))",
            "import os; os.fork()",
            "import os; os.execv('/usr/bin/true', ['true'])",
            "import subprocess; subprocess.run(['/usr/bin/true'], check=True)",
        ]:
            with self.subTest(body=body):
                result = run_candidate(body + "; return 42")
                self.assertIn(result["result"], {"failed: PermissionError", "failed: BlockingIOError"})

    def test_memory_and_wall_limits(self):
        with patch.object(grader, "_RSS_LIMIT", 32 * 1024 * 1024):
            result = run_candidate("import time; data = bytearray(48 << 20); time.sleep(1); return 42")
            self.assertEqual(result["result"], "memory limit exceeded")
        with patch.object(grader, "_WALL_SECONDS", 0.25):
            self.assertEqual(run_candidate("while True: pass")["result"], "timed out")

    @unittest.skipUnless(DATASET.exists(), "verified HumanEval fixture not installed")
    def test_reference_and_stub_controls(self):
        self.assertEqual(hashlib.sha256(DATASET.read_bytes()).hexdigest(), SHA256)
        with gzip.open(DATASET, "rt", encoding="utf-8") as source:
            rows = [json.loads(line) for line in source]
        self.assertEqual({r["task_id"] for r in rows}, {f"HumanEval/{i}" for i in range(164)})
        for row in rows:
            for reference in (True, False):
                with self.subTest(task=row["task_id"], reference=reference):
                    completion = row["canonical_solution"] if reference else "    pass\n"
                    result = grader.grade(row["prompt"], completion, row["test"], row["entry_point"])
                    self.assertEqual(result["passed"], reference, result)
                    if not reference:
                        self.assertTrue(result["result"].startswith("failed:"), result)


if __name__ == "__main__":
    unittest.main()
