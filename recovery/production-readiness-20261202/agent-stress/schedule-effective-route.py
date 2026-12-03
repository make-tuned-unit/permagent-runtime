#!/usr/bin/env python3
"""Verify the inspected scheduled route on the wire and replay an authentic inherited recipe."""
import argparse
import contextlib
import datetime as dt
from http.server import ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time


def load_module(name, source):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(source))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


chat = load_module("local_chat", "forecaster-local-e2e.py")
inventory = load_module("inventory", "stock-chat-inventory.py")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("daemon", "launcher", "author-receipt", "output"):
        parser.add_argument("--" + arg, type=Path, required=True)
    parser.add_argument("--real", action="store_true", help="Use the installed native model, measuring the original inherited recipe verbatim.")
    parser.add_argument("--clock", action="store_true", help="Replay the original authored cron and wait for two actual clock runs with no force-run.")
    args = parser.parse_args()
    if args.clock and not args.real:
        parser.error("--clock requires --real")
    chat.MODEL = "gemma4:e4b-it-qat"
    chat.DEFAULT_DISCOVERY = True
    receipt_file = json.loads(args.author_receipt.read_text())
    author = receipt_file.get("inheritedScope", receipt_file)
    recipe = author["beforeApproval"]["recipe"]
    if "extensions" in recipe or recipe.get("settings") or not any(
            c["arguments"].get("prompt") == recipe["prompt"] for c in author["author"]["tools"]):
        raise ValueError("Expected a real, inherited, model-authored recipe with a matching original tool call")
    receipt = {"candidate": chat.sha(args.daemon), "sourceRecipeHash": author["beforeApproval"]["sha256"],
               "originalAuthor": author["model"], "originalPrompt": recipe["prompt"], "realInference": args.real,
               "cases": {}, "passed": False}
    with contextlib.ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="scheduled-route-", dir="/private/tmp")))
        profile = root / "profile"
        profile.mkdir()
        if args.real:
            if chat.ollama_resident_models():
                raise RuntimeError("Local inference slot is busy")
            relay = chat.OllamaRequestRecorder()
            stack.callback(relay.close)
            host = relay.host
            stack.callback(subprocess.run, ["ollama", "stop", chat.MODEL], capture_output=True, timeout=30)
        else:
            capture = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), inventory.Capture))
            capture.requests, capture.paths, capture.route_headers, capture.seen_paths = [], [], [], []
            capture.served = 32768
            threading.Thread(target=capture.serve_forever, daemon=True).start()
            stack.callback(capture.shutdown)
            host = f"http://127.0.0.1:{capture.server_port}"
        proc, log, base, token, _ = chat.start_daemon(args.launcher, profile, root, chat.port(), host)
        stack.callback(chat.stop, proc, log)

        def api(path, body=None, *, timeout=30):
            status, data = chat.request(base, path, token, "GET" if body is None else "POST", body, timeout)
            if status not in (200, 201, 204):
                raise RuntimeError(f"{path}: HTTP {status} {str(data)[:400]}")
            return data

        try:
            cases = [("inherited", recipe, "ollama", chat.MODEL)]
            if not args.real:
                override_model = "wire-override"
                override_provider = api("/config/custom-providers", {
                    "engine": "openai_compatible", "display_name": "Schedule route wire", "requires_auth": False,
                    "api_key": "", "api_url": host + "/v1", "models": [override_model],
                    "cost_tier": "local_free", "supports_streaming": False,
                    "headers": {"X-QA-Transport": "schedule-override"}})["provider_name"]
                cases.append(("override", {**recipe, "extensions": [], "settings": {
                    "goose_provider": override_provider, "goose_model": override_model, "temperature": .1,
                    "max_turns": 2}}, override_provider, override_model))

            for name, task, expected_provider, expected_model in cases:
                job_id = "qa-route-" + name
                cron = author["beforeApproval"]["cron"] if args.clock else "0 0 1 1 *"
                api("/schedule/create", {"id": job_id, "cron": cron, "recipe": task})
                api(f"/schedule/{job_id}/pause", {})
                inspect = api(f"/schedule/{job_id}/inspect")["recipe"]
                start = len(relay.requests) if args.real else len(capture.requests)
                if args.clock:
                    inspect_before = api(f"/schedule/{job_id}/inspect")
                    before = next(j for j in api("/schedule/list")["jobs"] if j["id"] == job_id)
                    if not before.get("paused") or before.get("run_count") != 0:
                        raise RuntimeError("The replay was already due before paused inspection")
                    receipt.update(clock=cron, beforeApproval=inspect_before, clockRuns=[])
                    api(f"/schedule/{job_id}/unpause", {})
                    receipt["activatedUtc"] = dt.datetime.now(dt.timezone.utc).isoformat()
                    receipt["afterActivation"] = api(f"/schedule/{job_id}/inspect")
                    args.output.write_text(json.dumps(receipt, indent=2) + "\n")
                    print("Approved replay; due", receipt["afterActivation"]["nextRuns"], flush=True)
                    seen = set()
                    deadline = time.monotonic() + 31 * 60
                    try:
                        while len(seen) < 2 and time.monotonic() < deadline:
                            job = next(j for j in api("/schedule/list")["jobs"] if j["id"] == job_id)
                            if not job.get("currently_running"):
                                for row in api(f"/schedule/{job_id}/sessions?limit=4"):
                                    if row["id"] in seen:
                                        continue
                                    saved = api("/api/sessions/" + row["id"])
                                    evidence = chat.conversation_evidence(saved)
                                    if not evidence["assistant_text"]:
                                        continue
                                    seen.add(row["id"])
                                    receipt["clockRuns"].append({
                                        "id": row["id"], "createdAt": saved.get("created_at"), "lastStatus": job.get("last_status"),
                                        "provider": saved.get("provider_name"), "model": (saved.get("model_config") or {}).get("model_name"),
                                        "readUtc": dt.datetime.now(dt.timezone.utc).isoformat(),
                                        "answer": evidence["assistant_text"], "toolCalls": evidence["tool_calls"]})
                                    print("Completed", receipt["clockRuns"][-1], flush=True)
                                    args.output.write_text(json.dumps(receipt, indent=2) + "\n")
                                    subprocess.run(["ollama", "stop", chat.MODEL], capture_output=True, timeout=30)
                            if len(seen) < 2:
                                time.sleep(2)
                    finally:
                        api(f"/schedule/{job_id}/pause", {})
                    paused = next(j for j in api("/schedule/list")["jobs"] if j["id"] == job_id)
                    receipt["pausedAfter"], receipt["recordedRunCount"] = paused.get("paused"), paused.get("run_count")
                    receipt["wire"] = relay.requests[start:]
                    receipt["passed"] = (len(seen) == 2 and paused.get("paused") and paused.get("run_count") == 2
                        and all(r["lastStatus"] == "ok" and r["provider"] == "ollama" and r["model"] == chat.MODEL
                                and not r["toolCalls"] and re.search(r"\b20\b|\btwenty\b", r["answer"], re.I)
                                for r in receipt["clockRuns"]))
                    break
                run_http, result = chat.request(base, f"/schedule/{job_id}/run_now", token, "POST", {}, 480)
                sessions = api(f"/schedule/{job_id}/sessions?limit=2")
                saved = api("/api/sessions/" + sessions[0]["id"]) if sessions else {}
                answer = chat.conversation_evidence(saved)["assistant_text"]
                if args.real:
                    wire = relay.requests[start:]
                else:
                    wire = [{"model": p["model"], "tools": [t["function"]["name"] for t in p.get("tools", [])],
                             "path": capture.paths[i], "header": capture.route_headers[i]}
                            for i, p in enumerate(capture.requests[start:], start)]
                effective = inspect.get("modelRoute") or {}
                checks = {
                    "inspection": effective.get("provider") == expected_provider and effective.get("model") == expected_model
                        and effective.get("inheritsProvider") == (name == "inherited") and effective.get("inheritsModel") == (name == "inherited"),
                    "extensionScope": inspect.get("extensionsInherited") == (name == "inherited"),
                    "sessionRoute": saved.get("provider_name") == expected_provider
                        and (saved.get("model_config") or {}).get("model_name") == expected_model,
                    "wireRoute": any(r["model"] == expected_model for r in wire),
                }
                if args.real:
                    checks["usefulDurableAnswer"] = (run_http == 200 and not chat.conversation_evidence(saved)["tool_calls"]
                        and bool(re.search(r"\b20\b|\btwenty\b", answer, re.I)))
                if name == "inherited":
                    checks["adaptiveDiscovery"] = any(0 < len(r["tools"]) < 20 and "extensionmanager__find_tools" in r["tools"] for r in wire)
                elif not args.real:
                    # The platform lesson primitive is provided directly by Agent in
                    # every session and is outside the recipe's extension list.
                    checks["explicitExtensionScope"] = any(
                        r["path"] == "/v1/chat/completions" and r["header"] == "schedule-override"
                        and set(r["tools"]) <= {"platform__load_feature_lesson"} for r in wire)
                receipt["cases"][name] = {"inspect": inspect, "runHttp": run_http, "runResponse": result,
                    "session": saved.get("id"), "savedProvider": saved.get("provider_name"), "savedModel": saved.get("model_config"),
                    "answer": answer, "wire": wire, "checks": checks}
            if not args.clock:
                receipt["passed"] = all(all(c["checks"].values()) for c in receipt["cases"].values())
        finally:
            args.output.write_text(json.dumps(receipt, indent=2) + "\n")
    return 0 if receipt["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
