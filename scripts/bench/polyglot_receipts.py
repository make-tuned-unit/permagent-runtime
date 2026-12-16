#!/usr/bin/env python3
"""Recount the December Python study from receipts, without importing candidate code."""
import argparse
import hashlib
import json
from pathlib import Path


def require(condition, issue):
    if not condition:
        raise ValueError(issue)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read(folder, identity, controls, order, files):
    summary = json.loads((folder / "summary.json").read_bytes())
    for name in ("answers.jsonl", "verdicts.jsonl", *files):
        require(summary["files"][name] == digest(folder / name), f"Digest mismatch for {name}")
    answers, verdicts = (list(map(json.loads, (folder / name).read_bytes().splitlines()))
                         for name in ("answers.jsonl", "verdicts.jsonl"))
    require(len(answers) == len(verdicts) == len(order), "Incomplete attempts")
    records = {}
    for a, v, (task, mode) in zip(answers, verdicts, order):
        key = task, mode
        require(key not in records and all((r["task"], r["profile"]) == key for r in (a, v)),
                f"Inconsistent task or profile for {key}")
        require(a["system_sha256"] == identity["profiles"][mode] and a["compact"] is (mode == "compact")
                and a["verified"] is True and not a.get("error") and a["exit_code"] == 0
                and a["requests"] == len(a["calls"]) == 1, f"Incomplete receipt for {key}")
        call = a["calls"][0]
        require(call["model"] == identity["model"] and call["provider"] == "ollama"
                and call["cost_tier"] == "local_free" and call["tool_call_count"] == 0
                and call["cost_usd"] == v["api_usd"] == 0, f"Unexpected deployment or spend for {key}")
        for k in ("input_tokens", "output_tokens"):
            require(type(call[k]) is int and call[k] == v[k] and call[k] > 0, f"Incorrect {k} for {key}")
        expected = controls[task]["reference"]["tests"]
        complete = (v["changed"] and v["tests"] == expected and v["result"] == "passed"
                    and v["skipped"] == v["errors"] == v["failures"] == 0)
        require(v["expected"] == expected and v["passed"] is complete, f"Inconsistent verdict for {key}")
        records[key] = a, v
    return summary, records


def recount(summary, attempts, final):
    solved = sum(v["passed"] for _, v in final)
    totals = {k: sum(a["calls"][0][k] for a, _ in attempts) for k in ("input_tokens", "output_tokens")}
    tokens = sum(totals.values())
    totals.update(solved=solved, tasks=34, rate=solved / 34, api_usd=0, tokens=tokens,
                  tokens_per_solve=tokens / solved if solved else None)
    for k, value in totals.items():
        require(summary[k] == value, f"Incorrect reported {k}")
    require(summary.get("calls", summary.get("calls_planned")) == len(attempts), "Incorrect call count")
    return dict(calls=len(attempts), **totals)


def repeated_sources(attempts):
    repeats = [(a, v) for a, v in attempts
               if v.get("source_sha256") and a["first_source_sha256"] == v["source_sha256"]]
    return dict(repeated_tasks=[v["task"] for _, v in repeats],
                repeated_tokens=sum(a["calls"][0]["input_tokens"] + a["calls"][0]["output_tokens"]
                                    for a, _ in repeats))


def audit(folder, repair=None):
    identity = json.loads((folder / "manifest.json").read_bytes())
    controls = json.loads((folder / "controls.json").read_bytes())
    tasks = sorted(controls)
    require(len(tasks) == 34 and sum(c["reference"]["tests"] for c in controls.values()) == 584
            and all(c["reference"]["passed"] and not c["stub"]["passed"] for c in controls.values()),
            "Unexpected controls")
    main, pairs = read(folder, identity, controls, identity["order"], ("manifest.json", "controls.json"))
    expected = {(t, mode) for t in tasks for mode in ("full", "compact")}
    require(set(pairs) == expected, "Missing comparison")
    for task in tasks:
        require(pairs[task, "full"][0]["prompt_sha256"] == pairs[task, "compact"][0]["prompt_sha256"],
                f"Different user prompts for {task}")
    results = {}
    for mode in ("full", "compact"):
        rows = [pairs[t, mode] for t in tasks]
        results[mode] = recount(main[mode], rows, rows)
    if repair:
        run = json.loads((repair / "repair.json").read_bytes())
        require(run["first_sha256"] == digest(folder / "summary.json") and run["tasks"] == tasks
                and results["compact"]["solved"] == 0, "Wrong baseline for repair")
        order = [(t, "compact") for t in tasks]
        second, repairs = read(repair, identity, controls, order, ("repair.json",))
        for key in order:
            require(repairs[key][0]["first_source_sha256"] == pairs[key][1]["source_sha256"],
                    f"Wrong original source for {key}")
        final = list(repairs.values())
        require(second["solved_tasks"] == [v["task"] for _, v in final if v["passed"]], "Wrong solved tasks")
        results["compact_with_repair"] = recount(second, [pairs[k] for k in order] + final, final)
        results["compact_with_repair"].update(repeated_sources(final))
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--repair", type=Path)
    args = parser.parse_args()
    print(json.dumps(audit(args.evidence, args.repair), indent=2))
