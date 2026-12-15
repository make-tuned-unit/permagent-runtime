"""No model or account needed. Use an isolated, mocked proposal."""
import contextlib
from io import StringIO
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
from unittest.mock import patch

import propose


class TestProposal(unittest.TestCase):
    def test_first_block_only(self):
        value = "note\n```py\ndef f(): return 2\n```\n```python\ndef f(): return 3\n```"
        self.assertEqual(propose.replacement(value), "def f(): return 2\n")
        self.assertEqual(propose.replacement("a=2"), "a=2\n")
        self.assertEqual(propose.replacement("```python\npass"), "")

    def test_request_guards_before_launch(self):
        for data in ("{{ secret }}", "{% include 'x' %}", "{#", "<info-msg>", "x" * 32001):
            with patch.object(propose.subprocess, "Popen") as launch, self.assertRaises(ValueError):
                propose.generate(Path("/fake"), data, True)
            launch.assert_not_called()

    def test_reject_remote_tag(self):
        model = dict(name=propose.MODEL, digest="d"*64, remote_host="example.invalid")
        with patch.object(propose, "api", return_value=dict(models=[model])), self.assertRaises(ValueError):
            propose.model_digest()

    def test_read_only_proposal(self):
        with tempfile.TemporaryDirectory() as d:
            file = Path(d) / "fix.py"
            original = "def f(): return 1\n"
            file.write_text(original)
            for full in (False, True):
                stdout, stderr = StringIO(), StringIO()
                argv = ["propose.py", str(file), "Return two", "--binary", sys.executable]
                if full:
                    argv.append("--full")
                result = dict(answer="def f(): return 2\n", calls=[dict(input_tokens=8, output_tokens=2)])
                with patch.object(sys, "argv", argv), patch.object(propose, "model_digest"), \
                        patch.object(propose, "generate", return_value=result) as gen, \
                        contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                    propose.main()
                self.assertEqual(file.read_text(), original)
                self.assertIn("+def f(): return 2", stdout.getvalue())
                self.assertIn("8 input", stderr.getvalue())
                self.assertEqual(gen.call_args.args[-1], not full)
                self.assertIn(original, gen.call_args.args[1])

    def test_reject_control_chars_before_diff(self):
        with tempfile.TemporaryDirectory() as d:
            file = Path(d) / "fix.py"
            file.write_text("pass\n")
            out = StringIO()
            with patch.object(sys, "argv", ["prog", str(file), "fix", "--binary", sys.executable]), \
                    patch.object(propose, "model_digest"), patch.object(propose, "generate",
                        return_value=dict(answer="print(1)\n#\x1b[31m")), \
                    contextlib.redirect_stdout(out), contextlib.redirect_stderr(StringIO()), \
                    self.assertRaises(SystemExit):
                propose.main()
            self.assertEqual(out.getvalue(), "")

    def test_ledger_matches_exact_request(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            logs = root / "profile/logs"
            logs.mkdir(parents=True)
            db = root / "profile/spectral/permagent.db"
            db.parent.mkdir()
            with contextlib.closing(sqlite3.connect(db)) as c:
                c.execute("CREATE TABLE cost_ledger(provider,model,cost_tier,input_tokens,output_tokens,cost_usd,tool_call_count)")
                c.execute("INSERT INTO cost_ledger VALUES ('ollama',?,'local_free',10,4,0,0)", (propose.MODEL,))
                c.commit()
            row = dict(input=dict(model=propose.MODEL, options={"temperature": 0},
                                  messages=[dict(role="system", content="s"), dict(role="user", content="task")]))
            path = logs / "llm_request.x.jsonl"
            path.write_text(json.dumps(row))
            self.assertTrue(propose.receipt(root, "task")["verified"])
            self.assertFalse(propose.receipt(root, "other")["verified"])
            path.write_text((json.dumps(row) + "\n") * 2)
            self.assertFalse(propose.receipt(root, "task")["verified"])


if __name__ == "__main__":
    unittest.main()
