#!/usr/bin/env python3
"""Exercise Grow's Start, verification, measurement and results routes on synthetic history."""
import argparse
from contextlib import contextmanager
from datetime import date, datetime, timedelta, timezone
import json
from pathlib import Path
import re
import runpy
import sqlite3
import subprocess
import sys
import tempfile
from uuid import uuid4

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "split-chat"))
from harness_common import free_port, make_sandbox, request, sha_file, stop_group

wait_ready = runpy.run_path(str(HERE / "guard-unpaused-unavailable-worker-fixture.py"))["wait_ready"]
TITLE = "Try “Read the guide” on the landing page"
LAPSE = timedelta(days=35)


def shift_day(match):
    return (date.fromisoformat(match.group()) - LAPSE).isoformat()


def traffic(connection, project_id, start, days, daily):
    for offset in range(days):
        day = (start + timedelta(days=offset)).isoformat()
        connection.executemany(
            """INSERT INTO analytics_events(project_id, kind, path, visitor_hash, session_id, is_bot, created_at)
               VALUES (?, 'pageview', '/', ?, ?, 0, ?)""",
            ((project_id, f"visitor-{i}", f"{day}-{i}", f"{day}T12:00:00Z") for i in range(daily)),
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("launcher", "daemon", "receipt"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--ui-dir", type=Path, help="Built paired-browser UI directory for the Results acceptance")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="permagent-growth-window-", dir="/private/tmp") as scratch:
        root = Path(scratch)
        home, work = root / "home", root / "project"
        home.mkdir()
        work.mkdir()
        port = free_port()
        policy = make_sandbox(root, root, port, port)
        base = f"http://127.0.0.1:{port}"
        env = dict(HOME=str(home), TMPDIR=scratch, PERMAGENT_PATH_ROOT=str(home), PERMAGENT_DISABLE_KEYRING="1",
                   PATH="/usr/bin:/bin:/usr/sbin:/sbin", LANG="en_US.UTF-8")

        if args.ui_dir:
            env["PERMAGENT_UI_DIR"] = str(args.ui_dir.resolve())

        @contextmanager
        def daemon():
            with (root / "daemon.log").open("ab") as log:
                process = subprocess.Popen(["/usr/bin/sandbox-exec", "-f", policy, args.launcher, "agent",
                                            "--host", "127.0.0.1", "--port", str(port)], cwd=root, env=env,
                                           stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            try:
                token = wait_ready(base, process, home / "secrets/daemon_token.json")

                def api(route, method="GET", body=None):
                    status, result = request(base, route, token, method, body, timeout=45)
                    if status not in (200, 201):
                        raise RuntimeError(f"{method} {route} returned {status}, {result}")
                    return result

                yield api
            finally:
                stop_group(process)

        today = datetime.now(timezone.utc).date()
        db_path = home / "spectral/permagent.db"
        action = str(uuid4())
        with daemon() as api:
            project = api("/api/projects", "POST", {"name": "Guide rehearsal", "slug": "guide-rehearsal",
                          "rootPath": str(work), "tags": ["roadmap_paused"]})["id"]
            url = f"/api/projects/{project}/growth-actions/{action}"
            results_url = f"/api/growth-results?projectId={project}"
            with sqlite3.connect(db_path, timeout=15) as db:
                traffic(db, project, today - timedelta(days=105), 105, 100)
                db.execute("""INSERT INTO growth_actions(id,project_id,fingerprint,title,recommendation,category,status,artifact_kind,created_at)
                              VALUES(?,?,?,?,'Try a clearer label for the existing guide link.','copy','suggested','source_text_change',?)""",
                           (action, project, "fixture-guide", TITLE, f"{today}T00:00:00Z"))
                # Rehydrate an already admitted source-copy recommendation. Generation is a separate workflow.
                cached = {"prose": [{"fingerprint": "fixture-guide", "evidence": "Guide CTA in synthetic source.",
                                    "admissionReceipt": "growth-evidence-v1:source-copy-hypothesis",
                                    "steps": [], "impact": "", "confidence": ""}]}
                db.execute("UPDATE projects SET metadata_json=json_set(metadata_json,'$.growth_actions',json(?)) WHERE id=?",
                           (json.dumps(cached), project))
            api(url + "/status", "POST", {"status": "in_progress", "targetMetric": "pageviews", "targetDir": "up"})
            verified = api(url + "/verify", "POST", {"selfAttested": True})
            assert verified["verified"] and verified["baseline"]
            open_window = api("/api/growth-actions/measure", "POST")
            assert open_window["windowsJudged"] == 0 and not open_window["errors"]

        # Shift only this disposable history. The running product froze the baseline and registered its metric.
        with sqlite3.connect(db_path) as db:
            stored = db.execute("SELECT baseline_json, verified_at FROM growth_actions WHERE id=?", (action,)).fetchone()
            pattern = r'\d{4}-\d{2}-\d{2}'
            shifted_baseline, shifted_verification = (re.sub(pattern, shift_day, value) for value in stored)
            db.execute("UPDATE growth_actions SET baseline_json=?, verified_at=? WHERE id=?",
                       (shifted_baseline, shifted_verification, action))
            db.execute("UPDATE analytics_events SET created_at=strftime('%Y-%m-%dT%H:%M:%SZ',created_at,'-35 days') WHERE project_id=?", (project,))
            pivot = date.fromisoformat(json.loads(shifted_baseline)["pivot"])
            traffic(db, project, pivot, 28, 160)
        with daemon() as api:
            measured = api("/api/growth-actions/measure", "POST")
            assert measured["windowsJudged"] == 3 and measured["actionsCompleted"] == 1 and not measured["errors"], measured
            result = api(results_url)
            row = next(entry for entry in result["fleet"]["recent"] if entry["actionId"] == action)
            assert row["title"] == TITLE and row["verdict"] == "helped" and row["windowDays"] == 28, row
            by_project = result["project"]
            assert by_project["helped"] == 1 and by_project["projectId"] == project
            with sqlite3.connect(db_path) as db:
                rows = db.execute("SELECT window_days,verdict,rationale FROM growth_action_outcomes WHERE action_id=? ORDER BY window_days", (action,)).fetchall()
            assert [item[0] for item in rows] == [7, 14, 28] and all(item[1] == "helped" and item[2] for item in rows)
        browser_result = None
        with daemon() as api:
            again = api("/api/growth-actions/measure", "POST")
            assert again["windowsJudged"] == 0 and not again["errors"]
            assert api(results_url)["project"]["helped"] == 1
            if args.ui_dir:
                api("/config/upsert", "POST", {"key": "wizard_complete", "value": True, "is_secret": False})
                claim = api("/api/devices/pair", "POST", {"name": "Grow results rehearsal"})["claim_code"]
                proof = subprocess.run(["node", HERE / "growth-results-browser.mjs"], timeout=90, check=True,
                                       text=True, stdout=subprocess.PIPE, input=json.dumps(
                                           {"claim": claim, "project": project, "origin": base, "title": TITLE}))
                browser_result = json.loads(proof.stdout)
        receipt = {"candidateDaemonSha256": sha_file(args.daemon), "scope": "Seeded previously admitted copy recommendation and synthetic historical analytics, 35-day test time shift; loopback only.",
                   "entryPoints": ["start", "owner-attested verification", "measure now", "Grow results"],
                   "title": TITLE, "metric": "pageviews", "direction": "up", "dailyBefore": 100, "dailyAfter": 160,
                   "openWindowsJudged": 0, "result": row, "windows": [{"days": d, "verdict": v, "rationale": r} for d, v, r in rows],
                   "projectHelpedCountAfterRestart": 1, "duplicateWindowsOnRepeat": 0}
        if browser_result:
            receipt["pairedBrowser"] = browser_result
        args.receipt.write_text(json.dumps(receipt, indent=2) + "\n")


if __name__ == "__main__":
    main()
