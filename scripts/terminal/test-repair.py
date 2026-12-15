"""Local edit search, isolation and fail-closed regression tests."""
import contextlib
from io import StringIO
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import repair

CODE = "def valid(n):\n    return n > 4\n"
TEST = """import unittest
from sample import valid
class Example(unittest.TestCase):
    def test_small(self): self.assertFalse(valid(3))
    def test_boundary(self): self.assertTrue(valid(4))
    def test_large(self): self.assertTrue(valid(5))
"""


class Search(unittest.TestCase):
    def test_exclude_untouched_lines_and_preserve_unicode(self):
        source = "a = 0\nπ = 5; b = π + 7 # π\n"
        variants = list(repair.variants(source, {1: [1, 0], 2: [0, 1]}, 1))
        self.assertEqual(variants, [(2, "operator", source.replace("+ 7", "- 7"))])

    def test_suspiciousness_and_bounds(self):
        options = list(repair.variants("i += 3\nj = product(left, right)\n",
                                       {1: [0, 3], 2: [8, 1]}, 3))
        self.assertEqual(len(options), 3)
        self.assertIn("i -= 3", options[0][2])
        self.assertEqual(len(set(x[2] for x in options)), 3)
        with self.assertRaises(ValueError):
            repair.repair("sample", CODE, {"tests": TEST}, limit=49)

    def test_candidate_must_pass_twice(self):
        with patch.object(repair.sandbox, "check", side_effect=[(1, {2: [1, 1]}), (0, {}), None]):
            r = repair.repair("sample", CODE, {"tests": TEST}, limit=1)
            self.assertFalse(r["attempts"][0]["confirmed"])
            self.assertNotIn("source", r)

    def test_no_tests_and_name_collision(self):
        for tests in ({"sample": TEST}, {"test_example": "pass"}):
            with self.assertRaises(ValueError):
                repair.repair("sample", CODE, tests)

    def test_sandbox_required(self):
        with patch.object(repair.sandbox, "_command", side_effect=RuntimeError("sandbox required")):
            with self.assertRaisesRegex(RuntimeError, "sandbox required"):
                repair.repair("sample", CODE, {"tests": TEST})


@unittest.skipUnless(sys.platform == "darwin", "requires macOS sandbox-exec")
class Isolated(unittest.TestCase):
    def test_preview_and_confirmation_do_not_change_checkout(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "sample.py"
            test = path.with_name("test_sample.py")
            path.write_text(CODE)
            test.write_text(TEST)
            with patch.object(sys, "argv", ["repair.py", str(path), str(test)]), \
                 contextlib.redirect_stdout(StringIO()) as out, contextlib.redirect_stderr(StringIO()):
                self.assertEqual(repair.main(), 0)
            self.assertIn("+    return n >= 4", out.getvalue())
            self.assertEqual(path.read_text(), CODE)
            self.assertEqual(test.read_text(), TEST)

    def test_no_network_files_or_early_exit(self):
        with tempfile.TemporaryDirectory() as folder:
            secret = Path(folder) / "text"
            secret.write_text("private")
            for code in (f"open({str(secret)!r}).read()", f"open({str(secret)!r}, 'w')",
                         "import socket; socket.socket()", "import os; os._exit(0)"):
                with self.subTest(code=code):
                    result = repair.repair("sample", code + "\n" + CODE, {"tests": TEST})
                    self.assertEqual(result["state"], "incomplete")
            self.assertEqual(secret.read_text(), "private")

    def test_passing_skipped_and_unsolved_modules(self):
        statuses = [(CODE.replace(">", ">="), TEST, "already passing"),
                    (CODE, TEST.replace("self.assertTrue(valid(4))", 'self.skipTest("skip")'), "incomplete"),
                    ("def valid(n): return True", TEST, "no verified change")]
        for code, test, state in statuses:
            with self.subTest(state=state):
                result = repair.repair("sample", code, {"tests": test})
                self.assertEqual(result["state"], state)
                self.assertNotIn("source", result)


if __name__ == "__main__":
    unittest.main()
