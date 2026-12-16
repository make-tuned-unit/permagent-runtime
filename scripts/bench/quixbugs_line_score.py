#!/usr/bin/env python3
"""Grade the single-line run, simulate the frozen fallback policy, and recount usage."""
import argparse
import json
from pathlib import Path

if __package__:
    from . import quixbugs_line_run as run
else:
    import quixbugs_line_run as run

study, line = run.study, run.line
require, sha = study.require, study.digest
BASE = run.HERE / "results/quixbugs-python-20261215/results.jsonl"
SYSTEM = "ef176b8243236407a2dfe8e43ef4acf0eeca570c5505823914b1b266ac5e12de"


def encode(rows):
    return b"".join((json.dumps(r, sort_keys=True) + "\n").encode() for r in rows)


def baseline():
    raw = BASE.read_bytes()
    require(sha(raw) == run.FIRST, "Changed deterministic study")
    return list(map(json.loads, raw.splitlines()))


def capture(folder, output):
    manifest = (folder / "manifest.json").read_bytes()
    rows = [json.loads((folder / f"{n:02}.json").read_bytes()) for n in range(1, 41)]
    require([r["task"] for r in rows] == [r["name"] for r in baseline()], "Different task list")
    output.mkdir(parents=True, exist_ok=False)
    (output / "manifest.json").write_bytes(manifest)
    (output / "answers.jsonl").write_bytes(encode(rows))


def usage(row):
    calls = row.get("calls", [])
    if not calls:
        require(row.get("error") and not row.get("verified"), "Unexplained missing receipt")
        return None
    require(len(calls) == 1, "Multiple charges")
    call = calls[0]
    require(call["provider"] == "ollama" and call["model"] == run.MODEL and call["cost_tier"] == "local_free"
            and call["cost_usd"] == 0 and call["tool_call_count"] == 0, "Different route")
    counts = (call["input_tokens"], call["output_tokens"])
    require(all(type(n) is int and n > 0 for n in counts), "Invalid token counts")
    return counts


def accepted(row):
    return (usage(row) is not None and row["verified"] is True and row.get("exit_code") == 0
            and not row.get("error") and bool(row.get("answer")) and row["compact"] is True
            and row["requests"] == 1 and row["system_sha256"] == SYSTEM)


def inputs(folder):
    manifest = json.loads((folder / "manifest.json").read_bytes())
    rows = list(map(json.loads, (folder / "answers.jsonl").read_bytes().splitlines()))
    original = baseline()
    require(manifest["binary_sha256"] == run.BINARY and manifest["model"] == run.MODEL
            and manifest["model_digest"] == run.DIGEST and manifest["baseline"] == run.FIRST
            and manifest["scripts"] == run.scripts(), "Run identity mismatch")
    require([r["task"] for r in rows] == manifest["order"] == [r["name"] for r in original], "Wrong tasks")
    return original, rows, manifest


def grade(folder, suite):
    original, rows, manifest = inputs(folder)
    index, data = study.fixtures(suite)
    require(index["commit"] == manifest["revision"], "Different upstream revision")
    records = []
    for old, row in zip(original, rows):
        name = row["task"]
        source, tests, count = data[name]
        model_source = source.replace("\r\n", "\n")
        require(row.get("normalized_crlf", 0) == source.count("\r\n"), "Line ending receipt mismatch")
        if source != model_source:
            require(row["continuation_sha256"] == run.file_sha(run.HERE / "quixbugs_line_finish.py"),
                    "Continuation changed")
        require(sha(source.encode()) == old["baseline_sha256"] and sha(tests.encode()) == old["tests_sha256"]
                and count == old["tests"] and sha(line.prompt(model_source).encode()) == row["prompt_sha256"],
                f"Changed inputs for {name}")
        def check(code):
            result = study.repair.sandbox.check(name, code, {}, {"test_" + name: tests}, count)
            return result[0] if result is not None else None
        candidate = line.candidate(source, row["answer"]) if accepted(row) else None
        record = dict(name=name, checks=[], tests=count)
        if candidate is not None:
            record.update(patch=study.patch(name, source, candidate), sha256=sha(candidate.encode()))
            record["checks"].append(check(candidate))
            if record["checks"][0] == 0:
                record["checks"].append(check(candidate))
        control = study.read(suite, index, f"correct_python_programs/{name}.py")
        record.update(control=check(control))
        records.append(record)
        print(name, record["checks"], "control", record["control"], flush=True)
    return encode(records)


def stats(attempts, solved):
    receipts = [usage(r) for r in attempts]
    numbers = [c for c in receipts if c]
    incoming = sum(x for x, _ in numbers)
    outgoing = sum(x for _, x in numbers)
    tokens = incoming + outgoing if len(numbers) == len(attempts) else None
    return dict(solved=solved, count=len(solved), tasks=40, attempts=len(attempts), receipts=len(numbers),
                measured_input=incoming, measured_output=outgoing, tokens=tokens,
                tokens_per_solve=round(tokens / len(solved), 2) if solved and tokens is not None else None)


def recount(folder, records):
    original, rows, _ = inputs(folder)
    verdicts = list(map(json.loads, records.splitlines()))
    require([r["name"] for r in verdicts] == [r["task"] for r in rows], "Wrong verdicts")
    offline, direct, cascade, routed, incomplete, extra, duplicates, control_errors = [], [], [], [], [], [], [], []
    for old, row, result in zip(original, rows, verdicts):
        name = row["task"]
        # Route on observed offline state only. No reference or model verdict enters this decision.
        use_model = old["state"] == "no verified change" and old.get("baseline_failures", 0) > 0
        if use_model:
            routed.append(row)
        eligible = old.get("baseline_failures", 0) > 0
        if not eligible:
            incomplete.append(name)
        if result["control"] != 0:
            control_errors.append(name)
        checks = result["checks"]
        require(result["tests"] == old["tests"] and len(checks) <= 2
                and all(x is None or type(x) is int and 0 <= x <= old["tests"] for x in checks)
                and (not checks or len(checks) == (2 if checks[0] == 0 else 1))
                and bool(checks) == bool(result.get("patch")) == bool(result.get("sha256"))
                and (not checks or accepted(row)), "Invalid model verdict")
        duplicate = result.get("sha256") in {a["sha256"] for a in old["attempts"]}
        if duplicate and use_model:
            duplicates.append(name)
        passed = checks == [0, 0] and result["control"] == 0 and old["reference_passed"]
        if passed and not eligible:
            extra.append(name)
        if eligible and passed:
            direct.append(name)
        if old["passed"]:
            offline.append(name)
            if result["control"] == 0:
                cascade.append(name)
        elif use_model and passed and not duplicate:
            cascade.append(name)
    require(len(routed) == 29 and len(offline) == 5 and len(incomplete) == 6, "Unexpected routes")
    return dict(offline=stats([], offline), direct=stats(rows, direct), simulated=stats(routed, cascade),
                simulated_routes=[r["task"] for r in routed], repeated_local_edits=duplicates,
                incomplete_baselines=incomplete, uncredited_passes=extra, control_errors=control_errors,
                valid_edits=sum(bool(r["checks"]) for r in verdicts), hashes={
                    "manifest": run.file_sha(folder / "manifest.json"), "answers": run.file_sha(folder / "answers.jsonl"),
                    "verdicts": sha(records), "scorer": run.file_sha(Path(__file__))})


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--results", required=True, type=Path)
    modes = p.add_mutually_exclusive_group(required=True)
    modes.add_argument("--capture", type=Path)
    modes.add_argument("--grade", type=Path)
    modes.add_argument("--replay", type=Path)
    modes.add_argument("--recount", action="store_true")
    args = p.parse_args()
    if args.capture:
        capture(args.capture, args.results)
        return
    path = args.results / "verdicts.jsonl"
    records = path.read_bytes() if args.recount else grade(args.results, args.grade or args.replay)
    summary = recount(args.results, records)
    serialized = (json.dumps(summary, indent=2, sort_keys=True) + "\n").encode()
    for filename, data in [(path, records), (args.results / "summary.json", serialized)]:
        if args.grade:
            with filename.open("xb") as f:
                f.write(data)
        else:
            require(data == filename.read_bytes(), f"Replay differs for {filename.name}")
    for key in ("offline", "direct", "simulated"):
        print(key, summary[key])


if __name__ == "__main__":
    main()
