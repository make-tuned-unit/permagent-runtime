"""Optional, hash-pinned cross-check using upstream Python and local controls."""
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest

if __package__:
    from . import humaneval_upstream as up
else:
    import humaneval_upstream as up

ROOT = Path(__file__).resolve().parents[2] / "target/credibility"


class Upstream(unittest.TestCase):
    def test_altered_sources_never_imported(self):
        with tempfile.TemporaryDirectory() as d:
            folder = Path(d) / "human_eval"
            folder.mkdir()
            (folder / "data.py").write_text("raise RuntimeError('unexpected import')")
            with self.assertRaisesRegex(ValueError, "Expected OpenAI"):
                up.upstream(Path(d))

    @unittest.skipUnless(sys.platform == "darwin" and (ROOT / "openai").is_dir()
                         and (ROOT / "HumanEval.jsonl.gz").is_file()
                         and all(importlib.util.find_spec(name) for name in ("numpy", "tqdm")),
                         "requires macOS, verified upstream fixture, numpy and tqdm")
    def test_alternating_controls(self):
        dataset = ROOT / "HumanEval.jsonl.gz"
        tasks = up.load_tasks(dataset)
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "controls.jsonl"
            with path.open("w") as f:
                for i, task in enumerate(tasks):
                    body = task["canonical_solution"] if i % 2 else "    pass\n"
                    print(json.dumps(dict(task_id=task["task_id"], completion=body)), file=f)
            evaluate = up.upstream(ROOT / "openai")
            scores = evaluate(str(path), k=[1], n_workers=1, problem_file=str(dataset))
            self.assertEqual(scores["pass@1"], 0.5)
            rows = Path(str(path) + "_results.jsonl").read_text().splitlines()
            self.assertEqual(len(rows), 164)
            for i, row in enumerate(rows):
                self.assertEqual(json.loads(row)["passed"], bool(i % 2))


if __name__ == "__main__":
    unittest.main()
