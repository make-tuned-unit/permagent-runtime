#!/usr/bin/env python3
"""Run an offline developer-tools replay with Permagent on macOS."""

import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer


SANDBOX = "/usr/bin/sandbox-exec"
# The CLI requires a priced model ID even on a loopback OpenAI-compatible host.
# All replies and token counts are synthetic. No API key is supplied.
MODEL = "gpt-4o-mini"
TASK = "Fix page_count in pagination.py so a partial final page is counted. Run the tests."
BEFORE = "return items // size"
AFTER = "return (items + size - 1) // size"
SOURCE = f"def page_count(items, size):\n    {BEFORE}\n"
TEST = """from pagination import page_count

assert page_count(0, 10) == 0
assert page_count(10, 10) == 1
assert page_count(11, 10) == 2, "11 items need 2 pages"
"""
CHECKS = """import runpy
count = runpy.run_path('pagination.py')['page_count']
for items, size, expected in [(0, 3, 0), (1, 3, 1), (6, 3, 2), (7, 3, 3), (35, 7, 5), (36, 7, 6)]:
    if count(items, size) != expected:
        raise SystemExit(1)
"""
STEPS = [
    ("read", {"path": "pagination.py"}),
    ("edit", {"path": "pagination.py", "before": BEFORE, "after": AFTER}),
    ("verify", {"command": "python3 -B test_pagination.py"}),
]
OFFLINE_PROFILE = """
(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath (param "WORKSPACE")) (literal "/dev/null"))
(deny network*)
"""
PROFILE = OFFLINE_PROFILE + """
(allow network-outbound (remote ip "localhost:{port}"))
"""


def report(line):
    print(line, flush=True)


class Replay(BaseHTTPRequestHandler):
    """Offer one fixed tool call at a time, only after its predecessor succeeded."""

    def log_message(self, *args):
        pass

    def do_POST(self):
        self.connection.settimeout(4)
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if (self.path != "/v1/chat/completions" or self.headers.get("Authorization")
                    or not 0 < length <= 2_000_000):
                raise ValueError("Unexpected request to the local replay.")
            data = json.loads(self.rfile.read(length))
            chunk = self.next_chunk(data)
        except (ValueError, TypeError, KeyError, IndexError) as error:
            self.server.failure = str(error)
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())

    def next_chunk(self, request):
        index = self.server.step
        history = [m for m in request["messages"] if m["role"] == "tool"]
        if (request["model"] != MODEL or not request["stream"] or index > len(STEPS)
                or [m["tool_call_id"] for m in history] != ["demo_" + s[0] for s in STEPS[:index]]):
            raise ValueError("Unexpected CLI tool sequence.")
        if history:
            name = STEPS[index - 1][0]
            content = history[-1]["content"]
            expected = {"read": BEFORE, "edit": "Edited pagination.py", "verify": "PASS"}
            if not isinstance(content, str) or expected[name] not in content:
                raise ValueError(f"The CLI's {name} tool did not report the expected result.")
            detail = "Tests passed" if name == "verify" else "pagination.py"
            report(f"  [{index}/3]    {name:<7} {detail}")

        delta = {"role": "assistant"}
        if index < len(STEPS):
            name, args = STEPS[index]
            if name not in {tool["function"]["name"] for tool in request["tools"]}:
                raise ValueError(f"This CLI does not offer the {name} tool.")
            delta["tool_calls"] = [{
                "index": 0, "id": "demo_" + name, "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)},
            }]
            finish = "tool_calls"
        else:
            delta["content"] = "A partial last page now counts as a page."
            finish = "stop"
        self.server.step += 1
        return {
            "id": f"replay-{index}", "object": "chat.completion.chunk", "created": 1,
            "model": MODEL, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 10, "total_tokens": 510},
        }


def run(binary, root):
    repo = root / "project"
    repo.mkdir()
    # Whitelist the entire child environment. Never forward credentials,
    # proxy settings, startup hooks, the user's Git config or a live profile.
    env = {
        "HOME": str(root), "TMPDIR": str(root), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "PERMAGENT_PATH_ROOT": str(root / "profile"), "PERMAGENT_DISABLE_KEYRING": "1",
        "GOOSE_MODE": "auto", "OPENAI_TIMEOUT": "5", "NO_COLOR": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
    }

    def command(*argv, expected=0, timeout=15):
        with subprocess.Popen(
            argv, cwd=repo, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, errors="replace", start_new_session=True,
        ) as child:
            try:
                output, _ = child.communicate(timeout=timeout)
            except (subprocess.TimeoutExpired, KeyboardInterrupt):
                os.killpg(child.pid, signal.SIGKILL)
                raise
            if child.returncode and "sandbox_apply: Operation not permitted" in output:
                raise RuntimeError(
                    "macOS could not isolate the CLI. Run the demo directly from Terminal "
                    "outside another sandbox."
                )
            if child.returncode != expected:
                raise RuntimeError(f"{Path(argv[0]).name} exited {child.returncode}. {output[-450:]}")
            return output

    source = repo / "pagination.py"
    test = repo / "test_pagination.py"
    source.write_text(SOURCE)
    test.write_text(TEST)
    command("git", "init", "-q")
    command("git", "add", "--", source.name, test.name)
    baseline = command("python3", "-B", test.name, expected=1)
    if "AssertionError: 11 items need 2 pages" not in baseline:
        raise RuntimeError("Could not reproduce the fixture's expected failure.")
    report("  Before   11 items at 10 per page returned 1. Expected 2.\n")

    with HTTPServer(("127.0.0.1", 0), Replay) as server:
        server.step, server.failure = 0, None
        env["OPENAI_HOST"] = f"http://127.0.0.1:{server.server_port}"
        thread = threading.Thread(target=server.serve_forever, args=(0.1,), daemon=True)
        thread.start()
        try:
            command(
                SANDBOX, "-D", f"WORKSPACE={root}", "-p", PROFILE.format(port=server.server_port),
                str(binary), "run", "--no-session", "--no-profile", "--with-builtin", "developer",
                "--max-turns", "4", "--provider", "openai", "--model", MODEL, "-t", TASK,
                timeout=60,
            )
        except RuntimeError as error:
            if server.failure:
                raise RuntimeError(server.failure) from error
            raise
        finally:
            server.shutdown()
            thread.join()
        if server.failure or server.step != len(STEPS) + 1:
            raise RuntimeError(server.failure or "The CLI did not complete the scripted task.")

    if source.read_text() != SOURCE.replace(BEFORE, AFTER) or test.read_text() != TEST:
        raise RuntimeError("The expected edit or intact test file could not be verified.")
    diff = command("git", "diff", "--no-color", "--", source.name)
    if not diff.strip():
        raise RuntimeError("Git found no edit.")
    report("\n" + diff.rstrip())
    command("python3", "-I", "-S", "-B", "-c", CHECKS)
    report("\n  After    6 independent checks passed. The original tests are unchanged.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path(__file__).with_name("permagent"),
                        help="CLI executable (default: permagent beside this script)")
    binary = parser.parse_args().binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error("Cannot run the CLI. Use --binary /path/to/permagent.")
    if not os.access(SANDBOX, os.X_OK):
        parser.error("This demo requires macOS sandbox-exec for network isolation.")
    report("Permagent  /  Offline developer tools")
    report("This replay uses permagent run --with-builtin developer.")
    report("Scripted model replies drive real CLI tools. No API key or model evaluation.")
    report(f"\n  Task     {TASK}")
    try:
        with tempfile.TemporaryDirectory(prefix="permagent-demo-") as temp:
            run(binary, Path(temp).resolve())
    except subprocess.TimeoutExpired:
        parser.exit(1, "Demo timed out. Check that the CLI can run from Terminal.\n")
    except (OSError, RuntimeError) as error:
        parser.exit(1, f"Demo stopped. {error}\n")
    report("  Cleanup  Temporary repository and isolated profile removed.")


if __name__ == "__main__":
    main()
