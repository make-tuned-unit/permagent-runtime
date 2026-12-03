#!/usr/bin/env python3
"""Run an approved two-seat Council through the normal daemon APIs on synthetic inputs."""
import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parent / "split-chat"))
from harness_common import free_port, make_sandbox, request, sha_file, stop_group

TITLE = "Rehearse a clean restore"
VERDICT = "VERDICT: ACT — Restore the sample backup and record the result."


class ChairAndMembers(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        system = str(body["messages"][0]["content"])
        model = body["model"]
        if "projects_need_attention" in system and "chair" not in system[:50]:
            round_name = "first opinion"
            take = {"projects_need_attention": ["Release rehearsal"], "missing_patterns": ["Restore evidence"], "confidence": 0.8}
        elif "independent take" in system:
            round_name = "response to peers"
            take = {"votes": [TITLE], "dissent": "A second machine is still needed." if model == "seat-b" else ""}
        elif "headline" in system:
            round_name = "chair report"
            take = {"headline": "Rehearse recovery before release", "markdown": "The restore evidence is incomplete.\n\n" + VERDICT,
                    "consensus": [TITLE], "dissent": [{"seat": "seat-b", "concern": "Use a second machine."}],
                    "actions": [{"title": TITLE, "description": "Restore the sample backup into an empty profile and compare the record counts.",
                                 "project_id": self.server.project_id, "project_name": "Release rehearsal"}]}
        else:
            self.send_error(422, "Unrecognized Council phase")
            return
        self.server.calls.append([model, round_name])
        response = {"id": "synthetic-response", "model": model, "created": int(time.time()), "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": json.dumps(take)}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 64, "completion_tokens": 32, "total_tokens": 96}}
        data = json.dumps(response).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--launcher", type=Path, required=True)
    args.add_argument("--daemon", type=Path, required=True)
    args.add_argument("--receipt", type=Path, required=True)
    args = args.parse_args()
    with tempfile.TemporaryDirectory(prefix="permagent-council-", dir="/private/tmp") as scratch, ThreadingHTTPServer(("127.0.0.1", 0), ChairAndMembers) as provider:
        provider.calls = []
        thread = threading.Thread(target=provider.serve_forever, daemon=True)
        thread.start()
        root = Path(scratch)
        home, project = root / "home", root / "project"
        home.mkdir()
        project.mkdir()
        app_port = free_port()
        base = f"http://127.0.0.1:{app_port}"
        policy = make_sandbox(root, root, app_port, provider.server_port)
        env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8", "HOME": str(home), "TMPDIR": scratch,
               "PERMAGENT_PATH_ROOT": str(home), "PERMAGENT_DISABLE_KEYRING": "1", "GOOSE_TELEMETRY_ENABLED": "false"}
        worker = None
        token = None

        def start():
            nonlocal worker, token
            with (root / "log").open("ab") as out:
                worker = subprocess.Popen(["/usr/bin/sandbox-exec", "-f", policy, args.launcher, "agent", "--host", "127.0.0.1", "--port", str(app_port)],
                                          cwd=root, env=env, stdout=out, stderr=subprocess.STDOUT, start_new_session=True)
            for _ in range(180):
                if worker.poll() is not None:
                    raise RuntimeError("Council fixture daemon exited")
                try:
                    token = json.loads((home / "secrets/daemon_token.json").read_text())["token"]
                    if request(base, "/status", token, timeout=2)[0] == 200:
                        return
                except (OSError, ValueError):
                    pass
                time.sleep(0.25)
            raise TimeoutError("Council fixture could not start the daemon")

        def api(path, method="GET", body=None, expected=(200,)):
            status, value = request(base, path, token, method, body, timeout=40)
            if status not in expected:
                raise RuntimeError(f"{method} {path}: HTTP {status} {str(value)[:540]}")
            return value

        try:
            start()
            provider.project_id = api("/api/projects", "POST", {"name": "Release rehearsal", "slug": "release-rehearsal", "tags": ["roadmap_paused"], "rootPath": str(project)}, (200, 201))["id"]
            seats = {}
            for label in ("a", "b"):
                model = "seat-" + label
                conf = {"engine": "openai_compatible", "display_name": "Rehearsal " + label.upper(), "requires_auth": False, "api_key": "",
                        "api_url": f"http://127.0.0.1:{provider.server_port}/v1", "models": [model], "cost_tier": "local_free", "supports_streaming": False}
                seats[api("/config/custom-providers", "POST", conf)["provider_name"]] = model
            chair = next(iter(seats))
            api("/config/model-route", "POST", {"role": "chat", "provider": chair, "model": seats[chair]})
            roster = api("/api/council/members")["seats"]
            selected = api("/api/council/members", "PUT", {"exclude": [s["provider"] for s in roster if s["provider"] not in seats]})["seats"]
            assert {s["provider"] for s in selected if s["configured"] and not s["excluded"] and not s["cli_or_acp"]} == set(seats)
            session = api("/agent/start", "POST", {"working_dir": str(project)})["id"]
            question = {"question": "Which release rehearsal should we do first?", "session_id": session, "approved": False}
            api("/api/council/convene", "POST", question, (422,))
            assert not provider.calls
            result = api("/api/council/convene", "POST", {**question, "approved": True}, (202,))
            assert result["accepted"]
            for _ in range(120):
                latest = api("/api/council/latest")
                if latest.get("session"):
                    break
                time.sleep(0.25)
            assert latest["session"] and latest["session"]["status"] == "complete", (latest.get("session", {}) or {}).get("status")
            report = latest["report"]
            assert report and VERDICT in report["markdown"] and report["actions"][0]["title"] == TITLE
            assert len(latest["positions"]) == 4 and all(p["status"] == "ok" for p in latest["positions"])
            assert latest["openActions"] == 1
            choices = api("/api/decisions")
            if isinstance(choices, dict):
                choices = choices["items"]
            decision = next(d for d in choices if d.get("kind") == "council_action")
            assert decision["payload"]["title"] == TITLE and decision["project_id"] == provider.project_id
            assert decision["payload"]["session_id"] == latest["session"]["id"]
            stop_group(worker)
            start()
            detail = api("/api/council/" + latest["session"]["id"])
            assert detail["report"]["markdown"] == report["markdown"] and len(detail["positions"]) == 4
            assert api("/api/council/latest")["openActions"] == 1
            after = next(item for item in api("/api/decisions")["items"] if item["id"] == decision["id"])
            assert after["payload"] == decision["payload"] and after["status"] == "open"
            assert Counter(phase for _, phase in provider.calls) == {"first opinion": 2, "response to peers": 2, "chair report": 1}
            args.receipt.write_text(json.dumps({"candidateDaemonSha256": sha_file(args.daemon), "provider": "two configured zero-fee custom seats, scripted loopback completions",
                "unapprovedProviderCalls": 0, "approvedRoute": "POST /api/council/convene", "seatCount": len(seats),
                "calls": dict(Counter(phase for _, phase in provider.calls)), "positions": len(detail["positions"]),
                "headline": report["headline"], "verdict": VERDICT, "inboxAction": TITLE,
                "projectLinked": True, "durableReportAndOpenActionAfterRestart": True, "publications": 0}, indent=2) + "\n")
        finally:
            stop_group(worker)
            provider.shutdown()
            thread.join(timeout=3)


if __name__ == "__main__":
    main()
