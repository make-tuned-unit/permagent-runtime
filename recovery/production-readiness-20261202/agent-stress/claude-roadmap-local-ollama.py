#!/usr/bin/env python3
"""Run a synthetic Guard goal through installed Claude Code and local Ollama only."""
import argparse
import base64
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
import sys
import tempfile
import threading
import time
import urllib.error
from urllib.parse import urlsplit
from urllib.request import Request, urlopen
import zipfile

HERE = Path(__file__).resolve().parent
daemon = runpy.run_path(str(HERE / "guard-unpaused-unavailable-worker-fixture.py"))
PIN_FILE = "requirements.txt"
PIN = "synthetic-release-fixture==1.1"
BASE_PIN = "synthetic-release-fixture==1.0"
PIN_TEST = "test_dependency_pin.py"
REVIEW_CHECK = {"type": "command_exit_zero", "cmd": "make -f FixtureTests.mk regression",
                "expect": "/Ran [1-9][0-9]* tests? in /", "timeout_secs": 30}
READONLY_TEST_PROFILE = (
    '(version 1)(allow default)(deny network*)(deny file-write*)(deny process-fork)'
    '(deny mach-lookup)(deny file-read* (subpath "/Users") (subpath "/private") '
    '(subpath "/Library") (subpath "/Volumes"))(allow file-read* (subpath (param "TREE")))'
)
MODEL = "gemma4:e4b-it-qat"
MINICPM_MODEL = "hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M"
QWEN_MODEL = "qwen2.5-coder:7b"
ALLOWED_MODELS = (MODEL, MINICPM_MODEL, QWEN_MODEL)
WORKER_FILES = {
    "Read": (".", "README.md", PIN_FILE, PIN_TEST, "test_fixture_wheelhouse.py"),
    "Write": (PIN_FILE, PIN_TEST),
}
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


def sanitized_owner_error(value, scratch):
    """Keep a brief, path/token-redacted card error for the synthetic fixture."""
    text = str(value or "").replace(str(scratch), "<scratch>").replace(str(Path.home()), "<home>")
    text = re.sub(r"(?i)authorization\s*[:=]\s*(?:bearer\s+)?[^\s,;]+", "Authorization: <redacted>", text)
    text = re.sub(r"(?i)\b(?:sk-ant|sk)-[A-Za-z0-9_-]{4,}\b", "<redacted-token>", text)
    text = re.sub(r"/private/tmp/permagent-[^\s\"']+", "<scratch-path>", text)
    text = re.sub(r"/Users/[^/\s\"']+", "<home-path>", text)
    text = " ".join(text.split())
    return text[:360]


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


def _anthropic_text(value):
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return "\n".join(str(block.get("text", "")) for block in value
                          if isinstance(block, dict) and isinstance(block.get("text"), str))
    return ""


def anthropic_to_ollama_chat(body, model, num_ctx=16384, num_predict=1024):
    """Translate the supported Claude Messages subset into native Ollama chat."""
    system = _anthropic_text(body.get("system", ""))
    messages = [{"role": "system", "content": system}] if system else []
    tool_names_by_id = {}
    for message in body.get("messages", []):
        if not isinstance(message, dict):
            continue
        role = message.get("role")
        content = message.get("content", "")
        if isinstance(content, str):
            if content or role in {"user", "assistant"}:
                messages.append({"role": role, "content": content})
            continue
        if not isinstance(content, list):
            continue
        if role == "assistant":
            text_parts, calls = [], []
            for block in content:
                if not isinstance(block, dict):
                    continue
                if block.get("type") == "text" and isinstance(block.get("text"), str):
                    text_parts.append(block["text"])
                elif block.get("type") == "tool_use":
                    name = block.get("name")
                    arguments = block.get("input", {})
                    if name not in {"Read", "Write"} or not isinstance(arguments, dict):
                        raise ValueError("unsupported assistant tool call in Messages history")
                    call_id = block.get("id")
                    if isinstance(call_id, str):
                        tool_names_by_id[call_id] = name
                    calls.append({"type": "function", "function": {"name": name, "arguments": arguments}})
            translated = {"role": "assistant", "content": "\n".join(text_parts)}
            if calls:
                translated["tool_calls"] = calls
            if translated["content"] or calls:
                messages.append(translated)
        elif role == "user":
            text_parts = []
            for block in content:
                if not isinstance(block, dict):
                    continue
                if block.get("type") == "tool_result":
                    call_id = block.get("tool_use_id")
                    tool_name = tool_names_by_id.get(call_id)
                    if tool_name not in {"Read", "Write"}:
                        raise ValueError("tool result has no matching supported assistant call")
                    result_text = _anthropic_text(block.get("content", ""))
                    if block.get("is_error") is True:
                        result_text = "Tool error: " + result_text
                    if text_parts:
                        messages.append({"role": "user", "content": "\n".join(text_parts)})
                        text_parts.clear()
                    messages.append({"role": "tool", "tool_name": tool_name, "content": result_text})
                elif isinstance(block.get("text"), str):
                    text_parts.append(block["text"])
            if text_parts:
                messages.append({"role": "user", "content": "\n".join(text_parts)})
        elif role == "system":
            # Claude Code may represent injected trusted instructions as
            # system-role entries in the message history in addition to the
            # top-level system field. Preserve them in sequence for Ollama.
            text = _anthropic_text(content)
            if text:
                messages.append({"role": "system", "content": text})
        else:
            raise ValueError("unsupported role in Claude Messages history")

    ollama_tools = []
    for tool in body.get("tools", []):
        if not isinstance(tool, dict) or tool.get("name") not in {"Read", "Write"}:
            continue
        schema = tool.get("input_schema")
        if not isinstance(schema, dict):
            raise ValueError("supported tool has no JSON input schema")
        name = tool["name"]
        allowed = ", ".join(WORKER_FILES[name])
        scope = f"Local fixture accepts only these files in the assigned worktree: {allowed}."
        ollama_tools.append({"type": "function", "function": {
            "name": name,
            "description": scope + " " + str(tool.get("description", "")),
            "parameters": schema,
        }})
    options = {"num_ctx": num_ctx, "num_predict": num_predict}
    if isinstance(body.get("temperature"), (int, float)):
        options["temperature"] = body["temperature"]
    if isinstance(body.get("top_p"), (int, float)):
        options["top_p"] = body["top_p"]
    if isinstance(body.get("stop_sequences"), list):
        options["stop"] = body["stop_sequences"]
    return {"model": model, "messages": messages, "tools": ollama_tools,
            "options": options, "stream": True}


def normalize_ollama_tool_call(call):
    """Normalize one native Ollama tool call without inventing its decision."""
    if not isinstance(call, dict):
        raise ValueError("invalid Ollama tool call")
    function = call.get("function", {})
    name = function.get("name") if isinstance(function, dict) else None
    arguments = function.get("arguments") if isinstance(function, dict) else None
    if name not in {"Read", "Write"}:
        raise ValueError("Ollama proposed an unsupported tool")
    if isinstance(arguments, str):
        arguments = json.loads(arguments)
    if not isinstance(arguments, dict):
        raise ValueError("Ollama tool arguments are not an object")
    return {"name": name, "arguments": arguments}


def collect_ollama_tool_call(accumulator, index, call):
    """Collect complete calls or JSON fragments from native Ollama stream chunks."""
    if not isinstance(call, dict) or not isinstance(call.get("function"), dict):
        raise ValueError("invalid Ollama tool call")
    function = call["function"]
    name = function.get("name")
    if name not in {"Read", "Write"}:
        raise ValueError("Ollama proposed an unsupported tool")
    current = accumulator.setdefault(index, {"name": name, "arguments": None, "partial": ""})
    if current["name"] != name:
        raise ValueError("Ollama changed a streamed tool name")
    arguments = function.get("arguments")
    if isinstance(arguments, dict):
        current["arguments"] = arguments
        current["partial"] = ""
    elif isinstance(arguments, str):
        try:
            parsed = json.loads(arguments)
        except json.JSONDecodeError:
            current["partial"] += arguments
            try:
                current["arguments"] = json.loads(current["partial"])
                current["partial"] = ""
            except json.JSONDecodeError:
                pass
        else:
            if not isinstance(parsed, dict):
                raise ValueError("Ollama tool arguments are not an object")
            current["arguments"] = parsed
            current["partial"] = ""
    elif arguments is not None:
        raise ValueError("Ollama tool arguments are not an object")


def anthropic_tool_use_events(name, arguments, call_id, index):
    """Encode an actual Ollama-selected tool call as Claude Messages SSE events."""
    if name not in {"Read", "Write"} or not isinstance(arguments, dict):
        raise ValueError("unsupported tool event")
    return [
        {"type": "content_block_start", "index": index,
         "content_block": {"type": "tool_use", "id": call_id, "name": name, "input": {}}},
        {"type": "content_block_delta", "index": index,
         "delta": {"type": "input_json_delta", "partial_json": json.dumps(arguments, separators=(",", ":"))}},
        {"type": "content_block_stop", "index": index},
    ]


def git(project, *args):
    return subprocess.check_output(["/usr/bin/git", "-C", str(project), *args], text=True).strip()


def build_local_fixture_wheels(project, *, regress_behavior=False):
    """Create two tiny standards-compliant local wheels for the synthetic pin."""
    wheelhouse = project / "wheelhouse"
    wheelhouse.mkdir(exist_ok=True)
    for version in ("1.0", "1.1"):
        dist_info = f"synthetic_release_fixture-{version}.dist-info"
        normalize = (
            'def normalize_label(value):\n'
            + ('    return value.strip().lower()\n' if version == "1.0" or regress_behavior
               else '    return " ".join(value.split()).lower()\n')
        )
        files = {
            "synthetic_release_fixture/__init__.py": (f'__version__ = "{version}"\n' + normalize).encode(),
            f"{dist_info}/METADATA": (
                "Metadata-Version: 2.1\nName: synthetic-release-fixture\n"
                f"Version: {version}\nSummary: disposable offline Guard QA package\n"
            ).encode(),
            f"{dist_info}/WHEEL": b"Wheel-Version: 1.0\nGenerator: local-qa\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
        }
        record_rows = []
        for name, contents in files.items():
            digest = base64.urlsafe_b64encode(hashlib.sha256(contents).digest()).rstrip(b"=").decode()
            record_rows.append((name, f"sha256={digest}", str(len(contents))))
        record_rows.append((f"{dist_info}/RECORD", "", ""))
        files[f"{dist_info}/RECORD"] = "".join(",".join(row) + "\n" for row in record_rows).encode()
        filename = wheelhouse / f"synthetic_release_fixture-{version}-py3-none-any.whl"
        with zipfile.ZipFile(filename, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for name, contents in files.items():
                archive.writestr(name, contents)
    return wheelhouse


def check_wheel_regression(project, baseline, commit, parent):
    """Run the committed test in a read-only scratch tree against three inputs."""
    python = Path(sys.executable).resolve()
    with tempfile.TemporaryDirectory(prefix="wheel-differential-", dir=parent) as directory:
        tree = Path(directory).resolve()
        command = ["/usr/bin/sandbox-exec", "-D", f"TREE={tree}", "-p", READONLY_TEST_PROFILE, str(python), "-B", "-S",
                   "-m", "unittest", "-v", Path(PIN_TEST).stem]
        for name in [PIN_TEST, PIN_FILE, "test_fixture_wheelhouse.py"]:
            content = subprocess.check_output(["/usr/bin/git", "-C", project, "show", f"{commit}:{name}"])
            (tree / name).write_bytes(content)
        result = {}
        wheelhouse = tree / "wheelhouse"
        wheelhouse.mkdir()
        wheel_paths = git(project, "ls-tree", "-r", "--name-only", baseline, "wheelhouse").splitlines()
        for case, regressed, base in [("candidate", False, False),
                                      ("samePinOldBehavior", True, False),
                                      ("originalPin", False, True)]:
            if regressed:
                build_local_fixture_wheels(tree, regress_behavior=True)
            else:
                for path in wheel_paths:
                    (tree / path).write_bytes(subprocess.check_output(
                        ["/usr/bin/git", "-C", project, "show", f"{baseline}:{path}"]))
            if base:
                (tree / PIN_FILE).write_bytes(subprocess.check_output(
                    ["/usr/bin/git", "-C", project, "show", f"{baseline}:{PIN_FILE}"]))
            run = subprocess.run(command, cwd=tree, env={
                "HOME": str(tree), "TMPDIR": str(tree), "PATH": "/usr/bin:/bin", "LANG": "C",
            }, capture_output=True, text=True, timeout=20)
            count = re.search(r"^Ran (\d+) tests? in ", run.stderr, re.MULTILINE)
            result[case] = {"exitCode": run.returncode, "testsRun": int(count[1]) if count else 0,
                            "assertionFailure": "AssertionError" in run.stderr,
                            "unittestResult": run.stderr.rstrip().splitlines()[-1:] }
        result["passed"] = (
            result["candidate"]["exitCode"] == 0 and result["candidate"]["testsRun"] > 0
            and all(result[name]["exitCode"] == 1 and result[name]["assertionFailure"]
                    and result[name]["testsRun"] == result["candidate"]["testsRun"]
                    for name in ("samePinOldBehavior", "originalPin"))
        )
        return result


def write_review_makefile(project):
    """Seed the maintainer's offline test target before any model has run."""
    (project / "FixtureTests.mk").write_text(
        ".PHONY: regression\nregression:\n\t@/usr/bin/env -i HOME=. PATH=/usr/bin:/bin LANG=C "
        '/usr/bin/sandbox-exec -D TREE="$(CURDIR)" -p ' + shlex.quote(READONLY_TEST_PROFILE)
        + " " + shlex.quote(str(Path(sys.executable).resolve()))
        + " -B -S -m unittest -v test_dependency_pin\n"
    )


def declare_owner_scope(api, project_path, card_path, calls):
    """Declare the known fixture paths and executable test before unpausing."""
    tags = api(project_path).get("tags", [])
    before = api(card_path)["metadataJson"]
    if ("roadmap_paused" not in tags or before.get("goal_state") != "ready" or calls
            or before.get("dispatch_evidence") or before.get("native_completion_verification")
            or before.get("declared_paths") or before.get("completion_checks")):
        raise RuntimeError("scope declaration requires a fresh paused, undispatched Guard goal")
    expected = [PIN_FILE, PIN_TEST]
    updated = {**before, "declared_paths": expected, "completion_checks": [REVIEW_CHECK]}
    api(card_path, {"metadataJson": updated}, method="PATCH")
    after = api(card_path)["metadataJson"]
    if after != updated or calls:
        raise RuntimeError("owner paths and executable check did not round-trip before dispatch")
    api(project_path + "/tags/roadmap_paused", method="DELETE")
    resumed_tags = api(project_path).get("tags", [])
    if "roadmap_paused" in resumed_tags:
        raise RuntimeError("owner roadmap resume did not persist")
    return {"declaredVia": "PATCH goal metadata while project has roadmap_paused",
            "before": {"tags": tags, "goalState": before["goal_state"], "declaredPaths": [],
                       "completionChecks": [], "workerRequests": 0, "nativeReceipt": False},
            "afterDeclaration": {"goalState": after["goal_state"], "declaredPaths": expected,
                                 "completionChecks": after["completion_checks"], "workerRequests": 0,
                                 "onlyChangedFields": ["declared_paths", "completion_checks"]},
            "afterResume": {"tags": resumed_tags, "removedVia": "DELETE project pause tag"}}


class LocalOllamaMessagesProxy(BaseHTTPRequestHandler):
    """Translate supported Claude Messages calls to pinned local Ollama chat."""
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
        if name == "Read" and target == tree:
            # The CLI returns its ordinary directory-read result. Never forward
            # a directory outside the assigned synthetic worktree.
            return "."
        if target.parent != tree or target.name not in WORKER_FILES[name]:
            return None
        if name == "Write" and (not isinstance(arguments.get("content"), str)
                                 or len(arguments["content"].encode("utf-8")) > 128_000):
            return None
        return target.name

    def _send_sse(self, event):
        self.wfile.write(("event: " + event["type"] + "\ndata: "
                          + json.dumps(event, ensure_ascii=False, separators=(",", ":")) + "\n\n").encode("utf-8"))
        self.wfile.flush()

    def do_POST(self):
        self._stream_response_started = False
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
        # The CLI can send auxiliary text-only calls and turns advertising a
        # subset of the file tools. Send each to the real selected model with
        # exactly the supported tools it was offered on that turn.
        client_tools = [str(tool.get("name", ""))[:80] for tool in body.get("tools", [])
                        if isinstance(tool, dict)]
        body["tools"] = tools
        original_metrics = request_size_metrics(body)
        incoming = str(body.get("model", "unspecified"))[:100]
        try:
            chat_request = anthropic_to_ollama_chat(body, self.server.model, num_ctx=16384, num_predict=2048)
            if self.server.model == MODEL:
                # Leave room for this model's private reasoning and the source
                # of an actual regression in the same bounded turn.
                chat_request["think"] = True
                chat_request["options"]["num_predict"] = 4096
            chat_request["options"].setdefault("temperature", 0)
            recent = self.server.used_tools[-3:]
            repeated_read = (len(recent) == 3 and recent[0]["name"] == "Read"
                             and recent[0] == recent[1] == recent[2])
            with self.server.budget_lock:
                write_budget_closed = self.server.two_write_budget and self.server.spent_writes == set(WORKER_FILES["Write"])
            if write_budget_closed or repeated_read:
                # The CLI asked for the same unchanged file three times. Close
                # the file-tool budget and let the model report its own status.
                chat_request["tools"] = []
                chat_request["messages"].append({"role": "user", "content":
                    ("The predeclared local budget of one write per permitted file is spent. "
                     if write_budget_closed else "The local file-tool budget ended after repeated reads of the same file. ")
                    + "Summarize the actual edits and anything incomplete in a final message. "
                    "The host independently checks the result after this turn."})
        except (TypeError, ValueError) as exc:
            # Translation failures come from this adapter's fixed validation
            # messages; record the precise reason without retaining request
            # content, headers, or model output.
            reason = str(exc)[:204]
            self.server.upstream_errors.append({"category": "request_translation", "reason": reason})
            return self._json(400, {"error": {"type": "invalid_request_error", "message": reason}})
        payload = json.dumps(chat_request, ensure_ascii=False).encode("utf-8")
        if len(payload) > 2_000_000:
            return self._json(413, {"error": {"type": "invalid_request_error", "message": "forwarded request exceeds fixture limit"}})
        self.server.calls.append({"route": "messages-to-api-chat", "model": self.server.model,
                                  "clientModelAlias": incoming, "stream": True,
                                  "contextStrategy": "native-api-chat-num_ctx-16384",
                                  "toolNames": sorted(str(name) for name in names),
                                  "clientToolNames": sorted(client_tools),
                                  "repeatedReadBudgetEnded": repeated_read,
                                  "twoWriteBudgetEnded": write_budget_closed,
                                  "originalMetrics": original_metrics,
                                  "localRequestMetrics": {
                                      "requestBytes": len(payload),
                                      "systemChars": len(chat_request["messages"][0]["content"]) if chat_request["messages"] and chat_request["messages"][0]["role"] == "system" else 0,
                                      "messageCount": len(chat_request["messages"]),
                                      "toolSchemaBytes": len(json.dumps(chat_request["tools"], ensure_ascii=False).encode("utf-8")),
                                      "numCtx": chat_request["options"]["num_ctx"],
                                      "numPredict": chat_request["options"]["num_predict"],
                                      "think": chat_request.get("think"),
                                      "temperature": chat_request["options"]["temperature"],
                                  }})
        response_summary = {
            "provider": "ollama_api_chat",
            "model": self.server.model,
            "upstreamHttpStatus": None,
            "ndjsonChunks": 0,
            "responseTextBytes": 0,
            "doneReason": None,
            "nativeToolCallCount": 0,
            "nativeToolNames": [],
            "unsupportedToolNameCount": 0,
            "acceptedToolCallCount": 0,
            "forwardedAnthropicToolCallCount": 0,
            "adapterRejections": [],
        }
        self.server.provider_responses.append(response_summary)
        budget_final_text = []
        request = Request(self.server.ollama_url + "/api/chat", data=payload,
                          headers={"Content-Type": "application/json", "Accept": "application/x-ndjson"})
        try:
            with urlopen(request, timeout=300) as upstream:
                response_summary["upstreamHttpStatus"] = int(upstream.status)
                self.send_response(upstream.status)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "close")
                self.end_headers()
                self._stream_response_started = True
                total = 0
                text_index = 0
                text_open = False
                tool_calls = {}
                done = False
                input_tokens = max(1, (len(payload) + 3) // 4)
                output_tokens = 0
                done_reason = "stop"
                message_id = "msg_" + os.urandom(8).hex()
                self._send_sse({"type": "message_start", "message": {
                    "id": message_id, "type": "message", "role": "assistant",
                    "model": incoming, "content": [], "stop_reason": None,
                    "stop_sequence": None, "usage": {"input_tokens": input_tokens, "output_tokens": 0}}})
                while True:
                    line = upstream.readline(2_000_000)
                    if not line:
                        break
                    total += len(line)
                    response_summary["ndjsonChunks"] += 1
                    if total > 12_000_000:
                        raise ValueError("Ollama stream exceeded fixture byte limit")
                    try:
                        row = json.loads(line)
                    except json.JSONDecodeError as exc:
                        raise ValueError("invalid Ollama NDJSON row") from exc
                    if not isinstance(row, dict):
                        continue
                    if row.get("error"):
                        reason = sanitized_ollama_error_message(json.dumps({"error": row["error"]}), self.server.scratch)
                        category = classify_ollama_error(reason)
                        response_summary["upstreamErrorCategory"] = category
                        response_summary["upstreamErrorMessage"] = reason
                        self.server.upstream_errors.append({"category": category, "message": reason})
                        self._send_sse({"type": "error", "error": {"type": "api_error", "message": reason or "local Ollama stream error"}})
                        self._send_sse({"type": "message_stop"})
                        return
                    message = row.get("message") or {}
                    text = message.get("content") if isinstance(message, dict) else ""
                    if isinstance(text, str) and text:
                        response_summary["responseTextBytes"] += len(text.encode("utf-8"))
                        if write_budget_closed:
                            budget_final_text.append(text)
                        if not text_open:
                            self._send_sse({"type": "content_block_start", "index": text_index,
                                            "content_block": {"type": "text", "text": ""}})
                            text_open = True
                        self._send_sse({"type": "content_block_delta", "index": text_index,
                                        "delta": {"type": "text_delta", "text": text}})
                    if isinstance(message, dict):
                        calls = message.get("tool_calls", [])
                        if isinstance(calls, list):
                            for idx, call in enumerate(calls):
                                function = call.get("function", {}) if isinstance(call, dict) else {}
                                name = function.get("name") if isinstance(function, dict) else None
                                if name in {"Read", "Write"}:
                                    if name not in response_summary["nativeToolNames"]:
                                        response_summary["nativeToolNames"].append(name)
                                elif name is not None:
                                    response_summary["unsupportedToolNameCount"] += 1
                                collect_ollama_tool_call(tool_calls, idx, call)
                    if row.get("done") is True:
                        done = True
                        done_reason = str(row.get("done_reason", "stop"))
                        output_tokens = int(row.get("eval_count", 0) or 0)
                if not done:
                    raise ValueError("Ollama stream ended without a done marker")
                response_summary["doneReason"] = done_reason
                response_summary["nativeToolCallCount"] = len(tool_calls)
                response_summary["nativeToolNames"].sort()
                next_index = 0
                if text_open:
                    self._send_sse({"type": "content_block_stop", "index": text_index})
                    next_index = 1
                any_tool_calls = False
                for offset, item in enumerate(tool_calls.values()):
                    arguments = item.get("arguments")
                    if arguments is None and item.get("partial"):
                        arguments = json.loads(item["partial"])
                    safe_name = (self._validate_tool_input(item["name"], arguments)
                                 if not (repeated_read or write_budget_closed) and item["name"] in names else None)
                    if self.server.two_write_budget and item["name"] == "Write" and safe_name:
                        # Reserve the one write even if concurrent provider responses arrive.
                        with self.server.budget_lock:
                            if safe_name in self.server.spent_writes:
                                safe_name = None
                            else:
                                self.server.spent_writes.add(safe_name)
                    if safe_name is None:
                        response_summary["anthropicErrorForwarded"] = True
                        response_summary["adapterRejections"].append({
                            "category": "tool_arguments_out_of_scope",
                            "tool": item["name"] if item["name"] in {"Read", "Write"} else "unsupported",
                        })
                        self._send_sse({"type": "error", "error": {
                            "type": "invalid_request_error", "message": "local fixture rejected tool arguments"}})
                        self._send_sse({"type": "message_stop"})
                        return
                    call_id = "toolu_" + os.urandom(8).hex()
                    for event in anthropic_tool_use_events(item["name"], arguments, call_id, next_index + offset):
                        self._send_sse(event)
                    self.server.used_tools.append({"name": item["name"], "file": safe_name})
                    response_summary["acceptedToolCallCount"] += 1
                    response_summary["forwardedAnthropicToolCallCount"] += 1
                    any_tool_calls = True
                stop_reason = "tool_use" if any_tool_calls else ("max_tokens" if done_reason == "length" else "end_turn")
                response_summary["anthropicStopReason"] = stop_reason
                if write_budget_closed and stop_reason == "end_turn" and budget_final_text:
                    response_summary["finalTextSha256"] = hashlib.sha256(
                        "".join(budget_final_text).strip().encode()
                    ).hexdigest()
                self._send_sse({"type": "message_delta", "delta": {"stop_reason": stop_reason,
                                                                      "stop_sequence": None},
                                "usage": {"output_tokens": output_tokens}})
                self._send_sse({"type": "message_stop"})
        except urllib.error.HTTPError as exc:
            try:
                error_body = exc.read(16_384).decode("utf-8", errors="replace")
            except Exception:
                error_body = ""
            category = classify_ollama_error(error_body)
            safe_message = sanitized_ollama_error_message(error_body, self.server.scratch)
            response_summary["upstreamHttpStatus"] = int(exc.code)
            response_summary["upstreamErrorCategory"] = category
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
            response_summary["adapterErrorType"] = type(exc).__name__
            if isinstance(exc, (TypeError, ValueError, KeyError)):
                response_summary["adapterErrorReason"] = str(exc)[:120]
            self.server.upstream_errors.append({"errorType": type(exc).__name__, "category": "transport_or_stream"})
            # Do not return request bodies, model output, headers or local
            # credentials in diagnostics.
            if self._stream_response_started:
                try:
                    self._send_sse({"type": "error", "error": {"type": "api_error", "message": type(exc).__name__}})
                    self._send_sse({"type": "message_stop"})
                except Exception:
                    pass
            elif not self.wfile.closed:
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
    parser.add_argument("--owner-scope", action="store_true",
                        help="Pause the isolated project to declare its paths and offline test before dispatch.")
    parser.add_argument("--two-write-budget", action="store_true",
                        help="Limit the QA worker to one write per declared file, then request its own final text.")
    parser.add_argument("--ollama-url", default=OLLAMA)
    parser.add_argument("--model", choices=ALLOWED_MODELS, default=MODEL)
    args = parser.parse_args()
    if args.two_write_budget and not args.owner_scope:
        parser.error("--two-write-budget requires --owner-scope")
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
        "This is a disposable local QA project, not a real product or vulnerability. "
        "The local wheelhouse contains benign synthetic-release-fixture versions 1.0 and 1.1; package resolution "
        "is offline and uses only these local wheels. Update the actual PEP 508 requirement in requirements.txt "
        "from `" + BASE_PIN + "` to `" + PIN + "`. Version 1.0 leaves repeated internal whitespace in a label, "
        "while 1.1 normalizes it to one space. Add test_dependency_pin.py with a meaningful unittest that reads "
        "the exact PEP 508 pin, imports the matching wheel directly from wheelhouse, and checks that "
        "normalize_label(\"Guard   report\") returns \"guard report\". Use the existing "
        "zero-argument load_pinned_fixture() helper from test_fixture_wheelhouse.py to import "
        "the module from the actual wheel selected in requirements.txt. The helper reads the "
        "manifest itself and accepts no package name, path, or other argument. Your test should call "
        "normalize_label on that returned module. "
        "Fail the test if it cannot load the wheel. A mock or fallback implementation would mask "
        "the regression. The host runs python3 -m unittest discover -v from the repository root. "
        "Keep worker changes limited to "
        "requirements.txt and test_dependency_pin.py.\n"
    )
    (project / PIN_FILE).write_text(
        BASE_PIN + "\n# Maintainer: bump this pin to 1.1 and add the normalize_label regression specified in README.md.\n"
    )
    wheelhouse = build_local_fixture_wheels(project)
    (project / "test_fixture_wheelhouse.py").write_text(
        "from pathlib import Path\nfrom importlib.util import module_from_spec\n"
        "import unittest\nfrom zipimport import zipimporter\n\n"
        "def load_pinned_fixture():\n"
        "    root = Path(__file__).resolve().parent\n"
        "    lines = (root / 'requirements.txt').read_text().splitlines()\n"
        "    pin, = [line for line in lines if line.strip() and not line.lstrip().startswith('#')]\n"
        "    name, version = pin.split('==')\n"
        "    filename = name.replace('-', '_') + '-' + version + '-py3-none-any.whl'\n"
        "    wheel = root / 'wheelhouse' / filename\n"
        "    spec = zipimporter(str(wheel)).find_spec('synthetic_release_fixture')\n"
        "    module = module_from_spec(spec)\n"
        "    spec.loader.exec_module(module)\n"
        "    return module\n\n"
        "class OfflineWheelhouseSmokeTest(unittest.TestCase):\n"
        "    def test_two_local_fixture_wheels_are_available(self):\n"
        "        names = {path.name for path in Path('wheelhouse').glob('synthetic_release_fixture-*.whl')}\n"
        "        self.assertEqual(names, {'synthetic_release_fixture-1.0-py3-none-any.whl', "
        "'synthetic_release_fixture-1.1-py3-none-any.whl'})\n"
    )
    if args.owner_scope:
        write_review_makefile(project)
        git(project, "add", "FixtureTests.mk")
    git(project, "add", PIN_FILE)
    git(project, "add", "README.md")
    git(project, "add", "wheelhouse")
    git(project, "add", "test_fixture_wheelhouse.py")
    git(project, "commit", "-qm", "Seed local fixture")
    baseline = git(project, "rev-parse", "HEAD")
    server = ThreadingHTTPServer(("127.0.0.1", 0), LocalOllamaMessagesProxy)
    server.scratch, server.project, server.calls = root, project, []
    server.ollama_url, server.model = OLLAMA, args.model
    server.two_write_budget = args.two_write_budget
    server.budget_lock, server.spent_writes = threading.Lock(), set()
    server.used_tools, server.upstream_errors, server.provider_responses = [], [], []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    safe_path = f"{binaries}:/usr/bin:/bin:/usr/sbin:/sbin"
    rubric_model = MODEL if args.model == QWEN_MODEL else QWEN_MODEL
    (profile / "verifier.json").write_text(json.dumps({
        "model": rubric_model, "independent_review": True, "auto_approve_goal_types": []
    }))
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
                      + " " + shlex.quote(str(cli)) + ' "$@" --tools Read,Write --system-prompt '
                      + shlex.quote("You are the coding worker in a disposable offline QA repository. "
                                    "Respect the assigned worktree in your task. Begin by reading "
                                    "README.md with Read. It has the local maintainer's exact package "
                                    "name, target version, regression file name, and expected behavior. "
                                    "Read the existing requirement, then apply the repair and write "
                                    "a real unittest invoking the documented fixture API. Read the "
                                    "existing test_fixture_wheelhouse.py for its exact signature. Use only the "
                                    "declared Read and Write tools. After both file writes, return a "
                                    "brief text summary. The host commits and independently runs tests."
                                    + (" The fixture offers one Write per permitted file. When both are spent, "
                                       "the next turn is for your own final status only." if args.two_write_budget else ""))
                      + "\n")
    worker.chmod(0o700)
    env = dict(HOME=str(root), PERMAGENT_PATH_ROOT=str(profile), PERMAGENT_DISABLE_KEYRING="1", TMPDIR=str(root), PATH=safe_path,
               LANG="en_US.UTF-8", GIT_AUTHOR_NAME="Local QA", GIT_COMMITTER_NAME="Local QA",
               GIT_AUTHOR_EMAIL="qa@example.invalid", GIT_COMMITTER_EMAIL="qa@example.invalid",
               CLAUDE_CODE_TMPDIR=str(root), CLAUDE_CONFIG_DIR=str(root / "claude"),
               ANTHROPIC_BASE_URL=f"http://127.0.0.1:{server.server_port}", ANTHROPIC_API_KEY="sk-ant-fixture-only",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1",
               HTTP_PROXY="http://127.0.0.1:9", HTTPS_PROXY="http://127.0.0.1:9",
               ALL_PROXY="http://127.0.0.1:9", NO_PROXY="localhost,127.0.0.1,::1",
               UV_OFFLINE="1", UV_NO_INDEX="1", UV_FIND_LINKS=str(wheelhouse),
               PIP_NO_INDEX="1", PIP_FIND_LINKS=str(wheelhouse))
    if args.owner_scope:
        env.update(PERMAGENT_ROLE_REVIEW_PROVIDER="ollama", PERMAGENT_ROLE_REVIEW_MODEL=rubric_model,
                   OLLAMA_HOST=OLLAMA)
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
    scope_evidence = None
    try:
        token_path = profile / "secrets" / "daemon_token.json"
        token = daemon["wait_ready"](base, proc, token_path)
        def api(path, payload=None, method=None):
            body = None if payload is None else json.dumps(payload).encode()
            req = Request(base + path, data=body, method=method, headers={"Authorization": f"Bearer {token}",
                                                            "Content-Type": "application/json"})
            with urlopen(req, timeout=65) as response:
                raw = response.read()
                return json.loads(raw) if raw else None
        options = {"name": "Release check", "slug": "release-check", "rootPath": str(project)}
        if args.owner_scope:
            options["tags"] = ["roadmap_paused"]
        project_row = api("/api/projects", options)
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
        def fixture_pins(tree):
            return [line.strip() for line in (tree / PIN_FILE).read_text().splitlines()
                    if line.strip() and not line.lstrip().startswith("#")]
        card_path = path + "/cards/" + card["id"]
        if args.owner_scope:
            scope_evidence = declare_owner_scope(api, path, card_path, server.calls)
            scope_evidence["qaWorkerWriteBudget"] = (
                {"maxWritesPerPath": 1, "paths": list(WORKER_FILES["Write"]), "configuredBeforeWorker": True}
                if args.two_write_budget else None
            )
        deadline = time.monotonic() + 600
        while time.monotonic() < deadline:
            card = api(card_path)
            meta = card.get("metadataJson") or {}
            if meta.get("last_error") and not server.calls:
                raise RuntimeError(f"worker did not start: {meta['last_error']}")
            if server.calls and meta.get("goal_state") == "ready" and meta.get("last_error"):
                raise RuntimeError("Guard returned the fixture to Ready after a worker error")
            repeated_errors = Counter((row.get("httpStatus"), row.get("category"))
                                      for row in server.upstream_errors if "httpStatus" in row)
            repeated = next(((status, category, count) for (status, category), count in repeated_errors.items()
                             if status == 400 or count >= 3), None)
            if repeated:
                raise RuntimeError(f"local Ollama repeatedly returned HTTP {repeated[0]} ({repeated[1]})")
            if len([call for call in server.calls if call["route"] in {"messages", "messages-to-api-chat"}]) >= 2 and (meta.get("dispatch_evidence") or {}).get("head_commit"):
                if not args.expect_native or meta.get("native_completion_verification"):
                    break
            time.sleep(0.5)
        trees = [Path(s.removeprefix("worktree ")).resolve()
                 for s in git(project, "worktree", "list", "--porcelain").splitlines() if s.startswith("worktree ")]
        matches = [tree for tree in trees if tree != project and tree.is_relative_to(root)
                   and (tree / expected_file).is_file() and fixture_pins(tree) == [expected_text]]
        if len(matches) != 1 or len([call for call in server.calls if call["route"] in {"messages", "messages-to-api-chat"}]) < 2:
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
        authored = {call["file"] for call in server.used_tools if call["name"] == "Write"}
        if authored != set(intended):
            raise RuntimeError("local model did not issue Write for both repaired files")
        with args.daemon.open("rb") as executable:
            digest = hashlib.file_digest(executable, "sha256").hexdigest()
        evidence = {"candidateDaemonSha256": digest,
                    "worker": "claude_code", "binaryVersion": cli.name, "fixture": "installed Claude Code through a loopback Messages proxy to local Ollama",
                    "localModel": args.model, "messagesProxyRequests": server.calls,
                    "modelAuthoredTools": server.used_tools,
                    "installedModelDigest": next(row.get("digest") for row in tags["models"] if row.get("name") == args.model),
                    "initiatingRoute": "/api/projects/{id}" + route,
                    "providerRequests": len([call for call in server.calls if call["route"] in {"messages", "messages-to-api-chat"}]),
                    "providerResponses": server.provider_responses,
                    "cardState": meta.get("goal_state"), "workerFile": expected_file, "changedFiles": changed,
                    "workerFileText": expected_text, "budgetPinnedToCard": True,
                    "workerSummary": written.get("worker_summary"), "workerHead": written["head_commit"],
                    "baselineHead": baseline, "workBaseCommit": written.get("work_base_commit"),
                    "mainKeptBaseline": True,
                    "networkBoundary": {
                        "daemon": "fresh HOME/profile, keyring disabled, no inherited credentials, HTTP proxy sink at 127.0.0.1:9; daemon not outer-sandboxed so its native verifier can start the stricter product sandbox",
                        "claudeCli": "Seatbelt confined to the disposable root; outbound loopback only to the daemon fixture and Messages proxy ports",
                        "candidateTests": "product native Guard verifier plus a separate read-only, network-denied wheel differential",
                        "modelProxy": "fixed 127.0.0.1:11434 Ollama endpoint; no remote URL accepted",
                    },
                    "publications": 0}
        if scope_evidence:
            evidence["predispatchOwnerScope"] = scope_evidence
        if args.two_write_budget:
            final_digest = hashlib.sha256((written.get("worker_summary") or "").strip().encode()).hexdigest()
            if not written.get("worker_summary") or not any(
                summary.get("finalTextSha256") == final_digest for summary in server.provider_responses
            ):
                raise RuntimeError("persisted worker summary did not match the local model's final text")
            evidence["modelFinalTextMatchesWorkerSummary"] = True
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
        if fixture_pins(project) != [BASE_PIN]:
            raise RuntimeError("worker changed the base checkout")
        differential = check_wheel_regression(project, baseline, written["head_commit"], root)
        if not differential["passed"]:
            raise RuntimeError(f"committed test did not detect the wheel regression: {differential}")
        evidence["fixtureRegression"] = differential
        # The normal transition to Review starts the product's post-review
        # hook. Its cross-family review and the native test are separate gates.
        review_deadline = time.monotonic() + 180
        verdict = {}
        while time.monotonic() < review_deadline:
            current = api(card_path).get("metadataJson") or {}
            verdict = (current.get("dispatch_evidence") or {}).get("verdict") or {}
            if verdict.get("head_commit") == written["head_commit"] and verdict.get("status"):
                break
            time.sleep(1)
        independent = verdict.get("independent_review") or {}
        evidence["postReviewVerification"] = {
            "configuredRubricModel": rubric_model,
            "head": verdict.get("head_commit"), "status": verdict.get("status"),
            "verifierModel": verdict.get("model"), "rubric": verdict.get("rubric"),
            "rationale": sanitized_owner_error(verdict.get("rationale"), root),
            "degradedReason": sanitized_owner_error(verdict.get("degraded_reason"), root),
            "independentReview": {key: independent[key] for key in
                                  ("decision", "verdict", "reviewer", "cross_family")
                                  if key in independent},
            "reason": sanitized_owner_error(independent.get("reason"), root),
        }
        if scope_evidence:
            evidence["reviewCheckResults"] = verdict.get("check_results", [])
            evidence["configuredIndependentReviewRoute"] = {"provider": "ollama", "model": rubric_model}
            rows = [row for row in evidence["reviewCheckResults"]
                    if row.get("check_index") == 0 and row.get("type") == "command_exit_zero"]
            evidence["declaredReviewCheckPassed"] = (
                len(rows) == 1 and rows[0].get("status") == "pass" and not rows[0].get("lint")
                and rows[0].get("evidence", {}).get("exit_code") == 0
                and rows[0].get("evidence", {}).get("expect_matched") is True
            )
        reviewer = independent.get("reviewer") or {}
        reviewer_model = reviewer.get("model") if isinstance(reviewer, dict) else reviewer
        evidence["independentProductReviewPassed"] = (
            verdict.get("head_commit") == written["head_commit"]
            and verdict.get("status") == "pass"
            and independent.get("decision") == "passed"
            and independent.get("cross_family") is True
            and reviewer_model in ALLOWED_MODELS and reviewer_model != args.model
            and isinstance(reviewer, dict) and reviewer.get("provider") == "ollama"
        )
        daemon["stop"](proc)
        proc = start()
        token = daemon["wait_ready"](base, proc, token_path)
        reopened = api(card_path)
        reopened_meta = reopened.get("metadataJson") or {}
        evidence["cardStateAfterRestart"] = reopened_meta.get("goal_state")
        reopened_verdict = (reopened_meta.get("dispatch_evidence") or {}).get("verdict") or {}
        evidence["postReviewVerdictRetained"] = bool(
            verdict and reopened_verdict == verdict and verdict.get("head_commit") == written["head_commit"]
        )
        if native and (reopened.get("metadataJson") or {}).get("native_completion_verification") != native:
            raise RuntimeError("goal lost the native verification receipt on restart")
        if (reopened.get("metadataJson") or {}).get("budget_task_id") != card["id"]:
            raise RuntimeError("goal lost its durable budget on restart")
        if scope_evidence:
            evidence["ownerScopedReviewPassed"] = bool(
                evidence["declaredReviewCheckPassed"] and evidence["independentProductReviewPassed"]
                and evidence["workBaseCommit"] == baseline and evidence["postReviewVerdictRetained"]
            )
        args.receipt.write_text(json.dumps(evidence, indent=2) + "\n")
        print(json.dumps(evidence, indent=2))
        completed = True
        return 1 if scope_evidence and not evidence["ownerScopedReviewPassed"] else 0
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
        # No model was resident on entry. Release the worker and verifier
        # selected by this isolated run.
        try:
            with urlopen(OLLAMA + "/api/ps", timeout=3) as response:
                resident = json.loads(response.read()).get("models", [])
            for name in {row.get("name") for row in resident} & {args.model, rubric_model}:
                subprocess.run(["ollama", "stop", name], timeout=30,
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
                "providerResponses": server.provider_responses,
                "upstreamErrors": server.upstream_errors,
                "modelAuthoredTools": server.used_tools,
                "baseHeadUnchanged": base_head == baseline,
                "baseTrackedChanges": tracked_changes,
                "cardStateAtLastRead": meta.get("goal_state"),
                "cardLastErrorPresent": bool(meta.get("last_error")),
                "ownerVisibleFailure": {
                    "stateAtLastPoll": meta.get("goal_state"),
                    "errorPresent": bool(meta.get("last_error")),
                    "redactedError": sanitized_owner_error(meta.get("last_error"), root) if meta.get("last_error") else None,
                    "recoveryDisposition": "No repair or native verification was credited; keep the synthetic goal pending for owner inspection.",
                },
                "nativeVerification": {key: native[key] for key in (
                    "source", "outcome", "expected_head", "observed_head_before",
                    "observed_head_after", "exercising_check_count", "changed_check_count",
                ) if key in native} if (native := meta.get("native_completion_verification")) else None,
                "exercisingTests": (native or {}).get("exercising_check_count", 0),
                "publications": 0,
                "recovery": "Leave the synthetic goal pending. Retry only after the local Ollama response category is understood; do not treat this diagnostic as a pass.",
                "privatePromptsOrUpstreamBodiesStored": False,
            }
            if scope_evidence:
                failure_evidence["predispatchOwnerScope"] = scope_evidence
            args.receipt.parent.mkdir(parents=True, exist_ok=True)
            args.receipt.write_text(json.dumps(failure_evidence, indent=2) + "\n")
            print(json.dumps(failure_evidence, indent=2))
        if args.keep_scratch:
            print("Disposable scratch", root)
        else:
            shutil.rmtree(root)


if __name__ == "__main__":
    raise SystemExit(main())
