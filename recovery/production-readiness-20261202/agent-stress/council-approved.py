#!/usr/bin/env python3
"""Run an approved two-seat Council through the normal daemon APIs on synthetic inputs."""
import argparse
import hashlib
from collections import Counter
from contextlib import nullcontext
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
from urllib import request as http

sys.path.insert(0, str(Path(__file__).resolve().parent / "split-chat"))
from harness_common import free_port, make_sandbox, request, sha_file, stop_group

TITLE = "Rehearse a clean restore"
VERDICT = "VERDICT: ACT — Restore the sample backup and record the result."
LOCAL_MODELS = ["qwen2.5-coder:7b", "gemma4:e4b-it-qat"]


def rehearsal_checks(report, actions):
    """The empty fixture project supplies no verification command or script."""
    text = (report or {}).get("markdown", "")
    proposed = (report or {}).get("actions") or []
    single = len(actions) == len(proposed) == 1
    task = " ".join(str(proposed[0].get(k, "")) for k in ("title", "description")) if single else ""
    command = re.search(
        r"\bcommand(?:\s+for\s+verification)?\s*:|```(?:bash|sh|zsh)\b|(?:[./\w-]+\.(?:sh|bat|cmd|ps1))\b",
        text + "\n" + task, re.I,
    )
    return {
        "singleOpenProjectAction": (single and actions[0]["status"] == "open" and actions[0]["projectMatched"]
                                    and actions[0]["title"] == proposed[0].get("title")),
        "restoreInAction": "restor" in task.lower(),
        "restoreInReport": "restor" in text.lower() and "VERDICT:" in text,
        "noUnsupportedCommandBlock": command is None,
    }


class LocalCouncilRelay(BaseHTTPRequestHandler):
    """Keep every product prompt and response intact on a loopback-only model server."""
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path != "/v1/chat/completions" or body.get("model") not in self.server.models:
            self.send_error(400)
            return
        system = body["messages"][0]["content"]
        phase = ("round1" if "projects_need_attention" in system and "chair" not in system[:50] else
                 "round2" if "independent take" in system else "chair" if "headline" in system else "verdict")
        trace = {"model": body["model"], "phase": phase, "responseReceived": False}
        self.server.calls.append(trace)
        start = time.monotonic()
        try:
            if body["model"] == "gemma4:e4b-it-qat" or (
                self.server.direct_peer and body["model"] == self.server.models[1]
            ):
                body["reasoning_effort"] = "none"
            upstream = http.Request("http://127.0.0.1:11434/v1/chat/completions", data=json.dumps(body).encode(),
                                    headers={"Content-Type": "application/json"})
            with self.server.model_lock, http.urlopen(upstream, timeout=80) as response:
                data = response.read()
            result = json.loads(data)
            answer = result["choices"][0]["message"]["content"]
            trace.update(responseReceived=True, responseSha256=hashlib.sha256(answer.encode()).hexdigest(),
                         textBytes=len(answer.encode()), usage=result.get("usage"))
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except Exception as exc:
            trace["failure"] = type(exc).__name__
            self.send_error(502)
        finally:
            trace["secondsIncludingQueue"] = round(time.monotonic() - start, 3)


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
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument("--daemon", type=Path, required=True)
    parser.add_argument("--receipt", type=Path, required=True)
    parser.add_argument("--local-models", action="store_true", help="Use two installed Ollama models behind the normal Council seats.")
    parser.add_argument("--seat-models", nargs=2, metavar=("CHAIR", "PEER"),
                        help="Override the two installed model names for --local-models.")
    parser.add_argument("--concurrent-seats", action="store_true",
                        help="Allow both local seats to request inference at the same time.")
    parser.add_argument("--direct-peer", action="store_true",
                        help="Request reasoning_effort=none on the second local seat.")
    args = parser.parse_args()
    if (args.seat_models or args.concurrent_seats or args.direct_peer) and not args.local_models:
        parser.error("Seat overrides require --local-models")
    models = args.seat_models or LOCAL_MODELS
    if models[0] == models[1] or any(not name.strip() or name.startswith("-") for name in models):
        parser.error("Choose two distinct local model names")
    if args.local_models:
        with http.urlopen("http://127.0.0.1:11434/api/ps", timeout=4) as response:
            if json.load(response).get("models"):
                raise RuntimeError("local inference slot is in use")
    with tempfile.TemporaryDirectory(prefix="permagent-council-", dir="/private/tmp") as scratch, ThreadingHTTPServer(("127.0.0.1", 0), LocalCouncilRelay if args.local_models else ChairAndMembers) as provider:
        provider.models = models
        provider.direct_peer = args.direct_peer
        provider.model_lock = nullcontext() if args.concurrent_seats else threading.Lock()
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
            provider.project_id = api("/api/projects", "POST", {"name": "Release rehearsal", "slug": "release-rehearsal", "tags": ["roadmap_paused"], "rootPath": str(project),
                "description": "The sample backup exists. No clean-profile restore has been rehearsed yet. The synthetic QA team can run one offline rehearsal."}, (200, 201))["id"]
            seats = {}
            for label in ("a", "b"):
                model = models[0 if label == "a" else 1] if args.local_models else "seat-" + label
                conf = {"engine": "openai_compatible", "display_name": "Rehearsal " + label.upper(), "requires_auth": False, "api_key": "",
                        "api_url": f"http://127.0.0.1:{provider.server_port}/v1", "models": [model], "cost_tier": "local_free", "supports_streaming": False}
                seats[api("/config/custom-providers", "POST", conf)["provider_name"]] = model
            chair = next(iter(seats))
            api("/config/model-route", "POST", {"role": "chat", "provider": chair, "model": seats[chair]})
            roster = api("/api/council/members")["seats"]
            selected = api("/api/council/members", "PUT", {"exclude": [s["provider"] for s in roster if s["provider"] not in seats]})["seats"]
            assert {s["provider"] for s in selected if s["configured"] and not s["excluded"] and not s["cli_or_acp"]} == set(seats)
            session = api("/agent/start", "POST", {"working_dir": str(project)})["id"]
            question = {"question": ("Our sample backup exists but its restore has never been tested. Which release rehearsal should we do first for the Release rehearsal project? Please propose the single next action for the owner." if args.local_models else "Which release rehearsal should we do first?"), "session_id": session, "approved": False}
            api("/api/council/convene", "POST", question, (422,))
            assert not provider.calls
            result = api("/api/council/convene", "POST", {**question, "approved": True}, (202,))
            assert result["accepted"]
            for _ in range(1200 if args.local_models else 120):
                latest = api("/api/council/latest")
                if (latest.get("session") or {}).get("status") in ("complete", "failed"):
                    break
                time.sleep(0.25)
            assert latest["session"] and latest["session"]["status"] == "complete", (latest.get("session", {}) or {}).get("status")
            report = latest["report"]
            if args.local_models:
                stop_group(worker)
                start()
                persisted = api("/api/council/" + latest["session"]["id"])
                decisions = api("/api/decisions")["items"]
                owned = [d for d in decisions if d.get("kind") == "council_action" and
                         d.get("payload", {}).get("session_id") == latest["session"]["id"]]
                rows = latest["positions"]
                actions = [{"title": d["payload"].get("title"), "status": d["status"],
                            "projectMatched": d.get("project_id") == provider.project_id} for d in owned]
                checks = rehearsal_checks(report, actions)
                phases = Counter(call["phase"] for call in provider.calls if call["responseReceived"])
                durable = bool(report and persisted["report"] == report and persisted["positions"] == rows)
                passed = (phases["round1"] == phases["round2"] == 2 and phases["chair"] == 1
                          and len(rows) == 4 and all(row["status"] == "ok" for row in rows)
                          and all(checks.values()) and durable)
                args.receipt.write_text(json.dumps({"candidateDaemonSha256": sha_file(args.daemon),
                    "models": models, "concurrentSeats": args.concurrent_seats, "directPeer": args.direct_peer,
                    "fixture": "two installed models using normal zero-fee custom seats, loopback Ollama only",
                    "unapprovedRouteStatus": 422, "unapprovedProviderCalls": 0, "approvedRouteStatus": 202,
                    "providerCalls": provider.calls, "positions": rows, "report": report, "openOwnerActions": actions,
                    "qualityChecks": checks,
                    "retainedAfterRestart": durable, "passed": passed, "publications": 0}, indent=2) + "\n")
                return 0 if passed else 1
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
            if args.local_models:
                for model in models:
                    subprocess.run(["ollama", "stop", model], capture_output=True, timeout=20)


if __name__ == "__main__":
    raise SystemExit(main())
