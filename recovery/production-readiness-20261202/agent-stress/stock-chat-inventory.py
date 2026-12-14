#!/usr/bin/env python3
"""Measure the first stock desktop Chat request on a local recording endpoint."""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import re
import tempfile
import threading
import time
import uuid

spec = importlib.util.spec_from_file_location("local_chat", Path(__file__).with_name("forecaster-local-e2e.py"))
chat = importlib.util.module_from_spec(spec)
spec.loader.exec_module(chat)


class Capture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_data(self, value, mime="application/json"):
        data = value if isinstance(value, bytes) else json.dumps(value).encode() + b"\n"
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/api/tags":
            return self.send_data({"models": [{"name": chat.MODEL, "model": chat.MODEL, "size": 1, "digest": "fixture"}]})
        if self.path == "/api/ps":
            return self.send_data({"models": []})
        self.send_error(404)

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.seen_paths.append(self.path)
        if self.path == "/api/show":
            return self.send_data({"model_info": {"fixture.context_length": 131072}, "capabilities": ["tools", "completion"],
                                   "parameters": f"num_ctx {self.server.served}"})
        if self.path not in ("/api/chat", "/v1/chat/completions", "/changed/v1/chat/completions"):
            self.send_error(404)
            return
        self.server.requests.append(payload)
        self.server.paths.append(self.path)
        self.server.route_headers.append(self.headers.get("X-QA-Transport"))
        if self.path == "/api/chat":
            frame = {"model": payload["model"], "created_at": "2026-12-03T12:00:00Z",
                     "message": {"role": "assistant", "content": "Inventory captured."}, "done": False}
            final = dict(frame, done=True, done_reason="stop", prompt_eval_count=1, eval_count=1)
            if payload.get("stream", True):
                final["message"] = {"role": "assistant", "content": ""}
                rows = [json.dumps(block) for block in (frame, final)]
                return self.send_data(("\n".join(rows) + "\n").encode(), "application/x-ndjson")
            return self.send_data(final)
        if payload.get("stream"):
            first = {"id": "wire", "object": "chat.completion.chunk", "created": 1, "model": payload["model"],
                     "choices": [{"index": 0, "delta": {"role": "assistant", "content": "Inventory captured."},
                                  "finish_reason": None}]}
            last = dict(first, choices=[{"index": 0, "delta": {}, "finish_reason": "stop"}])
            chunks = "".join("data: " + json.dumps(part) + "\n\n" for part in (first, last))
            return self.send_data((chunks + "data: [DONE]\n\n").encode(), "text/event-stream")
        self.send_data({"id": "inventory-only", "object": "chat.completion", "model": payload["model"],
                 "choices": [{"index": 0, "message": {"role": "assistant", "content": "Inventory captured."},
                              "finish_reason": "stop"}]})


def summarize(payload):
    system = []
    for msg in payload["messages"]:
        if msg["role"] == "system":
            content = msg["content"]
            system.extend([content] if isinstance(content, str) else [b["text"] for b in content if b.get("text")])
    prompt = "\n".join(system)
    heading, sections = "(initial)", {}
    for line in prompt.splitlines():
        if re.match(r"^#{1,2} ", line):
            heading = line[:100]
        sections[heading] = sections.get(heading, 0) + len(line.encode()) + 1
    tools = payload.get("tools", [])
    return {"tool_count": len(tools), "tool_bytes": sum(len(json.dumps(t).encode()) for t in tools),
            "system_bytes": len(prompt.encode()), "sections": sorted(sections.items(), key=lambda x: -x[1])[:25],
            "tool_names": [t["function"]["name"] for t in tools]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--launcher", required=True, type=Path)
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--config", choices=("stock", "explicit", "wildcard", "disabled"), default="stock")
    parser.add_argument("--context", type=int, default=32768)
    parser.add_argument("--native-window", type=int, help="Use the Ollama transport and advertise this served Modelfile window.")
    parser.add_argument("--rotate-endpoint", action="store_true", help="Update the custom provider endpoint and header between two turns of the same session.")
    args = parser.parse_args()
    chat.DEFAULT_DISCOVERY, chat.REQUESTED_CONTEXT, chat.MODEL = True, args.context, "gemma4:e4b-it-qat"
    with tempfile.TemporaryDirectory(prefix="forecaster-stock-inventory-", dir="/private/tmp") as tmp, ThreadingHTTPServer(
            ("127.0.0.1", 0), Capture) as capture:
        capture.requests, capture.paths, capture.route_headers, capture.seen_paths = [], [], [], []
        capture.served = args.native_window
        threading.Thread(target=capture.serve_forever, daemon=True).start()
        root = Path(tmp)
        profile, project = root / "profile", root / "project"
        profile.mkdir()
        project.mkdir()
        provider = f"http://127.0.0.1:{capture.server_port}"
        proc, log, base, token, _ = chat.start_daemon(args.launcher, profile, root, chat.port(), provider)
        try:
            def post(path, data):
                status, obj = chat.request(base, path, token, "POST", data)
                if status not in (200, 201):
                    raise RuntimeError(f"{path} returned {status}")
                return obj
            config = {"engine": "openai_compatible", "display_name": "Stock inventory",
                "requires_auth": False, "api_key": "", "api_url": provider+"/v1", "models": [chat.MODEL],
                "cost_tier": "local_free", "supports_streaming": False, "headers": {"X-QA-Transport": "initial"}}
            chat.MODEL_PROVIDER = ("ollama" if args.native_window else
                                   post("/config/custom-providers", config)["provider_name"])
            post("/config/model-route", {"role": "chat", "provider": chat.MODEL_PROVIDER, "model": chat.MODEL})
            if args.config == "disabled":
                post("/config/upsert", {"key": "text_chat_tool_tiering", "value": False, "is_secret": False})
            elif args.config in ("explicit", "wildcard"):
                patterns = ["forecaster_series", "forecaster_forecast"] if args.config == "explicit" else ["*"]
                post("/config/upsert", {"key": "text_chat_tool_allowlist", "value": patterns, "is_secret": False})
            project_row = post("/api/projects", {"name": "Inventory", "slug": "inventory", "rootPath": str(project)})
            sid, _, events, saved, surface = chat.one_chat(base, token, project_row,
                "In project inventory, forecast its bound growth series seven daily steps ahead.", profile, required_tools=set())
            # A provider-side refusal can still send tool-free compaction or title requests.
            # Count only the actual tool-bearing desktop request as a stock turn on the wire.
            stock_request = next((payload for payload in capture.requests if payload.get("tools")), None)
            receipt = (summarize(stock_request) if stock_request else {"tool_count": None, "dispatched": False})
            receipt["capturedToolCounts"] = [len(p.get("tools", [])) for p in capture.requests]
            receipt["sessionContextAfterReply"] = (saved.get("model_config") or {}).get("context_limit")
            receipt["terminal"] = events[-1].get("type")
            if args.native_window:
                receipt["modelfileWindow"] = args.native_window
                receipt["nativeRequestContext"] = ((stock_request.get("options") or {}).get("num_ctx") if stock_request else None)
                receipt["reply"] = chat.conversation_evidence(saved)["assistant_text"]
            if args.rotate_endpoint:
                config.update(api_url=provider+"/changed/v1", headers={"X-QA-Transport": "changed"})
                status, _ = chat.request(base, "/config/custom-providers/"+chat.MODEL_PROVIDER, token, "PUT", config)
                if status != 200:
                    raise RuntimeError(f"Custom provider update returned {status}")
                post(f"/sessions/{sid}/reply", {"request_id": str(uuid.uuid4()), "origin": "typed",
                    "user_message": {"role": "user", "created": int(time.time()),
                        "metadata": {"userVisible": True, "agentVisible": True},
                        "content": [{"type":"text", "text":"Capture the updated route."}]}})
                deadline = time.monotonic() + 45
                while time.monotonic() < deadline:
                    _, updated = chat.request(base, "/api/sessions/"+sid, token)
                    messages = updated.get("conversation", [])
                    has_second_user = any(m.get("role") == "user" and any(
                        c.get("text") == "Capture the updated route." for c in m.get("content", []))
                        for m in messages)
                    if has_second_user and chat.conversation_evidence(updated)["assistant_text"]:
                        break
                    time.sleep(.1)
                else:
                    raise RuntimeError("The second user turn never received a durable answer")
                receipt["rotationAnswer"] = chat.conversation_evidence(updated)["assistant_text"]
                receipt["rotationObservedPaths"] = capture.seen_paths
                receipt["rotation"] = {"paths": capture.paths, "headers": capture.route_headers,
                    "passed": capture.paths == ["/v1/chat/completions", "/changed/v1/chat/completions"]
                           and capture.route_headers == ["initial", "changed"]}
            receipt.update(config=args.config, context=args.context, candidateDaemonSha256=chat.sha(args.daemon), catalog_count=len(surface["tools"]),
                           stockExtensions=len(surface["persisted_session_extensions"]),
                           purpose="Stock desktop builder through a recording loopback transport. No model inference.")
            args.output.write_text(json.dumps(receipt, indent=2)+"\n")
        finally:
            chat.stop(proc, log)
            capture.shutdown()


if __name__ == "__main__":
    main()
