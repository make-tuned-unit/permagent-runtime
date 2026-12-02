#!/usr/bin/env python3
"""Isolated ordinary-chat acceptance for the two-rank MLX OpenAI adapter.

The daemon receives only loopback access to the test adapter. It is configured
through the shipped custom-provider and Chat-route APIs, then receives a normal
user session reply. No private profile data, network egress or hosted provider
is used. The fixed prompt is public synthetic text.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

MODEL_ALIAS = "smollm2-135m-split"


from harness_common import (
    FIXED_PROMPT, HERE, ROOT, SPLIT_PORT_BASE, SPLIT_PORT_COUNT, TIMEOUT_SECONDS,
    assistant_text, disable_optional_extensions, free_port, make_sandbox, must,
    read_session_events, request, sha_file, stop_group, verify_mlx_sandbox, wait_http,
)



def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher", type=Path, default=Path("/private/tmp/permagent-20261202-run-candidate"))
    parser.add_argument("--mlx-root", type=Path, default=Path("/private/tmp/permagent-mesh-split-shard"))
    parser.add_argument("--receipt", type=Path, default=HERE / "chat-acceptance.json")
    parser.add_argument("--keep-scratch", action="store_true")
    parser.add_argument("--minimal-text-config", action="store_true",
                        help="disable optional extensions in the disposable profile before creating Chat")
    parser.add_argument("--probe-only", action="store_true",
                        help="test Metal math and loopback/nonlocal sandbox behavior without loading model weights")
    args = parser.parse_args()
    launcher = args.launcher.resolve(strict=True)
    mlx_root = args.mlx_root.resolve(strict=True)
    python = mlx_root / "venv/bin/python"
    mlx_launch = mlx_root / "venv/bin/mlx.launch"
    model_root = mlx_root / "model"
    if not python.is_file() or not mlx_launch.is_file() or not (model_root / "config.json").is_file():
        raise RuntimeError("the pinned local model and MLX runtime are not ready")
    daemon_binary = Path("/private/tmp/permagent-agent-qa-target/debug/permagentd")
    daemon_sha = sha_file(daemon_binary) if daemon_binary.is_file() else None
    run_root = Path(tempfile.mkdtemp(prefix="permagent-split-chat-", dir="/private/tmp"))
    profile = run_root / "profile"
    profile.mkdir(mode=0o700)
    profile.chmod(0o700)
    raw_requests = run_root / "captured-requests"
    raw_requests.mkdir(mode=0o700)
    raw_requests.chmod(0o700)
    private_bin = run_root / "bin"
    private_bin.mkdir(mode=0o700)
    mktemp_wrapper = private_bin / "mktemp"
    mktemp_wrapper.write_text('''#!/bin/sh
if [ "$#" -eq 0 ]; then
  exec /usr/bin/mktemp "$SPLIT_CHAT_TMPDIR/tmp.XXXXXXXXXX"
fi
exec /usr/bin/mktemp "$@"
''')
    mktemp_wrapper.chmod(0o700)
    daemon_port, adapter_port = free_port(), free_port()
    while adapter_port == daemon_port:
        adapter_port = free_port()
    daemon_policy = make_sandbox(run_root, model_root, daemon_port, adapter_port)
    mlx_policy = make_sandbox(run_root, model_root, daemon_port, adapter_port,
                              allow_metal=True)
    base = f"http://127.0.0.1:{daemon_port}"
    adapter_log = run_root / "adapter.log"
    daemon_log = run_root / "daemon.log"
    worker_receipt = run_root / "split-ranks.jsonl"
    local_raw: dict[str, str] = {}
    server: subprocess.Popen | None = None
    daemon: subprocess.Popen | None = None
    completed = False
    try:
        for filename in ("ranked_openai_adapter.py", "serial_reference.py"):
            shutil.copy2(HERE / filename, run_root / filename)
        offline_env = {
            key: value for key, value in os.environ.items()
            if not any(secret in key.upper() for secret in ("API_KEY", "TOKEN", "SECRET", "CREDENTIAL", "PASSWORD"))
            and not key.upper().startswith(("GOOSE_", "PERMAGENT_", "OPENAI_", "ANTHROPIC_", "OLLAMA_"))
        }
        env = dict(offline_env)
        env.update({
            "PERMAGENT_PATH_ROOT": str(profile), "HOME": str(profile), "TMPDIR": str(run_root),
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8",
            "GOOSE_TELEMETRY_ENABLED": "false", "HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1",
            "TOKENIZERS_PARALLELISM": "false", "MESH_PRETRAINED_MODEL_DIR": str(model_root),
            "MESH_CHAT_PORT": str(adapter_port), "MESH_CHAT_MODEL_ALIAS": MODEL_ALIAS,
            "MESH_CHAT_RAW_REQUEST_DIR": str(raw_requests), "MESH_CHAT_RECEIPT_PATH": str(worker_receipt),
        })
        verify_mlx_sandbox(mlx_policy, python, run_root, env, adapter_port)
        if args.probe_only:
            completed = True
            print(json.dumps({"result": "mlx_sandbox_probe_passed", "metal": "numeric op passed",
                              "loopback": "allowed", "nonlocalConnect": "sandbox denied",
                              "scratch": str(run_root) if args.keep_scratch else None}, sort_keys=True))
            return 0
        server_command = ["/usr/bin/sandbox-exec", "-f", str(mlx_policy), str(mlx_launch),
                          "--hosts", "127.0.0.1", "--repeat-hosts", "2", "--backend", "ring",
                          "--starting-port", str(SPLIT_PORT_BASE), "--cwd", str(run_root),
                          "--python", str(python), "--env", f"TMPDIR={run_root}", "--",
                          str(run_root / "ranked_openai_adapter.py")]
        server_env = dict(env)
        server_env["PATH"] = f"{private_bin}:{env['PATH']}"
        server_env["SPLIT_CHAT_TMPDIR"] = str(run_root)
        with adapter_log.open("wb") as output:
            server = subprocess.Popen(server_command, cwd=run_root, env=server_env, stdout=output,
                                      stderr=subprocess.STDOUT, start_new_session=True)
        adapter_ready = wait_http(f"http://127.0.0.1:{adapter_port}/health", server, 120, "two-rank adapter")

        daemon_env = dict(offline_env)
        daemon_env.update({
            "PERMAGENT_PATH_ROOT": str(profile), "HOME": str(profile), "TMPDIR": str(run_root),
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "en_US.UTF-8",
            "GOOSE_TELEMETRY_ENABLED": "false",
        })
        with daemon_log.open("wb") as output:
            daemon = subprocess.Popen(["/usr/bin/sandbox-exec", "-f", str(daemon_policy), str(launcher),
                                       "agent", "--host", "127.0.0.1", "--port", str(daemon_port)],
                                      cwd=run_root, env=daemon_env, stdout=output, stderr=subprocess.STDOUT,
                                      start_new_session=True)
        token_path = profile / "secrets/daemon_token.json"
        deadline = time.monotonic() + 45
        token = None
        daemon_ready = False
        last_ready_error = "daemon token not created yet"
        while time.monotonic() < deadline:
            if daemon.poll() is not None:
                raise RuntimeError(f"candidate daemon exited early ({daemon.returncode})")
            if token_path.is_file():
                try:
                    token = json.loads(token_path.read_text())["token"]
                    status, payload = request(base, "/status", token, timeout=3)
                    if status == 200:
                        daemon_ready = True
                        break
                    last_ready_error = f"GET /status returned HTTP {status}: {payload!r}"
                except Exception as error:
                    last_ready_error = f"GET /status failed: {type(error).__name__}: {error}"
            time.sleep(0.25)
        if not token or not daemon_ready:
            raise RuntimeError(f"isolated daemon did not become ready ({last_ready_error})")

        provider_payload = {
            "engine": "openai_compatible", "display_name": "Split Chat Acceptance Fixture",
            "api_url": f"http://127.0.0.1:{adapter_port}/v1/chat/completions",
            "api_key": "", "models": [MODEL_ALIAS], "supports_streaming": False,
            "requires_auth": False,
        }
        status, provider = request(base, "/config/custom-providers", token, "POST", provider_payload)
        must(status == 200 and isinstance(provider, dict) and provider.get("provider_name"),
             f"could not configure ordinary custom provider: HTTP {status}")
        provider_id = provider["provider_name"]
        # The Add Custom Provider API currently creates self-hosted endpoints
        # with PaidApi cost classification. For this known local-only fixture,
        # set its isolated config to local_free then use the ordinary provider
        # update endpoint, which preserves that existing classification.
        provider_file = profile / "custom_providers" / f"{provider_id}.json"
        provider_config = json.loads(provider_file.read_text())
        provider_config["cost_tier"] = "local_free"
        provider_file.write_text(json.dumps(provider_config, indent=2) + "\n")
        provider_file.chmod(0o600)
        status, _ = request(base, f"/config/custom-providers/{urllib.parse.quote(provider_id)}",
                            token, "PUT", provider_payload)
        must(status == 200, f"could not refresh local-free provider config: HTTP {status}")
        status, route_result = request(base, "/config/model-route", token, "POST",
                                       {"role": "chat", "provider": provider_id, "model": MODEL_ALIAS})
        must(status == 200, f"could not select isolated Chat route: HTTP {status}")
        disabled_extensions = disable_optional_extensions(base, token) if args.minimal_text_config else 0
        status, session = request(base, "/api/sessions", token, "POST", {"workingDir": str(run_root)})
        must(status == 200 and isinstance(session, dict) and session.get("id"),
             f"could not create ordinary user chat: HTTP {status}")
        session_id = session["id"]
        status, resolved = request(base, f"/config/chat-route/{urllib.parse.quote(session_id)}", token)
        must(status == 200 and resolved.get("provider") == provider_id and resolved.get("model") == MODEL_ALIAS,
             "the new chat did not resolve to the configured split provider/model")

        request_id = str(uuid.uuid4())
        message = {
            "role": "user", "created": int(time.time()),
            "content": [{"type": "text", "text": FIXED_PROMPT}],
            "metadata": {"userVisible": True, "agentVisible": True},
        }
        reply_payload = {
            "request_id": request_id, "user_message": message, "origin": "typed",
            "expected_chat_route": {"provider": provider_id, "model": MODEL_ALIAS},
        }
        status, accepted = request(base, f"/sessions/{urllib.parse.quote(session_id)}/reply",
                                   token, "POST", reply_payload, timeout=30)
        must(status == 200 and accepted.get("request_id") == request_id,
             f"ordinary Chat reply was not accepted: HTTP {status}")
        events = read_session_events(base, session_id, token, timeout=90)
        terminal = events[-1]
        if terminal.get("type") == "Error":
            raise RuntimeError(f"ordinary chat ended with daemon error: {terminal.get('error')}")
        must(terminal.get("type") == "Finish", "ordinary chat did not finish normally")
        status, stored = request(base, f"/api/sessions/{urllib.parse.quote(session_id)}", token)
        must(status == 200, f"could not read persisted chat history: HTTP {status}")
        persisted_text, assistant_message_count = assistant_text(stored)
        route_at_readback = {"provider": stored.get("provider_name"),
                             "model": (stored.get("model_config") or {}).get("model_name")}
        must(route_at_readback == {"provider": provider_id, "model": MODEL_ALIAS},
             f"persisted session route differs from selected split route: {route_at_readback}")

        stop_group(daemon); daemon = None
        stop_group(server); server = None
        if not worker_receipt.is_file():
            raise RuntimeError(
                "the chat finished without a split-rank receipt; the provider adapter likely failed "
                f"before inference. Inspect {adapter_log} in the retained scratch directory."
            )
        rank_records = [json.loads(line) for line in worker_receipt.read_text().splitlines() if line.strip()]
        front = [item for item in rank_records if item.get("kind") == "split_chat_frontend_request"]
        workers = [item for item in rank_records if item.get("kind") == "split_chat_worker_completed"]
        rejected = [item for item in rank_records if item.get("kind") == "split_chat_request_rejected"]
        must(len(front) == 1 and len(workers) == 1 and len(rejected) <= 1,
             f"expected one ordinary provider request served by one worker call; saw {len(front)} / {len(workers)}")
        split = front[0]
        worker = workers[0]
        must(worker.get("rank") == 1 and worker.get("ownedLayerIndices") == list(range(15, 30))
             and worker.get("generatedSteps", 0) > 0 and worker.get("workerProducedNextTokenIds") is True,
             "rank-1 worker receipt does not prove actual layer execution")
        raw_path = raw_requests / f"request-{split['requestId']}.json"
        must(raw_path.is_file(), "adapter did not preserve the exact request messages for serial comparison")
        serial_result = run_root / "serial-reference.json"
        reference_env = dict(env)
        reference_command = ["/usr/bin/sandbox-exec", "-f", str(mlx_policy), str(python),
                             str(run_root / "serial_reference.py"), str(raw_path), str(serial_result)]
        reference = subprocess.run(reference_command, cwd=run_root, env=reference_env,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=120, check=False)
        if reference.returncode != 0:
            raise RuntimeError("upstream serial reference failed: "
                               + reference.stderr.decode("utf-8", errors="replace")[-1500:])
        serial = json.loads(serial_result.read_text())
        must(split["renderedPromptSha256"] == serial["renderedPromptSha256"]
             and split["promptTokenIdsSha256"] == serial["promptTokenIdsSha256"],
             "serial reference did not use the exact tokenized messages from the actual product request")
        must(split["generatedTokenIdsSha256"] == serial["generatedTokenIdsSha256"]
             and split["outputText"] == serial["outputText"],
             "two-rank and upstream serial outputs differ on the exact ordinary product request")
        if rejected:
            must(rejected[0].get("reason") == "model_context_limit"
                 and rejected[0].get("renderedPromptTokenCount", 0) > 8192,
                 "rejected product request did not exceed the pinned model's 8,192-token position limit")
        must(FIXED_PROMPT in json.dumps(json.loads(raw_path.read_text()), ensure_ascii=False),
             "captured provider request does not contain the fixed public prompt")

        end_to_end_match = persisted_text == split["outputText"]
        arithmetic_answer = persisted_text.strip().rstrip(".") == "4"
        result_name = (
            "blocked_by_model_context_window" if rejected else
            "passed" if end_to_end_match and arithmetic_answer else
            "model_output_unhelpful" if end_to_end_match else
            "persisted_output_mismatch"
        )
        receipt = {
            "schema": "permagent-split-chat-acceptance-v1",
            "result": result_name,
            "candidateDaemonSha256": daemon_sha,
            "ordinaryProductPath": [
                "POST /config/custom-providers (OpenAI-compatible, local no-auth endpoint)",
                "POST /config/model-route (Chat role)", "POST /api/sessions",
                "POST /sessions/{id}/reply", "GET /sessions/{id}/events (Finish)",
                "GET /api/sessions/{id} (persisted assistant message)",
            ],
            "provider": {"id": provider_id, "model": MODEL_ALIAS, "source": "user-defined local OpenAI-compatible provider",
                         "supportsStreaming": False, "endpointHost": "127.0.0.1",
                         "endpointPort": adapter_port, "costTier": "local_free",
                         "localCostTierSetup": "isolated provider definition set to local_free then persisted through ordinary provider-update API"},
            "profileConfiguration": {"mode": "text_only" if args.minimal_text_config else "default",
                                      "optionalExtensionsDisabled": disabled_extensions},
            "model": {"repo": "mlx-community/SmolLM2-135M-Instruct",
                      "revision": "422de227b90002f443a21a58b1087f6ee7632731",
                      "weightSha256": "989e3ef746b41999ca096055a60c87057b8e842824253391bc0d9ed8dfc6936e",
                      "layers": 30, "maxPositionEmbeddings": 8192,
                      "rank0Layers": list(range(15)), "rank1Layers": list(range(15, 30)),
                      "processCount": 2, "transport": "MLX ring, loopback only"},
            "request": {"prompt": FIXED_PROMPT, "promptTokenCount": split["promptTokenCount"],
                        "promptTokenIdsSha256": split["promptTokenIdsSha256"],
                        "renderedPromptSha256": split["renderedPromptSha256"],
                        "toolSchemaCountReceivedButNotInterpreted": split["toolSchemaCountReceivedButNotInterpreted"]},
            "split": {"requestCount": len(front), "workerCount": len(workers),
                      "workerGeneratedSteps": worker["generatedSteps"],
                      "workerActivationBytesReceived": worker["activationBytesReceived"],
                      "workerProducedTokenIds": worker["workerProducedNextTokenIds"],
                      "outputText": split["outputText"],
                      "generatedTokenIdsSha256": split["generatedTokenIdsSha256"],
                      "elapsedMs": split["elapsedMs"]},
            "serialReference": {"path": serial["upstreamPath"], "outputText": serial["outputText"],
                                "generatedTokenIdsSha256": serial["generatedTokenIdsSha256"],
                                "elapsedMs": serial["elapsedMs"]},
            "productContextLimit": ({
                "rejectedProviderRequests": len(rejected),
                "reason": rejected[0]["reason"],
                "messageCount": rejected[0]["messageCount"],
                "messageChars": rejected[0]["messageChars"],
                "renderedPromptTokenCount": rejected[0]["renderedPromptTokenCount"],
                "renderedPromptSha256": rejected[0]["renderedPromptSha256"],
                "fixtureContextLimit": rejected[0]["fixtureContextLimit"],
                "systemAndToolContextWasNotTrimmedOrReplaced": True,
            } if rejected else {"rejectedProviderRequests": 0, "withinFixtureContext": True}),
            "parity": {"sameActualProductMessages": True, "sameTokenization": True,
                       "sameGreedyTokenIds": True, "sameDecodedText": True,
                       "persistedAssistantMatchesSplit": end_to_end_match,
                       "endToEndChatSucceeded": end_to_end_match and arithmetic_answer,
                       "fixedPromptAnswerWasCorrect": arithmetic_answer},
            "persistence": {"sessionId": session_id, "assistantMessageCountAfterPrompt": assistant_message_count,
                            "storedProvider": provider_id, "storedModel": MODEL_ALIAS,
                            "finishEventReceived": True,
                            "assistantText": persisted_text},
            "machine": {"platform": "macOS Apple Silicon; one physical host",
                        "topology": "two local MLX rank processes; no second device"},
            "limitations": [
                "135M research checkpoint; output quality is reported, not promoted as production quality.",
                "The exact assistant output and quality are recorded; passing requires persisted history to match the split model and answer the fixed arithmetic prompt.",
                "The model has 8,192 learned position embeddings; the adapter refuses larger product prompts before computation and never truncates or replaces system content.",
                "The Add Custom Provider UI payload has no cost-tier field; the harness set local_free only in its isolated provider file before the normal update route.",
                "One local adapter handles plain system/user/assistant text only; image and structured content are rejected.",
                "Tool schemas are accepted as metadata but not interpreted by this text-only adapter; no tool execution or fixed/canned response path exists.",
                "This demonstrates ordinary product Chat routing to a single user-configured split endpoint, not Mesh group job dispatch.",
                "A single local Mac with loopback ranks is protocol and computation evidence, not a multi-device speed claim.",
            ],
        }
        args.receipt.parent.mkdir(parents=True, exist_ok=True)
        args.receipt.write_text(json.dumps(receipt, sort_keys=True, indent=2) + "\n")
        completed = True
        print(json.dumps({"result": receipt["result"], "receipt": str(args.receipt),
                          "splitOutput": split["outputText"], "serialOutput": serial["outputText"],
                          "modelPromptTokens": rejected[0]["renderedPromptTokenCount"],
                          "daemonSha256": daemon_sha}, sort_keys=True))
        return 0 if result_name == "passed" else 2
    finally:
        stop_group(daemon)
        stop_group(server)
        if not args.keep_scratch:
            shutil.rmtree(run_root, ignore_errors=True)
        else:
            print(f"scratch retained at {run_root}")


if __name__ == "__main__":
    raise SystemExit(main())
