#!/usr/bin/env python3
"""Acceptance harness for Automate, Skills, and Notifications recovery.

Exercises only normal user/daemon HTTP and WebSocket entrypoints against a
disposable isolated profile and a loopback-only deterministic provider:
  1. Scheduled job failure, Job Health digest + stale-failure acknowledgement
     (including 409 conflict rejection on a mismatched failure_id).
  2. Three-strike auto-pause circuit breaker -> Decision Inbox unblock item +
     in-app Notification routed over GET /events -> owner approval + Run Now
     retry -> persisted reply.
  3. Truthful dead-letter UX check: confirms GET /api/job-health exposes the
     read-only dead_letters summary and POST /api/job-health/acknowledge
     refuses dead-letters (HTTP 409), while recording that production code has
     no retry/replay/clear route for dead-lettered effect_outbox entries.
  4. Skill proposal creation via two ordinary Chat turns invoking a built-in
     read-only tool -> GET /permagent/skills/proposals -> owner approval via
     POST /permagent/skills -> persisted active skill.
  5. Durable readback of schedule health, resolved decision, recovery session,
     and approved skill across a full daemon restart.

Requires Node 22+ on PATH for its built-in global WebSocket client (no npm
dependencies). Never mutates SQLite tables directly, never touches live user
schedules or external accounts, and isolates HOME, profile root, keychain, and
network.
"""
from __future__ import annotations

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import runpy
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import uuid

_HELPERS = runpy.run_path(
    str(Path(__file__).resolve().with_name("onboarding-coach-local-e2e.py"))
)
sha256_file = _HELPERS["sha"]
free_port = _HELPERS["free_port"]
api = _HELPERS["api"]
read_session_events = _HELPERS["read_events"]
stop_group = _HELPERS["stop_group"]

MODEL_ALIAS = "automation-recovery-fixture"
JOB_ID = "synthetic-recovery-job"
RECOVERY_REPLY = "Synthetic recovery job completed cleanly."
SKILL_TURN_1_REPLY = "Searched for the inventory fixture."
SKILL_TURN_2_REPLY = "Searched for the delivery fixture."

_WS_BRIDGE_JS = r"""
const url = require("fs").readFileSync(0, "utf8").trim();
if (typeof WebSocket !== "function") {
  process.stderr.write("Node 22+ built-in WebSocket required\n");
  process.exit(2);
}
const ws = new WebSocket(url);
ws.addEventListener("open", () => process.stdout.write("__OPEN__\n"));
ws.addEventListener("message", (ev) => {
  process.stdout.write(String(ev.data).replace(/\r?\n/g, " ") + "\n");
});
ws.addEventListener("error", (ev) => {
  process.stderr.write((ev.message || "websocket error") + "\n");
  process.exit(1);
});
ws.addEventListener("close", () => process.exit(0));
""".strip()


class EventBusListener:
    """Local Node 22+ built-in WebSocket client for GET /events?token=... (no npm deps)."""

    def __init__(self, port: int, token: str):
        self.port = port
        self.token = token
        self.events: list[dict] = []
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._error: str | None = None
        self._proc: subprocess.Popen[str] | None = None
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self, timeout: float = 10.0) -> None:
        self._proc = subprocess.Popen(
            ["node", "-e", _WS_BRIDGE_JS],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        assert self._proc.stdin is not None
        self._proc.stdin.write(
            f"ws://127.0.0.1:{self.port}/events?token={urllib.parse.quote(self.token)}\n"
        )
        self._proc.stdin.close()
        self._thread.start()
        if not self._ready.wait(timeout):
            self.close()
            raise RuntimeError(f"timed out connecting to /events WebSocket: {self._error}")
        if self._error is not None:
            self.close()
            raise RuntimeError(f"failed to connect to /events WebSocket: {self._error}")

    def close(self) -> None:
        proc = self._proc
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=3.0)
        if self._thread.is_alive() and threading.current_thread() is not self._thread:
            self._thread.join(timeout=3.0)
        if proc is not None:
            for stream in (proc.stdout, proc.stderr):
                if stream is not None and not stream.closed:
                    stream.close()

    def snapshot(self) -> list[dict]:
        with self._lock:
            return list(self.events)

    def wait_for(self, predicate, timeout: float = 20.0) -> dict | None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self._lock:
                for event in self.events:
                    if predicate(event):
                        return event
            time.sleep(0.15)
        return None

    def _run(self) -> None:
        proc = self._proc
        assert proc is not None and proc.stdout is not None and proc.stderr is not None
        try:
            for raw_line in proc.stdout:
                line = raw_line.strip()
                if not line:
                    continue
                if line == "__OPEN__":
                    self._ready.set()
                    continue
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(event, dict):
                    with self._lock:
                        self.events.append(event)
        finally:
            if not self._ready.is_set():
                err = proc.stderr.read().strip()
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
                self._error = err or f"WebSocket bridge exited ({proc.returncode})"
                self._ready.set()


class DeterministicProvider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def _send_json(self, status: int, value: dict) -> None:
        raw = json.dumps(value).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path.rstrip("/") != "/v1/models":
            self.send_error(404)
            return
        self._send_json(
            200,
            {"object": "list", "data": [{"id": MODEL_ALIAS, "object": "model"}]},
        )

    def do_POST(self):
        if self.path.rstrip("/") != "/v1/chat/completions":
            self.send_error(404)
            return
        size = int(self.headers.get("Content-Length", "0"))
        if not 0 < size <= 4_000_000:
            self.send_error(413)
            return
        try:
            req = json.loads(self.rfile.read(size))
        except Exception:
            self.send_error(400)
            return

        mode = self.server.mode
        tool_names = [
            t["function"]["name"]
            for t in req.get("tools", [])
            if isinstance(t, dict)
            and isinstance(t.get("function"), dict)
            and isinstance(t["function"].get("name"), str)
        ]
        self.server.request_count += 1
        req_num = self.server.request_count

        if mode == "fail":
            self.server.fail_count += 1
            self._send_json(
                500,
                {
                    "error": {
                        "message": f"synthetic loopback provider outage #{self.server.fail_count}",
                        "type": "server_error",
                    }
                },
            )
            return

        if mode == "schedule_ok":
            self._reply(req_num, RECOVERY_REPLY, "stop")
            return

        if mode in {"skill_turn_1", "skill_turn_2"}:
            if any(call["mode"] == mode for call in self.server.skill_tool_calls):
                reply = SKILL_TURN_1_REPLY if mode == "skill_turn_1" else SKILL_TURN_2_REPLY
                self._reply(req_num, reply, "stop")
                return
            tool_name = next((n for n in tool_names if n.endswith("search_memory")), None)
            if not tool_name:
                self._reply(req_num, "No search_memory tool was advertised.", "stop")
                return
            query = "fixture inventory" if mode == "skill_turn_1" else "fixture delivery"
            self.server.skill_tool_calls.append({"mode": mode, "tool": tool_name, "query": query})
            self._reply(
                req_num,
                None,
                "tool_calls",
                tool_calls=[
                    {
                        "id": f"call_skill_fixture_{req_num}",
                        "type": "function",
                        "function": {
                            "name": tool_name,
                            "arguments": json.dumps({"query": query}),
                        },
                    }
                ],
            )
            return

        self._reply(req_num, "Synthetic provider default reply.", "stop")

    def _reply(self, req_num: int, text: str | None, finish: str, tool_calls=None) -> None:
        msg: dict = {"role": "assistant", "content": text}
        if tool_calls:
            msg["tool_calls"] = tool_calls
        self._send_json(
            200,
            {
                "id": f"chatcmpl-recovery-{req_num}",
                "object": "chat.completion",
                "created": int(time.time()),
                "model": MODEL_ALIAS,
                "choices": [{"index": 0, "message": msg, "finish_reason": finish}],
                "usage": {"prompt_tokens": 64, "completion_tokens": 16, "total_tokens": 80},
            },
        )


def run_acceptance(daemon: Path, dylibs: Path, root: Path) -> dict:
    candidate_sha256 = sha256_file(daemon)
    profile = root / "profile"
    profile.mkdir(mode=0o700)
    home = root / "home"
    home.mkdir(mode=0o700)
    (profile / "config.yaml").write_text("strix_enabled: false\n", encoding="utf-8")

    daemon_port = free_port()
    provider_port = free_port()
    while provider_port == daemon_port:
        provider_port = free_port()

    provider = ThreadingHTTPServer(("127.0.0.1", provider_port), DeterministicProvider)
    provider.mode = "fail"
    provider.request_count = 0
    provider.fail_count = 0
    provider.skill_tool_calls = []
    threading.Thread(target=provider.serve_forever, daemon=True).start()

    base = f"http://127.0.0.1:{daemon_port}"
    policy = root / "loopback.sb"
    policy.write_text(
        f"""(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "{Path.home() / '.permagent'}"))
(allow file-write* (subpath "{root}") (literal "/dev/null"))
(allow process-fork)
(allow process-exec*)
(allow signal)
(allow sysctl-read)
(allow mach-lookup)
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))
(allow network-bind (local ip "localhost:{daemon_port}"))
(allow network-inbound (local ip "localhost:{daemon_port}"))
(allow network-outbound (remote ip "localhost:{daemon_port}") (remote ip "localhost:{provider_port}"))
""",
        encoding="utf-8",
    )

    env = {
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "HOME": str(home),
        "TMPDIR": str(root),
        "PERMAGENT_PATH_ROOT": str(profile),
        "PERMAGENT_DISABLE_KEYRING": "1",
        "GOOSE_TELEMETRY_ENABLED": "false",
        "HTTP_PROXY": "http://127.0.0.1:9",
        "HTTPS_PROXY": "http://127.0.0.1:9",
        "ALL_PROXY": "http://127.0.0.1:9",
        "NO_PROXY": "localhost,127.0.0.1,::1",
    }
    command = [
        "/usr/bin/sandbox-exec",
        "-f",
        str(policy),
        "/usr/bin/env",
        f"DYLD_LIBRARY_PATH={dylibs}",
        str(daemon),
    ]
    token_file = profile / "secrets" / "daemon_token.json"
    process: subprocess.Popen | None = None
    ws: EventBusListener | None = None

    def must_api(
        path: str,
        token: str,
        method: str = "GET",
        body=None,
        expected: int = 200,
        kind: type | None = None,
    ):
        status, payload = api(base, path, token, method, body)
        if status != expected or (kind is not None and not isinstance(payload, kind)):
            raise RuntimeError(f"{method} {path} failed (HTTP {status}): {payload}")
        return payload

    def start_daemon() -> str:
        nonlocal process
        with (root / "daemon.log").open("ab") as log:
            process = subprocess.Popen(
                [*command, "agent", "--host", "127.0.0.1", "--port", str(daemon_port)],
                cwd=root,
                env=env,
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(
                    f"isolated daemon exited with {process.returncode}; see {root / 'daemon.log'}"
                )
            if token_file.is_file():
                try:
                    tok = json.loads(token_file.read_text(encoding="utf-8"))["token"]
                    status, _ = api(base, "/status", tok, timeout=2)
                    if status == 200:
                        return tok
                except (OSError, urllib.error.URLError, json.JSONDecodeError, KeyError):
                    pass
            time.sleep(0.25)
        raise RuntimeError("timed out waiting for isolated daemon")

    def find_schedule(token: str, job_id: str) -> dict:
        body = must_api("/schedule/list", token, kind=dict)
        for job in body.get("jobs", []):
            if job.get("id") == job_id:
                return job
        raise RuntimeError(f"schedule '{job_id}' not found in /schedule/list")

    def find_health_row(token: str, job_id: str) -> tuple[dict, dict]:
        digest = must_api("/api/job-health", token, kind=dict)
        row = next((j for j in digest.get("jobs", []) if j.get("id") == job_id), None)
        if row is None:
            raise RuntimeError(f"job '{job_id}' missing from /api/job-health")
        return digest, row

    try:
        token = start_daemon()

        # ── Configure loopback-only local_free deterministic provider ─────────
        created_provider = must_api(
            "/config/custom-providers",
            token,
            "POST",
            {
                "engine": "openai_compatible",
                "display_name": "Automation Recovery Loopback Fixture",
                "api_url": f"http://127.0.0.1:{provider_port}/v1/chat/completions",
                "api_key": "",
                "models": [MODEL_ALIAS],
                "supports_streaming": False,
                "requires_auth": False,
                "cost_tier": "local_free",
            },
            kind=dict,
        )
        provider_id = created_provider.get("provider_name")
        if not provider_id:
            raise RuntimeError(f"POST /config/custom-providers missing provider_name: {created_provider}")

        must_api(
            "/config/set_provider",
            token,
            "POST",
            {"provider": provider_id, "model": MODEL_ALIAS},
        )
        must_api(
            "/config/model-route",
            token,
            "POST",
            {"role": "chat", "provider": provider_id, "model": MODEL_ALIAS},
        )

        # Attach WebSocket listener on /events to observe live Notifications.
        ws = EventBusListener(daemon_port, token)
        ws.start()

        # ── Part 1: Failed scheduled job + Job Health acknowledgement ───────
        created_job = must_api(
            "/schedule/create",
            token,
            "POST",
            {
                "id": JOB_ID,
                "cron": "0 0 0 1 1 *",
                "recipe": {
                    "version": "1.0.0",
                    "title": "Synthetic Recovery Job",
                    "description": "Benign loopback fixture for Automate failure and recovery.",
                    "prompt": "Summarize the synthetic recovery fixture status in one short sentence.",
                },
            },
            kind=dict,
        )
        if created_job.get("id") != JOB_ID:
            raise RuntimeError(f"POST /schedule/create returned unexpected job: {created_job}")

        # Failure #1 with loopback provider returning HTTP 500.
        provider.mode = "fail"
        status, fail_1 = api(base, f"/schedule/{JOB_ID}/run_now", token, "POST")
        if status < 400:
            raise RuntimeError(f"expected first failing run_now to fail, got HTTP {status}: {fail_1}")

        job_after_1 = find_schedule(token, JOB_ID)
        if (
            job_after_1.get("last_status") != "error"
            or job_after_1.get("consecutive_failures") != 1
            or job_after_1.get("paused") is not False
        ):
            raise RuntimeError(f"unexpected job state after failure #1: {job_after_1}")

        digest_1, health_row_1 = find_health_row(token, JOB_ID)
        failure_id_1 = health_row_1.get("failure_id")
        if (
            digest_1.get("all_green") is not False
            or health_row_1.get("outcome") != "failed"
            or health_row_1.get("failure_streak") != 1
            or not isinstance(failure_id_1, str)
            or len(failure_id_1) != 64
        ):
            raise RuntimeError(f"unexpected job-health state after failure #1: {health_row_1}")

        # Stale/mismatched failure_id must be rejected with 409 Conflict.
        stale_status, stale_body = api(
            base,
            "/api/job-health/acknowledge",
            token,
            "POST",
            {"failures": [{"id": JOB_ID, "failure_id": "0" * 64}]},
        )
        if stale_status != 409:
            raise RuntimeError(
                f"expected 409 Conflict for stale failure_id, got HTTP {stale_status}: {stale_body}"
            )

        # Valid failure acknowledgement must succeed and appear in /api/job-health.
        ack_body = must_api(
            "/api/job-health/acknowledge",
            token,
            "POST",
            {"failures": [{"id": JOB_ID, "failure_id": failure_id_1}]},
            kind=dict,
        )
        if ack_body.get("acknowledged") != 1:
            raise RuntimeError(f"valid failure acknowledgement failed: {ack_body}")

        digest_after_ack, _ = find_health_row(token, JOB_ID)
        acked = digest_after_ack.get("acknowledged_failures", [])
        if {"id": JOB_ID, "failure_id": failure_id_1} not in acked:
            raise RuntimeError(f"acknowledged failure missing from /api/job-health: {acked}")

        # ── Part 2: 3-strike auto-pause + Decision Inbox + Notification ─────
        for strike in (2, 3):
            st, body = api(base, f"/schedule/{JOB_ID}/run_now", token, "POST")
            if st < 400:
                raise RuntimeError(f"expected strike #{strike} run_now to fail, got HTTP {st}: {body}")

        job_paused = find_schedule(token, JOB_ID)
        if (
            job_paused.get("paused") is not True
            or job_paused.get("consecutive_failures") != 3
            or not job_paused.get("pause_episode")
        ):
            raise RuntimeError(f"expected 3-strike auto-pause, got: {job_paused}")
        if provider.fail_count < 3:
            raise RuntimeError("the three schedule failures did not reach the configured provider")
        pause_episode_id = job_paused["pause_episode"]["id"]

        # Verify /api/runs reflects paused state and failure count.
        runs_body = must_api("/api/runs", token, kind=dict)
        run_row = next(
            (r for r in runs_body.get("runs", []) if r.get("kind") == "schedule" and r.get("id") == JOB_ID),
            None,
        )
        if not run_row or run_row.get("status") != "paused" or run_row.get("consecutive_failures") != 3:
            raise RuntimeError(f"unexpected /api/runs row for auto-paused job: {run_row}")

        # Wait briefly for the Decision Inbox unblock item to be reconciled.
        pause_decision = None
        decision_deadline = time.monotonic() + 15
        while time.monotonic() < decision_deadline and pause_decision is None:
            d_status, d_body = api(base, "/api/decisions", token)
            if d_status == 200 and isinstance(d_body, dict):
                pause_decision = next(
                    (
                        item
                        for item in d_body.get("items", [])
                        if item.get("kind") == "unblock"
                        and item.get("status") == "open"
                        and (item.get("payload") or {}).get("reason") == "consecutive_failure_limit"
                        and ((item.get("payload") or {}).get("target") or {}).get("job_id") == JOB_ID
                    ),
                    None,
                )
            if pause_decision is None:
                time.sleep(0.25)
        if pause_decision is None:
            raise RuntimeError("auto-paused schedule did not file an open Decision Inbox unblock item")
        pause_decision_id = pause_decision["id"]

        # Verify Notifications routed an in_app notification matching this pause decision.
        def matches_pause_notification(ev: dict) -> bool:
            payload = ev.get("payload") or {}
            return (
                ev.get("type") == "notification_routed"
                and payload.get("channel") == "in_app"
                and (
                    (payload.get("source_payload") or {}).get("decision_id") == pause_decision_id
                    or payload.get("decision_id") == pause_decision_id
                    or JOB_ID in json.dumps(ev)
                )
            )

        routed_notif = ws.wait_for(matches_pause_notification, timeout=15.0)
        if routed_notif is None:
            raise RuntimeError(
                f"no in_app notification_routed observed for auto-paused schedule; saw {len(ws.snapshot())} events"
            )
        notif_payload = routed_notif["payload"]

        # ── Owner recovery: approve Decision Inbox item + retry via Run Now ─
        provider.mode = "schedule_ok"
        ans_body = must_api(
            f"/api/decisions/{urllib.parse.quote(pause_decision_id)}/answer",
            token,
            "POST",
            {"answer": "approve", "note": "Synthetic outage resolved; resume job."},
            kind=dict,
        )
        if ans_body.get("effect") != "scheduled_job_resume":
            raise RuntimeError(f"approving schedule pause decision failed: {ans_body}")

        job_resumed = find_schedule(token, JOB_ID)
        if (
            job_resumed.get("paused") is not False
            or job_resumed["pause_episode"]["effect"]["decision_id"] != pause_decision_id
            or job_resumed.get("consecutive_failures") != 0
        ):
            raise RuntimeError(f"job did not cleanly resume after owner approval: {job_resumed}")

        before_retry_requests = provider.request_count
        run_resp = must_api(f"/schedule/{JOB_ID}/run_now", token, "POST", kind=dict)
        recovery_session_id = run_resp.get("session_id")
        if not recovery_session_id:
            raise RuntimeError(f"owner retry run_now missing session_id: {run_resp}")
        if provider.request_count <= before_retry_requests:
            raise RuntimeError("owner retry run_now did not invoke the configured provider")

        job_recovered = find_schedule(token, JOB_ID)
        if (
            job_recovered.get("last_status") != "ok"
            or job_recovered.get("consecutive_failures") != 0
            or job_recovered.get("last_error") is not None
            or not job_recovered.get("last_success")
        ):
            raise RuntimeError(f"schedule did not reach healthy state after retry: {job_recovered}")

        digest_recovered, health_row_recovered = find_health_row(token, JOB_ID)
        if (
            health_row_recovered.get("outcome") != "ok"
            or health_row_recovered.get("failure_streak") != 0
            or health_row_recovered.get("failure_id") is not None
        ):
            raise RuntimeError(f"job-health row not ok after retry: {health_row_recovered}")

        sess_list = must_api(f"/schedule/{JOB_ID}/sessions?limit=5", token, kind=list)
        if not any(s.get("id") == recovery_session_id for s in sess_list):
            raise RuntimeError(f"recovery session missing from /schedule/{JOB_ID}/sessions: {sess_list}")

        sess_detail = must_api(f"/api/sessions/{urllib.parse.quote(recovery_session_id)}", token)
        if RECOVERY_REPLY not in json.dumps(sess_detail, ensure_ascii=False):
            raise RuntimeError(f"recovery session missing persisted reply: {sess_detail}")

        # ── Part 3: Dead-letter UX truth check ──────────────────────────────
        dead_letters_summary = digest_recovered.get("dead_letters")
        if not isinstance(dead_letters_summary, dict) or dead_letters_summary.get("dead") != 0:
            raise RuntimeError(f"unexpected dead_letters summary: {dead_letters_summary}")
        dl_ack_status, dl_ack_body = api(
            base,
            "/api/job-health/acknowledge",
            token,
            "POST",
            {"failures": [{"id": "dead-letters", "failure_id": "a" * 64}]},
        )
        if dl_ack_status != 409:
            raise RuntimeError(
                f"expected 409 Conflict when attempting to acknowledge dead-letters, got HTTP {dl_ack_status}: {dl_ack_body}"
            )

        # ── Part 4: Skill proposal creation & owner approval via normal routes
        chat_session = must_api("/api/sessions", token, "POST", {"workingDir": str(root)}, kind=dict)
        chat_session_id = chat_session.get("id")
        if not chat_session_id:
            raise RuntimeError(f"POST /api/sessions missing id: {chat_session}")

        for turn_mode, prompt_text in (
            ("skill_turn_1", "Search memory for the inventory fixture."),
            ("skill_turn_2", "Search memory for the delivery fixture."),
        ):
            provider.mode = turn_mode
            req_id = str(uuid.uuid4())
            accepted = must_api(
                f"/sessions/{urllib.parse.quote(chat_session_id)}/reply",
                token,
                "POST",
                {
                    "request_id": req_id,
                    "user_message": {
                        "role": "user",
                        "created": int(time.time()),
                        "content": [{"type": "text", "text": prompt_text}],
                        "metadata": {"userVisible": True, "agentVisible": True},
                    },
                    "origin": "composed",
                    "expected_chat_route": {"provider": provider_id, "model": MODEL_ALIAS},
                },
                kind=dict,
            )
            if accepted.get("request_id") != req_id:
                raise RuntimeError(f"POST /sessions/{chat_session_id}/reply mismatched request_id: {accepted}")
            events = read_session_events(base, chat_session_id, token)
            if not events or events[-1].get("type") != "Finish":
                raise RuntimeError(f"chat turn {turn_mode} did not finish cleanly: {events[-1:]}")
            expected_reply = SKILL_TURN_1_REPLY if turn_mode == "skill_turn_1" else SKILL_TURN_2_REPLY
            deadline = time.monotonic() + 45
            while time.monotonic() < deadline:
                detail = must_api(f"/api/sessions/{chat_session_id}", token, kind=dict)
                if expected_reply in json.dumps(detail):
                    break
                time.sleep(0.2)
            else:
                raise RuntimeError(f"the completed reply for {turn_mode} was never persisted")
            # The skills ledger groups visible messages by their Unix second.
            time.sleep(1.1)

        if len(provider.skill_tool_calls) != 2:
            raise RuntimeError(f"expected two search_memory model tool calls, got: {provider.skill_tool_calls}")

        proposals = must_api("/permagent/skills/proposals", token, kind=list)
        proposal = next(
            (
                p
                for p in proposals
                if isinstance(p, dict)
                and str(p.get("toolUsed", "")).endswith("search_memory")
                and p.get("occurrenceCount", 0) >= 2
            ),
            None,
        )
        if proposal is None:
            db = profile / "spectral" / "permagent.db"
            with sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True) as evidence:
                tasks = evidence.execute(
                    "SELECT tool_used,status,error_message FROM tasks WHERE session_id=?",
                    (chat_session_id,),
                ).fetchall()
            raise RuntimeError(
                f"no proposal after two Chat turns; provider tool requests "
                f"{provider.skill_tool_calls}, recorded tasks {tasks}, proposals {proposals}"
            )

        source_task_ids = proposal.get("sourceTaskIds")
        if (
            not isinstance(source_task_ids, list)
            or len(source_task_ids) < 2
            or not all(isinstance(task_id, str) and task_id for task_id in source_task_ids)
        ):
            raise RuntimeError(f"skill proposal missing real nonempty sourceTaskIds: {proposal}")

        # Owner approves the proposal using the exact payload shape from Command Center store.ts.
        created_skill = must_api(
            "/permagent/skills",
            token,
            "POST",
            {
                "name": "synthetic-memory-search-skill",
                "description": proposal["description"],
                "toolUsed": proposal["toolUsed"],
                "argumentShapeHash": proposal["argumentShapeHash"],
                "definitionJson": {"source_task_ids": source_task_ids},
                "sourceTaskId": source_task_ids[0],
            },
            expected=201,
            kind=dict,
        )
        approved_skill_id = created_skill.get("id")
        if not approved_skill_id:
            raise RuntimeError(f"POST /permagent/skills missing id: {created_skill}")

        sk_list = must_api("/permagent/skills", token, kind=list)
        if not any(s.get("id") == approved_skill_id and s.get("status") == "active" for s in sk_list):
            raise RuntimeError(f"approved skill missing or inactive in GET /permagent/skills: {sk_list}")

        proposals_after = must_api("/permagent/skills/proposals", token, kind=list)
        if any(p.get("argumentShapeHash") == proposal["argumentShapeHash"] for p in proposals_after):
            raise RuntimeError(
                f"approved proposal still present in GET /permagent/skills/proposals: {proposals_after}"
            )

        # ── Part 5: Durable readback across daemon restart ──────────────────
        ws.close()
        ws = None
        stop_group(process)
        process = None

        token_after = start_daemon()
        if token_after != token:
            raise RuntimeError("daemon token changed unexpectedly across restart")

        job_restarted = find_schedule(token_after, JOB_ID)
        if (
            job_restarted.get("paused") is not False
            or job_restarted.get("last_status") != "ok"
            or job_restarted.get("consecutive_failures") != 0
            or job_restarted.get("last_success") != job_recovered.get("last_success")
        ):
            raise RuntimeError(f"schedule state did not survive restart: {job_restarted}")

        digest_restarted, health_row_restarted = find_health_row(token_after, JOB_ID)
        if (
            health_row_restarted.get("outcome") != "ok"
            or health_row_restarted.get("failure_streak") != 0
            or digest_restarted["dead_letters"]["dead"] != 0
        ):
            raise RuntimeError(f"job-health did not survive restart: {health_row_restarted}")

        hist_body = must_api("/api/decisions/history", token_after, kind=dict)
        if not any(
            d.get("id") == pause_decision_id and d.get("status") == "answered"
            for d in hist_body.get("items", [])
        ):
            raise RuntimeError(
                f"resolved pause decision missing from /api/decisions/history after restart: {hist_body}"
            )

        sess_after = must_api(f"/api/sessions/{urllib.parse.quote(recovery_session_id)}", token_after)
        if RECOVERY_REPLY not in json.dumps(sess_after, ensure_ascii=False):
            raise RuntimeError("recovery session reply did not survive restart")

        skill_detail_after = must_api(
            f"/permagent/skills/{urllib.parse.quote(approved_skill_id)}", token_after, kind=dict
        )
        if (
            skill_detail_after.get("status") != "active"
            or skill_detail_after.get("toolUsed") != proposal["toolUsed"]
        ):
            raise RuntimeError(f"approved skill did not survive restart: {skill_detail_after}")

        proposals_restart = must_api("/permagent/skills/proposals", token_after, kind=list)
        if any(p.get("argumentShapeHash") == proposal["argumentShapeHash"] for p in proposals_restart):
            raise RuntimeError(f"approved proposal reappeared after restart: {proposals_restart}")

        if sha256_file(daemon) != candidate_sha256:
            raise RuntimeError("daemon binary hash changed during run")

        return {
            "candidateSha256": candidate_sha256,
            "platform": "macOS",
            "isolation": {
                "disposableProfile": True,
                "loopbackOnlySandbox": True,
                "keychainDisabled": True,
                "directDatabaseMutations": 0,
                "externalAccountsTouched": False,
            },
            "scheduledJobRecovery": {
                "jobId": JOB_ID,
                "firstFailure": {
                    "consecutiveFailures": 1,
                    "jobHealthOutcome": "failed",
                    "failureId": failure_id_1,
                    "staleFailureIdRejectedHttpStatus": stale_status,
                    "acknowledgedHttpStatus": 200,
                    "presentInAcknowledgedFailures": True,
                },
                "autoPauseCircuitBreaker": {
                    "threshold": 3,
                    "paused": True,
                    "pauseEpisodeId": pause_episode_id,
                    "runsSurfaceStatus": run_row["status"],
                    "decisionId": pause_decision_id,
                    "decisionKind": pause_decision["kind"],
                    "notificationRouted": {
                        "eventType": routed_notif["type"],
                        "channel": notif_payload["channel"],
                        "severity": notif_payload.get("severity"),
                    },
                },
                "ownerActionAndRetry": {
                    "decisionAnswerEffect": ans_body["effect"],
                    "resumedPaused": False,
                    "resumedConsecutiveFailures": 0,
                    "retrySessionId": recovery_session_id,
                    "recoveredOutcome": health_row_recovered["outcome"],
                    "persistedReplyVerified": True,
                },
            },
            "deadLetterRecovery": {
                "jobHealthDeadLettersSurface": dead_letters_summary,
                "acknowledgeDeadLettersRefusedHttpStatus": dl_ack_status,
                "automatedRetryOrClearSupported": False,
                "truthfulAssessment": (
                    "Production code surfaces effect_outbox dead letters read-only via "
                    "GET /api/job-health (dead_letters) and a one-time effect_dead_letter "
                    "briefing on 0->nonzero transition, and explicitly rejects acknowledging "
                    "dead-letters with HTTP 409. No HTTP route, CLI command, or Automate UI "
                    "action exists to retry, replay, or clear dead-lettered effect_outbox rows."
                ),
            },
            "skillProposalAcceptance": {
                "chatSessionId": chat_session_id,
                "toolUsed": proposal["toolUsed"],
                "argumentShapeHash": proposal["argumentShapeHash"],
                "occurrenceCount": proposal["occurrenceCount"],
                "sourceTaskCount": len(source_task_ids),
                "approvedSkillId": approved_skill_id,
                "approvedSkillName": created_skill["name"],
                "proposalClearedAfterApproval": True,
            },
            "durableRestartReadback": {
                "scheduleHealthy": True,
                "jobHealthOk": True,
                "resolvedDecisionInHistory": True,
                "recoverySessionReplyIntact": True,
                "approvedSkillActive": True,
                "approvedProposalRemainsAbsent": True,
            },
        }
    finally:
        if ws is not None:
            ws.close()
        stop_group(process)
        provider.shutdown()
        provider.server_close()


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Automate, Skills, and Notifications recovery acceptance harness."
    )
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--dylibs", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(
        prefix="permagent-automation-recovery-", dir="/private/tmp"
    ) as temp:
        receipt = run_acceptance(args.daemon.resolve(), args.dylibs.resolve(), Path(temp))
    print(json.dumps(receipt, indent=2))


if __name__ == "__main__":
    main()
