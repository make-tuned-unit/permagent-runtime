#!/usr/bin/env python3
"""Run a synthetic Guard goal through installed Claude Code and local Ollama only."""
import argparse
import ast
import copy
from collections import Counter
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import runpy
import shlex
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve().parent
daemon = runpy.run_path(str(HERE / "guard-unpaused-unavailable-worker-fixture.py"))
PIN_FILE = "requirements.txt"
PIN = "synthetic-release-fixture==1.1"
PIN_TEST = "test_dependency_pin.py"
MODEL = "gemma4:e4b-it-qat"
MINICPM_MODEL = "hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M"
ALLOWED_MODELS = (MODEL, MINICPM_MODEL)
OLLAMA = "http://127.0.0.1:11434"


def classify_ollama_error(value):
    """Reduce an upstream message to a bounded, non-content diagnostic."""
    text = str(value).lower()
    if any(term in text for term in ("context length", "context window", "context size", "num_ctx", "too many tokens", "prompt is too long")):
        return "context_limit"
    if any(term in text for term in ("payload too large", "request too large", "body too large", "413")):
        return "payload_limit"
    if any(term in text for term in ("tool", "function call", "unsupported schema", "unsupported parameter")):
        return "tool_request_rejected"
    if any(term in text for term in ("model not found", "model is required", "unknown model")):
        return "model_unavailable"
    return "upstream_rejected"


def sanitized_ollama_error_message(raw, scratch):
    """Keep only a short provider error string, with fixture secrets/paths redacted."""
    try:
        parsed = json.loads(raw)
        message = parsed.get("error", parsed.get("message", "")) if isinstance(parsed, dict) else ""
        if isinstance(message, dict):
            message = message.get("message", "")
    except Exception:
        message = ""
    text = str(message).replace(str(scratch), "<scratch>").replace(str(Path.home()), "<home>")
    text = re.sub(r"(?i)authorization\s*[:=]\s*(?:bearer\s+)?[^\s,;]+", "Authorization: <redacted>", text)
    text = re.sub(r"(?i)\b(?:sk-ant|sk)-[A-Za-z0-9_-]{4,}\b", "<redacted-token>", text)
    text = re.sub(r"/private/tmp/permagent-[^\s\"']+", "<scratch-path>", text)
    text = re.sub(r"/Users/[^/\s\"']+", "<home-path>", text)
    text = " ".join(text.split())
    return text[:240]


def request_size_metrics(body):
    """Return sizes only; never retain prompts, tool descriptions, or schemas."""
    system = body.get("system", "")
    if isinstance(system, list):
        system = "".join(str(item.get("text", "")) for item in system if isinstance(item, dict))
    tools = body.get("tools", [])
    tool_fields = {}
    for tool in tools if isinstance(tools, list) else []:
        if not isinstance(tool, dict) or not isinstance(tool.get("name"), str):
            continue
        schema = tool.get("input_schema", {})
        properties = schema.get("properties", {}) if isinstance(schema, dict) else {}
        required = schema.get("required", []) if isinstance(schema, dict) else []
        tool_fields[tool["name"]] = {
            "properties": sorted(str(name) for name in properties) if isinstance(properties, dict) else [],
            "required": sorted(str(name) for name in required) if isinstance(required, list) else [],
        }
    return {
        "requestBytes": len(json.dumps(body, ensure_ascii=False).encode("utf-8")),
        "systemChars": len(str(system)),
        "messageCount": len(body.get("messages", [])) if isinstance(body.get("messages"), list) else 0,
        "toolSchemaBytes": len(json.dumps(tools, ensure_ascii=False).encode("utf-8")),
        "toolFields": tool_fields,
    }


def compact_local_messages_request(body):
    """Trim Claude Code boilerplate/schema for the installed 4K local model."""
    compact = copy.deepcopy(body)
    system = compact.get("system", "")
    if isinstance(system, list):
        system = "".join(str(item.get("text", "")) for item in system if isinstance(item, dict))
    system = str(system)
    if len(system) > 2600:
        compact["system"] = system[:1000] + "\n[Middle of generic CLI system instructions omitted for local context budget.]\n" + system[-1400:]
    else:
        compact["system"] = system

    compact_tools = []
    for tool in compact.get("tools", []):
        if not isinstance(tool, dict):
            continue
        name = tool.get("name")
        if name == "Read":
            compact_tools.append({
                "name": "Read",
                "description": "Read one allowed file in the synthetic project.",
                "input_schema": {"type": "object", "properties": {
                    "file_path": {"type": "string", "description": "Project-relative file path."}},
                    "required": ["file_path"], "additionalProperties": False},
            })
        elif name == "Write":
            compact_tools.append({
                "name": "Write",
                "description": "Write full file contents to an allowed synthetic project file.",
                "input_schema": {"type": "object", "properties": {
                    "file_path": {"type": "string", "description": "Project-relative file path."},
                    "content": {"type": "string", "description": "Complete replacement file contents."}},
                    "required": ["file_path", "content"], "additionalProperties": False},
            })
    compact["tools"] = compact_tools
    if isinstance(compact.get("max_tokens"), int):
        compact["max_tokens"] = min(compact["max_tokens"], 512)
    return compact


def git(project, *args):
    return subprocess.check_output(["/usr/bin/git", "-C", str(project), *args], text=True).strip()


def test_source_checks_expected_pin(source):
    """Inspect the synthetic test syntax without importing or executing it."""
    if len(source.encode()) > 128_000:
        return False
    try:
        module = ast.parse(source)
    except (SyntaxError, ValueError):
        return False
    candidates = []
    for node in ast.walk(module):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test_"):
            candidates.append(node)
    constants = {node.value for node in ast.walk(module)
                     if isinstance(node, ast.Constant) and isinstance(node.value, str)}
    for test in candidates:
        has_assertion = any(isinstance(node, ast.Assert) or
                            (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                             and node.func.attr.startswith("assert"))
                            for node in ast.walk(test))
        if PIN in constants and PIN_FILE in constants and has_assertion:
            return True
    return False


class LocalOllamaMessagesProxy(BaseHTTPRequestHandler):
    """Expose only the Messages API and pin every generation to local Gemma."""
    def log_message(self, *_):
        pass

    def _json(self, status, payload):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _worker_tree(self):
        try:
            rows = git(self.server.project, "worktree", "list", "--porcelain").splitlines()
        except Exception:
            return None
        root = self.server.scratch.resolve()
        trees = [Path(line.removeprefix("worktree ")).resolve()
                 for line in rows if line.startswith("worktree ")]
        matches = [tree for tree in trees if tree != self.server.project.resolve()
                   and tree.parent == root / ".permagent-goal-worktrees"
                   and tree.is_dir()]
        return matches[0] if len(matches) == 1 else None

    def _validate_tool_input(self, name, arguments):
        tree = self._worker_tree()
        if tree is None or name not in {"Read", "Write"}:
            return None
        path_value = arguments.get("file_path")
        if not isinstance(path_value, str) or not path_value:
            return None
        target = Path(path_value)
        if not target.is_absolute():
            target = tree / target
        target = target.resolve()
        if target.parent != tree.resolve() or target.name not in {
            "README.md", PIN_FILE, PIN_TEST,
        }:
            return None
        if name == "Write" and target.name not in {PIN_FILE, PIN_TEST}:
            return None
        return target.name

    def do_POST(self):
        path = urlsplit(self.path).path
        if path not in ("/v1/messages", "/v1/messages/count_tokens"):
            self._json(404, {"error": {"type": "not_found", "message": "only Messages API routes are available"}})
            return
        try:
            size = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return self._json(400, {"error": {"type": "invalid_request_error", "message": "invalid content length"}})
        if not 0 < size <= 2_000_000:
            return self._json(413, {"error": {"type": "invalid_request_error", "message": "request exceeds fixture limit"}})
        try:
            body = json.loads(self.rfile.read(size))
        except Exception:
            return self._json(400, {"error": {"type": "invalid_request_error", "message": "invalid JSON"}})
        if not isinstance(body, dict):
            return self._json(400, {"error": {"type": "invalid_request_error", "message": "object required"}})
        if path.endswith("count_tokens"):
            # Ollama's Anthropic compatibility layer has varied in support for
            # this endpoint. Return a conservative local estimate; generation
            # still goes through the installed local model below.
            estimate = max(1, (len(json.dumps(body, ensure_ascii=False)) + 3) // 4)
            self.server.calls.append({"route": "count_tokens", "model": self.server.model})
            return self._json(200, {"input_tokens": estimate})
        tools = [tool for tool in body.get("tools", [])
                 if isinstance(tool, dict) and tool.get("name") in {"Read", "Write"}]
        names = [tool.get("name") for tool in tools]
        if not {"Read", "Write"}.issubset(set(names)):
            return self._json(502, {"error": {"type": "local_fixture_error", "message": "expected local file tools are unavailable"}})
        body["tools"] = tools
        original_metrics = request_size_metrics(body)
        incoming = str(body.get("model", "unspecified"))[:100]
        body["model"] = self.server.model
        body["stream"] = True
        body = compact_local_messages_request(body)
        payload = json.dumps(body).encode()
        if len(payload) > 2_000_000:
            return self._json(413, {"error": {"type": "invalid_request_error", "message": "forwarded request exceeds fixture limit"}})
        compact_metrics = request_size_metrics(body)
        self.server.calls.append({"route": "messages", "model": self.server.model,
                                  "clientModelAlias": incoming, "stream": True,
                                  "toolNames": sorted(str(name) for name in names),
                                  "originalMetrics": original_metrics,
                                  "localRequestMetrics": compact_metrics})
        request = Request(self.server.ollama_url + "/v1/messages", data=payload,
                          headers={"Content-Type": "application/json", "Accept": "text/event-stream"})
        try:
            with urlopen(request, timeout=300) as upstream:
                self.send_response(upstream.status)
                content_type = upstream.headers.get("Content-Type", "text/event-stream")
                self.send_header("Content-Type", content_type)
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "close")
                self.end_headers()
                total = 0
                tool_blocks = {}
                while True:
                    line = upstream.readline(1_000_000)
                    if not line:
                        break
                    total += len(line)
                    if total > 12_000_000:
                        break
                    if line.startswith(b"data:"):
                        try:
                            event = json.loads(line[5:].strip())
                        except Exception:
                            event = {}
                        event_type = event.get("type") if isinstance(event, dict) else None
                        if event_type == "content_block_start":
                            block = event.get("content_block") or {}
                            if block.get("type") == "tool_use":
                                tool_name = block.get("name")
                                if tool_name not in {"Read", "Write"}:
                                    return
                                tool_blocks[event.get("index")] = {"name": tool_name, "input": ""}
                        elif event_type == "content_block_delta":
                            tool = tool_blocks.get(event.get("index"))
                            if not tool:
                                self.wfile.write(line)
                                self.wfile.flush()
                                continue
                            delta = event.get("delta") or {}
                            if delta.get("type") == "input_json_delta":
                                tool["input"] += str(delta.get("partial_json", ""))
                                if len(tool["input"]) > 128_000:
                                    return
                        elif event_type == "content_block_stop" and event.get("index") in tool_blocks:
                            tool = tool_blocks.pop(event.get("index"))
                            try:
                                arguments = json.loads(tool["input"])
                            except Exception:
                                return
                            safe_name = self._validate_tool_input(tool["name"], arguments)
                            if safe_name is None:
                                return
                            self.server.used_tools.append({"name": tool["name"], "file": safe_name})
                    self.wfile.write(line)
                    self.wfile.flush()
                if tool_blocks:
                    return
        except urllib.error.HTTPError as exc:
            try:
                error_body = exc.read(16_384).decode("utf-8", errors="replace")
            except Exception:
                error_body = ""
            category = classify_ollama_error(error_body)
            safe_message = sanitized_ollama_error_message(error_body, self.server.scratch)
            self.server.upstream_errors.append({"httpStatus": int(exc.code), "category": category,
                                                "responseBytes": len(error_body.encode("utf-8")),
                                                "message": safe_message})
            # Never forward or persist arbitrary upstream text. Status and a
            # small classification are enough for local recovery diagnostics.
            if not self.wfile.closed:
                try:
                    self._json(502, {"error": {"type": "upstream_error",
                                                "message": f"local Ollama returned HTTP {exc.code} ({category}): {safe_message}"}})
                except Exception:
                    pass
        except Exception as exc:
            self.server.upstream_errors.append({"errorType": type(exc).__name__, "category": "transport_or_stream"})
            # Do not return request bodies, model output, headers or local
            # credentials in diagnostics.
            if not self.wfile.closed:
                try:
                    self._json(502, {"error": {"type": "upstream_error", "message": type(exc).__name__}})
                except Exception:
                    pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--launcher", required=True, type=Path)
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--receipt", required=True, type=Path)
    parser.add_argument("--expect-native", choices=("pass",), default="pass")
    parser.add_argument("--keep-scratch", action="store_true")
    parser.add_argument("--ollama-url", default=OLLAMA)
    parser.add_argument("--model", choices=ALLOWED_MODELS, default=MODEL)
    args = parser.parse_args()
    ollama_url = urlsplit(args.ollama_url)
    if (ollama_url.scheme, ollama_url.hostname, ollama_url.port, ollama_url.path) != ("http", "127.0.0.1", 11434, ""):
        raise SystemExit("only the fixed local Ollama endpoint http://127.0.0.1:11434 is allowed")
    try:
        with urlopen(OLLAMA + "/api/tags", timeout=3) as response:
            tags = json.loads(response.read())
        with urlopen(OLLAMA + "/api/ps", timeout=3) as response:
            resident = json.loads(response.read()).get("models", [])
    except Exception as exc:
        raise SystemExit(f"local Ollama preflight failed: {type(exc).__name__}")
    if not any(row.get("name") == args.model for row in tags.get("models", [])):
        raise SystemExit(f"required installed local model is missing: {args.model}")
    if resident:
        raise SystemExit("refusing to compete with a resident local Ollama model; wait for its owner to release it")
    cli = Path(shutil.which("claude") or "claude").resolve(strict=True)
    root = Path(tempfile.mkdtemp(prefix="permagent-claude-roadmap-", dir="/private/tmp"))
    profile, project, binaries = root / "profile", root / "project", root / "bin"
    for directory in (profile, project, binaries):
        directory.mkdir()
    git(project, "init", "-q", "-b", "main")
    git(project, "config", "user.name", "Local QA")
    git(project, "config", "user.email", "qa@example.invalid")
    (project / "README.md").write_text(
        "# Synthetic dependency test fixture\n\n"
        "This repository is a local QA fixture, not a real product or vulnerability. "
        "The supported synthetic replacement for synthetic-release-fixture is version 1.1. "
        "Update the pin in requirements.txt and add a small unittest that asserts the exact pin. "
        "Keep the change limited to those two files.\n"
    )
    (project / PIN_FILE).write_text("synthetic-release-fixture==1.0\n")
    git(project, "add", PIN_FILE)
    git(project, "add", "README.md")
    git(project, "commit", "-qm", "Seed local fixture")
    baseline = git(project, "rev-parse", "HEAD")
    server = ThreadingHTTPServer(("127.0.0.1", 0), LocalOllamaMessagesProxy)
    server.scratch, server.project, server.calls = root, project, []
    server.ollama_url, server.model = OLLAMA, args.model
    server.used_tools, server.upstream_errors = [], []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    safe_path = f"{binaries}:/usr/bin:/bin:/usr/sbin:/sbin"
    (profile / "config.yaml").write_text(f"strix_enabled: false\nGOOSE_SEARCH_PATHS: ['{binaries}']\n")
    policy = root / "loopback.sb"
    policy.write_text(f'''(version 1)
(deny default)
(allow file-read*)
(deny file-read* (subpath "{Path.home()}"))
(allow file-read* (literal "{cli}"))
(allow file-write* (subpath "{root}") (literal "/dev/null"))
(allow process-fork)
(allow process-exec*)
(allow sysctl-read)
(allow mach-lookup)
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc"))
(allow signal)
(allow process-info*)
(allow network-bind (local ip "localhost:{port}"))
(allow network-inbound (local ip "localhost:{port}"))
(allow network-outbound (remote ip "localhost:{port}") (remote ip "localhost:{server.server_port}"))
''')
    worker = binaries / "claude"
    worker.write_text("#!/bin/sh\nunset HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY\nexec /usr/bin/sandbox-exec -f " + shlex.quote(str(policy))
                      + " " + shlex.quote(str(cli)) + ' "$@"\n')
    worker.chmod(0o700)
    env = dict(HOME=str(root), PERMAGENT_PATH_ROOT=str(profile), PERMAGENT_DISABLE_KEYRING="1", TMPDIR=str(root), PATH=safe_path,
               LANG="en_US.UTF-8", GIT_AUTHOR_NAME="Local QA", GIT_COMMITTER_NAME="Local QA",
               GIT_AUTHOR_EMAIL="qa@example.invalid", GIT_COMMITTER_EMAIL="qa@example.invalid",
               CLAUDE_CODE_TMPDIR=str(root), CLAUDE_CONFIG_DIR=str(root / "claude"),
               ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}", ANTHROPIC_API_KEY="sk-ant-fixture-only",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1",
               HTTP_PROXY="http://127.0.0.1:9", HTTPS_PROXY="http://127.0.0.1:9",
               ALL_PROXY="http://127.0.0.1:9", NO_PROXY="localhost,127.0.0.1,::1")
    def start():
        with (root / "daemon.log").open("ab") as log:
            # Keep the daemon outside an outer Seatbelt sandbox so the
            # product's native verifier can create its own stricter child
            # sandbox. It has a fresh HOME/profile, no inherited credentials,
            # keyring disabled, and proxy traffic sent to a closed local port.
            return subprocess.Popen([str(args.launcher),
                                     "agent", "--host", "127.0.0.1", "--port", str(port)],
                                    cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    proc = start()
    meta = {}
    completed = False
    failure_class = None
    try:
        token_path = profile / "secrets" / "daemon_token.json"
        token = daemon["wait_ready"](base, proc, token_path)
        def api(path, payload=None):
            body = None if payload is None else json.dumps(payload).encode()
            req = Request(base + path, data=body, headers={"Authorization": f"Bearer {token}",
                                                            "Content-Type": "application/json"})
            with urlopen(req, timeout=65) as response:
                return json.load(response)
        project_row = api("/api/projects", {"name": "Release check", "slug": "release-check", "rootPath": str(project)})
        path = f'/api/projects/{project_row["id"]}'
        report = {"version": "2.1.0", "runs": [{"tool": {"driver": {"name": "synthetic-pin-review"}},
                  "results": [{"ruleId": "OSV-2026-SYNTHETIC-PIN", "level": "error",
                               "message": {"text": "Synthetic fixture advisory."},
                               "locations": [{"physicalLocation": {"artifactLocation": {"uri": PIN_FILE}}}]}]}]}
        (project / "fixture-report.sarif").write_text(json.dumps(report))
        route = "/guard/passive-source"
        intake = api(path + route, {"path": "fixture-report.sarif"})
        if intake.get("goals_created") != 1:
            raise RuntimeError("expected one automatically queued defensive fixture goal")
        cards = api(path + "/cards?card_type=goal")
        if len(cards) != 1:
            raise RuntimeError("expected exactly one Guard card")
        card = cards[0]
        expected_file, expected_text = PIN_FILE, PIN
        card_path = path + "/cards/" + card["id"]
        deadline = time.monotonic() + 600
        while time.monotonic() < deadline:
            card = api(card_path)
            meta = card.get("metadataJson") or {}
            if meta.get("last_error") and not server.calls:
                raise RuntimeError(f"worker did not start: {meta['last_error']}")
            repeated_errors = Counter((row.get("httpStatus"), row.get("category"))
                                      for row in server.upstream_errors if "httpStatus" in row)
            repeated = next(((status, category, count) for (status, category), count in repeated_errors.items()
                             if status == 400 or count >= 3), None)
            if repeated:
                raise RuntimeError(f"local Ollama repeatedly returned HTTP {repeated[0]} ({repeated[1]})")
            if len([call for call in server.calls if call["route"] == "messages"]) >= 2 and (meta.get("dispatch_evidence") or {}).get("head_commit"):
                if not args.expect_native or meta.get("native_completion_verification"):
                    break
            time.sleep(0.5)
        trees = [Path(s.removeprefix("worktree ")).resolve()
                 for s in git(project, "worktree", "list", "--porcelain").splitlines() if s.startswith("worktree ")]
        matches = [tree for tree in trees if tree != project and tree.is_relative_to(root)
                   and (tree / expected_file).is_file() and (tree / expected_file).read_text() == expected_text + "\n"]
        if len(matches) != 1 or len([call for call in server.calls if call["route"] == "messages"]) < 2:
            raise RuntimeError(f"missing expected worker result (state={meta.get('goal_state')}, calls={len(server.calls)}, matched={len(matches)})")
        if git(project, "rev-parse", "HEAD") != baseline:
            raise RuntimeError("worker wrote to the base checkout")
        written = meta.get("dispatch_evidence") or {}
        if meta.get("budget_task_id") != card["id"] or meta.get("worker_key") != "claude_code":
            raise RuntimeError("worker selection or durable budget attribution did not match this goal")
        if written.get("head_commit") in {None, baseline}:
            raise RuntimeError("no committed worker change reached the goal's evidence panel")
        changed = git(project, "diff", "--name-only", baseline, written["head_commit"]).splitlines()
        intended = sorted([PIN_FILE, PIN_TEST])
        if sorted(changed) != intended:
            raise RuntimeError(f"worker commit included unexpected paths: {changed}")
        with args.daemon.open("rb") as executable:
            digest = hashlib.file_digest(executable, "sha256").hexdigest()
        evidence = {"candidateDaemonSha256": digest,
                    "worker": "claude_code", "binaryVersion": cli.name, "fixture": "installed Claude Code through a loopback Messages proxy to local Ollama",
                    "localModel": args.model, "messagesProxyRequests": server.calls,
                    "modelAuthoredTools": server.used_tools,
                    "installedModelDigest": next(row.get("digest") for row in tags["models"] if row.get("name") == args.model),
                    "initiatingRoute": "/api/projects/{id}" + route,
                    "providerRequests": len([call for call in server.calls if call["route"] == "messages"]),
                    "cardState": meta.get("goal_state"), "workerFile": expected_file, "changedFiles": changed,
                    "workerFileText": expected_text, "budgetPinnedToCard": True,
                    "workerSummary": written.get("worker_summary"), "workerHead": written["head_commit"],
                    "baselineHead": baseline, "mainKeptBaseline": True,
                    "networkBoundary": {
                        "daemon": "fresh HOME/profile, keyring disabled, no inherited credentials, HTTP proxy sink at 127.0.0.1:9; daemon not outer-sandboxed so its native verifier can start the stricter product sandbox",
                        "claudeCli": "Seatbelt confined to the disposable root; outbound loopback only to the daemon fixture and Messages proxy ports",
                        "candidateTests": "executed only by the product's native no-network Guard verifier sandbox",
                        "modelProxy": "fixed 127.0.0.1:11434 Ollama endpoint; no remote URL accepted",
                    },
                    "publications": 0}
        native = meta.get("native_completion_verification")
        if args.expect_native:
            if not native or native.get("expected_head") != written["head_commit"] or not native.get("attempt_id"):
                raise RuntimeError(f"No native verification bound to the observed worker commit (state={meta.get('goal_state')}, last_error={meta.get('last_error')})")
            if args.expect_native == "pass":
                if (native.get("outcome") != "pass" or native.get("exercising_check_count", 0) < 1
                        or native.get("changed_check_count") != 0
                        or any(native.get(key) != written["head_commit"] for key in ("observed_head_before", "observed_head_after"))):
                    raise RuntimeError(f"The native verifier did not accept the exact checked commit: {native}")
            elif native.get("outcome") == "pass" or not native.get("reason"):
                raise RuntimeError("Expected a recorded, explained verification refusal")
        if native:
            evidence["nativeVerification"] = {key: native[key] for key in (
                "source", "outcome", "expected_head", "observed_head_before", "observed_head_after",
                "check_count", "genuine_check_count", "exercising_check_count", "changed_check_count", "reason",
                "checks") if key in native}
        test_source = (matches[0] / PIN_TEST).read_text()
        if (project / PIN_FILE).read_text().strip() != "synthetic-release-fixture==1.0":
            raise RuntimeError("worker changed the base checkout")
        if PIN not in (matches[0] / PIN_FILE).read_text() or not test_source_checks_expected_pin(test_source):
            raise RuntimeError("model did not create the bounded pin change and matching Python test")
        evidence["fixtureRegression"] = {
            "basePin": "1.0 (does not satisfy the synthetic expected pin)",
            "branchTest": "executed only by the product's isolated native verifier",
            "nativeVerifier": "passed the exact committed branch with at least one exercising check",
        }
        evidence["independentProductReview"] = "separate release gate"
        daemon["stop"](proc)
        proc = start()
        token = daemon["wait_ready"](base, proc, token_path)
        reopened = api(card_path)
        evidence["cardStateAfterRestart"] = (reopened.get("metadataJson") or {}).get("goal_state")
        if native and (reopened.get("metadataJson") or {}).get("native_completion_verification") != native:
            raise RuntimeError("goal lost the native verification receipt on restart")
        if (reopened.get("metadataJson") or {}).get("budget_task_id") != card["id"]:
            raise RuntimeError("goal lost its durable budget on restart")
        args.receipt.write_text(json.dumps(evidence, indent=2) + "\n")
        print(json.dumps(evidence, indent=2))
        completed = True
    except KeyboardInterrupt:
        failure_class = "interrupted"
        raise
    except Exception as exc:
        failure_class = type(exc).__name__
        raise
    finally:
        daemon["stop"](proc)
        server.shutdown()
        server.server_close()
        # The preflight refused to start if any model was resident, so this
        # can only unload the one model this fixture selected and loaded.
        try:
            with urlopen(OLLAMA + "/api/ps", timeout=3) as response:
                resident = json.loads(response.read()).get("models", [])
            if any(row.get("name") == args.model for row in resident):
                subprocess.run(["ollama", "stop", args.model], timeout=30,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
        except Exception:
            pass
        if not completed:
            try:
                base_head = git(project, "rev-parse", "HEAD")
                tracked_changes = git(project, "diff", "--name-only", baseline).splitlines()
            except Exception:
                base_head, tracked_changes = None, []
            failure_evidence = {
                "candidateDaemonSha256": hashlib.file_digest(args.daemon.open("rb"), "sha256").hexdigest(),
                "worker": "claude_code",
                "localModel": args.model,
                "fixture": "synthetic local dependency pin and SARIF; no real vulnerability or target",
                "provider": "local Ollama through a loopback-only Messages proxy; no cloud provider or credentials",
                "outcome": "no repair or verification credited",
                "failureClass": failure_class,
                "proxyRequests": server.calls,
                "upstreamErrors": server.upstream_errors,
                "modelAuthoredTools": server.used_tools,
                "baseHeadUnchanged": base_head == baseline,
                "baseTrackedChanges": tracked_changes,
                "cardStateAtLastRead": meta.get("goal_state"),
                "cardLastErrorPresent": bool(meta.get("last_error")),
                "nativeVerification": None,
                "exercisingTests": 0,
                "publications": 0,
                "recovery": "Leave the synthetic goal pending. Retry only after the local Ollama response category is understood; do not treat this diagnostic as a pass.",
                "privatePromptsOrUpstreamBodiesStored": False,
            }
            args.receipt.parent.mkdir(parents=True, exist_ok=True)
            args.receipt.write_text(json.dumps(failure_evidence, indent=2) + "\n")
            print(json.dumps(failure_evidence, indent=2))
        if args.keep_scratch:
            print("Disposable scratch", root)
        else:
            shutil.rmtree(root)


if __name__ == "__main__":
    main()
