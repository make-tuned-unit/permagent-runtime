#!/usr/bin/env python3
"""Measure a bounded, no-inference repair step on frozen Python proposals."""
import argparse
import json
from pathlib import Path

if __package__:
    from . import polyglot_repair as baseline
else:
    import polyglot_repair as baseline

# The frozen proposal loader adds scripts/terminal to the module search path.
import repair

score = baseline.score
require = score.require


def run(practice, first):
    prompts, _, inputs = baseline.originals(first, practice)
    rows = list(map(json.loads, (first / "verdicts.jsonl").read_bytes().splitlines()))
    compact = {r["task"]: r for r in rows if r["profile"] == "compact"}
    require(len(compact) == len(prompts) == 34, "Expected all 34 tasks")
    results = []
    for task in prompts:
        folder = practice / task
        before = compact[task]
        source = baseline.propose.replacement(inputs[task]["answer"])
        require(not before["passed"] and before["source_sha256"] == score.sha(source.encode()),
                "Changed baseline proposal")
        name, modules, expected = score.grader._tests(folder)
        require(before["expected"] == expected, "Different test population")
        tests = {k: v for k, v in modules.items() if k.endswith("_test")}
        support = {k: v for k, v in modules.items() if k not in tests}
        try:
            trial = repair.repair(name, source, tests, support)
        except (SyntaxError, ValueError) as error:
            trial = dict(state=type(error).__name__, attempts=[], tests=expected)
        require(trial["tests"] == expected, "Test count mismatch")
        row = dict(task=task, first_source_sha256=before["source_sha256"], passed=False,
                   original_tokens=before["input_tokens"] + before["output_tokens"], **trial)
        if trial.get("source"):
            candidate = trial["source"]
            require(source != candidate and row["attempts"][-1]["sha256"] == score.sha(candidate.encode()),
                    "Unexpected proposed source")
            outcome = score.grader.grade(folder, candidate)
            require(not outcome["result"].startswith("grader unavailable"), "Grader unavailable")
            row.update(grade=outcome, passed=outcome["passed"] and outcome["tests"] == expected)
        print(task, row["state"], len(row["attempts"]), row["passed"], flush=True)
        results.append(row)
    data = b"".join(map(score.encode, results))
    solved = [r["task"] for r in results if r["passed"]]
    tokens = sum(r["original_tokens"] for r in results)
    report = dict(tasks=len(results), solved=solved, rate=len(solved) / len(results),
                  workspace="Test-visible Python development study. Earlier failures inspected.",
                  max_edits_per_task=repair.LIMIT,
                  attempts=sum(len(r["attempts"]) for r in results),
                  incomplete=[r["task"] for r in results if r["state"] == "incomplete"],
                  original_calls=34, additional_calls=0, total_tokens=tokens,
                  tokens_per_solve=tokens / len(solved) if solved else None,
                  first_sha256=baseline.BASE, results_sha256=score.sha(data),
                  scripts={p.name: score.sha(p.read_bytes()) for p in map(Path, (
                      __file__, repair.__file__, repair.sandbox.__file__, score.grader.__file__,
                      score.grader.humaneval_grade.__file__))})
    return {"results.jsonl": data,
            "summary.json": (json.dumps(report, sort_keys=True, indent=2) + "\n").encode()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--practice", required=True, type=Path)
    parser.add_argument("--first", required=True, type=Path)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument("--out", type=Path)
    choice.add_argument("--replay", type=Path)
    args = parser.parse_args()
    files = run(args.practice, args.first)
    if args.out:
        args.out.mkdir(parents=True, exist_ok=False)
        for name, data in files.items():
            (args.out / name).write_bytes(data)
    else:
        for name, data in files.items():
            require(data == (args.replay / name).read_bytes(), f"Replay differed for {name}")
        print("All local repair records matched.")
    print(files["summary.json"].decode())


if __name__ == "__main__":
    main()
