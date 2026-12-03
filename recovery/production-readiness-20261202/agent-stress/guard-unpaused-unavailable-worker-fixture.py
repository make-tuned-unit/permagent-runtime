#!/usr/bin/env python3
"""Offline candidate check: passive Guard goal dispatch with no coding CLI available."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


SCRATCH_PARENT = Path("/private/tmp/permagent-20261202-run-data")
SAFE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin"


def request(base, path, token=None, method="GET", body=None):
    headers = {}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if body is not None:
        headers["Content-Type"] = "application/json"
    req = Request(base + path, data=body, headers=headers, method=method)
    try:
        with urlopen(req, timeout=8) as response:
            raw = response.read()
            if not raw:
                payload = None
            else:
                try:
                    payload = json.loads(raw)
                except json.JSONDecodeError:
                    payload = raw.decode("utf-8", errors="replace")
            return response.status, payload
    except HTTPError as error:
        raw = error.read()
        if not raw:
            payload = None
        else:
            try:
                payload = json.loads(raw)
            except json.JSONDecodeError:
                payload = raw.decode("utf-8", errors="replace")
        return error.code, payload


def must(value, message):
    if not value:
        raise RuntimeError(message)


def launch(launcher, policy, root, port, log, scratch):
    env = {
        "PERMAGENT_PATH_ROOT": str(root),
        "HOME": str(root),
        "TMPDIR": str(scratch),
        "PATH": SAFE_PATH,
        "LANG": "en_US.UTF-8",
    }
    with log.open("ab") as output:
        return subprocess.Popen(
            ["/usr/bin/sandbox-exec", "-f", str(policy), launcher,
             "agent", "--host", "127.0.0.1", "--port", str(port)],
            cwd="/tmp", env=env, stdout=output, stderr=subprocess.STDOUT,
            start_new_session=True,
        )


def stop(proc):
    if proc.poll() is None:
        os.killpg(proc.pid, signal.SIGTERM)
        try:
            proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait(timeout=5)


def wait_ready(base, proc, token_path):
    deadline = time.monotonic() + 45
    last = "daemon_token.json not present"
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"candidate daemon exited early ({proc.returncode})")
        if token_path.is_file():
            try:
                status, payload = request(base, "/status")
                last = f"GET /status returned {status}: {payload!r}"
                if status == 200:
                    return json.loads(token_path.read_text())["token"]
            except (URLError, ValueError) as error:
                last = f"GET /status failed: {type(error).__name__}"
        time.sleep(0.25)
    raise RuntimeError(f"candidate daemon did not become ready ({last}; token={token_path.is_file()})")


def seed_local_repo(root):
    root.mkdir(parents=True)
    (root / "Cargo.lock").write_text("# synthetic local dependency manifest\n")
    commands = [
        ["/usr/bin/git", "init", "-b", "main", str(root)],
        ["/usr/bin/git", "-C", str(root), "config", "user.name", "Synthetic Guard QA"],
        ["/usr/bin/git", "-C", str(root), "config", "user.email", "guard-qa@example.invalid"],
        ["/usr/bin/git", "-C", str(root), "add", "Cargo.lock"],
        ["/usr/bin/git", "-C", str(root), "commit", "-m", "seed synthetic manifest"],
    ]
    for command in commands:
        subprocess.run(command, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def card_snapshot(base, token, project_id):
    status, cards = request(base, f"/api/projects/{project_id}/cards?card_type=goal", token)
    must(status == 200, "could not read disposable project's goal cards")
    return cards


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher", required=True, help="candidate launcher with local dylib path")
    parser.add_argument("--policy", required=True, type=Path, help="loopback-only Seatbelt policy")
    parser.add_argument("--candidate-sha256", required=True)
    parser.add_argument("--receipt", required=True, type=Path)
    parser.add_argument(
        "--expect-missing-briefings",
        action="store_true",
        help="record the pre-fix fresh-schema failure instead of requiring morning delivery",
    )
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="guard-no-worker-", dir=SCRATCH_PARENT) as scratch_name:
        scratch = Path(scratch_name)
        profile = scratch / "profile"
        project_root = scratch / "synthetic-project"
        profile.mkdir()
        (profile / "config.yaml").write_text("strix_enabled: false\nsovereign_mode: true\n")
        seed_local_repo(project_root)

        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        policy_text = args.policy.read_text().replace("51065", str(port)).replace("51066", str(port))
        policy = scratch / "loopback.sb"
        policy.write_text(policy_text)
        base = f"http://127.0.0.1:{port}"
        log = scratch / "daemon.log"
        proc = launch(args.launcher, policy, profile, port, log, SCRATCH_PARENT)
        result = {
            "candidate_sha256": args.candidate_sha256,
            "fixture": "disposable unpaused project, local Git repo, static local SARIF, isolated profile",
            "scanner_enabled": False,
            "external_network_allowed": False,
            "worker_path": SAFE_PATH,
            "host_coding_cli_paths_inherited": False,
            "codex_resolved_in_worker_path": bool(shutil.which("codex", path=SAFE_PATH)),
            "claude_resolved_in_worker_path": bool(shutil.which("claude", path=SAFE_PATH)),
        }
        must(not result["codex_resolved_in_worker_path"] and not result["claude_resolved_in_worker_path"],
             "worker path unexpectedly resolves a host coding CLI")
        try:
            token_path = profile / "secrets" / "daemon_token.json"
            token = wait_ready(base, proc, token_path)
            status, project = request(
                base, "/api/projects", token, "POST",
                json.dumps({
                    "name": "Synthetic unpaused Guard worker-unavailable check",
                    "slug": "guard-unpaused-no-worker",
                    "rootPath": str(project_root),
                    "tags": [],
                }).encode(),
            )
            must(status == 201, "could not create the unpaused fixture project")
            project_id = project["id"]
            status, project_readback = request(base, f"/api/projects/{project_id}", token)
            must(status == 200 and "roadmap_paused" not in project_readback.get("tags", []),
                 "fixture project was not unpaused")

            report = {
                "version": "2.1.0",
                "runs": [{
                    "tool": {"driver": {"name": "synthetic-local-advisory"}},
                    "results": [{
                        "ruleId": "OSV-2026-UNPAUSED-FIXTURE",
                        "level": "error",
                        "message": {"text": "Synthetic report text is untrusted."},
                        "locations": [{"physicalLocation": {
                            "artifactLocation": {"uri": "Cargo.lock"}
                        }}],
                    }],
                }],
            }
            (project_root / "guard-report.sarif").write_text(json.dumps(report))
            source = f"/api/projects/{project_id}/guard/passive-source"
            status, configured = request(
                base, source, token, "POST", json.dumps({"path": "guard-report.sarif"}).encode()
            )
            must(status == 200 and configured.get("enabled"), "could not configure local passive report")
            must(configured.get("goals_created") == 1,
                 f"eligible report did not create exactly one goal: {configured}")
            cards = card_snapshot(base, token, project_id)
            must(len(cards) == 1, f"expected one synthetic fix goal, got {len(cards)}")
            card = cards[0]
            goal_id = card["id"]

            # Make the ready wait old enough that the next normal worker tick
            # files its regular actionable owner briefing; this changes only
            # the disposable fixture's synthetic stage timestamp.
            db_path = profile / "spectral" / "permagent.db"
            must(db_path.is_file(), "disposable daemon database was not created")
            old_stamp = "2000-01-01T00:00:00+00:00"
            with sqlite3.connect(db_path, timeout=5) as db:
                db.execute("PRAGMA busy_timeout=5000")
                row = db.execute("SELECT metadata_json FROM cards WHERE id=?", (goal_id,)).fetchone()
                must(row is not None, "synthetic fix goal was not persisted")
                before_meta = json.loads(row[0])
                must(before_meta.get("goal_state") == "ready", f"goal did not remain Ready: {before_meta.get('goal_state')}")
                db.execute(
                    "UPDATE cards SET metadata_json=json_set(metadata_json,'$.security_fix.stage_at',?) WHERE id=?",
                    (old_stamp, goal_id),
                )
                db.commit()

            with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5) as db:
                briefing_table = db.execute(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_briefings'"
                ).fetchone()[0] == 1

            deadline = time.monotonic() + 90
            henry = None
            matching = []
            notification_attempted = False
            while time.monotonic() < deadline:
                with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5) as db:
                    row = db.execute("SELECT metadata_json FROM cards WHERE id=?", (goal_id,)).fetchone()
                state_now = json.loads(row[0]).get("security_fix", {}) if row else {}
                notification_attempted = bool(state_now.get("notified"))
                if notification_attempted:
                    break
                time.sleep(1)

            status, henry = request(base, "/api/henry/status", token)
            must(status == 200, "could not read normal owner morning status")
            matching = [b for b in henry.get("briefings", [])
                        if "Security fix is waiting:" in b.get("summary", "")]
            if args.expect_missing_briefings:
                must(notification_attempted, "security-fix tick never reached its overdue waiting notification")
                must(not briefing_table, "pre-fix candidate unexpectedly has the fixed briefing table")
                must(not matching, "pre-fix candidate unexpectedly surfaced a waiting briefing")
                log_text = log.read_text(errors="replace")
                must(
                    "Failed to file briefing from strix" in log_text
                    and "no such table: agent_briefings" in log_text,
                    "pre-fix daemon did not log the failed owner-briefing write",
                )
            else:
                must(briefing_table, "fresh schema did not create agent_briefings")
                must(matching, "waiting briefing did not appear in the owner morning status")

            cards = card_snapshot(base, token, project_id)
            current = next((item for item in cards if item["id"] == goal_id), None)
            must(current is not None, "goal disappeared from the project board")
            metadata = current.get("metadata_json", current.get("metadataJson", {}))
            if isinstance(metadata, str):
                metadata = json.loads(metadata)
            attempts = None
            with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5) as db:
                columns = {row[1] for row in db.execute("PRAGMA table_info(goal_attempts)")}
                if "goal_id" in columns:
                    attempts = db.execute("SELECT COUNT(*) FROM goal_attempts WHERE goal_id=?", (goal_id,)).fetchone()[0]
            worktree_listing = subprocess.run(
                ["/usr/bin/git", "-C", str(project_root), "worktree", "list", "--porcelain"],
                check=True, capture_output=True, text=True,
            ).stdout.splitlines()
            result.update({
                "project_id": project_id,
                "goal_id": goal_id,
                "project_unpaused": True,
                "source_enabled": configured["enabled"],
                "source_goals_created": configured["goals_created"],
                "goal_state_after_dispatch_nudge": metadata.get("goal_state"),
                "attempt_count": metadata.get("attempt_count", 0),
                "worker_session_id_present": bool(metadata.get("worker_session_id")),
                "worker_run_id_present": bool(metadata.get("run_id") or metadata.get("worker_run_id")),
                "goal_attempt_rows": attempts,
                "git_worktree_entries": len([line for line in worktree_listing if line.startswith("worktree ")]),
                "synthetic_wait_timestamp_used": True,
                "notification_attempted": notification_attempted,
                "briefing_table_present": briefing_table,
                "owner_status_route": "/api/henry/status",
                "waiting_briefing_visible": bool(matching),
                "waiting_briefing_summary": matching[0]["summary"] if matching else None,
                "briefing_ids": [entry["id"] for entry in matching],
                "morning_queue_failure": (
                    "fresh database lacked agent_briefings; owner-status read was empty"
                    if notification_attempted and not briefing_table and not matching
                    else None
                ),
                "briefing_write_failure_logged": (
                    "no such table: agent_briefings"
                    if not briefing_table and "no such table: agent_briefings" in log.read_text(errors="replace")
                    else None
                ),
                "scanner_started": False,
                "external_targets_contacted": False,
                "real_worker_started": False,
            })
            must(
                result["goal_state_after_dispatch_nudge"] == "ready",
                f"expected a Ready goal after unavailable dispatch; state={result['goal_state_after_dispatch_nudge']!r}, metadata_keys={list(metadata)}",
            )
            must(result["attempt_count"] in (0, None), f"unavailable worker unexpectedly consumed an attempt: {result['attempt_count']}")
            must(result["worker_session_id_present"] is False, "unavailable worker unexpectedly created a session")
            must(result["worker_run_id_present"] is False, "unavailable worker unexpectedly created a run id")
            must(result["goal_attempt_rows"] == 0, f"unavailable worker unexpectedly wrote an attempt row: {attempts}")
            must(result["git_worktree_entries"] == 1, "unavailable worker unexpectedly created a branch worktree")
            row = None
            if matching and briefing_table:
                with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5) as db:
                    row = db.execute(
                        "SELECT detail FROM agent_briefings WHERE id=?", (matching[0]["id"],)
                    ).fetchone()
                    original = db.execute(
                        "SELECT task_id FROM goal_execution_bindings WHERE goal_id=? AND task_id=goal_id "
                        "AND authority='native' AND json_extract(contract_json,'$.source')='owner_selected_passive_advisory'",
                        (goal_id,),
                    ).fetchone()
                detail = row[0] if row else ""
                result["waiting_briefing_detail"] = detail
                if original:
                    summary = matching[0]["summary"]
                    must(goal_id in summary and "project Chat" in summary and "Permagent worker" in summary,
                         "the stock owner briefing must state how to dispatch this native advisory")
                else:
                    must("codex" in detail.lower() and "claude code" in detail.lower()
                         and "worker path" in detail.lower() and "guard will retry automatically" in detail.lower(),
                         "legacy worker briefing did not explain its recovery action")
        except Exception:
            if log.exists():
                print("disposable daemon log tail:\n" + "\n".join(log.read_text(errors="replace").splitlines()[-80:]))
            raise
        finally:
            stop(proc)

    args.receipt.parent.mkdir(parents=True, exist_ok=True)
    args.receipt.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
