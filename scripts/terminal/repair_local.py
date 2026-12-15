#!/usr/bin/env python3
"""Optional local single-line fallback after the offline repair command."""
import argparse
import ast
import difflib
import hashlib
import http.client
import importlib.util
from pathlib import Path
import re
import sys
import tokenize


def sibling(name):
    path = Path(__file__).resolve().with_name(name + ".py")
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


repair = sibling("repair")
line = sibling("repair_line")


def read(path):
    if (not re.fullmatch(r"[A-Za-z_]\w*\.py", path.name, re.ASCII)
            or path.is_symlink() or not path.is_file() or path.stat().st_size > 65536):
        raise ValueError("Choose regular Python modules up to 64 KiB with simple names")
    return path.read_text(encoding="utf8")


def verified(row, tag):
    calls = row.get("calls")
    if (row.get("error") or row.get("exit_code") != 0 or row.get("verified") is not True
            or not row.get("answer") or row.get("requests") != 1 or not calls or len(calls) != 1):
        return False
    call = calls[0]
    return (call.get("model") == tag and call.get("provider") == "ollama"
            and call.get("cost_tier") == "local_free" and call.get("cost_usd") == 0
            and call.get("tool_call_count") == 0
            and all(type(call.get(k)) is int and call[k] > 0 for k in ("input_tokens", "output_tokens")))


def preserves_returns(before, after):
    """Reject a new implicit None path in a function that previously had none.

    Conservative syntax check only. It cannot prove the full return contract.
    """
    def terminates(block):
        if not block:
            return False
        last = block[-1]
        if isinstance(last, (ast.Return, ast.Raise)):
            return True
        if isinstance(last, ast.If):
            return terminates(last.body) and terminates(last.orelse)
        if isinstance(last, ast.While):
            return (isinstance(last.test, ast.Constant) and last.test.value is True
                    and not any(isinstance(n, ast.Break) for n in ast.walk(last)))
        return False

    def functions(text):
        return [n for n in ast.walk(ast.parse(text)) if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))]

    old, new = functions(before), functions(after)
    if len(old) != len(new):
        return False
    for a, b in zip(old, new):
        if (a.name != b.name or type(a) is not type(b) or ast.dump(a.args) != ast.dump(b.args)
                or (terminates(a.body) and not terminates(b.body))):
            return False
    return True


def solve(binary, tag, name, source, tests, limit):
    if any(not (c.isprintable() or c in "\n\t") for c in source):
        raise ValueError("Unsupported source characters")
    local = repair.repair(name, source, tests, limit=limit)
    state = local["state"]
    count = len(local["attempts"])
    stats = f"offline edits tried {count} · tests {local['tests']}"
    if state != "no verified change":
        print(f"{state} · {stats} · no model calls", file=sys.stderr)
        if state == "incomplete":
            print("Check imports, skipped tests and resource limits before retrying.", file=sys.stderr)
        return state, local.get("source")
    if not local.get("baseline_failures"):
        raise RuntimeError("Cannot establish a failing baseline")
    print(f"{stats} · trying one local suggestion", file=sys.stderr, flush=True)
    digest = line.deployment(tag)
    result = line.generate(binary, tag, source, digest)
    if not verified(result, tag):
        raise RuntimeError("No verified Ollama response. Usage may be incomplete.")
    receipt = result["calls"][0]
    print(f"{tag} · {receipt['input_tokens']} input · {receipt['output_tokens']} output", file=sys.stderr)
    after = line.candidate(source, result["answer"])
    if after is None:
        print("No valid single-line change returned.", file=sys.stderr)
        return state, None
    if not preserves_returns(source, after):
        print("Rejected a change to a function signature or return path.", file=sys.stderr)
        return state, None
    candidate_hash = hashlib.sha256(after.encode()).hexdigest()
    if any(a["sha256"] == candidate_hash for a in local["attempts"]):
        print("That change already failed the offline checks.", file=sys.stderr)
        return state, None
    for _ in range(2):
        check = repair.sandbox.check(name, after, {}, tests, local["tests"])
        if check is None or check[0]:
            print("Local suggestion did not pass verification.", file=sys.stderr)
            return state, None
    print("Verified proposal · passed twice · review only", file=sys.stderr)
    return "verified proposal", after


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--local-model", required=True)
    parser.add_argument("--limit", type=int, default=repair.LIMIT)
    parser.add_argument("source", type=Path)
    parser.add_argument("tests", type=Path, nargs="+")
    args = parser.parse_args()
    try:
        source = read(args.source)
        tests = {p.stem: read(p) for p in args.tests}
        if len(tests) != len(args.tests):
            raise ValueError("Test module names must be unique")
        state, after = solve(args.binary.resolve(strict=True), args.local_model, args.source.stem,
                             source, tests, args.limit)
        if state == "already passing":
            return 0
        if not after:
            return 1
        if read(args.source) != source or any(read(p) != tests[p.stem] for p in args.tests):
            raise ValueError("Source or tests changed during repair. Try again.")
        def lines(text):
            return (text if text.endswith("\n") else text + "\n").splitlines(True)
        sys.stdout.writelines(difflib.unified_diff(lines(source), lines(after),
                                                  "a/" + args.source.name, "b/" + args.source.name))
        return 0
    except ConnectionError:
        parser.error("Cannot connect to local Ollama at 127.0.0.1:11434. Check that it is running.")
    except (ValueError, RuntimeError, SyntaxError, OSError, http.client.HTTPException,
            RecursionError, tokenize.TokenError) as error:
        parser.error(ascii(str(error)))


if __name__ == "__main__":
    raise SystemExit(main())
