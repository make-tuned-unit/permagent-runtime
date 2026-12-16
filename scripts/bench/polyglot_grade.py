"""Offline unittest grading for the pinned Aider Polyglot Python exercises.

The child receives only the proposed source and verified test modules. The
HumanEval supervisor enforces macOS isolation and resource limits. Unit tests
share the candidate's interpreter, so integrity checks catch common forms of
tampering but do not make this a secure exam against an adversarial submission.
"""

import ast
import base64
import hashlib
import json
from pathlib import Path
import secrets
import subprocess
import zlib

if __package__:
    from . import humaneval_grade
else:
    import humaneval_grade


_MANIFEST = Path(__file__).with_name("fixtures") / "polyglot-python.json"
_COMMIT = "7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f"


def _tests(exercise):
    manifest = json.loads(_MANIFEST.read_bytes())
    if manifest["commit"] != _COMMIT:
        raise ValueError("unexpected suite revision")

    def read(relative):
        expected = manifest["files"][exercise.name + "/" + relative]
        path = exercise / relative
        if path.is_symlink() or not path.is_file():
            raise ValueError("missing pristine fixture")
        data = path.read_bytes()
        blob = b"blob %d\0" % len(data) + data
        if hashlib.sha1(blob).hexdigest() != expected:
            raise ValueError("pristine fixture mismatch")
        return data.decode("utf-8")

    files = json.loads(read(".meta/config.json"))["files"]
    [solution] = files["solution"]
    modules = {Path(name).stem: read(name) for name in files["test"]}
    # Count the individual test methods in the pinned files independently
    # of the candidate process. Every class in this suite uses direct methods.
    expected = sum(
        1
        for name, text in modules.items() if name.endswith("_test")
        for cls in ast.parse(text).body if isinstance(cls, ast.ClassDef)
        for method in cls.body if isinstance(method, ast.FunctionDef)
        and method.name.startswith("test")
    )
    return Path(solution).stem, modules, expected


# In-memory modules reproduce imports without exposing an exercise directory.
# Load test helpers such as Paasio's test_utils before the *_test modules.
_RUNNER = r"""
def evaluate(name, source, modules, prefix):
    import builtins, sys, types, unittest, unittest.mock

    def install(module_name, text):
        module = types.ModuleType(module_name)
        module.__file__ = module_name + ".py"
        sys.modules[module_name] = module
        exec(compile(text, module.__file__, "exec"), module.__dict__)
        return module

    def fingerprint(objects):
        return tuple(
            (id(obj), tuple((k, id(v), id(getattr(v, "__code__", None)))
                            for k, v in vars(obj).items()))
            for obj in objects
        )

    protected = (builtins, unittest, unittest.TestCase, unittest.TestResult,
                 unittest.TestLoader, unittest.TestSuite)
    original = fingerprint(protected)

    def intact():
        if sys.modules.get("unittest") is not unittest or fingerprint(protected) != original:
            raise RuntimeError("modified test runner")

    install(name, source)
    intact()
    for key, text in modules.items():
        if not key.endswith("_test"):
            install(key, text)
    suite = unittest.TestSuite()
    loader = unittest.TestLoader()
    for key, text in modules.items():
        if key.endswith("_test"):
            suite.addTests(loader.loadTestsFromModule(install(key, text)))
    intact()
    result = unittest.TestResult()
    suite.run(result)
    intact()
    counts = (result.testsRun, len(result.failures) + len(result.unexpectedSuccesses),
              len(result.errors) + len(loader.errors),
              len(result.skipped) + len(result.expectedFailures))
    # The frozen supervisor permits only a bounded exception identifier as
    # return data. Send no candidate output, tracebacks or assertion details.
    raise type(prefix + "_".join(map(str, counts)), (Exception,), {})()
"""


def _failed(reason):
    return dict(passed=False, tests=0, failures=0, errors=1, skipped=0, result=reason)


def grade(exercise: Path, source: str) -> dict:
    """Run the exercise's unchanged tests against the proposed module source."""
    try:
        name, modules, expected = _tests(exercise)
        if not expected:
            return _failed("no tests")
        if type(source) is not str or len(source) > 1_048_576:
            return _failed("invalid candidate source")
        prefix = "Suite_" + secrets.token_hex(8) + "_"
        program = _RUNNER + f"\nevaluate({name!r}, {source!r}, {modules!r}, {prefix!r})"
        encoded = program.encode("utf-8")
        if len(encoded) > 1_048_576:
            return _failed("program too large")
        # Python 3.9 does not resume a partial stdin write after the supervisor's
        # first timeout poll. Keep the program within one macOS pipe buffer.
        packed = base64.b64encode(zlib.compress(encoded))
        bootstrap = f"import base64,zlib; exec(zlib.decompress(base64.b64decode({packed!r})))".encode()
        if len(bootstrap) + 16 > 16 * 1024:
            return _failed("compressed program too large")
        receipt = humaneval_grade._run(bootstrap)
    except (OSError, ValueError, KeyError, TypeError, SyntaxError, RuntimeError,
            subprocess.SubprocessError):
        return _failed("grader unavailable or invalid fixture")

    marker = "failed: " + prefix
    if not receipt.startswith(marker):
        # Do not expose arbitrary candidate-supplied exception identifiers.
        if receipt in {"timed out", "memory limit exceeded", "failed: SyntaxError",
                       "failed: ImportError", "failed: ModuleNotFoundError"}:
            return _failed(receipt)
        if receipt.startswith("grader unavailable"):
            return _failed("grader unavailable")
        return _failed("test execution failed")
    fields = receipt[len(marker):].split("_")
    if len(fields) != 4 or not all(s.isascii() and s.isdecimal() for s in fields):
        return _failed("invalid test counts")
    tests, failures, errors, skipped = map(int, fields)
    passed = tests == expected and not (errors or failures or skipped)
    result = "passed" if passed else "failed"
    if tests != expected:
        result = "incomplete test run"
    return dict(passed=passed, tests=tests, failures=failures, errors=errors,
                skipped=skipped, result=result)
