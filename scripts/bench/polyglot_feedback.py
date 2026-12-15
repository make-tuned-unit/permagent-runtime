"""Bounded test evidence for a separate, post-score Polyglot repair attempt.

Only the verified tests and submitted module enter the existing macOS sandbox.
Feedback is untrusted diagnostic data, never a verdict or a replacement grade.
"""

import ast
import base64
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import time
import zlib

if __package__:
    from . import humaneval_grade as sandbox, polyglot_grade as grader
else:
    import humaneval_grade as sandbox, polyglot_grade as grader


_LIMIT = 3500
_WIRE = 12000  # fits the macOS result pipe, even with the 16-byte receipt


# Retain the frozen module loader, unittest integrity checks and test discovery.
# Replace only the counts-only result collector. No traceback or print output
# crosses the boundary. Capture operands in assertion order without re-evaluating.
_SETUP, _FOUND, _ = grader._RUNNER.partition("    result = unittest.TestResult()")
_COLLECT = r"""
    import reprlib, signal
    records = []
    def short(value):
        if isinstance(value, (set, frozenset)):
            return "{" + ", ".join(sorted(reprlib.repr(v) for v in value)[:8]) + "}"
        return reprlib.repr(value)

    class Evidence(unittest.TestResult):
        def record(self, case, err):
            if len(records) >= 16:
                return
            kind, value, tb = err
            method = getattr(case, "_testMethodName", "")
            line, operands = 0, []
            while tb:
                frame = tb.tb_frame
                if frame.f_globals.get("__name__") in modules and frame.f_code.co_name == method:
                    line = tb.tb_lineno
                if not operands and frame.f_globals.get("__name__") == "unittest.case":
                    local = frame.f_locals
                    if "first" in local and "second" in local:
                        operands = [short(local[k])[:180] for k in ("first", "second")]
                tb = tb.tb_next
            records.append([method, line, kind.__name__[:48], str(value)[:240], operands])

        def addFailure(self, case, err):
            self.failures.append((case, None))
            self.record(case, err)

        def addError(self, case, err):
            self.errors.append((case, None))
            self.record(case, err)

        def addSkip(self, case, reason):
            super().addSkip(case, reason)
            records.append([case._testMethodName, 0, "SkipTest", str(reason)[:100], []])

    result = Evidence()
    # Before the hard CPU limit, let unittest name a nonterminating test.
    # The parent still enforces the original wall, CPU and memory bounds.
    def timeout(*_):
        result.stop()
        raise TimeoutError("test did not terminate")
    signal.signal(signal.SIGPROF, timeout)
    signal.setitimer(signal.ITIMER_PROF, 2.5)
    try:
        suite.run(result)
    finally:
        signal.setitimer(signal.ITIMER_PROF, 0)
    intact()
    return [result.testsRun, len(result.failures), len(result.errors), len(result.skipped), records]
"""


def _program(name, source, modules):
    # Use the frozen supervisor's exact resource limits, stream isolation,
    # audit guard and invocation key. Its normal 64-byte status is too small
    # for failure evidence, so only the trusted child return protocol differs.
    prefix, found, _ = sandbox._CHILD.partition("    try:\n        exec(compile(source,")
    if not found or not _FOUND:
        raise RuntimeError("incompatible frozen grader")
    child = prefix + '''
    import json
    env = {}
    exec(compile(source, "<evidence>", "exec"), env)
    evidence = env["evidence"]
    while True:
        data = json.dumps(evidence, ensure_ascii=True).encode("ascii")
        if len(data) <= 12000:
            send(receipt, key + data)
            finish(0)
        evidence[-1].pop()

run()
'''
    driver = _SETUP + _COLLECT + f"""
import random
random.seed(0)
try:
    evidence = evaluate({name!r}, {source!r}, {modules!r}, None)
except (ImportError, SyntaxError) as error:
    evidence = [0, 0, 1, 0, [["import", 0, type(error).__name__, str(error)[:240], []]]]
except BaseException as error:
    evidence = [0, 0, 1, 0, [["setup", 0, type(error).__name__, "", []]]]
"""
    encoded = driver.encode("utf-8")
    if len(encoded) > 1_048_576:
        raise ValueError("program too large")
    packed = base64.b64encode(zlib.compress(encoded))
    payload = f"import base64,zlib; exec(zlib.decompress(base64.b64decode({packed!r})))".encode()
    if len(payload) + 16 > 16 * 1024:
        raise ValueError("program too large")
    return sandbox._command()[:-1] + [child], payload


def _run(command, payload):
    key = os.urandom(16)
    # As in the grading supervisor, never drain a potentially hostile output
    # stream while the child runs. Excess output blocks until the deadline.
    reader, writer = os.pipe()
    with os.fdopen(reader, "rb", buffering=0) as result, os.fdopen(writer, "wb") as output:
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=output,
                              stderr=subprocess.DEVNULL, close_fds=True,
                              start_new_session=True, cwd="/", env={}) as child:
            output.close()
            deadline = time.monotonic() + sandbox._WALL_SECONDS
            data = key + payload
            missing = 0
            try:
                while True:
                    try:
                        child.communicate(input=data, timeout=0.02)
                        break
                    except subprocess.TimeoutExpired:
                        data = None
                    if time.monotonic() >= deadline:
                        return "Execution timed out."
                    rss = sandbox._rss(child.pid)
                    missing = missing + 1 if rss is None else 0
                    if missing >= 5:
                        raise RuntimeError("resource monitoring unavailable")
                    if rss is not None and rss > sandbox._RSS_LIMIT:
                        return "Memory limit exceeded."
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
            if child.returncode in (-signal.SIGXCPU, -signal.SIGKILL):
                return "Execution timed out."
            if child.returncode:
                raise RuntimeError("execution failed")
        record = result.read(_WIRE + 17)
    if not record.startswith(key) or len(record) > _WIRE + 16:
        raise RuntimeError("missing receipt")
    return json.loads(record[16:])


def _clean(text):
    text = " ".join(text.split())
    text = re.sub(r"0x[0-9a-fA-F]{6,}", "<address>", text)
    text = re.sub(r" \([\w-]+\.py\)", "", text)
    text = re.sub(r"(?<![\w:])/(?:[^/\s]+/)*[^\s'\")]+", "<path>", text)
    return "".join(c for c in text if c.isprintable())


def _format(modules, expected, outcome):
    count, failures, errors, skipped, events = outcome
    summary = (f"Pristine unittest run: {count}/{expected} tests, "
               f"{failures} failures, {errors} errors, {skipped} skipped.")
    lines = [summary]
    methods, imports = {}, []
    for name, text in modules.items():
        if not name.endswith("_test"):
            continue
        for node in ast.walk(ast.parse(text)):
            if isinstance(node, ast.FunctionDef):
                methods[node.name] = (text, node)
            if isinstance(node, ast.ImportFrom) and node.module not in {"unittest", "unittest.mock", "test_utils", "functools"}:
                imports.extend(item.name for item in node.names)

    seen = {}
    for method, line, kind, detail, operands in events:
        label = method if method in methods else "module setup"
        snippet = ""
        labels = ("left", "right")
        if method in methods:
            text, node = methods[method]
            statements = [n for n in ast.walk(node) if isinstance(n, ast.stmt)
                          and n is not node and n.lineno <= line <= n.end_lineno]
            if statements:
                stmt = min(statements, key=lambda n: n.end_lineno - n.lineno)
                snippet = " ".join(ast.get_source_segment(text, stmt).split())[:280]
                if isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Call):
                    args = stmt.value.args[:2]
                    fixed = [isinstance(arg, (ast.Constant, ast.List, ast.Dict, ast.Set, ast.Tuple))
                             or (isinstance(arg, ast.Name) and arg.id.startswith("expected"))
                             for arg in args]
                    if fixed == [False, True]:
                        labels = ("actual", "expected")
                    elif fixed == [True, False]:
                        labels = ("expected", "actual")
        if method == "import" and imports:
            snippet = "Required exports: " + ", ".join(imports)
        if len(operands) == 2:
            comparison = ", ".join(f"{k}={_clean(v)}" for k, v in zip(labels, operands))
        else:
            comparison = _clean(detail)[:220]
        row = f"{label}: {_clean(kind)} {comparison}".rstrip()
        if snippet:
            row += "\n  " + snippet
        signature = (kind, comparison)
        seen[signature] = seen.get(signature, 0) + 1
        if seen[signature] > 2:
            continue
        if sum(len(s) + 1 for s in lines) + len(row) > _LIMIT:
            break
        lines.append(row)
    return "\n".join(lines)[:_LIMIT]


def feedback(exercise: Path, source: str) -> str:
    """Return concise test evidence without running submitted code on the host."""
    try:
        name, modules, expected = grader._tests(exercise)
        if not expected or type(source) is not str or len(source) > 1_048_576:
            raise ValueError("no tests or invalid program")
        outcome = _run(*_program(name, source, modules))
        if isinstance(outcome, str):
            return outcome
        return _format(modules, expected, outcome)
    except (OSError, RuntimeError, ValueError, SyntaxError, KeyError, TypeError,
            IndexError, AttributeError, subprocess.SubprocessError):
        return "No valid unittest evidence was returned."
