#!/usr/bin/env python3
"""Replay alternate repair answers, compare outcomes and charge original calls."""
import argparse
import json
import math
from pathlib import Path

if __package__:
    from . import polyglot_switch as switch, polyglot_repair_score as repair_score
else:
    import polyglot_switch as switch
    import polyglot_repair_score as repair_score

score = switch.score
require = score.require


def read_rows(folder, name):
    return list(map(json.loads, (folder / name).read_bytes().splitlines()))


def summarize(first, same, alternate):
    report = {}
    for name, rows, profile in (("same", same, "compact"), ("alternate", alternate, "alternate")):
        require(all(row["profile"] == profile and type(row["passed"]) is bool for row in rows),
                "Wrong repair profile or verdict")
        summary = repair_score.aggregate(first, rows)
        repeated = [r for r, base in zip(rows, first)
                    if r.get("source_sha256") and r["source_sha256"] == base["source_sha256"]]
        summary["repeated_tasks"] = [r["task"] for r in repeated]
        summary["repeated_tokens"] = sum(r["input_tokens"] + r["output_tokens"] for r in repeated)
        measured = [r for r in first + rows if r.get("input_tokens") is not None
                    and r.get("output_tokens") is not None]
        summary["measured_calls"] = len(measured)
        summary["measured_tokens"] = sum(r["input_tokens"] + r["output_tokens"] for r in measured)
        summary["operational_failures"] = {r["task"]: r["operational_error"] for r in rows
                                           if r.get("operational_error")}
        summary["second_turn_tokens"] = (summary["tokens"] - sum(r["input_tokens"] + r["output_tokens"]
                                                               for r in first)
                                         if summary["tokens"] is not None else None)
        report[name] = summary
    x = set(report["same"]["solved_tasks"])
    y = set(report["alternate"]["solved_tasks"])
    m, n = len(x - y), len(y - x)
    tail = sum(math.comb(m + n, k) for k in range(min(m, n) + 1))
    report["paired"] = dict(same_only=sorted(x - y), alternate_only=sorted(y - x),
                            both=len(x & y), neither=34 - len(x | y),
                            mcnemar_exact_two_sided_p=min(1.0, 2 * tail / 2**(m + n)))
    return report


def evaluate(practice, first, folder, replay):
    prompts, original = switch.requests(first, practice)
    meta = json.loads((folder / "run.json").read_bytes())
    require(meta == switch.identity(prompts, original), "Alternate protocol mismatch")
    base = {r["task"]: r for r in read_rows(first, "verdicts.jsonl") if r["profile"] == "compact"}
    same = read_rows(first / "repair", "verdicts.jsonl")
    if replay:
        rows = read_rows(folder, "answers.jsonl")
    else:
        paths = sorted(folder.glob("[0-9]*.json"))
        require([p.name for p in paths] == [f"{i:02}.json" for i in range(1, 35)], "Missing slot")
        rows = [json.loads(p.read_bytes()) for p in paths]
    require(len(rows) == len(prompts) == len(base) == len(same) == 34, "Incorrect slot count")
    verdicts = []
    for row, (name, prompt) in zip(rows, prompts.items()):
        switch.validate(row, name, prompt)
        verdicts.append(score.evaluate(practice / name, row, base[name]["expected"]))
    report = summarize([base[t] for t in prompts], same, verdicts)
    files = {"answers.jsonl": b"".join(map(score.encode, rows)), "run.json": score.encode(meta),
             "verdicts.jsonl": b"".join(map(score.encode, verdicts))}
    report["files"] = {name: score.sha(data) for name, data in files.items()}
    report["scope"] = ("Local follow-up using the same stored user prompts. Each workflow includes the "
                       "same original calls. Different system templates and tokenizers. No live router.")
    report["scorer_sha256"] = score.sha(Path(__file__).read_bytes())
    files["summary.json"] = (json.dumps(report, indent=2, sort_keys=True, allow_nan=False) + "\n").encode()
    return files


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--practice", type=Path, required=True)
    p.add_argument("--first", type=Path, required=True, help="Original evidence directory including repair/")
    choice = p.add_mutually_exclusive_group(required=True)
    choice.add_argument("--run", type=Path)
    choice.add_argument("--replay", type=Path)
    p.add_argument("--export", type=Path)
    args = p.parse_args()
    if bool(args.run) != bool(args.export):
        p.error("Specify --export only with --run")
    data = evaluate(args.practice, args.first, args.run or args.replay, bool(args.replay))
    if args.run:
        args.export.mkdir(parents=True, exist_ok=False)
        for name, blob in data.items():
            (args.export / name).write_bytes(blob)
    else:
        for name, blob in data.items():
            require((args.replay / name).read_bytes() == blob, f"Different replay for {name}")
        print("All 34 alternate repairs and paired statistics replayed exactly.")
    print(data["summary.json"].decode())


if __name__ == "__main__":
    main()
