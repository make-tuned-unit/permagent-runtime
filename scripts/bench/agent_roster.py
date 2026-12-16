#!/usr/bin/env python3
"""Exercise a macOS daemon's roster and coding handoffs in disposable local projects.

No credentials, model calls, subscriptions or external network required. The CLI
stand-ins read a unique marker from the goal and commit it with real Git.
This measures routing and the worktree boundary. Model quality is separate.
"""
import argparse
import concurrent.futures
import hashlib
import json
import math
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from urllib.request import Request, urlopen

WORKERS = set("""scheduler librarian git_steward initiative watcher onboarding_coach
growth_measurement playbook concierge strix financier forecaster council""".split())
CLI = {
    "claude_code": ("claude", ["-p", "--permission-mode", "auto", "--permission-prompts", "none",
                               "--output-format", "stream-json", "--verbose"]),
    "codex": ("codex", ["exec", "--approve-for-me"]),
    "cursor": ("cursor-agent", ["-p", "--auto-review", "--sandbox", "enabled", "--output-format", "text"]),
    "antigravity": ("agy", ["-p", "--mode", "accept-edits", "--sandbox", "--output-format", "text"]),
}
DISPATCH = set(CLI) | {"librarian", "steward", "strix", "financier", "permagent", "reviewer"}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


@contextmanager
def daemon(exe, root):
    home, profile, bins = root / "home", root / "profile", root / "bin"
    for directory in (home, profile, bins):
        directory.mkdir(exist_ok=True)
    config = profile / "config.yaml"
    if not config.exists():
        config.write_text(f"strix_enabled: false\nGOOSE_SEARCH_PATHS: ['{bins}']\n")
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    # SearchPaths can find real installed CLIs outside PATH. Only the fixture
    # executable of each kind may be visible, including to the availability probe.
    policy = root / "profile.sb"
    policy.write_text(f"""(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath "{root}") (literal "/dev/null") (literal "/dev/tty"))
(deny file-read* (subpath {json.dumps(str(Path.home()))}) (subpath "/opt/homebrew") (subpath "/usr/local/bin"))
(allow file-read* (literal {json.dumps(str(exe))}))
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))
(deny network*)
(allow network-bind (local ip "localhost:{port}"))
(allow network-inbound (local ip "localhost:{port}"))
(allow network-outbound (remote ip "localhost:{port}"))
""")
    env = dict(HOME=str(home), TMPDIR=str(root), PERMAGENT_PATH_ROOT=str(profile),
               PERMAGENT_DISABLE_KEYRING="1", GOOSE_TELEMETRY_ENABLED="false",
               LANG="en_US.UTF-8", PATH=f"{bins}:/usr/bin:/bin:/usr/sbin:/sbin",
               GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null")
    base = f"http://127.0.0.1:{port}"
    token = ""

    def api(route, body=None):
        data = None if body is None else json.dumps(body).encode()
        req = Request(base + route, data=data, headers={"Authorization": "Bearer " + token,
                                                         "Content-Type": "application/json"})
        with urlopen(req, timeout=15) as response:
            return json.load(response)

    with (root / "daemon.log").open("ab") as log:
        proc = subprocess.Popen(["/usr/bin/sandbox-exec", "-f", policy, exe, "agent",
                                 "--host", "127.0.0.1", "--port", str(port)],
                                env=env, cwd=root, start_new_session=True, stdout=log, stderr=log)
        try:
            for _ in range(300):
                require(proc.poll() is None, f"Daemon exited with {proc.returncode}")
                try:
                    token = json.loads((profile / "secrets/daemon_token.json").read_text())["token"]
                    with urlopen(base + "/status", timeout=2):
                        break
                except (OSError, ValueError):
                    time.sleep(0.1)
            else:
                raise TimeoutError("Daemon startup")
            yield api
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGTERM)
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait()


def roster(api, rounds):
    rows = []
    roster_data = api("/api/agents/roster")
    for kind, key, population, expected in [
        ("worker", "id", "workers", WORKERS),
        ("dispatch_persona", "key", "dispatch_roster", DISPATCH),
    ]:
        listing = roster_data[population]
        ids = [r[key] for r in listing]
        require(len(ids) == len(expected) and set(ids) == expected,
                f"{kind} roster drift: {ids}")
        rows.extend((kind, key, ident) for ident in ids)

    def check(row):
        kind, key, ident = row
        route = "/api/agents/" + ident
        start = time.monotonic()
        detail = api(route + "?kind=" + kind)
        middle = time.monotonic()
        require(detail["kind"] == kind and detail[key] == ident, f"Misrouted {row}")
        work = api(route + "/work?limit=1")
        end = time.monotonic()
        for section in ("activity", "goals", "scheduled_jobs", "spend"):
            require(work[section]["status"] == "ok" and len(work[section]["items"]) <= 1,
                    f"{ident} invalid work section {section}")
        return [kind, ident, round(1000 * (middle - start), 2), round(1000 * (end - middle), 2)]

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        return list(pool.map(check, rows * rounds))


def git(repo, *args):
    return subprocess.check_output(["/usr/bin/git", "-C", repo, *args], text=True,
                                   env=dict(HOME=str(repo.parent), GIT_CONFIG_NOSYSTEM="1",
                                            GIT_CONFIG_GLOBAL="/dev/null", PATH="/usr/bin:/bin")).strip()


def handoff(exe, root, key):
    binary, flags = CLI[key]
    repo = root / "fixture"
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.name", "Agent QA")
    git(repo, "config", "user.email", "fixture@example.invalid")
    git(repo, "commit", "--allow-empty", "-qm", "Baseline")
    original = git(repo, "rev-parse", "HEAD")
    marker = "release-marker-" + secrets.token_hex(8)
    worker = root / "bin" / binary
    worker.parent.mkdir()
    worker.write_text(f"""#!/bin/sh
set -eu
test -f .git
printf '%s\\0' "$@" > '{root}/args'
printf '%s\\n' "$@" | grep -Eo 'release-marker-[0-9a-f]{{16}}' | sort -u > marker.txt
test -s marker.txt
git add marker.txt
git commit -qm 'Record fixture marker'
echo 'Recorded the requested marker.'
""")
    worker.chmod(0o700)
    with daemon(exe, root) as api:
        project = api("/api/projects", {"name": "Handoff", "slug": "handoff", "rootPath": str(repo)})
        path = "/api/projects/" + project["id"]
        start = time.monotonic()
        card = api(path + "/roadmap/goals", {"title": "Save release marker",
                   "description": f"Write {marker} to marker.txt and commit it.",
                   "acceptanceCriteria": ["marker.txt contains exactly the supplied marker."]})
        route = path + "/cards/" + card["id"]
        while time.monotonic() - start < 60:
            meta = api(route).get("metadataJson") or {}
            require(not meta.get("last_error"), f"{key}: {meta.get('last_error')}")
            head = (meta.get("dispatch_evidence") or {}).get("head_commit")
            if head and head != original:
                break
            time.sleep(0.2)
        else:
            raise TimeoutError(f"{key} missing commit for {meta.get('worker_key')}")
        elapsed = round(time.monotonic() - start, 2)
        require(meta["worker_key"] == key and meta["budget_task_id"] == card["id"], f"{key} attribution")
        args = (root / "args").read_text().split("\0")
        require(sum(marker in arg for arg in args) == 1, f"{key} prompt lost or split")
        require(not set(args).intersection({"--force", "--dangerously-skip-permissions",
                                            "--dangerously-bypass-approvals-and-sandbox"}),
                f"{key} disabled permissions")
        require(all(flag in args for flag in flags), f"{key} missing flags {[f for f in flags if f not in args]}")
        require(git(repo, "diff", "--name-only", original, head) == "marker.txt", f"{key} changed other paths")
        require(git(repo, "show", head + ":marker.txt") == marker, f"{key} wrong content")
        require(git(repo, "rev-parse", "HEAD") == original and not git(repo, "status", "--porcelain"),
                f"{key} modified baseline")
    with daemon(exe, root) as api:
        reopened = api(route)["metadataJson"]
        require(reopened.get("budget_task_id") == card["id"], f"{key} lost budget attribution on restart")
        require(reopened.get("dispatch_evidence", {}).get("head_commit") == head,
                f"{key} lost commit on restart")
    return elapsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("daemon", type=Path)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--only", choices=["roster", *CLI])
    args = parser.parse_args()
    exe = args.daemon.resolve(strict=True)
    require(args.rounds >= 1, "At least one round is required")
    args.receipt.parent.mkdir(parents=True, exist_ok=True)
    with exe.open("rb") as f:
        results = {"daemon_sha256": hashlib.file_digest(f, "sha256").hexdigest(), "errors": {}}
    for task in ([args.only] if args.only else ["roster", *CLI]):
        try:
            with tempfile.TemporaryDirectory(prefix="agent-qa-", dir="/private/tmp") as tmp:
                root = Path(tmp)
                if task == "roster":
                    samples = []
                    for _ in range(2):
                        with daemon(exe, root) as api:
                            samples.extend(roster(api, args.rounds))
                    values = sorted(t for _, _, *pair in samples for t in pair)
                    results[task] = {"clients": 8, "cycles": 2, "reads": len(values),
                                     "p95_ms": values[math.ceil(len(values) * 0.95) - 1],
                                     "max_ms": max(values)}
                    results["samples_kind_id_detail_ms_work_ms"] = samples
                else:
                    results[task] = {"scripted_handoff_to_commit_s": handoff(exe, root, task)}
                print(task, results[task], flush=True)
        except Exception as exc:
            results["errors"][task] = str(exc)
            print(task, "FAILED", exc, flush=True)
        args.receipt.write_text(json.dumps(results, indent=2) + "\n")
    return int(bool(results["errors"]))


if __name__ == "__main__":
    raise SystemExit(main())
