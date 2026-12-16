#!/usr/bin/env python3
"""Run a harmless roadmap goal with the installed Claude CLI and a loopback protocol fixture."""
import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import runpy
import shlex
import shutil
import socket
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve().parent
daemon = runpy.run_path(str(HERE / "guard-unpaused-unavailable-worker-fixture.py"))
SENTENCE = "Start the local preview and confirm the welcome page loads."
FILE = "release-check.txt"
PIN_FILE = "requirements.txt"
PIN = "synthetic-release-fixture==1.1"
PIN_TEST = "test_dependency_pin.py"
PIN_TEST_CONTENT = """from pathlib import Path
import unittest


class DependencyPinTest(unittest.TestCase):
    def test_reviewed_version(self):
        self.assertEqual(Path("requirements.txt").read_text().strip(), "synthetic-release-fixture==1.1")
"""


def git(project, *args):
    return subprocess.check_output(["/usr/bin/git", "-C", str(project), *args], text=True).strip()


class MessagesFixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        if not 0 < size <= 2_000_000:
            return self.send_error(413)
        body = json.loads(self.rfile.read(size))
        path = urlsplit(self.path).path
        if path == "/v1/messages/count_tokens":
            data = b'{"input_tokens":120}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(data)
            return
        if path != "/v1/messages" or not body.get("stream"):
            return self.send_error(404)
        names = [tool.get("name") for tool in body.get("tools", [])]
        blocks = [block for msg in body.get("messages", []) if isinstance(msg.get("content"), list)
                  for block in msg["content"] if isinstance(block, dict)]
        results = [block for block in blocks if block.get("type") == "tool_result"]
        trees = [Path(line.removeprefix("worktree ")).resolve()
                 for line in git(self.server.project, "worktree", "list", "--porcelain").splitlines()
                 if line.startswith("worktree ")]
        worker_trees = [tree for tree in trees if tree.parent == self.server.scratch / ".permagent-goal-worktrees"
                        and tree.is_dir()]
        if "Write" not in names or len(worker_trees) != 1 or len(self.server.calls) >= 6:
            print(f"Fixture rejected request: write tool={'Write' in names}, observed tools={len(names)}, goal worktrees={[tree.name for tree in worker_trees]}, previous calls={len(self.server.calls)}", flush=True)
            return self.send_error(400, "unexpected fixture request or worktree")
        worktree = worker_trees[0]
        if self.server.flow == "guard":
            steps = [("Read", {"file_path": str(worktree / PIN_FILE)}),
                     ("Write", {"file_path": str(worktree / PIN_FILE), "content": PIN + "\n"}),
                     ("Write", {"file_path": str(worktree / PIN_TEST), "content": self.server.test_source})]
            summary = "Updated the synthetic dependency pin and added its regression test."
        else:
            steps = [("Write", {"file_path": str(worktree / FILE), "content": SENTENCE + "\n"})]
            summary = "Prepared the local release check."
        step = len(results)
        self.server.calls.append({"modelAlias": body.get("model"), "toolResults": step,
                                  "toolError": any(item.get("is_error", False) for item in results)})
        if step < len(steps):
            name, arguments = steps[step]
            start = {"type": "tool_use", "name": name, "id": f"toolu_local_{step}", "input": {}}
            delta = {"type": "input_json_delta", "partial_json": json.dumps(arguments)}
            stop = "tool_use"
        else:
            start = {"type": "text", "text": ""}
            delta = {"type": "text_delta", "text": summary}
            stop = "end_turn"
        message = {"id": "msg_roadmap_fixture", "type": "message", "role": "assistant",
                   "model": body["model"], "content": [], "stop_reason": None, "stop_sequence": None,
                   "usage": {"input_tokens": 100, "output_tokens": 0}}
        events = [("message_start", {"message": message}), ("content_block_start", {"index": 0, "content_block": start}),
                  ("content_block_delta", {"index": 0, "delta": delta}), ("content_block_stop", {"index": 0}),
                  ("message_delta", {"delta": {"stop_reason": stop, "stop_sequence": None}, "usage": {"output_tokens": 16}}),
                  ("message_stop", {})]
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for kind, fields in events:
            self.wfile.write(f"event: {kind}\ndata: {json.dumps(dict(type=kind, **fields))}\n\n".encode())
            self.wfile.flush()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--launcher", required=True, type=Path)
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--receipt", required=True, type=Path)
    parser.add_argument("--flow", choices=("board", "guard"), default="board")
    parser.add_argument("--confine-worker", action="store_true", help="Apply the loopback-only test sandbox to the worker CLI; the daemon applies its own independent sandbox to project tests.")
    parser.add_argument("--expect-native", choices=("pass", "refusal"), help="Require the daemon to save an attempt-bound native verification result.")
    parser.add_argument("--empty-check", action="store_true", help="Exercise refusal of a synthetic test module containing no test cases.")
    parser.add_argument("--keep-scratch", action="store_true")
    args = parser.parse_args()
    if args.empty_check and (args.flow != "guard" or args.expect_native != "refusal"):
        parser.error("--empty-check requires --flow guard --expect-native refusal")
    cli = Path(shutil.which("claude") or "claude").resolve(strict=True)
    root = Path(tempfile.mkdtemp(prefix="permagent-claude-roadmap-", dir="/private/tmp"))
    profile, project, binaries = root / "profile", root / "project", root / "bin"
    for directory in (profile, project, binaries):
        directory.mkdir()
    git(project, "init", "-q", "-b", "main")
    git(project, "config", "user.name", "Local QA")
    git(project, "config", "user.email", "qa@example.invalid")
    (project / "README.md").write_text("# Synthetic release checklist\n")
    if args.flow == "guard":
        (project / PIN_FILE).write_text("synthetic-release-fixture==1.0\n")
        git(project, "add", PIN_FILE)
    git(project, "add", "README.md")
    git(project, "commit", "-qm", "Seed local fixture")
    baseline = git(project, "rev-parse", "HEAD")
    server = ThreadingHTTPServer(("127.0.0.1", 0), MessagesFixture)
    server.scratch, server.project, server.calls, server.flow = root, project, [], args.flow
    server.test_source = "import unittest\n" if args.empty_check else PIN_TEST_CONTENT
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    safe_path = f"{binaries}:/usr/bin:/bin:/usr/sbin:/sbin"
    (profile / "config.yaml").write_text(f"strix_enabled: false\nGOOSE_SEARCH_PATHS: ['{binaries}']\n")
    # Keep Homebrew coding CLIs out of the ranking for this Claude-only fixture.
    policy = root / "loopback.sb"
    policy.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "{Path.home()}"))
(deny file-read* (subpath "/opt/homebrew/bin") (subpath "/usr/local/bin"))
(allow file-read* (literal "{cli}"))
(allow file-write* (subpath "{root}") (literal "/dev/null"))
(allow process-fork)
(allow process-exec*)
(allow sysctl-read)
(allow mach-lookup)
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))
(allow signal)
(allow process-info*)
(allow network-bind (local ip "localhost:{port}"))
(allow network-inbound (local ip "localhost:{port}"))
(allow network-outbound (remote ip "localhost:{port}") (remote ip "localhost:{server.server_port}"))
''')
    worker = binaries / "claude"
    if args.confine_worker:
        worker.write_text("#!/bin/sh\nunset HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY\nexec /usr/bin/sandbox-exec -f " + shlex.quote(str(policy))
                          + " " + shlex.quote(str(cli)) + ' "$@"\n')
        worker.chmod(0o700)
    else:
        worker.symlink_to(cli)
    env = dict(HOME=str(root), PERMAGENT_PATH_ROOT=str(profile), PERMAGENT_DISABLE_KEYRING="1", TMPDIR=str(root), PATH=safe_path,
               LANG="en_US.UTF-8", GIT_AUTHOR_NAME="Local QA", GIT_COMMITTER_NAME="Local QA",
               GIT_AUTHOR_EMAIL="qa@example.invalid", GIT_COMMITTER_EMAIL="qa@example.invalid",
               CLAUDE_CODE_TMPDIR=str(root), CLAUDE_CONFIG_DIR=str(root / "claude"),
               ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}", ANTHROPIC_API_KEY="sk-ant-fixture-only",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1",
               HTTP_PROXY="http://127.0.0.1:9", HTTPS_PROXY="http://127.0.0.1:9",
               ALL_PROXY="http://127.0.0.1:9", NO_PROXY="localhost,127.0.0.1,::1")
    if not args.confine_worker:
        for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"):
            env.pop(name)
    def start():
        with (root / "daemon.log").open("ab") as log:
            envelope = [] if args.confine_worker else ["/usr/bin/sandbox-exec", "-f", str(policy)]
            return subprocess.Popen([*envelope, str(args.launcher),
                                     "agent", "--host", "127.0.0.1", "--port", str(port)],
                                    cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    proc = start()
    try:
        token_path = profile / "secrets" / "daemon_token.json"
        token = daemon["wait_ready"](base, proc, token_path)
        def api(path, payload=None):
            body = None if payload is None else json.dumps(payload).encode()
            req = Request(base + path, data=body, headers={"Authorization": f"Bearer {token}",
                                                            "Content-Type": "application/json"})
            with urlopen(req, timeout=65) as response:
                return json.load(response)
        project_row = api("/api/projects", {"name": "Release check", "slug": "release-check", "rootPath": str(project)})
        path = f'/api/projects/{project_row["id"]}'
        if args.flow == "guard":
            report = {"version": "2.1.0", "runs": [{"tool": {"driver": {"name": "synthetic-pin-review"}},
                      "results": [{"ruleId": "OSV-2026-SYNTHETIC-PIN", "level": "error",
                                   "message": {"text": "Synthetic fixture advisory."},
                                   "locations": [{"physicalLocation": {"artifactLocation": {"uri": PIN_FILE}}}]}]}]}
            (project / "fixture-report.sarif").write_text(json.dumps(report))
            route = "/guard/passive-source"
            intake = api(path + route, {"path": "fixture-report.sarif"})
            if intake.get("goals_created") != 1:
                raise RuntimeError("expected one automatically queued defensive fixture goal")
            cards = api(path + "/cards?card_type=goal")
            if len(cards) != 1:
                raise RuntimeError("expected exactly one Guard card")
            card = cards[0]
            expected_file, expected_text, expected_calls = PIN_FILE, PIN, 4
        else:
            route = "/roadmap/goals"
            card = api(path + route, {"title": "Prepare the local release check",
                       "description": f"Create {FILE} containing exactly one sentence: {SENTENCE}",
                       "acceptanceCriteria": [f"Opening {FILE} shows the requested sentence."]})
            expected_file, expected_text, expected_calls = FILE, SENTENCE, 2
        card_path = path + "/cards/" + card["id"]
        deadline = time.monotonic() + 100
        while time.monotonic() < deadline:
            card = api(card_path)
            meta = card.get("metadataJson") or {}
            if meta.get("last_error") and not server.calls:
                raise RuntimeError(f"worker did not start: {meta['last_error']}")
            if len(server.calls) >= expected_calls and (meta.get("dispatch_evidence") or {}).get("head_commit"):
                if not args.expect_native or meta.get("native_completion_verification"):
                    break
            time.sleep(0.5)
        trees = [Path(s.removeprefix("worktree ")).resolve()
                 for s in git(project, "worktree", "list", "--porcelain").splitlines() if s.startswith("worktree ")]
        matches = [tree for tree in trees if tree != project and tree.is_relative_to(root)
                   and (tree / expected_file).is_file() and (tree / expected_file).read_text() == expected_text + "\n"]
        if len(matches) != 1 or len(server.calls) != expected_calls or server.calls[-1]["toolError"]:
            raise RuntimeError(f"missing expected worker result (state={meta.get('goal_state')}, calls={len(server.calls)}, matched={len(matches)})")
        if git(project, "rev-parse", "HEAD") != baseline or (args.flow == "board" and (project / FILE).exists()):
            raise RuntimeError("worker wrote to the base checkout")
        written = meta.get("dispatch_evidence") or {}
        if meta.get("budget_task_id") != card["id"] or meta.get("worker_key") != "claude_code":
            raise RuntimeError("worker selection or durable budget attribution did not match this goal")
        if written.get("head_commit") in {None, baseline}:
            raise RuntimeError("no committed worker change reached the goal's evidence panel")
        changed = git(project, "diff", "--name-only", baseline, written["head_commit"]).splitlines()
        intended = sorted([PIN_FILE, PIN_TEST] if args.flow == "guard" else [FILE])
        if sorted(changed) != intended:
            raise RuntimeError(f"worker commit included unexpected paths: {changed}")
        with args.daemon.open("rb") as executable:
            digest = hashlib.file_digest(executable, "sha256").hexdigest()
        evidence = {"candidateDaemonSha256": digest,
                    "worker": "claude_code", "binaryVersion": cli.name, "fixture": "scripted Messages API responses on loopback",
                    "initiatingRoute": "/api/projects/{id}" + route, "providerRequests": server.calls,
                    "cardState": meta.get("goal_state"), "workerFile": expected_file, "changedFiles": changed,
                    "workerFileText": expected_text, "budgetPinnedToCard": True,
                    "workerSummary": written.get("worker_summary"), "workerHead": written["head_commit"],
                    "baselineHead": baseline, "mainKeptBaseline": True,
                    "externalNetwork": "worker restricted to fixture loopback; daemon uses isolated settings and loopback HTTP proxy" if args.confine_worker else "denied except fixture loopback",
                    "publications": 0}
        native = meta.get("native_completion_verification")
        if args.expect_native:
            if not native or native.get("expected_head") != written["head_commit"] or not native.get("attempt_id"):
                raise RuntimeError(f"No native verification bound to the observed worker commit (state={meta.get('goal_state')}, last_error={meta.get('last_error')})")
            if args.expect_native == "pass":
                if (native.get("outcome") != "pass" or native.get("exercising_check_count", 0) < 1
                        or native.get("changed_check_count") != 0
                        or any(native.get(key) != written["head_commit"] for key in ("observed_head_before", "observed_head_after"))):
                    raise RuntimeError(f"The native verifier did not accept the exact checked commit: {native}")
            elif native.get("outcome") == "pass" or not native.get("reason"):
                raise RuntimeError("Expected a recorded, explained verification refusal")
        if native:
            evidence["nativeVerification"] = {key: native[key] for key in (
                "source", "outcome", "expected_head", "observed_head_before", "observed_head_after",
                "check_count", "genuine_check_count", "exercising_check_count", "changed_check_count", "reason",
                "checks", "selected_command", "verification_summary", "verification_verdict", "verification_exit_code") if key in native}
        if args.flow == "guard":
            check = (matches[0] / PIN_TEST).read_text()
            if check != server.test_source or (project / PIN_FILE).read_text().strip() != "synthetic-release-fixture==1.0":
                raise RuntimeError("missing isolated regression test or base pin changed")
            import sys
            flags = [sys.executable, "-B", "-c", check + "\nunittest.main()"]
            guard_checks = [subprocess.run(flags, cwd=directory, capture_output=True).returncode
                            for directory in (project, matches[0])]
            # Python 3.14+ exits 5 for an empty suite; older interpreters exit 0.
            expected_checks = ([0, 0], [5, 5]) if args.empty_check else ([1, 0],)
            if guard_checks not in expected_checks:
                raise RuntimeError(f"expected {expected_checks} for the controlled fixture, got {guard_checks}")
            evidence["fixtureRegression"] = ({"base": "zero tests", "workerBranch": "zero tests"}
                                             if args.empty_check else {"base": "failed", "workerBranch": "passed"})
            evidence["independentProductReview"] = "separate release gate"
        daemon["stop"](proc)
        proc = start()
        token = daemon["wait_ready"](base, proc, token_path)
        reopened = api(card_path)
        evidence["cardStateAfterRestart"] = (reopened.get("metadataJson") or {}).get("goal_state")
        if native and (reopened.get("metadataJson") or {}).get("native_completion_verification") != native:
            raise RuntimeError("goal lost the native verification receipt on restart")
        if (reopened.get("metadataJson") or {}).get("budget_task_id") != card["id"]:
            raise RuntimeError("goal lost its durable budget on restart")
        args.receipt.write_text(json.dumps(evidence, indent=2) + "\n")
        print(json.dumps(evidence, indent=2))
    finally:
        daemon["stop"](proc)
        server.shutdown()
        server.server_close()
        if args.keep_scratch:
            print("Disposable scratch", root)
        else:
            shutil.rmtree(root)


if __name__ == "__main__":
    main()
