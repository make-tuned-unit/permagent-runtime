#!/usr/bin/env python3
"""Disposable native iOS pairing + active Goals UI acceptance.

Requires explicit --confirmed (only after the simulator owner authorizes use).
Runs an isolated loopback daemon under the caller-supplied Seatbelt policy and
uses idb accessibility APIs; claim and bearer tokens are never written to logs
or the receipt.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone

DEFAULT_RECEIPT = Path(__file__).with_name("iphone-17e-pairing-goals.receipt.json")
DEFAULT_FIRST = Path(__file__).with_name("iphone-17e-first-run.png")
DEFAULT_PAIRED = Path(__file__).with_name("iphone-17e-paired-goal.png")
UDID_FILE = Path("/private/tmp/permagent-dec02-live-simulator-id")
IDB_PATH_FILE = Path("/private/tmp/permagent-ios-control-path")
BUNDLE_ID = "ai.permagent.ios"
SPLASH_LABELS = {"Built to grow with you.", "Forever."}
GOAL_TITLE = "Synthetic native Goals acceptance"


def run_idb(idb: Path, udid: str, *args: str, capture=True):
    cmd = [str(idb), *args, "--udid", udid]
    return subprocess.run(cmd, check=True, text=True, capture_output=capture)


def describe(idb: Path, udid: str):
    raw = run_idb(idb, udid, "ui", "describe-all", "--json").stdout
    try:
        return json.loads(raw)
    except json.JSONDecodeError:
        # Some idb versions prefix the JSON with a short status line.
        start = raw.find("{")
        if start < 0:
            raise RuntimeError("idb accessibility output was not JSON")
        return json.loads(raw[start:])


def nodes(tree):
    if isinstance(tree, dict):
        yield tree
        for value in tree.values():
            yield from nodes(value)
    elif isinstance(tree, list):
        for value in tree:
            yield from nodes(value)


def labels(tree):
    found = []
    for node in nodes(tree):
        for key in ("accessibilityLabel", "AXLabel", "label", "name", "title", "value", "AXValue", "identifier"):
            value = node.get(key)
            if isinstance(value, str) and value.strip():
                found.append(value.strip())
    return found


def rect(node):
    candidates = [node.get("frame"), node.get("frameInScreen"), node.get("rect"),
                  node.get("bounds"), node.get("AXFrame")]
    for value in candidates:
        if isinstance(value, dict):
            x = value.get("x", value.get("originX"))
            y = value.get("y", value.get("originY"))
            w = value.get("width", value.get("w"))
            h = value.get("height", value.get("h"))
            if all(isinstance(v, (int, float)) for v in (x, y, w, h)) and w > 0 and h > 0:
                return (x + w / 2, y + h / 2)
        if isinstance(value, str):
            nums = [float(x) for x in re.findall(r"-?\d+(?:\.\d+)?", value)]
            if len(nums) == 4 and nums[2] > 0 and nums[3] > 0:
                return (nums[0] + nums[2] / 2, nums[1] + nums[3] / 2)
    return None


def find_control(tree, target):
    target_fold = target.casefold()
    for node in nodes(tree):
        searchable = " ".join(str(node.get(k, "")) for k in
                              ("accessibilityLabel", "AXLabel", "label", "name", "title", "value", "AXValue", "identifier"))
        if target_fold in searchable.casefold():
            center = rect(node)
            if center:
                return center
    return None


def pairing_field_value(tree):
    for node in nodes(tree):
        if node.get("AXLabel") == "Pairing link" or node.get("accessibilityLabel") == "Pairing link":
            value = node.get("AXValue", node.get("value"))
            return value if isinstance(value, str) else None
    return None


def pairing_error_category(visible):
    joined = " ".join(visible).casefold()
    if "valid pairing url" in joined:
        return "malformed_url"
    if "couldn’t reach the hub" in joined or "couldn't reach the hub" in joined:
        return "hub_unreachable"
    if "rejected this pairing code" in joined:
        return "claim_rejected"
    if "couldn’t save the new pairing" in joined or "couldn't save the new pairing" in joined:
        return "keychain_save_failed"
    return None


def tap_control(idb, udid, target, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        tree = describe(idb, udid)
        center = find_control(tree, target)
        if center:
            run_idb(idb, udid, "ui", "tap", str(round(center[0])), str(round(center[1])), capture=True)
            return
        time.sleep(1)
    raise RuntimeError(f"UI control not found: {target}")


def wait_label(idb, udid, predicate, timeout=45):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        current = labels(describe(idb, udid))
        if predicate(current):
            return current
        time.sleep(1)
    raise RuntimeError("timed out waiting for expected native UI state")


def request(base, path, token=None, method="GET", body=None, timeout=8):
    headers = {"Accept": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            raw = response.read()
            if not raw:
                payload = None
            else:
                try:
                    payload = json.loads(raw)
                except json.JSONDecodeError:
                    payload = raw.decode("utf-8", errors="replace")
            return response.status, payload
    except urllib.error.HTTPError as error:
        raw = error.read()
        try:
            payload = json.loads(raw)
        except Exception:
            payload = None
        return error.code, payload


def wait_daemon(base, process, token_file):
    deadline = time.monotonic() + 50
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"isolated daemon exited ({process.returncode}); see private run log")
        if token_file.is_file():
            try:
                status, _ = request(base, "/status")
                if status == 200:
                    return json.loads(token_file.read_text())["token"]
            except (OSError, KeyError, urllib.error.URLError):
                pass
        time.sleep(0.25)
    raise RuntimeError("isolated daemon did not become ready")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--confirmed", action="store_true", help="required after explicit simulator authorization")
    parser.add_argument("--launcher", type=Path, required=True, help="candidate daemon wrapper")
    parser.add_argument("--policy", type=Path, required=True, help="Seatbelt policy allowing selected loopback port and scratch writes")
    parser.add_argument("--receipt", type=Path, default=DEFAULT_RECEIPT)
    parser.add_argument("--first-run", type=Path, default=DEFAULT_FIRST)
    parser.add_argument("--paired-screen", type=Path, default=DEFAULT_PAIRED)
    parser.add_argument("--device-name", default="Disposable iPhone 17e")
    parser.add_argument("--pairing-method", choices=("ui", "debug-bootstrap"), default="ui",
                        help="debug-bootstrap proves the DEBUG launch hook, not pasted Pairing UI input")
    args = parser.parse_args()
    if not args.confirmed:
        parser.error("refusing all simulator operations without --confirmed after owner authorization")
    if not args.launcher.is_file() or not args.policy.is_file():
        parser.error("candidate launcher and Seatbelt policy must exist")
    udid = UDID_FILE.read_text().strip()
    if not udid:
        parser.error("disposable simulator ID file is empty")
    idb_root = Path(IDB_PATH_FILE.read_text().strip())
    idb = idb_root / "venv" / "bin" / "idb"
    if not idb.is_file():
        parser.error("idb executable was not found at the configured path")
    for path in (args.receipt, args.first_run, args.paired_screen):
        path.parent.mkdir(parents=True, exist_ok=True)

    # The shared QA Seatbelt policy grants writes only beneath this scratch
    # root. Keep the disposable profile/project under that allowed subtree.
    scratch_base = Path("/private/tmp/permagent-20261202-run-data")
    scratch_base.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="iphone-goals-", dir=scratch_base) as temp_name:
        temp = Path(temp_name)
        profile = temp / "profile"
        project_root = temp / "synthetic-project"
        profile.mkdir()
        project_root.mkdir()
        (profile / "config.yaml").write_text("strix_enabled: false\n")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        policy_text = args.policy.read_text()
        # Existing fixture policies use a single explicit daemon-port literal.
        policy_text, substitutions = re.subn(r"\b51065\b", str(port), policy_text)
        if substitutions == 0:
            raise RuntimeError("policy did not contain the expected replaceable port 51065")
        run_policy = temp / "loopback-only.sb"
        run_policy.write_text(policy_text)
        base = f"http://127.0.0.1:{port}"
        log_path = temp / "daemon.log"
        env = os.environ.copy()
        env.update({"PERMAGENT_PATH_ROOT": str(profile), "HOME": str(profile), "TMPDIR": str(scratch_base),
                    "GOOSE_TELEMETRY_ENABLED": "false"})
        env.pop("PERMAGENT_UI_DIR", None)
        with log_path.open("ab") as log:
            process = subprocess.Popen(
                ["/usr/bin/sandbox-exec", "-f", str(run_policy), str(args.launcher),
                 "agent", "--host", "127.0.0.1", "--port", str(port)],
                cwd=str(temp), env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            receipt = {"status": "running", "device": "disposable iPhone 17e simulator",
                       "daemon_isolated": True, "network_scope": f"loopback:{port}",
                       "project": None, "goal_visible": False, "pairing_ui": False,
                       "goal_state_visible": False, "paired_screen": False, "secrets_recorded": False}
            failed = False
            stage = "daemon startup"
            last_http_status = None
            try:
                master_token = wait_daemon(base, process, profile / "secrets" / "daemon_token.json")
                stage = "project create"
                status, project = request(base, "/api/projects", master_token, "POST", {
                    "name": "Synthetic iPhone acceptance fixture",
                    "slug": f"ios-goals-{temp.name[-10:]}",
                    "description": "Disposable localhost-only native Goals acceptance fixture.",
                    "rootPath": str(project_root),
                    "tags": ["roadmap_paused"],
                })
                last_http_status = status
                if status not in (200, 201):
                    raise RuntimeError(f"fixture project creation failed with HTTP {status}")
                project_id = project["id"]
                stage = "project columns read"
                col_status, columns = request(base, f"/api/projects/{project_id}/columns", master_token)
                last_http_status = col_status
                if col_status != 200:
                    raise RuntimeError(f"project columns read failed with HTTP {col_status}")
                if isinstance(columns, dict):
                    columns = columns.get("columns", columns.get("items", []))
                ready = next((col for col in columns if str(col.get("name", "")).casefold() == "ready"), None)
                seed_id = None
                if ready is None:
                    # New projects begin with manual Backlog/Doing/Done columns;
                    # the first goal card creates canonical lifecycle columns.
                    stage = "lifecycle column seed"
                    seed_status, seed_card = request(base, f"/api/projects/{project_id}/cards", master_token,
                        "POST", {"title": "Disposable lifecycle seed", "cardType": "goal"})
                    last_http_status = seed_status
                    if seed_status not in (200, 201):
                        raise RuntimeError(f"could not seed goal lifecycle columns (HTTP {seed_status})")
                    seed_id = seed_card["id"]
                    stage = "lifecycle columns readback"
                    col_status, columns = request(base, f"/api/projects/{project_id}/columns", master_token)
                    last_http_status = col_status
                    if col_status != 200:
                        raise RuntimeError(f"seeded project columns read failed with HTTP {col_status}")
                    if isinstance(columns, dict):
                        columns = columns.get("columns", columns.get("items", []))
                    ready = next((col for col in columns if str(col.get("name", "")).casefold() == "ready"), None)
                    if ready is None:
                        raise RuntimeError("seeded project still has no Ready column")
                stage = "goal card create"
                card_status, card = request(base, f"/api/projects/{project_id}/cards", master_token, "POST", {
                    "title": GOAL_TITLE, "cardType": "goal", "columnId": ready["id"]})
                last_http_status = card_status
                if card_status not in (200, 201):
                    raise RuntimeError(f"synthetic goal create failed with HTTP {card_status}")
                if seed_id:
                    stage = "archive lifecycle seed"
                    archive_status, _ = request(base, f"/api/projects/{project_id}/cards/{seed_id}", master_token,
                        "PATCH", {"archivedAt": datetime.now(timezone.utc).isoformat()})
                    last_http_status = archive_status
                    if archive_status != 200:
                        raise RuntimeError(f"lifecycle seed cleanup failed with HTTP {archive_status}")
                stage = "active goals readback"
                goals_status, goals = request(base, "/api/goals/active", master_token)
                last_http_status = goals_status
                if goals_status != 200:
                    raise RuntimeError(f"active goals read failed with HTTP {goals_status}")
                if isinstance(goals, dict):
                    goals = goals.get("goals", [])
                if not any(g.get("title") == GOAL_TITLE for g in goals):
                    raise RuntimeError("synthetic goal was not returned by /api/goals/active")
                receipt["project"] = {"id": project_id, "name": project.get("name"), "goal_seeded": True}

                # The simulator is expected to be booted by its owner. idb launch
                # does not boot a device, and a missing booted target is fatal.
                stage = "native app launch and first-run capture"
                # Reset only this disposable unpaired app process so an expired
                # prior fixture URL cannot remain in its in-memory text field.
                subprocess.run(["xcrun", "simctl", "terminate", udid, BUNDLE_ID],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
                run_idb(idb, udid, "launch", "-f", BUNDLE_ID, capture=True)
                # Wait for splash copy to actually appear before waiting for its
                # exit; the underlying Pairing form is already in the tree.
                wait_label(idb, udid,
                           lambda visible: any(label in SPLASH_LABELS for label in visible), timeout=20)
                wait_label(idb, udid, lambda visible: "Pairing link" in visible
                           and "Pair with your Mac" in visible
                           and not any(label in SPLASH_LABELS for label in visible), timeout=60)
                # Capture after the native transition settles.
                time.sleep(1)
                run_idb(idb, udid, "screenshot", str(args.first_run), capture=True)
                first_labels = labels(describe(idb, udid))
                receipt["first_run_labels"] = sorted(set(first_labels))[:80]
                receipt["first_run_screenshot"] = str(args.first_run)

                stage = "pairing UI"
                claim_status, claim_data = request(base, "/api/devices/pair", master_token, "POST",
                                                   {"name": args.device_name})
                if claim_status != 200:
                    raise RuntimeError(f"could not create one-time device claim (HTTP {claim_status})")
                claim = claim_data["claim_code"]
                claim_url = f"{base}/#claim={claim}"
                receipt["pairing_method"] = args.pairing_method
                if args.pairing_method == "debug-bootstrap":
                    # This uses the app's documented DEBUG-only launch hook and
                    # calls the production HubSession.pair flow. It is a
                    # downstream pairing/readback proof, not UI-input evidence.
                    stage = "DEBUG bootstrap pairing"
                    launch_env = os.environ.copy()
                    launch_env["SIMCTL_CHILD_PERMAGENT_PAIR_URL"] = claim_url
                    subprocess.run(["xcrun", "simctl", "launch", "--terminate-running-process",
                                    udid, BUNDLE_ID], env=launch_env, check=True,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    receipt["pairing_ui_input_proved"] = False
                else:
                    # The claim exists only in memory and is sent directly to idb.
                    stage = "pairing controls discovery"
                    if find_control(describe(idb, udid), "Pairing link") is None:
                        # Initial native flow should be pairing. If the app exposes
                        # a pairing route through More, surface the visible labels.
                        if find_control(describe(idb, udid), "More"):
                            tap_control(idb, udid, "More")
                        if find_control(describe(idb, udid), "Pair"):
                            tap_control(idb, udid, "Pair")
                    stage = "pairing link field tap"
                    tap_control(idb, udid, "Pairing link")
                    stage = "one-time claim text entry"
                    run_idb(idb, udid, "ui", "text", claim_url, capture=True)
                    entered = pairing_field_value(describe(idb, udid))
                    # Validate locally without persisting or printing any claim text.
                    receipt["claim_input_shape_valid"] = bool(
                        entered and entered.startswith(f"{base}/#claim=") and entered.endswith(claim))
                    if not receipt["claim_input_shape_valid"]:
                        raise RuntimeError("native text input did not preserve the one-time claim link")
                    # The normal product submit path is the TextField's Go action;
                    # it remains reachable even when the keyboard covers the CTA.
                    stage = "Connect to Mac Go action"
                    run_idb(idb, udid, "ui", "key", "40", capture=True)
                    receipt["pairing_ui_input_proved"] = True
                # The optional voice setup can appear after pairing; dismiss it
                # only through its explicit skip/close accessibility control.
                deadline = time.monotonic() + 70
                paired_labels = []
                pairing_error = None
                while time.monotonic() < deadline:
                    paired_labels = labels(describe(idb, udid))
                    if any(GOAL_TITLE in label for label in paired_labels):
                        break
                    pairing_error = pairing_error_category(paired_labels)
                    if pairing_error:
                        break
                    if any("voice" in label.casefold() and ("skip" in label.casefold() or "not now" in label.casefold())
                           for label in paired_labels):
                        candidate = next(label for label in paired_labels if "voice" in label.casefold()
                                         and ("skip" in label.casefold() or "not now" in label.casefold()))
                        tap_control(idb, udid, candidate)
                    elif any("skip voice" in label.casefold() or "not now" == label.casefold() for label in paired_labels):
                        target = next(label for label in paired_labels if "skip voice" in label.casefold()
                                      or "not now" == label.casefold())
                        tap_control(idb, udid, target)
                    time.sleep(1)
                if not any(GOAL_TITLE in label for label in paired_labels):
                    if pairing_error:
                        raise RuntimeError("native pairing flow returned a visible error")
                    # The tab may be present but not selected yet.
                    if find_control(describe(idb, udid), "In Flight"):
                        tap_control(idb, udid, "In Flight")
                    paired_labels = wait_label(idb, udid,
                        lambda visible: any(GOAL_TITLE in label for label in visible), timeout=30)
                state_labels = [label for label in paired_labels
                                if label.strip().casefold() in {"ready", "in progress", "running"}]
                if not state_labels:
                    raise RuntimeError("goal title appeared without a visible Ready/In Progress state")
                receipt["pairing_ui"] = True
                receipt["goal_visible"] = True
                receipt["goal_state_visible"] = True
                receipt["goal_state_ui"] = state_labels[0]
                receipt["paired_screen"] = True
                receipt["paired_labels"] = sorted(set(paired_labels))[:100]
                receipt["paired_screenshot"] = str(args.paired_screen)
                run_idb(idb, udid, "screenshot", str(args.paired_screen), capture=True)
                receipt["status"] = "passed"
                stage = "complete"
            except Exception as error:
                receipt["status"] = "failed"
                # Subprocess exception text can contain argv, including the
                # one-time claim URL sent to idb. Keep durable errors generic.
                receipt["error"] = type(error).__name__
                receipt["failed_stage"] = stage
                if last_http_status is not None:
                    receipt["http_status"] = last_http_status
                if "pairing_error" in locals() and pairing_error:
                    receipt["pairing_error_category"] = pairing_error
                try:
                    devices_status, devices = request(base, "/api/devices", master_token)
                    receipt["device_registered"] = bool(
                        devices_status == 200 and isinstance(devices, list)
                        and any(d.get("name") == args.device_name for d in devices))
                except Exception:
                    receipt["device_registered"] = False
                failed = True
                try:
                    request(base, "/status")
                except Exception:
                    pass
                # No daemon log or UI dump is copied into the durable evidence;
                # those could contain temporary credentials.
            finally:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
                receipt["daemon_log_sha256"] = hashlib.sha256(log_path.read_bytes()).hexdigest() if log_path.exists() else None
                args.receipt.write_text(json.dumps(receipt, indent=2) + "\n")
                os.chmod(args.receipt, 0o600)
    print(json.dumps({"status": receipt["status"], "receipt": str(args.receipt),
                      "first_run_screenshot": receipt.get("first_run_screenshot"),
                      "paired_screenshot": receipt.get("paired_screenshot"),
                      "goal_visible": receipt.get("goal_visible")}, indent=2))
    if failed:
        raise SystemExit(f"native acceptance failed; see sanitized receipt {args.receipt}")


if __name__ == "__main__":
    main()
