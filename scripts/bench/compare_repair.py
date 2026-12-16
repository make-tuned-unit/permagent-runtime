#!/usr/bin/env python3
"""Explain rejected-edit count differences between two saved repair runs.

This diagnostic supplements the strict byte-for-byte replay. A changed candidate,
control, verdict, patch, baseline, test population or positive result is an error.
Exit 0 on identical evidence, 2 on reported differences, 1 on other mismatches.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path


def read(path):
    report = json.loads((path / "summary.json").read_bytes())
    raw = (path / "results.jsonl").read_bytes()
    digest = report.pop("results_sha256")
    if sha256(raw).hexdigest() != digest:
        raise ValueError("Invalid results digest")
    rows = list(map(json.loads, raw.splitlines()))
    if len(rows) != report["tasks"] or sum(len(r["attempts"]) for r in rows) != report["attempts"]:
        raise ValueError("Unexpected number of tasks or attempts")
    return report, rows, digest


def compare(original, repeat):
    first, rows, before = read(original)
    second, replay, after = read(repeat)
    if first != second:
        changes = sorted(k for k in set(first) | set(second) if first.get(k) != second.get(k))
        raise ValueError(f"Different study summary fields {changes}")
    differences = []
    for r, s in zip(rows, replay):
        name = r.get("name") or r["task"]
        a, b = r.pop("attempts"), s.pop("attempts")
        if r != s or len(a) != len(b):
            raise ValueError(f"Changed task or verdict for {name}")
        for number, (u, v) in enumerate(zip(a, b), 1):
            if u == v:
                continue
            old, new = u.pop("failures"), v.pop("failures")
            if (u != v or u.get("confirmed") or old == new or
                    any(n is not None and (type(n) is not int or n <= 0) for n in (old, new))):
                raise ValueError(f"Changed candidate or passing check for {name} edit {number}")
            differences.append(dict(task=name, attempt=number, sha256=u["sha256"],
                                    original_failures=old, repeat_failures=new))
    if before != after and not differences:
        raise ValueError("Changed serialization")
    return dict(original_sha256=before, repeat_sha256=after, tasks=len(rows),
                attempts=first["attempts"], rejected_edit_differences=differences)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("original", type=Path)
    cli.add_argument("repeat", type=Path)
    args = cli.parse_args()
    result = compare(args.original, args.repeat)
    print(json.dumps(result, indent=2, sort_keys=True))
    raise SystemExit(2 if result["rejected_edit_differences"] else 0)
