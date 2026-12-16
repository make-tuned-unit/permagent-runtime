"""Offline contract tests for the single-sample protocol. No model required."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import humaneval_score as h
    from .humaneval_run import extract
else:
    import humaneval_score as h
    from humaneval_run import extract


def example():
    tasks = [{"task_id": f"HumanEval/{i}", "prompt": "def square(x):\n", "entry_point": "square",
              "test": "def check(f): assert f(7) == 49"} for i in range(2)]
    manifest = dict(dataset_sha256=h.DATA_SHA, task_ids=[t["task_id"] for t in tasks],
                    generator_sha256=h.sha((h.HERE / "humaneval_run.py").read_bytes()),
                    samples_per_task=1, recipe=h.RECIPE, prefix=h.PREFIX, timeout=h.TIMEOUT,
                    cli_sha256="a"*64, model_digest="b"*64, model="example", cli_version="1",
                    python="3", platform="mac", ollama="0")
    rows = [dict(task_id=t["task_id"], verified=True, requests=1, exit_code=0, seconds=1.5,
                 answer="    return x*x", prompt_sha256=h.sha(t["prompt"].encode()), system_sha256="e"*64,
                 calls=[dict(model="example", provider="ollama", cost_tier="local_free", cost_usd=0,
                             tool_call_count=0, input_tokens=40, output_tokens=5)]) for t in tasks]
    return tasks, manifest, rows


class ScoringTests(unittest.TestCase):
    def test_extract_only_assistant_text(self):
        messages = [dict(role=role, content=[dict(type="text", text=text)])
                    for role, text in (("user", "ignore"), ("assistant", "return"), ("assistant", " 42"))]
        self.assertEqual(extract("receipt\n"+json.dumps(dict(messages=messages), indent=2)+"\ntrailer"), "return 42")

    def test_first_python_fence_no_best_of(self):
        answer = "prefix\n```python\ndef square(x): return 0\n```\n```python\ndef square(x): return x*x\n```"
        src, fmt = h.completion(answer, "square")
        self.assertEqual(fmt, "definition")
        self.assertNotIn("x*x", src)
        self.assertEqual(h.completion("    return x*x", "square"), ("\n    return x*x\n", "body"))
        self.assertEqual(h.completion("```python\nunfinished", "square"), ("", "empty"))

    def test_missing_or_misordered_rows_rejected(self):
        tasks, manifest, rows = example()
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "manifest.json").write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, "ordered records"):
                h.load_run(root, tasks)
            archive = root / "answers.jsonl"
            for invalid in (rows[:-1], rows[::-1], rows + rows, [rows[0], rows[0]]):
                archive.write_bytes(h.lines(invalid))
                with self.assertRaises(ValueError):
                    h.load_run(root, tasks)
            archive.write_bytes(h.lines(rows))
            self.assertEqual(h.load_run(root, tasks), (manifest, rows))

    def test_identity_or_cost_drift_fails_closed(self):
        tasks, manifest, rows = example()
        for key, val in [("timeout", 300), ("generator_sha256", "0"*64), ("samples_per_task", 2)]:
            with self.assertRaises(ValueError):
                h.validate_manifest(dict(manifest, **{key: val}), tasks)
        for field, value in [("tool_call_count", 1), ("model", "other"), ("cost_usd", 2),
                             ("input_tokens", None), ("provider", "remote")]:
            call = dict(rows[0]["calls"][0], **{field: value})
            with self.assertRaises(ValueError):
                h.verify(tasks[0], dict(rows[0], calls=[call]), manifest["model"])

    def test_failure_tokens_and_interrupted_attempts(self):
        _, _, rows = example()
        verdicts = [dict(passed=x, result=str(x), format="body") for x in (True, False)]
        s = h.summarize(rows, verdicts)
        self.assertEqual((s["pass_at_1"], s["observed_tokens_per_solve"]), (0.5, 90))
        rows[1] = {"error": "interrupted"}
        s = h.summarize(rows, verdicts)
        self.assertEqual((s["tasks"], s["operational_failures"]), (2, 1))
        self.assertIsNone(s["api_usd_per_solve"])
        self.assertIsNone(s["observed_tokens_per_solve"])

    def test_artifacts_replay_and_grader_outage(self):
        tasks, manifest, rows = example()
        with patch.object(h, "grade", return_value={"passed": True, "result": "passed"}):
            _, files = h.score(tasks, manifest, rows)
            with tempfile.TemporaryDirectory() as d:
                root = Path(d)
                for name, data in files.items():
                    (root / name).write_bytes(data)
                self.assertEqual(files, h.score(tasks, *h.load_run(root, tasks))[1])
        with patch.object(h, "grade", return_value={"passed": False, "result": "grader unavailable: OS"}):
            with self.assertRaises(RuntimeError):
                h.score(tasks, manifest, rows)


if __name__ == "__main__":
    unittest.main()
