#!/usr/bin/env python3
"""Collect every CLI comparison even if the strict QuixBugs replay stops early."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

if __package__:
    from . import quixbugs as study
else:
    import quixbugs as study


def compare(suite, results, binary):
    binary = binary.resolve(strict=True)
    sha = study.digest(binary.read_bytes())
    _, data = study.fixtures(suite)
    raw = (results / "results.jsonl").read_bytes()
    study.require(study.digest(raw) == json.loads((results / "summary.json").read_bytes())["results_sha256"],
                  "Results digest mismatch")
    rows = list(map(json.loads, raw.splitlines()))
    study.require([r["name"] for r in rows] == list(data), "Unexpected task list")
    mismatches, verified, patches = [], [], []
    for row in rows:
        name = row["name"]
        code, tests, _ = data[name]
        with tempfile.TemporaryDirectory(prefix="repair-cli-") as tmp:
            source = Path(tmp) / f"{name}.py"
            test = Path(tmp) / f"test_{name}.py"
            source.write_text(code)
            test.write_text(tests)
            proc = subprocess.run([binary, "repair", source.name, test.name], cwd=tmp, capture_output=True,
                                  env={"HOME": tmp, "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
                                       "PERMAGENT_PATH_ROOT": tmp + "/profile", "PERMAGENT_DISABLE_KEYRING": "1"},
                                  stdin=subprocess.DEVNULL, timeout=95)
            study.require(not (Path(tmp) / "profile").exists() and source.read_bytes() == code.encode()
                          and test.read_bytes() == tests.encode(), f"Side effect on {name}")
            line = proc.stderr.decode().splitlines()[0]
            observed = re.fullmatch(r"(verified proposal|already passing|incomplete|no verified change) · "
                                    r"(\d+) edits tried · (\d+) tests · no model calls", line)
            study.require(observed and int(observed[3]) == row["tests"], f"Unexpected CLI status on {name}")
            state, count = observed[1], int(observed[2])
            same_diff = proc.stdout == row.get("patch", "").encode()
            same_exit = proc.returncode == (0 if row["state"] in ("verified proposal", "already passing") else 1)
            if row["passed"] and same_diff and same_exit and state == "verified proposal":
                patches.append(name)
            if (state, count) == (row["state"], len(row["attempts"])) and same_diff and same_exit:
                verified.append(name)
                print(name, "matched", file=sys.stderr, flush=True)
            else:
                mismatches.append(dict(name=name, expected=row["state"], observed=state,
                                       expected_edits=len(row["attempts"]), observed_edits=count,
                                       same_diff=same_diff, same_exit=same_exit))
                print(name, "mismatch", state, count, file=sys.stderr, flush=True)
    study.require(sha == study.digest(binary.read_bytes()), "Executable changed during run")
    return dict(binary_sha256=sha, checked=len(rows), verified=len(verified), matched_patches=patches,
                mismatches=mismatches, results_sha256=study.digest(raw))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--suite", type=Path, required=True)
    cli.add_argument("--results", type=Path, required=True)
    cli.add_argument("--binary", type=Path, required=True)
    args = cli.parse_args()
    report = compare(args.suite, args.results, args.binary)
    print(json.dumps(report, indent=2, sort_keys=True))
    raise SystemExit(2 if report["mismatches"] else 0)
