#!/usr/bin/env python3
"""Run the frozen offline repair tool on the 40 Python QuixBugs programs."""
import argparse
import ast
import difflib
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "terminal"))
import repair

INDEX = HERE / "fixtures/quixbugs-python.json"
PIN = "29b4d37b84d53db9dc79fbeab69ee61ead84a839ec302a1ae2a8b803a9f429d3"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read(root, index, path):
    target = root / path
    require(target.resolve().is_relative_to(root.resolve()) and not target.is_symlink(), path)
    data = target.read_bytes()
    require(hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest() == index["files"][path],
            f"Fixture differs: {path}")
    return data.decode("utf8")


def cases(root, index, name):
    """Keep upstream Python assertions. Flatten JSON parametrization into unittest."""
    def get(path):
        return read(root, index, path)
    text = get(f"python_testcases/test_{name}.py")
    tree = ast.parse(text)
    body = ["import unittest", f"from {name} import {name}"]
    calls, rows, excluded = [], [], 0
    for stmt in tree.body:
        if isinstance(stmt, ast.Import):
            require(ast.unparse(stmt) == "import pytest", "Unexpected test import")
        elif isinstance(stmt, ast.ImportFrom):
            require(stmt.module in ("node", "load_testdata"), "Unknown test helper")
            if stmt.module == "node":
                body.append(get("python_testcases/node.py"))
        elif isinstance(stmt, ast.If):
            require(ast.unparse(stmt.test) == "pytest.use_correct"
                    and ast.unparse(stmt.orelse[0]) == f"from python_programs.{name} import {name}",
                    "Unexpected upstream module selection")
        elif isinstance(stmt, ast.Assign) and isinstance(stmt.value, ast.Call) and \
                ast.unparse(stmt.value.func) == "load_json_testcases":
            rows = list(map(json.loads, get(f"json_testcases/{name}.json").splitlines()))
            body.append("testdata = " + repr(rows))
        elif isinstance(stmt, ast.FunctionDef):
            if stmt.decorator_list:
                require(len(stmt.decorator_list) == 1 and ast.unparse(stmt.decorator_list[0]) ==
                        "pytest.mark.parametrize('input_data,expected', testdata)" and rows,
                        "Unknown parametrization")
                stmt.decorator_list = []
                skip = None
                if isinstance(stmt.body[0], ast.If):
                    guard = stmt.body.pop(0)
                    require(name in ("levenshtein", "knapsack") and not guard.orelse and
                            ast.unparse(guard.body[0]).startswith("pytest.skip("), "Unknown test skip")
                    condition = guard.test
                    if isinstance(condition, ast.BoolOp):
                        require(ast.unparse(condition.values[0]) == "not pytest.run_slow", "Unknown skip")
                        condition = condition.values[1]
                    require(ast.unparse(condition).startswith("input_data == ["), "Unexpected skip condition")
                    skip = ast.literal_eval(condition.comparators[0])
                for i, (args, _) in enumerate(rows):
                    if skip is not None and args == skip:
                        excluded += 1
                    else:
                        calls.append(f"{stmt.name}(*testdata[{i}])")
            else:
                require(not stmt.args.args and stmt.name.startswith("test"), "Unexpected function")
                calls.append(f"{stmt.name}()")
            code = ast.unparse(stmt)
            if name == "sqrt":
                code = code.replace("sqrt(*input_data) == pytest.approx(expected, abs=input_data[-1])",
                                    "abs(sqrt(*input_data) - expected) <= input_data[-1]")
            require("pytest." not in code, "Unsupported pytest API")
            body.append(code)
        else:
            body.append(ast.unparse(stmt))
    require(calls and excluded == int(name in ("knapsack", "levenshtein")), "Unexpected test count")
    body.append("class Cases(unittest.TestCase):")
    body.extend(f"    def test_{i:03}(self): {call}" for i, call in enumerate(calls))
    return "\n".join(body) + "\n", len(calls)


def fixtures(root):
    raw = INDEX.read_bytes()
    require(digest(raw) == PIN, "Unexpected QuixBugs revision")
    index = json.loads(raw)
    data = {}
    for path in sorted(index["files"]):
        if not path.startswith("python_testcases/test_"):
            continue
        name = Path(path).stem[5:]
        text, n = cases(root, index, name)
        data[name] = (read(root, index, f"python_programs/{name}.py"), text, n)
    require(len(data) == 40, "Unexpected exercise population")
    return index, data


def patch(name, before, after):
    def lines(text):
        return (text if text.endswith("\n") else text + "\n").splitlines(True)
    return "".join(difflib.unified_diff(lines(before), lines(after), f"a/{name}.py", f"b/{name}.py"))


def run(root):
    index, data = fixtures(root)
    proposals = {}
    for name, (source, tests, count) in data.items():
        trial = repair.repair(name, source, {"test_" + name: tests})
        require(trial["tests"] == count, "Different tests")
        proposals[name] = trial
        print(name, trial["state"], len(trial["attempts"]), flush=True)

    # Only after search is complete, check controls and compare abstract syntax.
    rows = []
    for name, trial in proposals.items():
        before, tests, n = data[name]
        reference = read(root, index, f"correct_python_programs/{name}.py")
        ok = repair.sandbox.check(name, reference, {}, {"test_" + name: tests}, n)
        record = dict(name=name, reference_passed=ok is not None and ok[0] == 0,
                      baseline_sha256=digest(before.encode()), tests_sha256=digest(tests.encode()),
                      passed=False, exact_ast=False, **trial)
        if "source" in record:
            after = record.pop("source")
            record["patch"] = patch(name, before, after)
            require(record["patch"] and trial["baseline_failures"] and record["attempts"][-1]["confirmed"],
                    "Missing confirmed change")
            record["passed"] = record["reference_passed"]
            record["exact_ast"] = ast.dump(ast.parse(after)) == ast.dump(ast.parse(reference))
        rows.append(record)
    results = "".join(json.dumps(r, sort_keys=True) + "\n" for r in rows).encode()
    summary = dict(revision=index["commit"], tasks=len(rows), tests=sum(r["tests"] for r in rows),
                   upstream_skips=2, calls=0, limit=repair.LIMIT,
                   attempts=sum(len(r["attempts"]) for r in rows),
                   solved=[r["name"] for r in rows if r["passed"]],
                   reference_ast_matches=[r["name"] for r in rows if r["passed"] and r["exact_ast"]],
                   incomplete=[r["name"] for r in rows if r["state"] == "incomplete"],
                   already_passing=[r["name"] for r in rows if r["state"] == "already passing"],
                   control_errors=[r["name"] for r in rows if not r["reference_passed"]],
                   results_sha256=digest(results), scripts={p.name: digest(p.read_bytes()) for p in
                     map(Path, (__file__, repair.__file__, repair.sandbox.__file__))})
    return {"summary.json": (json.dumps(summary, sort_keys=True, indent=2) + "\n").encode(),
            "results.jsonl": results, "LICENSE": read(root, index, "LICENSE").encode()}


def verify_cli(root, folder, binary):
    binary = binary.resolve(strict=True)
    _, data = fixtures(root)
    rows = list(map(json.loads, (folder / "results.jsonl").read_bytes().splitlines()))
    require([r["name"] for r in rows] == list(data), "Unexpected repair list")
    checked = []
    for row in rows:
        name = row["name"]
        code, tests, _ = data[name]
        with tempfile.TemporaryDirectory(prefix="repair-cli-") as tmp:
            source = Path(tmp) / f"{name}.py"
            suite = Path(tmp) / f"test_{name}.py"
            source.write_text(code)
            suite.write_text(tests)
            proc = subprocess.run([binary, "repair", source.name, suite.name], cwd=tmp, capture_output=True,
                                  env={"HOME": tmp, "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
                                       "PERMAGENT_PATH_ROOT": tmp + "/profile", "PERMAGENT_DISABLE_KEYRING": "1"},
                                  stdin=subprocess.DEVNULL, timeout=95)
            expected = 0 if row["state"] in ("already passing", "verified proposal") else 1
            require(proc.returncode == expected and proc.stdout == row.get("patch", "").encode()
                    and proc.stderr.startswith((row["state"] + " · " + str(len(row["attempts"])) + " edits tried").encode())
                    and not (Path(tmp) / "profile").exists() and source.read_bytes() == code.encode()
                    and suite.read_bytes() == tests.encode(), f"CLI mismatch: {name}")
            checked.append(name)
            print(name, "matched", flush=True)
    print(json.dumps(dict(verified=len(checked), binary_sha256=digest(binary.read_bytes()))))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--suite", type=Path, required=True)
    group = p.add_mutually_exclusive_group(required=True)
    group.add_argument("--out", type=Path)
    group.add_argument("--replay", type=Path)
    p.add_argument("--binary", type=Path, help="Cross-check saved diffs via the CLI instead of rerunning search here")
    args = p.parse_args()
    if args.binary:
        if not args.replay:
            p.error("--binary requires --replay")
        verify_cli(args.suite, args.replay, args.binary)
        return
    files = run(args.suite)
    if args.out:
        args.out.mkdir(parents=True, exist_ok=False)
        for name, blob in files.items():
            (args.out / name).write_bytes(blob)
    else:
        for name, blob in files.items():
            require((args.replay / name).read_bytes() == blob, f"Different replay for {name}")
        print("All 40 tasks replayed exactly.")
    print(files["summary.json"].decode())


if __name__ == "__main__":
    main()
