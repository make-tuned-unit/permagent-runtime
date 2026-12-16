"""Evidence checks on synthetic receipts and task IDs only."""
import unittest
from unittest.mock import patch
from pathlib import Path

if __package__:
    from . import polyglot_score as s
else:
    import polyglot_score as s


def sample():
    return dict(task="fixture", profile="full", compact=False, exit_code=0, requests=1,
                answer="def hello(): pass", seconds=3, prompt_sha256=s.sha(b"instructions"),
                system_sha256=s.pair.PROFILES["full"], verified=True,
                calls=[dict(provider="ollama", model=s.proposal.MODEL, cost_tier="local_free",
                            cost_usd=0, input_tokens=5, output_tokens=8, tool_call_count=0)])


class TestScores(unittest.TestCase):
    def test_balanced_order(self):
        tasks = [str(i) for i in range(34)]
        schedule = list(s.pair.order(tasks))
        self.assertEqual(len(set(schedule)), 68)
        self.assertEqual(len(schedule), 68)
        self.assertEqual(sum(schedule.index((t, "compact")) < schedule.index((t, "full"))
                             for t in tasks), 17)

    def test_tamper(self):
        row = sample()
        check = lambda r: s.validate(r, "fixture", "full", "instructions")
        check(row)
        for key, value in (("task", "other"), ("compact", True), ("system_sha256", "x"),
                           ("prompt_sha256", "x"), ("requests", 2), ("exit_code", 1),
                           ("calls", row["calls"] * 2)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                check(dict(row, **{key: value}))
        for key, value in (("model", "other"), ("tool_call_count", 1), ("input_tokens", None),
                           ("cost_usd", 1)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                check(dict(row, calls=[dict(row["calls"][0], **{key: value})]))

    def test_interrupted_remains_unknown(self):
        r = dict(task="fixture", profile="full", error="interrupted")
        s.validate(r, "fixture", "full", "instructions")
        with patch.object(s.grader, "grade") as grade:
            result = s.evaluate(Path("/unused"), r, 3)
            grade.assert_not_called()
        self.assertFalse(result["passed"])
        self.assertIsNone(result["input_tokens"])
        self.assertIsNone(result["api_usd"])

    def test_unchanged_never_passes(self):
        row = sample()
        with patch.object(Path, "read_bytes", return_value=b'{"files":{"solution":["foo.py"]}}'), \
                patch.object(Path, "read_text", return_value="def hello(): pass\n"), \
                patch.object(s.grader, "grade") as grade:
            result = s.evaluate(Path("/unused"), row, 3)
            grade.assert_not_called()
        self.assertFalse(result["passed"])
        self.assertEqual(result["input_tokens"], 5)


if __name__ == "__main__":
    unittest.main()
