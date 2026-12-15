#!/usr/bin/env python3
"""Re-run the pinned OpenAI HumanEval aggregation with the macOS isolation adapter.

Run in a separate Python 3.12 process with numpy and tqdm. No checked-out
upstream package, import hooks or unverified execution module are loaded.
"""
import argparse
import json
from pathlib import Path
import sys
import tempfile
from types import ModuleType

if __package__:
    from .humaneval_grade import grade
    from .humaneval_run import load_tasks, sha
else:
    from humaneval_grade import grade
    from humaneval_run import load_tasks, sha

REV = "b9453e8f1865df0a0057a1383767caa400acfbcf"
DIGESTS = {
    "data": "e1351f0ded89b072490180ce94ce33b88bac4e38b26f08eb26ab0714586585ab",
    "evaluation": "e926d5e9b8f1ec040096cd5952e8cf79f8dc0b7fb80ba6667ce604ffea0397bc",
}


def check_correctness(problem, completion, timeout, completion_id):
    """The official runner's Python call contract with a sandboxed execution backend."""
    if timeout != 3.0 or completion_id != 0:
        raise ValueError("Unexpected timeout or repeat sample")
    result = grade(problem["prompt"], completion, problem["test"], problem["entry_point"])
    if result["result"].startswith("grader unavailable"):
        raise RuntimeError(result["result"])
    return dict(task_id=problem["task_id"], completion_id=completion_id, **result)


def upstream(root):
    sources = {}
    for name, digest in DIGESTS.items():
        code = (root / "human_eval" / f"{name}.py").read_bytes()
        if sha(code) != digest:
            raise ValueError(f"Expected OpenAI {REV} source for {name}")
        sources[name] = code
    execution = ModuleType("human_eval.execution")
    execution.check_correctness = check_correctness
    package = ModuleType("human_eval")
    data = ModuleType("human_eval.data")
    data.__file__ = str(root / "human_eval" / "data.py")
    evaluation = ModuleType("human_eval.evaluation")
    # Only execute the exact verified source bytes, never sibling files from
    # the checkout, unverified bytecode or anything inside the evidence bundle.
    exec(compile(sources["data"], "human_eval/data.py", "exec"), data.__dict__)
    overrides = {"human_eval": package, "human_eval.data": data, "human_eval.execution": execution}
    previous = {name: sys.modules[name] for name in overrides if name in sys.modules}
    try:
        sys.modules.update(overrides)
        exec(compile(sources["evaluation"], "human_eval/evaluation.py", "exec"), evaluation.__dict__)
    finally:
        for key in overrides:
            sys.modules.pop(key, None)
        sys.modules.update(previous)
    return evaluation.evaluate_functional_correctness


def crosscheck(dataset, evidence, root):
    ids = [t["task_id"] for t in load_tasks(dataset)]
    report = json.loads((evidence / "summary.json").read_bytes())
    for file in ("samples.jsonl", "verdicts.jsonl", "answers.jsonl", "manifest.json"):
        if sha((evidence / file).read_bytes()) != report["files"][file]:
            raise ValueError(f"Evidence mismatch for {file}")
    sample_data = (evidence / "samples.jsonl").read_bytes()
    verdicts = [json.loads(line) for line in (evidence / "verdicts.jsonl").read_bytes().splitlines()]
    samples = [json.loads(line) for line in sample_data.splitlines()]
    if any([r["task_id"] for r in rows] != ids for rows in (samples, verdicts)):
        raise ValueError("Expected all 164 ordered tasks exactly once")
    evaluate = upstream(root)
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "samples.jsonl"
        path.write_bytes(sample_data)
        scores = evaluate(str(path), k=[1], n_workers=1, timeout=3.0, problem_file=str(dataset))
        output = Path(str(path) + "_results.jsonl")
        results = [json.loads(line) for line in output.read_bytes().splitlines()]
    for a, b in zip(verdicts, results, strict=True):
        if (a["task_id"], a["passed"]) != (b["task_id"], b["passed"]):
            raise ValueError(f"Disagreement on {a['task_id']}")
    if float(scores["pass@1"]) != report["pass_at_1"] or sum(r["passed"] for r in results) != report["solved"]:
        raise ValueError("Pass count or pass@1 mismatch")
    return {"openai_human_eval_commit": REV, "source_sha256": DIGESTS,
            "execution": "Permagent macOS sandbox in both runs",
            "samples_sha256": sha(sample_data), "matching_verdicts": len(results),
            "pass_at_1": float(scores["pass@1"])}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dataset", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--upstream", type=Path, required=True)
    parser.add_argument("--write", type=Path)
    args = parser.parse_args()
    result = crosscheck(args.dataset, args.evidence, args.upstream)
    text = json.dumps(result, sort_keys=True, indent=2)
    if args.write:
        with args.write.open("x") as f:
            print(text, file=f)
    print(text)
