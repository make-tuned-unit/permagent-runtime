#!/usr/bin/env python3
"""Regrade all second-turn responses and account for both rounds."""
import argparse
import json
from pathlib import Path

if __package__:
    from . import polyglot_repair as repair
else:
    import polyglot_repair as repair

score = repair.score


def aggregate(first, second):
    score.require(len(first) == len(second) == 34, "Need 34 original and repaired proposals")
    score.require([v["task"] for v in first] == sorted(set(v["task"] for v in second)),
                  "Mismatched repair tasks")
    score.require(all(not v["passed"] and v["profile"] == "compact" for v in first),
                  "Expected the unchanged compact baseline")
    score.require([v["task"] for v in first] == [v["task"] for v in second], "Misordered repairs")
    solved = sum(v["passed"] for v in second)
    usage = {}
    for metric in ("input_tokens", "output_tokens", "api_usd", "seconds"):
        values = [v.get(metric) for v in first + second]
        usage[metric] = None if None in values else round(sum(values), 3)
    complete = all(usage[k] is not None for k in ("input_tokens", "output_tokens"))
    tokens = usage["input_tokens"] + usage["output_tokens"] if complete else None
    return dict(tasks=34, solved=solved, rate=solved / 34, calls_planned=68,
                operational_errors=sum(bool(v.get("operational_error")) for v in first + second),
                tokens=tokens, tokens_per_solve=tokens / solved if solved and complete else None,
                solved_tasks=[v["task"] for v in second if v["passed"]], **usage)


def validate_feedback(exercise, source, recorded, regenerate):
    score.require(isinstance(recorded, str) and 0 < len(recorded) <= 3500, "Invalid feedback length")
    if regenerate:
        actual = repair.polyglot_feedback.feedback(exercise, source)
        score.require(actual == recorded, f"Different failure diagnostics for {exercise.name}")


def evaluate(practice, first, folder, replay, check_feedback=False):
    prompts, _, originals = repair.originals(first, practice)
    baseline = sorted([v for v in map(json.loads, (first / "verdicts.jsonl").read_bytes().splitlines())
                       if v["profile"] == "compact"], key=lambda v: v["task"])
    manifest = json.loads((folder / "repair.json").read_bytes())
    score.require(manifest == dict(first_sha256=repair.BASE, tasks=list(prompts),
                                   runner=score.sha(Path(repair.__file__).read_bytes()),
                                   feedback=score.sha(Path(repair.polyglot_feedback.__file__).read_bytes())),
                  "Repair protocol mismatch")
    if replay:
        rows = list(map(json.loads, (folder / "answers.jsonl").read_bytes().splitlines()))
    else:
        paths = sorted(folder.glob("[0-9]*.json"))
        score.require([f.name for f in paths] == [f"{i:02}.json" for i in range(1, 35)], "Missing repair slots")
        rows = [json.loads(f.read_bytes()) for f in paths]
    score.require(len(rows) == len(prompts) == len(baseline) == 34, "Incorrect repair count")
    verdicts = []
    for task, row, before in zip(prompts, rows, baseline):
        source = repair.propose.replacement(originals[task]["answer"])
        score.require(row["first_source_sha256"] == score.sha(source.encode()), "Original source mismatch")
        validate_feedback(practice / task, source, row["feedback"], check_feedback)
        prompt = repair.repair_prompt(prompts[task], source, row["feedback"])
        score.validate(row, task, "compact", prompt)
        verdicts.append(score.evaluate(practice / task, row, before["expected"]))
    report = aggregate(baseline, verdicts)
    files = dict()
    files["answers.jsonl"] = b"".join(map(score.encode, rows))
    files["verdicts.jsonl"] = b"".join(map(score.encode, verdicts))
    files["repair.json"] = score.encode(manifest)
    report["files"] = {name: score.sha(data) for name, data in files.items()}
    report["scorer_sha256"] = score.sha(Path(__file__).read_bytes())
    report["scope"] = "Post-hoc compact repair study. Includes both rounds. Recorded feedback is reused for replay."
    files["summary.json"] = (json.dumps(report, indent=2, sort_keys=True, allow_nan=False) + "\n").encode()
    return files


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--practice", type=Path, required=True)
    p.add_argument("--first", type=Path, required=True)
    group = p.add_mutually_exclusive_group(required=True)
    group.add_argument("--run", type=Path)
    group.add_argument("--replay", type=Path)
    p.add_argument("--export", type=Path)
    p.add_argument("--check-feedback", action="store_true",
                   help="Additionally regenerate each original failure diagnostic and compare it exactly")
    args = p.parse_args()
    if bool(args.run) != bool(args.export):
        p.error("--export is required for --run and forbidden for --replay")
    files = evaluate(args.practice, args.first, args.run or args.replay, bool(args.replay), args.check_feedback)
    if args.run:
        args.export.mkdir(parents=True, exist_ok=False)
        for name, data in files.items():
            (args.export / name).write_bytes(data)
    else:
        for name, data in files.items():
            score.require((args.replay / name).read_bytes() == data, f"Different repair replay: {name}")
        print("All 34 repair records and aggregate costs replayed exactly.")
    if args.check_feedback:
        print("All 34 failure reports regenerated exactly.")
    print(files["summary.json"].decode())


if __name__ == "__main__":
    main()
