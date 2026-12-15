#!/usr/bin/env python3
"""Verify a frozen 164-row Permagent run and score its original answers offline."""
import argparse
import ast
from collections import Counter
import json
import math
from pathlib import Path
import re
import statistics
import textwrap

if __package__:
    from .humaneval_grade import grade
    from .humaneval_run import DATA_SHA, PREFIX, RECIPE, TIMEOUT, load_tasks, sha
else:
    from humaneval_grade import grade
    from humaneval_run import DATA_SHA, PREFIX, RECIPE, TIMEOUT, load_tasks, sha

HERE = Path(__file__).resolve().parent
DIGEST = re.compile(r"[0-9a-f]{64}")
FENCE = re.compile(r"^[ \t]*```([^\n]*)\n(.*?)^[ \t]*```[ \t]*$", re.M | re.S)


def completion(answer, name):
    """First Python block only. Never search multiple answers for one that passes."""
    code = answer.replace("\r\n", "\n")
    if "```" in code:
        blocks = (body for tag, body in FENCE.findall(code) if tag.strip().lower() in ("python", "py", ""))
        code = next(blocks, "")
    code = textwrap.dedent(code).strip("\n")
    if not code.strip():
        return "", "empty"
    try:
        module = ast.parse(code)
    except (SyntaxError, ValueError, RecursionError):
        # A body may start inside a block of the original function.
        module = None
    if module and any(isinstance(node, ast.FunctionDef) and node.name == name for node in module.body):
        return "\n\n" + code + "\n", "definition"
    # The prompt ends inside the function. Comments and docstrings alone
    # are a valid Python stub but must still face that function's tests.
    return "\n" + textwrap.indent(code, "    ") + "\n", "body"


def validate_manifest(manifest, tasks):
    required = dict(dataset_sha256=DATA_SHA, task_ids=[r["task_id"] for r in tasks],
                    generator_sha256=sha((HERE / "humaneval_run.py").read_bytes()),
                    samples_per_task=1, recipe=RECIPE, prefix=PREFIX, timeout=TIMEOUT)
    for key, value in required.items():
        if manifest.get(key) != value:
            raise ValueError(f"Protocol mismatch in {key}")
    for key in ("cli_sha256", "model_digest"):
        if not DIGEST.fullmatch(manifest.get(key, "")):
            raise ValueError(f"Missing digest for {key}")
    for key in ("model", "cli_version", "python", "platform", "ollama"):
        if not manifest.get(key):
            raise ValueError(f"Missing {key}")


def verify(task, row, model):
    if row["task_id"] != task["task_id"]:
        raise ValueError(f"Misordered or duplicated task {task['task_id']}")
    if row.get("error") == "interrupted" and not row.get("answer") and not row.get("calls"):
        return
    if row.get("prompt_sha256") != sha(task["prompt"].encode()):
        raise ValueError(f"Prompt mismatch for {row['task_id']}")
    if not isinstance(row["answer"], str) or len(row["answer"]) > 100_000:
        raise ValueError("Malformed answer")
    if not math.isfinite(row["seconds"]) or row["seconds"] < 0:
        raise ValueError("Invalid time")
    if row.get("error"):
        return
    if (row.get("verified") is not True or row.get("exit_code") != 0
            or row.get("requests") != 1 or len(row.get("calls", [])) != 1
            or not DIGEST.fullmatch(row.get("system_sha256", ""))):
        raise ValueError(f"Unverified generation for {row['task_id']}")
    call, = row["calls"]
    if (call["model"] != model or call["provider"] != "ollama" or call["cost_tier"] != "local_free"
            or call["cost_usd"] != 0 or call["tool_call_count"] != 0
            or any(type(call[k]) is not int or call[k] <= 0 for k in ("input_tokens", "output_tokens"))):
        raise ValueError(f"Unexpected ledger fields for {row['task_id']}")


def encode(obj):
    return json.dumps(obj, ensure_ascii=True, sort_keys=True, allow_nan=False, separators=(",", ":"))


def lines(rows):
    return "".join(encode(row) + "\n" for row in rows).encode()


def load_run(folder, tasks):
    manifest = json.loads((folder / "manifest.json").read_bytes())
    validate_manifest(manifest, tasks)
    expected = [f"{i:03}.json" for i in range(len(tasks))]
    archived = folder / "answers.jsonl"
    if archived.exists():
        if any(folder.glob("[0-9]*.json")):
            raise ValueError("Mixed archived and raw generation records")
        rows = [json.loads(line) for line in archived.read_bytes().splitlines()]
    else:
        if sorted(f.name for f in folder.glob("[0-9]*.json")) != expected:
            raise ValueError(f"Need all {len(tasks)} ordered records before scoring")
        rows = [json.loads((folder / name).read_bytes()) for name in expected]
    if len(rows) != len(tasks):
        raise ValueError("Incomplete run or extra attempts")
    for t, row in zip(tasks, rows):
        verify(t, row, manifest["model"])
    return manifest, rows


def summarize(records, verdicts):
    solved = sum(row["passed"] for row in verdicts)
    calls = [call for row in records for call in row.get("calls", [])]
    times = [r["seconds"] for r in records if "seconds" in r]
    costs = [c.get("cost_usd") for c in calls]
    complete = all(not r.get("error") for r in records)
    usd = math.fsum(costs) if complete and all(c is not None for c in costs) else None
    tokens = {k: sum(c.get(k) or 0 for c in calls) for k in ("input_tokens", "output_tokens")}
    return dict(tasks=len(verdicts), solved=solved, pass_at_1=solved / len(verdicts),
                operational_failures=sum(bool(r.get("error")) for r in records),
                results=dict(Counter(v["result"] for v in verdicts)),
                formats=dict(Counter(v["format"] for v in verdicts)),
                unique_system_prompts=len({r["system_sha256"] for r in records if "system_sha256" in r}),
                calls=len(calls), observed_tokens=tokens,
                observed_tokens_per_solve=sum(tokens.values()) / solved if solved and complete else None,
                local_api_usd=usd, api_usd_per_solve=usd / solved if usd is not None and solved else None,
                generation_seconds=round(math.fsum(times), 3) if len(times) == len(records) else None,
                median_seconds=statistics.median(times) if times else None)


def score(tasks, manifest, rows):
    verdicts, samples = [], []
    if len(tasks) != len(rows):
        raise ValueError("Exactly one generation record per task required")
    for task, row in zip(tasks, rows):
        name = task["entry_point"]
        source, fmt = completion(row["answer"], name) if not row.get("error") else ("", "operational")
        # An unimplemented stub must fail even in an independent replay.
        if not source:
            source = "\n    raise NotImplementedError\n"
        samples.append({"task_id": task["task_id"], "completion": source})
        outcome = grade(task["prompt"], source, task["test"], name)
        if outcome["result"].startswith("grader unavailable"):
            raise RuntimeError(outcome["result"])
        verdicts.append(dict(task_id=task["task_id"], format=fmt, **outcome))
    report = summarize(rows, verdicts)
    report["scope"] = "HumanEval Python, one CLI generation per task. Local evaluation, no routing comparison."
    artifacts = {"answers.jsonl": lines(rows), "samples.jsonl": lines(samples),
                 "manifest.json": lines([manifest]), "verdicts.jsonl": lines(verdicts)}
    report["files"] = {filename: sha(content) for filename, content in artifacts.items()}
    report["scorer_sha256"] = sha(Path(__file__).read_bytes())
    report["grader_sha256"] = sha((HERE / "humaneval_grade.py").read_bytes())
    artifacts["summary.json"] = (json.dumps(report, sort_keys=True, indent=2, allow_nan=False) + "\n").encode()
    return report, artifacts


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--dataset", type=Path, required=True)
    group = p.add_mutually_exclusive_group(required=True)
    group.add_argument("--run", type=Path, help="complete generation directory")
    group.add_argument("--replay", type=Path, help="compare an archived run byte for byte")
    p.add_argument("--export", type=Path, help="new directory for evidence")
    args = p.parse_args()
    if bool(args.run) != bool(args.export):
        p.error("--export is required for --run and forbidden with --replay")
    tasks = load_tasks(args.dataset)
    manifest, rows = load_run(args.run or args.replay, tasks)
    report, files = score(tasks, manifest, rows)
    if args.export:
        args.export.mkdir(parents=True, exist_ok=False)
        for name, data in files.items():
            (args.export / name).write_bytes(data)
    else:
        for name, data in files.items():
            if (args.replay / name).read_bytes() != data:
                raise SystemExit(f"Replay mismatch in {name}")
        print("All samples, receipts, verdicts and totals replayed exactly.")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
