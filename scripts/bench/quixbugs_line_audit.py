#!/usr/bin/env python3
"""Diagnose a QuixBugs line replay without changing the frozen scorer or results.

Exit 0 for exact bytes, 2 for differences confined to rejected checks or
incomplete controls on ineligible tasks, and 1 for other discrepancies.
"""
import argparse
from contextlib import redirect_stdout
import json
from pathlib import Path
import sys

if __package__:
    from . import quixbugs_line_score as score
else:
    import quixbugs_line_score as score


STUDY = score.run.HERE / "results/quixbugs-line-20261215"


def rejected(checks, tests):
    if not isinstance(checks, list) or len(checks) != 1:
        return False
    failures = checks[0]
    return failures is None or type(failures) is int and 0 < failures <= tests


def compare(repeat):
    original = (STUDY / "verdicts.jsonl").read_bytes()
    first = score.recount(STUDY, original)
    score.require(first == json.loads((STUDY / "summary.json").read_bytes()), "Original evidence changed")
    before = list(map(json.loads, original.splitlines()))
    after = list(map(json.loads, repeat.splitlines()))
    score.require(len(before) == len(after) and score.encode(after) == repeat, "Changed population or encoding")
    differences = []
    for old, new in zip(before, after):
        name = old["name"]
        expected = dict(old, checks=new["checks"], control=new["control"])
        # Encoded comparison also distinguishes False from 0 and 1.0 from 1.
        score.require(score.encode([expected]) == score.encode([new]), f"Changed candidate or inputs for {name}")
        checks, control = new["checks"], new["control"]
        score.require(control is None or type(control) is int and control == 0, f"Failed reference for {name}")
        if old["control"] != control:
            score.require(name in first["incomplete_baselines"], f"Changed eligible reference for {name}")
        if old["checks"] != checks:
            score.require(rejected(old["checks"], old["tests"]) and rejected(checks, old["tests"]),
                          f"Changed passing check or attempts for {name}")
        if old != new:
            differences.append(dict(task=name, original_checks=old["checks"], repeat_checks=checks,
                                    original_reference=old["control"], repeat_reference=control))

    second = score.recount(STUDY, repeat)
    for field in first.keys() - {"control_errors", "hashes"}:
        score.require(first[field] == second[field], f"Changed {field}")
    score.require(bool(differences) == (original != repeat), "Unexplained serialization change")
    return dict(original_sha256=score.sha(original), repeat_sha256=score.sha(repeat),
                repeat_control_errors=second["control_errors"], repeat_model=second["direct"]["solved"],
                repeat_simulated=second["simulated"]["solved"], differences=differences)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--verdicts", type=Path, help="Inspect a saved replay JSONL without executing code")
    source.add_argument("--suite", type=Path, help="Regrade frozen responses in the macOS sandbox")
    args = parser.parse_args()
    try:
        with redirect_stdout(sys.stderr):
            repeat = args.verdicts.read_bytes() if args.verdicts else score.grade(STUDY, args.suite)
        report = compare(repeat)
    except (KeyError, TypeError, ValueError, OSError, RuntimeError) as error:
        print(f"Cannot verify replay: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True, indent=2))
    return 2 if report["differences"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
