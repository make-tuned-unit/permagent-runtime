"""Run in-memory unittest checks and collect per-line coverage in an isolated child.

The macOS profile, resource limits and pipe monitor follow the frozen
scripts/bench/humaneval_grade.py. Tests and the subject share an interpreter.
Use only tests you trust. A hostile submission could falsify test results.
"""

import ctypes
import json
import zlib
from functools import lru_cache
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


_WALL_SECONDS = 4.0
_RSS_LIMIT = 256 * 1024 * 1024
_SANDBOX = "/usr/bin/sandbox-exec"
# The literal filesystem root is needed by dyld. It grants no descendants.
# No general file reads, writes, Mach service lookups, networking or fork.
_PROFILE = """
(version 1)
(deny default (with no-log))
(allow process-exec (literal (param "PYTHON")))
(allow file-read* (literal "/") (literal "/dev/urandom"))
(allow file-read* file-map-executable
  (literal (param "PYTHON"))
  (literal (param "FRAMEWORK"))
  (subpath (param "STDLIB")))
(deny file-read* file-map-executable (subpath (param "SITE")))
"""

# Only trusted bootstrap code appears in argv. The input pipe contains a
# per-run receipt prefix and the assembled program, never the dataset row.
_CHILD = r"""
import os, resource, sys

def run():
    for limit, cap in (
        (resource.RLIMIT_CPU, 3), (resource.RLIMIT_CORE, 0),
        (resource.RLIMIT_FSIZE, 0), (resource.RLIMIT_NOFILE, 16),
        (resource.RLIMIT_NPROC, 0),
    ):
        resource.setrlimit(limit, (cap, cap))

    receipt = os.dup(1)
    os.dup2(2, 1)
    key = sys.stdin.buffer.read(16)
    source = sys.stdin.buffer.read().decode("utf-8")
    send, finish = os.write, os._exit

    # The profile admits the interpreter executable for initial startup.
    # Also prevent replacing this process with another copy through Python.
    def guard(event, args):
        if event == "os.exec" or event.startswith(("ctypes.", "socket.")):
            raise PermissionError()
    sys.addaudithook(guard)

    import json, types, unittest, unittest.mock, zlib
    name, code, support, tests, trace = json.loads(zlib.decompress(bytes.fromhex(source)))
    filename = name + ".py"
    def install(module, text):
        mod = types.ModuleType(module)
        mod.__file__ = module + ".py"
        sys.modules[module] = mod
        exec(compile(text, mod.__file__, "exec"), mod.__dict__)
        return mod

    def fingerprint():
        return [(id(obj), tuple((k, id(v)) for k, v in vars(obj).items()))
                for obj in (unittest, unittest.TestCase, unittest.TestResult, unittest.TestLoader)]
    original = fingerprint()
    install(name, code)
    for helper, text in support.items():
        install(helper, text)
    loader, suite = unittest.TestLoader(), unittest.TestSuite()
    for module, text in tests.items():
        suite.addTests(loader.loadTestsFromModule(install(module, text)))
    if loader.errors or original != fingerprint():
        finish(2)

    covered, counts = set(), {}
    def record(frame, event, arg):
        if frame.f_code.co_filename == filename:
            if event == "line":
                covered.add(frame.f_lineno)
            return record

    class Run(unittest.TestResult):
        def startTest(self, case):
            super().startTest(case)
            self.before = len(self.failures) + len(self.errors)
            covered.clear()
            if trace:
                sys.settrace(record)

        def stopTest(self, case):
            if trace:
                sys.settrace(None)
                failed = self.before < len(self.failures) + len(self.errors)
                for line in covered:
                    counts.setdefault(line, [0, 0])[int(failed)] += 1
            super().stopTest(case)

    result = Run()
    suite.run(result)
    if original != fingerprint() or sys.modules.get("unittest") is not unittest:
        finish(2)
    data = [result.testsRun, len(result.failures), len(result.errors),
            len(result.skipped) + len(result.expectedFailures) + len(result.unexpectedSuccesses),
            counts]
    encoded = json.dumps(data, separators=(",", ":")).encode("ascii")
    if len(encoded) > 12000:
        finish(2)
    send(receipt, key + encoded)
    finish(0)

run()
"""


@lru_cache(maxsize=1)
def _command():
    if sys.platform != "darwin" or not os.access(_SANDBOX, os.X_OK):
        raise RuntimeError("macOS sandbox-exec required")
    # Use Apple's isolated Python, regardless of the parent's virtualenv.
    # Its command line shim spawns Python.app. Launch that executable directly
    # so the sandbox needs no permission to start additional processes.
    info = subprocess.check_output(
        ["/usr/bin/python3", "-I", "-B", "-S", "-c",
         "import sys, sysconfig; print(sys.base_prefix); print(sysconfig.get_path('stdlib'))"],
        env={}, cwd="/", timeout=5, text=True, stderr=subprocess.DEVNULL,
    )
    prefix, stdlib = [Path(s).resolve(strict=True) for s in info.splitlines()]
    executable = (prefix / "Resources/Python.app/Contents/MacOS/Python").resolve(strict=True)
    framework = (prefix / "Python3").resolve(strict=True)
    if not stdlib.is_relative_to(prefix) or stdlib == prefix:
        raise RuntimeError("unexpected Apple Python layout")
    return [
        _SANDBOX, "-D", f"PYTHON={executable}", "-D", f"FRAMEWORK={framework}",
        "-D", f"STDLIB={stdlib}", "-D", f"SITE={stdlib / 'site-packages'}",
        "-p", _PROFILE, str(executable), "-I", "-B", "-S", "-c", _CHILD,
    ]


@lru_cache(maxsize=1)
def _pidinfo():
    return ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidinfo


def _rss(pid):
    # Darwin's PROC_PIDTASKINFO (sys/proc_info.h), 96 bytes. RLIMIT_AS
    # cannot reliably bound Python on macOS. Monitor resident bytes instead.
    info = (ctypes.c_uint64 * 12)()
    size = ctypes.sizeof(info)
    if _pidinfo()(pid, 4, 0, info, size) != size:
        return None
    return info[1]


def _run(source):
    key = os.urandom(16)
    # The parent does not drain this dedicated result pipe while the sample
    # runs. Even an attempt to flood it is bounded by the kernel pipe buffer.
    reader, writer = os.pipe()
    with os.fdopen(reader, "rb", buffering=0) as result, os.fdopen(writer, "wb") as output:
        with subprocess.Popen(
            _command(), cwd="/", env={}, stdin=subprocess.PIPE, stdout=output,
            stderr=subprocess.DEVNULL, close_fds=True, start_new_session=True,
        ) as child:
            output.close()
            deadline = time.monotonic() + _WALL_SECONDS
            payload = key + source
            missing_samples = 0
            try:
                while True:
                    try:
                        child.communicate(input=payload, timeout=0.02)
                        break
                    except subprocess.TimeoutExpired:
                        payload = None
                    if time.monotonic() >= deadline:
                        return None
                    rss = _rss(child.pid)
                    if rss is None:
                        # Darwin can briefly hide task info during exec or
                        # exit. Poll again while the wall deadline runs.
                        missing_samples += 1
                        if missing_samples < 5:
                            continue
                        raise RuntimeError("cannot monitor sandbox memory")
                    missing_samples = 0
                    if rss > _RSS_LIMIT:
                        return None
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
            if child.returncode in (-signal.SIGXCPU, -signal.SIGKILL):
                return None
            if child.returncode:
                return None
        record = result.read(12017)
    if not record.startswith(key) or len(record) > 12016:
        return None
    try:
        return json.loads(record[16:])
    except (ValueError, RecursionError):
        return None


def check(name, code, support, tests, expected, trace=False):
    """Return (failure count, line => [passed, failed]) or None on incomplete execution."""
    raw = json.dumps([name, code, support, tests, trace]).encode("utf8")
    payload = zlib.compress(raw).hex().encode("ascii")
    # Keep the transport bounded, even if sandboxed code never consumes stdin.
    if len(payload) + 16 > 16384:
        raise ValueError("Modules exceed the isolated check size limit")
    data = _run(payload)
    if not isinstance(data, list) or len(data) != 5:
        return None
    total, failures, errors, skipped, counts = data
    if not all(type(n) is int and n >= 0 for n in data[:4]):
        return None
    if total != expected or not total or skipped or not isinstance(counts, dict):
        return None
    for k, v in counts.items():
        if (not k.isascii() or not k.isdecimal() or len(k) > 7 or not isinstance(v, list)
                or len(v) != 2 or not all(type(n) is int and 0 <= n <= total for n in v)):
            return None
    return failures + errors, {int(k): v for k, v in counts.items()}
