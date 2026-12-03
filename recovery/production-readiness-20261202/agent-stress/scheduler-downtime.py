#!/usr/bin/env python3
"""Verify one-time (`at`) scheduler downtime policy across SIGSTOP/CONT and restart.

Uses normal /schedule routes on an isolated loopback daemon and deterministic fixture:
  (a) Daemon SIGSTOP/SIGCONT spanning a real due time (active one-time + paused control).
  (b) Daemon shutdown/restart crossing a real due time (active one-time + paused control).
  (c) Subsequent restart confirming durable sessions, self-deletion, at-most-once delivery,
      and zero unintended paused/control fires.
"""
from __future__ import annotations

import argparse, json, os, runpy, signal, subprocess, tempfile, threading, time
from datetime import datetime, timedelta, timezone
from http.server import ThreadingHTTPServer
from pathlib import Path
import urllib.error, urllib.parse

_FX = runpy.run_path(str(Path(__file__).resolve().with_name("automation-recovery-acceptance.py")))
DeterministicProvider, MODEL_ALIAS, RECOVERY_REPLY = _FX["DeterministicProvider"], _FX["MODEL_ALIAS"], _FX["RECOVERY_REPLY"]
sha256_file, free_port, api, stop_group = _FX["sha256_file"], _FX["free_port"], _FX["api"], _FX["stop_group"]
utc_now = lambda: datetime.now(timezone.utc)
iso_utc = lambda dt: dt.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")


def run_check(daemon: Path, dylibs: Path, root: Path) -> dict:
    candidate_sha256 = sha256_file(daemon)
    profile, home = root / "profile", root / "home"
    profile.mkdir(mode=0o700)
    home.mkdir(mode=0o700)
    (profile / "config.yaml").write_text("strix_enabled: false\n", encoding="utf-8")

    daemon_port, provider_port = free_port(), free_port()
    while provider_port == daemon_port:
        provider_port = free_port()

    provider = ThreadingHTTPServer(("127.0.0.1", provider_port), DeterministicProvider)
    provider.mode, provider.request_count, provider.fail_count, provider.skill_tool_calls = ("schedule_ok", 0, 0, [])
    threading.Thread(target=provider.serve_forever, daemon=True).start()

    base = f"http://127.0.0.1:{daemon_port}"
    policy = root / "loopback.sb"
    policy.write_text(
        f'(version 1)\n(deny default)\n(allow file-read*)\n'
        f'(deny file-read* (subpath "{Path.home() / ".permagent"}"))'
        f'\n(allow file-write* (subpath "{root}") (literal "/dev/null"))\n'
        f'(allow process-fork)\n(allow process-exec*)\n(allow signal)\n(allow sysctl-read)\n(allow mach-lookup)\n'
        f'(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))\n'
        f'(allow network-bind (local ip "localhost:{daemon_port}"))\n'
        f'(allow network-inbound (local ip "localhost:{daemon_port}"))\n'
        f'(allow network-outbound (remote ip "localhost:{daemon_port}") (remote ip "localhost:{provider_port}"))\n',
        encoding="utf-8",
    )
    env = {
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "TMPDIR": str(root),
        "PERMAGENT_PATH_ROOT": str(profile), "PERMAGENT_DISABLE_KEYRING": "1",
        "GOOSE_TELEMETRY_ENABLED": "false", "HTTP_PROXY": "http://127.0.0.1:9",
        "HTTPS_PROXY": "http://127.0.0.1:9", "ALL_PROXY": "http://127.0.0.1:9", "NO_PROXY": "localhost,127.0.0.1,::1",
    }
    cmd = ["/usr/bin/sandbox-exec", "-f", str(policy), "/usr/bin/env", f"DYLD_LIBRARY_PATH={dylibs}", str(daemon)]
    token_file = profile / "secrets" / "daemon_token.json"
    process: subprocess.Popen | None = None
    sigstopped = False

    def must_api(path: str, token: str, method: str = "GET", body=None, expected: int = 200, kind: type | None = None):
        status, payload = api(base, path, token, method, body)
        if status != expected or (kind is not None and not isinstance(payload, kind)):
            raise RuntimeError(f"{method} {path} failed (HTTP {status}): {payload}")
        return payload

    def start_daemon() -> str:
        nonlocal process
        with (root / "daemon.log").open("ab") as log:
            process = subprocess.Popen(
                [*cmd, "agent", "--host", "127.0.0.1", "--port", str(daemon_port)],
                cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
            )
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"daemon exited ({process.returncode}); see {root / 'daemon.log'}")
            if token_file.is_file():
                try:
                    tok = json.loads(token_file.read_text(encoding="utf-8"))["token"]
                    if api(base, "/status", tok, timeout=2)[0] == 200:
                        return tok
                except (OSError, urllib.error.URLError, json.JSONDecodeError, KeyError):
                    pass
            time.sleep(0.25)
        raise RuntimeError("timed out waiting for isolated daemon")

    def create_one_shot(token: str, job_id: str, due_at: datetime, pause: bool = False) -> None:
        must_api("/schedule/create", token, "POST", {
            "id": job_id, "at": iso_utc(due_at),
            "recipe": {
                "version": "1.0.0", "title": f"Synthetic {job_id}",
                "description": "Benign one-time loopback fixture for scheduler downtime policy.",
                "prompt": "Confirm this benign scheduled downtime fixture ran cleanly.",
            },
        }, kind=dict)
        if pause:
            must_api(f"/schedule/{urllib.parse.quote(job_id)}/pause", token, "POST", expected=204)

    def wait_one_shot_done(token: str, job_id: str, timeout: float = 45.0) -> str:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            jobs = {j["id"]: j for j in must_api("/schedule/list", token, kind=dict).get("jobs", [])}
            sessions = must_api(f"/schedule/{urllib.parse.quote(job_id)}/sessions?limit=5", token, kind=list)
            if job_id not in jobs and sessions:
                if len(sessions) != 1:
                    raise RuntimeError(f"expected 1 session for '{job_id}', got {len(sessions)}")
                sid = sessions[0]["id"]
                if RECOVERY_REPLY not in json.dumps(must_api(f"/api/sessions/{urllib.parse.quote(sid)}", token), ensure_ascii=False):
                    raise RuntimeError(f"session '{sid}' missing persisted reply")
                return sid
            time.sleep(0.25)
        raise RuntimeError(f"one-time job '{job_id}' did not complete and self-delete within {timeout}s")

    def verify_control(token: str, job_id: str) -> dict:
        job = next((j for j in must_api("/schedule/list", token, kind=dict).get("jobs", []) if j["id"] == job_id), None)
        sessions = must_api(f"/schedule/{urllib.parse.quote(job_id)}/sessions?limit=5", token, kind=list)
        if not job or job.get("paused") is not True or job.get("run_count") != 0 or job.get("last_run") is not None or job.get("last_status") is not None or sessions:
            raise RuntimeError(f"paused control '{job_id}' unexpected state: job={job}, sessions={sessions}")
        return {"id": job_id, "paused": True, "runCount": 0, "lastStatus": None, "sessionCount": 0}

    try:
        token = start_daemon()
        provider_id = must_api("/config/custom-providers", token, "POST", {
            "engine": "openai_compatible", "display_name": "Scheduler Downtime Loopback Fixture",
            "api_url": f"http://127.0.0.1:{provider_port}/v1/chat/completions", "api_key": "",
            "models": [MODEL_ALIAS], "supports_streaming": False, "requires_auth": False, "cost_tier": "local_free",
        }, kind=dict)["provider_name"]
        must_api("/config/set_provider", token, "POST", {"provider": provider_id, "model": MODEL_ALIAS})
        must_api("/config/model-route", token, "POST", {"role": "chat", "provider": provider_id, "model": MODEL_ALIAS})

        # (a) SIGSTOP / SIGCONT spanning a real one-time due instant
        sig_due = utc_now() + timedelta(seconds=5)
        create_one_shot(token, "downtime-sigstop-job", sig_due)
        create_one_shot(token, "downtime-sigstop-control", sig_due, pause=True)
        assert process is not None and utc_now() < sig_due, "SIGSTOP must begin before due time"
        sig_stopped_at = utc_now()
        os.killpg(process.pid, signal.SIGSTOP)
        sigstopped = True
        time.sleep(max(0.0, (sig_due - utc_now()).total_seconds()) + 2.5)
        sig_resumed_at = utc_now()
        os.killpg(process.pid, signal.SIGCONT)
        sigstopped = False
        sig_session = wait_one_shot_done(token, "downtime-sigstop-job")
        sig_ctrl = verify_control(token, "downtime-sigstop-control")
        if provider.request_count != 1:
            raise RuntimeError(f"expected 1 provider call after SIGSTOP case, got {provider.request_count}")

        # (b) Clean daemon shutdown & restart crossing a real one-time due instant
        rst_due = utc_now() + timedelta(seconds=8)
        create_one_shot(token, "downtime-restart-job", rst_due)
        create_one_shot(token, "downtime-restart-control", rst_due, pause=True)
        stop_group(process)
        process = None
        rst_down_at = utc_now()
        if rst_down_at >= rst_due:
            raise RuntimeError(f"daemon exited after due time ({iso_utc(rst_down_at)} >= {iso_utc(rst_due)})")
        time.sleep(max(0.0, (rst_due - utc_now()).total_seconds()) + 2.5)
        rst_up_at = utc_now()
        token = start_daemon()
        rst_session = wait_one_shot_done(token, "downtime-restart-job")
        rst_ctrl = verify_control(token, "downtime-restart-control")
        verify_control(token, "downtime-sigstop-control")
        if provider.request_count != 2:
            raise RuntimeError(f"expected 2 provider calls after restart case, got {provider.request_count}")

        # (c) Second restart: durable sessions, at-most-once delivery, controls still paused
        stop_group(process)
        process = None
        token = start_daemon()
        time.sleep(2.0)
        listed_ids = {j["id"] for j in must_api("/schedule/list", token, kind=dict).get("jobs", [])}
        if {"downtime-sigstop-job", "downtime-restart-job"} & listed_ids or provider.request_count != 2:
            raise RuntimeError(f"at-most-once violated: listed={sorted(listed_ids)}, calls={provider.request_count}")
        for jid, sid in (("downtime-sigstop-job", sig_session), ("downtime-restart-job", rst_session)):
            rows = must_api(f"/schedule/{urllib.parse.quote(jid)}/sessions?limit=5", token, kind=list)
            detail = must_api(f"/api/sessions/{urllib.parse.quote(sid)}", token)
            if len(rows) != 1 or rows[0]["id"] != sid or RECOVERY_REPLY not in json.dumps(detail, ensure_ascii=False):
                raise RuntimeError(f"durable session check failed for '{jid}': {rows}")
        verify_control(token, "downtime-sigstop-control")
        verify_control(token, "downtime-restart-control")

        return {
            "candidateSha256": candidate_sha256,
            "policyObserved": "one-time `at` jobs exempt from 900s floor; fire once after SIGSTOP or restart, self-delete, paused controls skipped",
            "isolation": {"disposableProfile": True, "loopbackOnlySandbox": True, "directDbOrJsonEdits": 0},
            "sigstopCase": {
                "jobId": "downtime-sigstop-job", "dueAt": iso_utc(sig_due), "stoppedAt": iso_utc(sig_stopped_at),
                "resumedAt": iso_utc(sig_resumed_at), "sessionId": sig_session, "selfDeleted": True, "control": sig_ctrl,
            },
            "restartCase": {
                "jobId": "downtime-restart-job", "dueAt": iso_utc(rst_due), "downAt": iso_utc(rst_down_at),
                "restartedAt": iso_utc(rst_up_at), "sessionId": rst_session, "selfDeleted": True, "control": rst_ctrl,
            },
            "atMostOnceDurable": {
                "totalProviderRequests": provider.request_count, "spentJobsAbsentAfterSecondRestart": True,
                "durableSessionsIntact": True, "unintendedControlFires": 0,
            },
            "passed": True,
        }
    finally:
        if process is not None and process.poll() is None and sigstopped:
            try:
                os.killpg(process.pid, signal.SIGCONT)
            except ProcessLookupError:
                pass
        stop_group(process)
        provider.shutdown()
        provider.server_close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description="Scheduler one-time downtime policy check.")
    p.add_argument("--daemon", required=True, type=Path)
    p.add_argument("--dylibs", required=True, type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="permagent-scheduler-downtime-", dir="/private/tmp") as tmp:
        print(json.dumps(run_check(a.daemon.resolve(), a.dylibs.resolve(), Path(tmp)), indent=2))
