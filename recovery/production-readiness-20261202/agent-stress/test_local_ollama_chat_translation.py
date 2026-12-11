#!/usr/bin/env python3
"""No-model regressions for Claude Messages ↔ native Ollama chat translation."""
import http.client
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import threading
from types import SimpleNamespace
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODULE_PATH = Path(__file__).with_name("claude-roadmap-local-ollama.py")
SPEC = importlib.util.spec_from_file_location("local_guard_fixture", MODULE_PATH)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class FakeOllama(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        request = json.loads(self.rfile.read(size))
        self.server.requests.append(request)
        path = "../README.md" if self.server.unsafe_path else "README.md"
        call = {"type": "function", "function": {"name": "Read", "arguments": {"file_path": path}}}
        rows = ([
            {"message": {"role": "assistant", "content": "", "tool_calls": [call]}, "done": False},
            {"message": {"role": "assistant", "content": ""}, "done": True,
             "done_reason": "tool_calls", "prompt_eval_count": 123, "eval_count": 18},
        ] if self.server.no_partial_content else [
            {"message": {"role": "assistant", "content": "I will inspect the fixture."}, "done": False},
            {"message": {"role": "assistant", "content": "", "tool_calls": [call]}, "done": False},
            {"done": True, "done_reason": "tool_calls", "prompt_eval_count": 123, "eval_count": 18},
        ])
        data = b"".join(json.dumps(row).encode() + b"\n" for row in rows)
        self.send_response(200)
        self.send_header("Content-Type", "application/x-ndjson")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class TranslationTests(unittest.TestCase):
    def test_messages_history_preserves_system_task_tools_and_results(self):
        body = {
            "system": [{"type": "text", "text": "trusted CLI system instructions"}],
            "messages": [
                {"role": "system", "content": [{"type": "text", "text": "trusted injected system note"}]},
                {"role": "user", "content": [{"type": "text", "text": "Inspect and repair the local fixture."}]},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "Inspecting README."},
                    {"type": "tool_use", "id": "call-1", "name": "Read", "input": {"file_path": "README.md"}},
                ]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call-1",
                                                       "content": [{"type": "text", "text": "fixture readback"}]},
                                             {"type": "text", "text": "Continue the repair."}]},
            ],
            "tools": [
                {"name": "Read", "description": "read", "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}}}},
                {"name": "Write", "description": "write", "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}, "content": {"type": "string"}}}},
            ],
            "max_tokens": 4096,
        }
        translated = MODULE.anthropic_to_ollama_chat(body, MODULE.QWEN_MODEL)
        self.assertEqual(translated["model"], MODULE.QWEN_MODEL)
        self.assertEqual(translated["messages"][0], {"role": "system", "content": "trusted CLI system instructions"})
        self.assertEqual(translated["messages"][1], {"role": "system", "content": "trusted injected system note"})
        self.assertEqual(translated["messages"][2], {"role": "user", "content": "Inspect and repair the local fixture."})
        self.assertEqual(translated["messages"][3]["tool_calls"][0]["function"], {
            "name": "Read", "arguments": {"file_path": "README.md"}
        })
        self.assertEqual(translated["messages"][4], {
            "role": "tool", "tool_name": "Read", "content": "fixture readback"
        })
        self.assertEqual(translated["messages"][5], {"role": "user", "content": "Continue the repair."})
        self.assertEqual([t["function"]["name"] for t in translated["tools"]], ["Read", "Write"])
        for tool in translated["tools"]:
            function = tool["function"]
            self.assertIn(", ".join(MODULE.WORKER_FILES[function["name"]]), function["description"])
        self.assertEqual(translated["options"], {"num_ctx": 16384, "num_predict": 1024})

    def test_wheel_differential_rejects_a_pin_only_assertion(self):
        if not Path("/usr/bin/sandbox-exec").is_file():
            self.skipTest("the acceptance fixture uses macOS Seatbelt")
        with tempfile.TemporaryDirectory(dir="/private/tmp") as directory:
            project = Path(directory)
            def git(*args):
                return subprocess.check_output(["/usr/bin/git", "-C", project, *args], text=True).strip()
            git("init", "-q")
            git("config", "user.name", "QA")
            git("config", "user.email", "qa@example.invalid")
            MODULE.build_local_fixture_wheels(project)
            (project / MODULE.PIN_FILE).write_text(MODULE.BASE_PIN + "\n")
            (project / "test_fixture_wheelhouse.py").write_text("")
            git("add", ".")
            git("commit", "-qm", "Base")
            base = git("rev-parse", "HEAD")
            (project / MODULE.PIN_FILE).write_text(MODULE.PIN + "\n")
            test = project / MODULE.PIN_TEST
            source = """from pathlib import Path
import sys
import unittest

class PinTest(unittest.TestCase):
    def test_repaired(self):
        pin = Path("requirements.txt").read_text().strip()
        self.assertEqual(pin, "synthetic-release-fixture==1.1")
        wheel = next(Path("wheelhouse").glob("synthetic_release_fixture-1.1-*.whl"))
        sys.path.insert(0, str(wheel))
        import synthetic_release_fixture as fixture
"""
            test.write_text(source + '        self.assertEqual(fixture.normalize_label("Guard   report"), "guard report")\n')
            git("add", ".")
            git("commit", "-qm", "Repair")
            self.assertTrue(MODULE.check_wheel_regression(project, base, "HEAD", project)["passed"])
            test.write_text(source)
            git("commit", "-qam", "Only assert the pin")
            result = MODULE.check_wheel_regression(project, base, "HEAD", project)
            self.assertFalse(result["passed"])
            self.assertEqual(result["samePinOldBehavior"]["exitCode"], 0)

    def test_streamed_tool_argument_fragments_are_reassembled(self):
        collected = {}
        MODULE.collect_ollama_tool_call(collected, 0, {"function": {"name": "Write", "arguments": '{"file_path":"'}})
        MODULE.collect_ollama_tool_call(collected, 0, {"function": {"name": "Write", "arguments": 'requirements.txt","content":"ok"}'}})
        self.assertEqual(collected[0]["arguments"], {"file_path": "requirements.txt", "content": "ok"})

    def test_proxy_translates_real_native_tool_call_to_messages_sse(self):
        response, proxy, fake, temp = self._proxy_round_trip(unsafe_path=False)
        try:
            self.assertEqual(response.status, 200)
            events = [json.loads(line[6:]) for line in response.body.decode().splitlines() if line.startswith("data: ")]
            self.assertIn("message_start", [event["type"] for event in events])
            self.assertIn("content_block_delta", [event["type"] for event in events])
            tool = next(event for event in events if event["type"] == "content_block_start"
                        and event["content_block"]["type"] == "tool_use")
            self.assertEqual(tool["content_block"]["name"], "Read")
            tool_delta = next(event for event in events if event["type"] == "content_block_delta"
                              and event["delta"]["type"] == "input_json_delta")
            self.assertEqual(json.loads(tool_delta["delta"]["partial_json"]), {"file_path": "README.md"})
            self.assertEqual(next(event for event in events if event["type"] == "message_delta")["delta"]["stop_reason"], "tool_use")
            self.assertEqual(proxy.used_tools, [{"name": "Read", "file": "README.md"}])
            self.assertEqual(proxy.provider_responses[0]["doneReason"], "tool_calls")
            self.assertEqual(proxy.provider_responses[0]["nativeToolCallCount"], 1)
            self.assertEqual(proxy.provider_responses[0]["forwardedAnthropicToolCallCount"], 1)
            request = fake.requests[0]
            self.assertEqual(request["options"]["num_ctx"], 16384)
            self.assertEqual(request["messages"][0]["content"], "unaltered trusted system prompt")
            self.assertEqual(request["messages"][1]["content"], "Read README.md using your tool.")
            self.assertEqual(proxy.upstream_errors, [])
        finally:
            response.connection.close()
            proxy.shutdown(); proxy.server_close(); fake.shutdown(); fake.server_close()
            temp.cleanup()

    def test_proxy_refuses_out_of_scope_tool_path(self):
        response, proxy, fake, temp = self._proxy_round_trip(unsafe_path=True)
        try:
            events = [json.loads(line[6:]) for line in response.body.decode().splitlines() if line.startswith("data: ")]
            self.assertTrue(any(event["type"] == "error" for event in events))
            self.assertEqual(proxy.used_tools, [])
            self.assertEqual(proxy.provider_responses[0]["nativeToolCallCount"], 1)
            self.assertEqual(proxy.provider_responses[0]["forwardedAnthropicToolCallCount"], 0)
            self.assertEqual(proxy.provider_responses[0]["adapterRejections"], [{
                "category": "tool_arguments_out_of_scope", "tool": "Read"
            }])
        finally:
            response.connection.close()
            proxy.shutdown(); proxy.server_close(); fake.shutdown(); fake.server_close()
            temp.cleanup()

    def test_proxy_forwards_tool_call_without_partial_text_content(self):
        response, proxy, fake, temp = self._proxy_round_trip(unsafe_path=False, no_partial_content=True)
        try:
            events = [json.loads(line[6:]) for line in response.body.decode().splitlines() if line.startswith("data: ")]
            self.assertTrue(any(event["type"] == "content_block_start" and
                                event.get("content_block", {}).get("type") == "tool_use" for event in events))
            summary = proxy.provider_responses[0]
            self.assertEqual(summary["responseTextBytes"], 0)
            self.assertEqual(summary["nativeToolCallCount"], 1)
            self.assertEqual(summary["nativeToolNames"], ["Read"])
            self.assertEqual(summary["doneReason"], "tool_calls")
            self.assertEqual(summary["forwardedAnthropicToolCallCount"], 1)
        finally:
            response.connection.close()
            proxy.shutdown(); proxy.server_close(); fake.shutdown(); fake.server_close()
            temp.cleanup()

    def test_exhausted_budgets_send_no_tools_and_reject_an_unsolicited_call(self):
        for flag, previous in (
            ("repeatedReadBudgetEnded", [{"name": "Read", "file": "README.md"} for _ in range(3)]),
            ("twoWriteBudgetEnded", [{"name": "Write", "file": name} for name in MODULE.WORKER_FILES["Write"]]),
        ):
            with self.subTest(flag=flag):
                response, proxy, fake, temp = self._proxy_round_trip(
                    False, previous=previous, two_write_budget=flag == "twoWriteBudgetEnded"
                )
                try:
                    self.assertTrue(proxy.calls[-1][flag])
                    self.assertEqual(fake.requests[-1]["tools"], [])
                    self.assertEqual(proxy.used_tools, previous)
                    self.assertEqual(proxy.provider_responses[-1]["forwardedAnthropicToolCallCount"], 0)
                    self.assertNotIn("finalTextSha256", proxy.provider_responses[-1])
                finally:
                    response.connection.close()
                    proxy.shutdown()
                    proxy.server_close()
                    fake.shutdown()
                    fake.server_close()
                    temp.cleanup()

    def _proxy_round_trip(self, unsafe_path, no_partial_content=False, previous=(), two_write_budget=False):
        temp = tempfile.TemporaryDirectory(prefix="guard-chat-translation-")
        root = Path(temp.name)
        project = root / "project"
        project.mkdir()
        subprocess.run(["/usr/bin/git", "init", "-q", "-b", "main", str(project)], check=True)
        subprocess.run(["/usr/bin/git", "-C", str(project), "config", "user.name", "Local QA"], check=True)
        subprocess.run(["/usr/bin/git", "-C", str(project), "config", "user.email", "qa@example.invalid"], check=True)
        (project / "README.md").write_text("synthetic fixture\n")
        subprocess.run(["/usr/bin/git", "-C", str(project), "add", "README.md"], check=True)
        subprocess.run(["/usr/bin/git", "-C", str(project), "commit", "-qm", "fixture"], check=True)
        worktree = root / ".permagent-goal-worktrees" / "worker"
        worktree.parent.mkdir()
        subprocess.run(["/usr/bin/git", "-C", str(project), "worktree", "add", "--detach", str(worktree), "HEAD"], check=True, capture_output=True)

        fake = ThreadingHTTPServer(("127.0.0.1", 0), FakeOllama)
        fake.requests, fake.unsafe_path, fake.no_partial_content = [], unsafe_path, no_partial_content
        threading.Thread(target=fake.serve_forever, daemon=True).start()
        proxy = ThreadingHTTPServer(("127.0.0.1", 0), MODULE.LocalOllamaMessagesProxy)
        proxy.scratch, proxy.project = root, project
        proxy.calls, proxy.used_tools, proxy.upstream_errors, proxy.provider_responses = [], [], [], []
        proxy.model = MODULE.QWEN_MODEL
        proxy.two_write_budget = two_write_budget
        proxy.budget_lock = threading.Lock()
        proxy.spent_writes = {call["file"] for call in previous if call["name"] == "Write"}
        proxy.ollama_url = f"http://127.0.0.1:{fake.server_port}"
        proxy.used_tools = list(previous)
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        body = {
            "model": "claude-opus-5-5", "max_tokens": 4096,
            "system": "unaltered trusted system prompt",
            "messages": [{"role": "user", "content": [{"type": "text", "text": "Read README.md using your tool."}]}],
            "tools": [
                {"name": "Read", "description": "Read a file", "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}}, "required": ["file_path"]}},
                {"name": "Write", "description": "Write a file", "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}, "content": {"type": "string"}}, "required": ["file_path", "content"]}},
            ],
        }
        conn = http.client.HTTPConnection("127.0.0.1", proxy.server_port, timeout=10)
        conn.request("POST", "/v1/messages", body=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
        upstream_response = conn.getresponse()
        response = SimpleNamespace(status=upstream_response.status, body=upstream_response.read(), connection=conn)
        return response, proxy, fake, temp


if __name__ == "__main__":
    unittest.main()
