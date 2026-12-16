#!/usr/bin/env python3
"""Grade or replay a complete paired run, with all receipts and original failures."""
import argparse
import json
import math
from pathlib import Path
import re

if __package__:
    from . import polyglot_pair as pair, polyglot_grade as grader, polyglot_stats as stats
else:
    import polyglot_pair as pair, polyglot_grade as grader, polyglot_stats as stats

proposal = pair.propose
sha = proposal.sha


def encode(data):
    return (json.dumps(data, sort_keys=True, ensure_ascii=True, allow_nan=False) + "\n").encode()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify_run(manifest, prompts):
    expected = dict(index_sha256=pair.PIN, profiles=pair.PROFILES, timeout=proposal.TIMEOUT,
                    runner_sha256=sha(Path(pair.__file__).read_bytes()),
                    proposal_sha256=sha(Path(proposal.__file__).read_bytes()),
                    order=[list(entry) for entry in pair.order(list(prompts))], model=proposal.MODEL)
    for k, v in expected.items():
        require(manifest.get(k) == v, f"Changed generation protocol: {k}")
    for k in ("model_digest", "cli_sha256"):
        require(re.fullmatch("[0-9a-f]{64}", manifest.get(k, "")), f"Missing digest: {k}")
    for k in ("cli_version", "ollama", "platform"):
        require(manifest.get(k), f"Missing version: {k}")


def validate(row, task, profile, prompt):
    require((row["task"], row["profile"]) == (task, profile), "Misordered or repeated generation")
    if row.get("error") == "interrupted":
        require(not row.get("calls") and not row.get("answer"), "Incorrect interruption marker")
        return
    require(row["prompt_sha256"] == sha(prompt.encode()), "Changed prompt")
    require(row["compact"] is (profile == "compact"), "Wrong profile")
    require(math.isfinite(row["seconds"]) and row["seconds"] >= 0, "Invalid elapsed time")
    require(isinstance(row["answer"], str) and len(row["answer"]) < 100000, "Malformed answer")
    if row.get("error"):
        return
    require(row["verified"] is True and row["exit_code"] == 0 and row["requests"] == 1
            and len(row["calls"]) == 1 and row["system_sha256"] == pair.PROFILES[profile],
            "Missing or invalid request receipt")
    call = row["calls"][0]
    require(call["provider"] == "ollama" and call["model"] == proposal.MODEL
            and call["cost_tier"] == "local_free" and call["cost_usd"] == 0 and call["tool_call_count"] == 0
            and all(type(call[k]) is int and call[k] > 0 for k in ("input_tokens", "output_tokens")),
            "Unexpected model or accounting")


def load(folder, prompts, replay):
    manifest = json.loads((folder / "manifest.json").read_bytes())
    verify_run(manifest, prompts)
    if replay:
        rows = list(map(json.loads, (folder / "answers.jsonl").read_bytes().splitlines()))
    else:
        names = [f"{i:02}.json" for i in range(1, 69)]
        require(sorted(p.name for p in folder.glob("[0-9]*.json")) == names, "Need exactly 68 attempt slots")
        rows = [json.loads((folder / p).read_bytes()) for p in names]
    require(len(rows) == len(manifest["order"]) == 68, "Incomplete or extra attempts")
    for row, (name, profile) in zip(rows, manifest["order"]):
        validate(row, name, profile, prompts[name])
    return manifest, rows


def evaluate(folder, row, control):
    call = row["calls"][0] if not row.get("error") else {}
    data = dict(task=row["task"], profile=row["profile"], seconds=row.get("seconds"),
                input_tokens=call.get("input_tokens"), output_tokens=call.get("output_tokens"),
                api_usd=call.get("cost_usd"), passed=False, tests=0, expected=control,
                changed=False, operational_error=row.get("error"))
    if row.get("error"):
        return dict(data, result="operational failure")
    source = proposal.replacement(row["answer"])
    name, = json.loads((folder / ".meta/config.json").read_bytes())["files"]["solution"]
    data["source_sha256"] = sha(source.encode())
    data["changed"] = bool(source.strip()) and source != (folder / name).read_text()
    if not data["changed"]:
        return dict(data, result="empty or unchanged")
    outcome = grader.grade(folder, source)
    require(not outcome["result"].startswith("grader unavailable"), "Grader failed")
    require(not outcome["passed"] or outcome["tests"] == control, "Unexpected test count")
    return dict(data, **outcome)


def controls(folder):
    meta = json.loads((folder / ".meta/config.json").read_bytes())["files"]
    name, = meta["solution"]
    example, = meta["example"]
    ref = grader.grade(folder, (folder / example).read_text())
    stub = grader.grade(folder, (folder / name).read_text())
    require(ref["passed"] and not stub["passed"] and not stub["result"].startswith("grader unavailable"),
            f"Control failure: {folder.name}")
    return {"reference": ref, "stub": stub}


def score(root, folder, replay):
    prompts = pair.tasks(root)
    manifest, rows = load(folder, prompts, replay)
    baseline = {task: controls(root / task) for task in prompts}
    require(sum(v["reference"]["tests"] for v in baseline.values()) == 584, "Test population changed")
    verdicts = [evaluate(root / r["task"], r, baseline[r["task"]]["reference"]["tests"]) for r in rows]
    report = stats.compare(verdicts)
    files = {"manifest.json": encode(manifest), "controls.json": encode(baseline),
             "answers.jsonl": b"".join(map(encode, rows)), "verdicts.jsonl": b"".join(map(encode, verdicts))}
    report["operational_errors"] = sum(bool(row.get("error")) for row in rows)
    report["scope"] = "Aider Polyglot Python track only, Permagent one-turn proposals. Local evaluation."
    report["files"] = {name: sha(blob) for name, blob in files.items()}
    report["scripts"] = {p.name: sha(p.read_bytes()) for p in
                         map(Path, (__file__, grader.__file__, stats.__file__, grader.humaneval_grade.__file__))}
    files["summary.json"] = (json.dumps(report, sort_keys=True, indent=2, allow_nan=False) + "\n").encode()
    return files


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--practice", type=Path, required=True)
    group = p.add_mutually_exclusive_group(required=True)
    group.add_argument("--run", type=Path)
    group.add_argument("--replay", type=Path)
    p.add_argument("--export", type=Path)
    args = p.parse_args()
    if bool(args.run) != bool(args.export):
        p.error("--export is required for --run and forbidden for --replay")
    files = score(args.practice, args.run or args.replay, bool(args.replay))
    if args.run:
        args.export.mkdir(parents=True, exist_ok=False)
        for name, data in files.items():
            (args.export / name).write_bytes(data)
    else:
        for name, data in files.items():
            require((args.replay / name).read_bytes() == data, f"Different replay: {name}")
        print("All 68 answers, controls, verdicts and statistics replayed exactly.")
    print(files["summary.json"].decode())


if __name__ == "__main__":
    main()
