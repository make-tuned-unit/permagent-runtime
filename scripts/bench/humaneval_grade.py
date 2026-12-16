"""Run one HumanEval completion under a deny-by-default macOS sandbox.

This scores ordinary generated programs. As in HumanEval, the solution and
checks share one Python namespace. A hostile candidate can tamper with tests
inside its own interpreter. The OS boundary protects the host, not test secrecy.
"""

import ctypes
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
        if event == "os.exec" or event.startswith("ctypes."):
            raise PermissionError()
    sys.addaudithook(guard)

    try:
        exec(compile(source, "<humaneval>", "exec"), {})
    except BaseException as exc:
        send(receipt, key + b"fail:" + type(exc).__name__.encode()[:64])
    else:
        send(receipt, key + b"ok")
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
                        return "timed out"
                    rss = _rss(child.pid)
                    if rss is None:
                        # Darwin can briefly hide task info during exec or
                        # exit. Poll again while the wall deadline runs.
                        missing_samples += 1
                        if missing_samples < 5:
                            continue
                        return "grader unavailable: cannot monitor memory"
                    missing_samples = 0
                    if rss > _RSS_LIMIT:
                        return "memory limit exceeded"
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
            if child.returncode in (-signal.SIGXCPU, -signal.SIGKILL):
                return "timed out"
            if child.returncode:
                return f"child exited {child.returncode}"
        record = result.read(96)
    if record == key + b"ok":
        return "passed"
    if record.startswith(key + b"fail:"):
        name = record[len(key + b"fail:"):].decode("ascii", "replace")
        return "failed: " + (name if name.isidentifier() else "exception")
    return "child exited without a grading result"


def grade(prompt: str, completion: str, test: str, entry_point: str) -> dict:
    """Apply the HumanEval check in a fresh process. Never retry unsandboxed."""
    if not entry_point.isidentifier():
        return {"passed": False, "result": "invalid entry point"}
    source = f"{prompt}{completion}\n{test}\ncheck({entry_point})"
    try:
        encoded = source.encode("utf-8")
        result = _run(encoded) if len(encoded) <= 1_048_576 else "program too large"
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        result = f"grader unavailable: {error}"
    return {"passed": result == "passed", "result": result}
