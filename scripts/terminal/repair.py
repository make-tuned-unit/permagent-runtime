#!/usr/bin/env python3
"""Find one small Python edit with local unittest feedback. Print a review-only diff."""
import argparse
import ast
import difflib
import hashlib
import importlib.util
import io
from pathlib import Path
import re
import sys
import tokenize


def _load_sandbox():
    path = Path(__file__).resolve().with_name("sandbox_python.py")
    spec = importlib.util.spec_from_file_location("sandbox_python", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


sandbox = _load_sandbox()
LIMIT = 12
# Local substitutions only. Never copy literals or code from a test.
OPPOSITES = {"<": ("<=", ">"), ">": (">=", "<"), "<=": ("<", ">="), ">=": (">", "<="),
             "==": ("!=",), "!=": ("==",), "+": ("-",), "-": ("+",),
             "*": ("/",), "/": ("//", "*"), "//": ("/",),
             "and": ("or",), "or": ("and",), "&": ("|",), "|": ("&",),
             "+=": ("-=",), "-=": ("+=",)}


def variants(code, coverage, limit):
    """One mutation at a time. AST offsets are UTF-8 bytes, tokenizer offsets are characters."""
    tree = ast.parse(code)
    lines = code.splitlines(keepends=True)
    if len(code.encode()) > 65536 or len(lines) > 4096:
        raise ValueError("Choose a module up to 64 KiB and 4096 lines")
    positions = [0]
    for line in lines:
        positions.append(positions[-1] + len(line))
    def offset(line, byte):
        return positions[line - 1] + len(lines[line - 1].encode()[:byte].decode())
    def span(n):
        return offset(n.lineno, n.col_offset), offset(n.end_lineno, n.end_col_offset)
    tokens = {}
    for token in tokenize.generate_tokens(io.StringIO(code).readline):
        if token.string in OPPOSITES:
            line, col = token.start
            tokens[positions[line - 1] + col] = token.string
    edits = []
    def suggest(site, kind, left, right, text, priority):
        good, bad = coverage.get(site.lineno, (0, 0))
        if bad and text != code[left:right]:
            # Squared Ochiai ranking. The total number of failing tests is constant.
            edits.append((-bad * bad / (good + bad), priority, site.lineno, left, right, kind, text))

    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and len(node.args) == 2 and not node.keywords:
            a, b = node.args
            if not isinstance(a, ast.Starred) and not isinstance(b, ast.Starred):
                i, j = span(a)
                k, l = span(b)
                if code[j:k].strip() == "," and not isinstance(a, ast.Lambda) and not isinstance(b, ast.Lambda):
                    suggest(node, "swap arguments", i, l, code[k:l] + code[j:k] + code[i:j], 0)
        if isinstance(node, (ast.BinOp, ast.Compare, ast.BoolOp, ast.AugAssign)):
            if isinstance(node, ast.BoolOp):
                operands = node.values
            elif isinstance(node, ast.Compare):
                operands = [node.left] + node.comparators
            elif isinstance(node, ast.AugAssign):
                operands = [node.target, node.value]
            else:
                operands = [node.left, node.right]
            for before, after in zip(operands, operands[1:]):
                start, stop = span(before)[1], span(after)[0]
                for i, op in tokens.items():
                    if start <= i < stop:
                        for rank, other in enumerate(OPPOSITES[op]):
                            suggest(node, "operator", i, i + len(op), other, 1 + rank)
        if isinstance(node, ast.Constant) and type(node.value) is int and 0 <= node.value <= 100:
            i, j = span(node)
            if code[i:j].isdecimal():
                for value in (node.value - 1, node.value + 1):
                    suggest(node, "boundary", i, j, str(value) if value >= 0 else f"({value})", 3)
        if isinstance(node, ast.For):
            item = node.iter
            i, j = span(item)
            if (isinstance(item, ast.Call) and isinstance(item.func, ast.Name)
                    and item.func.id == "reversed" and len(item.args) == 1 and not item.keywords):
                a, b = span(item.args[0])
                suggest(node, "iteration order", i, j, code[a:b], 2)
            elif isinstance(item, (ast.Name, ast.Attribute)):
                suggest(node, "iteration order", i, j, "reversed(" + code[i:j] + ")", 2)
    seen = set()
    for _, _, line, i, j, kind, text in sorted(edits):
        candidate = code[:i] + text + code[j:]
        if candidate in seen:
            continue
        try:
            ast.parse(candidate)
        except SyntaxError:
            continue
        seen.add(candidate)
        yield line, kind, candidate
        if len(seen) >= limit:
            break


def repair(name, code, tests, support=None, limit=LIMIT):
    if not 1 <= limit <= 48:
        raise ValueError("Choose a limit between 1 and 48")
    support = support or {}
    if len({name, *tests, *support}) != 1 + len(tests) + len(support):
        raise ValueError("Use distinct file names")
    expected = sum(1 for text in tests.values() for cls in ast.parse(text).body
                   if isinstance(cls, ast.ClassDef) for fn in cls.body
                   if isinstance(fn, ast.FunctionDef) and fn.name.startswith("test"))
    if not expected:
        raise ValueError("Expected unittest.TestCase classes with test methods")
    initial = sandbox.check(name, code, support, tests, expected, trace=True)
    attempts = []
    result = dict(tests=expected, attempts=attempts, state="incomplete")
    if initial is None:
        return result
    failures, coverage = initial
    result["baseline_failures"] = failures
    if not failures:
        again = sandbox.check(name, code, support, tests, expected)
        if again is not None and again[0] == 0:
            result["state"] = "already passing"
        return result
    result["state"] = "no verified change"
    for line, kind, candidate in variants(code, coverage, limit):
        record = dict(line=line, edit=kind, sha256=hashlib.sha256(candidate.encode()).hexdigest())
        attempts.append(record)
        outcome = sandbox.check(name, candidate, support, tests, expected)
        record["failures"] = outcome[0] if outcome is not None else None
        if outcome is not None and outcome[0] == 0:
            again = sandbox.check(name, candidate, support, tests, expected)
            record["confirmed"] = again is not None and again[0] == 0
            if record["confirmed"]:
                result.update(state="verified proposal", source=candidate)
                break
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="one standalone Python module")
    parser.add_argument("tests", nargs="+", type=Path, help="trusted unittest modules importing the source")
    parser.add_argument("--limit", type=int, default=LIMIT, help="maximum proposed edits (1–48, default 12)")
    args = parser.parse_args()
    def read(path):
        if (not re.fullmatch(r"[a-zA-Z_]\w*\.py", path.name, re.ASCII)
                or path.is_symlink() or not path.is_file() or path.stat().st_size > 65536):
            parser.error("Choose regular Python modules up to 64 KiB with simple names")
        return path.read_text(encoding="utf8")
    try:
        before = read(args.source)
        if any(not (c.isprintable() or c in "\n\t") for c in before):
            parser.error("Unsafe terminal characters in source")
        tests = {path.stem: read(path) for path in args.tests}
        if len(tests) != len(args.tests):
            parser.error("Test module names must be unique")
        result = repair(args.source.stem, before, tests, limit=args.limit)
        status = result["state"]
        print(f"{status} · {len(result['attempts'])} edits tried · {result['tests']} tests · no model calls",
              file=sys.stderr)
        if status == "already passing":
            return 0
        if status != "verified proposal":
            if status == "incomplete":
                print("Baseline did not complete. Check imports, skipped tests and resource limits.", file=sys.stderr)
            return 1
        path = args.source.name
        def lines(text):
            return (text if text.endswith("\n") else text + "\n").splitlines(True)
        sys.stdout.writelines(difflib.unified_diff(lines(before), lines(result["source"]), "a/"+path, "b/"+path))
        return 0
    except (ValueError, OSError, RuntimeError, SyntaxError, tokenize.TokenError) as error:
        parser.error(ascii(str(error)))


if __name__ == "__main__":
    raise SystemExit(main())
