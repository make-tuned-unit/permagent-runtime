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

MODEL_ID = "mlx-community/Qwen2.5-0.5B-Instruct-4bit"
MODEL_REVISION = "a5339a4131f135d0fdc6a5c8b5bbed2753bbe0f3"
MODEL_WEIGHT_SHA256 = "ddffab9cbc7bf6dde941c6724841eeca8981fcfa81ca20ff8efff1396326d153"
MODEL_ALIAS = "qwen25-05b-split"


from harness_common import (
    FIXED_PROMPT, HERE, ROOT, SPLIT_PORT_BASE, SPLIT_PORT_COUNT, TIMEOUT_SECONDS,
    assistant_text, disable_optional_extensions, free_port, make_sandbox, must,
    read_session_events, request, sha_file, stop_group, verify_mlx_sandbox, wait_http,
)



def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--launcher", type=Path, default=Path("/private/tmp/permagent-20261202-run-candidate"))
    parser.add_argument("--mlx-root", type=Path, default=Path("/private/tmp/permagent-mesh-split-shard"))
    parser.add_argument("--model-dir", type=Path, default=Path("/private/tmp/permagent-qwen-chat/model"))
    parser.add_argument("--receipt", type=Path, default=HERE / "qwen-chat-acceptance.json")
    parser.add_argument("--keep-scratch", action="store_true")
    parser.add_argument("--minimal-text-config", action="store_true",
                        help="disable optional extensions in the disposable profile before creating Chat")
    parser.add_argument("--direct-probe", action="store_true",
                        help="send a short dynamic text request directly to the local adapter, without daemon Chat")
    parser.add_argument("--probe-only", action="store_true",
                        help="test Metal math and loopback/nonlocal sandbox behavior without loading model weights")
    args = parser.parse_args()
    launcher = args.launcher.resolve(strict=True)
    mlx_root = args.mlx_root.resolve(strict=True)
    python = mlx_root / "venv/bin/python"
    mlx_launch = mlx_root / "venv/bin/mlx.launch"
    model_root = args.model_dir.resolve(strict=True)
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
        for filename, local_name in (("ranked_qwen_openai_adapter.py", "ranked_openai_adapter.py"),
                                     ("qwen_serial_reference.py", "serial_reference.py")):
            shutil.copy2(HERE / filename, run_root / local_name)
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

        if args.direct_probe:
            messages = [
                {"role": "system", "content": "Answer briefly and use the supplied facts only."},
                {"role": "user", "content": FIXED_PROMPT},
            ]
            status, response = request(f"http://127.0.0.1:{adapter_port}", "/v1/chat/completions",
                                       method="POST", body={"model": MODEL_ALIAS, "messages": messages,
                                                             "max_tokens": 16, "stream": False})
            must(status == 200 and isinstance(response, dict),
                 f"direct local adapter probe failed: HTTP {status}")
            choices = response.get("choices") or []
            must(len(choices) == 1, "direct adapter response did not contain exactly one choice")
            direct_text = choices[0].get("message", {}).get("content", "")
            stop_group(server); server = None
            rank_records = [json.loads(line) for line in worker_receipt.read_text().splitlines() if line.strip()]
            front = [item for item in rank_records if item.get("kind") == "split_chat_frontend_request"]
            workers = [item for item in rank_records if item.get("kind") == "split_chat_worker_completed"]
            must(len(front) == 1 and len(workers) == 1, "direct adapter probe did not complete on both ranks")
            split, worker = front[0], workers[0]
            must(worker.get("ownedLayerIndices") == list(range(12, 24))
                 and worker.get("activationBytesReceived") == split.get("activationBytesToRank1")
                 and worker.get("activationDtype") == split.get("activationDtype"),
                 "direct probe rank partition or activation byte/dtype receipt mismatched")
            raw_path = raw_requests / f"request-{split['requestId']}.json"
            serial_path = run_root / "serial-reference.json"
            serial_command = ["/usr/bin/sandbox-exec", "-f", str(mlx_policy), str(python),
                              str(run_root / "serial_reference.py"), str(raw_path), str(serial_path)]
            serial_run = subprocess.run(serial_command, cwd=run_root, env=env,
                                        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                        timeout=120, check=False)
            if serial_run.returncode != 0:
                raise RuntimeError("direct Qwen serial reference failed: "
                                   + serial_run.stderr.decode("utf-8", errors="replace")[-1500:])
            serial = json.loads(serial_path.read_text())
            must(split["generatedTokenIdsSha256"] == serial["generatedTokenIdsSha256"]
                 and split["outputText"] == serial["outputText"] == direct_text,
                 "direct probe split/serial/provider response parity failed")
            probe_receipt = {
                "schema": "permagent-qwen-direct-adapter-probe-v1",
                "result": "passed",
                "model": MODEL_ID,
                "revision": MODEL_REVISION,
                "weightSha256": MODEL_WEIGHT_SHA256,
                "directProbe": {"prompt": FIXED_PROMPT, "messages": messages,
                                "promptTokenCount": split["promptTokenCount"],
                                "promptTokenIdsSha256": split["promptTokenIdsSha256"],
                                "renderedPromptSha256": split["renderedPromptSha256"],
                                "outputText": direct_text,
                                "finishReason": split["finishReason"]},
                "ranks": {"rank0Layers": split["rank0LayerIndices"],
                          "rank1Layers": worker["ownedLayerIndices"],
                          "prefillChunkCount": worker["prefillChunkCount"],
                          "activationDtype": split["activationDtype"],
                          "sentActivationBytes": split["activationBytesToRank1"],
                          "receivedActivationBytes": worker["activationBytesReceived"],
                          "fullLoadThenPrune": True},
                "serialReference": {"generatedTokenIdsSha256": serial["generatedTokenIdsSha256"],
                                    "outputText": serial["outputText"]},
                "parity": {"splitEqualsSerial": True, "httpResponseEqualsSplit": True},
                "limitations": ["Direct adapter probe only; not an ordinary product Chat acceptance."],
            }
            args.receipt.parent.mkdir(parents=True, exist_ok=True)
            args.receipt.write_text(json.dumps(probe_receipt, sort_keys=True, indent=2) + "\n")
            completed = True
            print(json.dumps({"result": "passed", "receipt": str(args.receipt),
                              "output": direct_text, "promptTokens": split["promptTokenCount"]}, sort_keys=True))
            return 0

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
        model_config = next((item for item in provider_config["models"]
                             if item.get("name") == MODEL_ALIAS), None)
        must(model_config is not None, "created provider config is missing the selected model")
        # This local model's published maximum is 32,768 positions; make the
        # actual provider route respect that limit rather than default 128K.
        model_config["context_limit"] = 32768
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
        events = read_session_events(base, session_id, token, timeout=180)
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
        must(len(front) > 0 and len(workers) == len(front) and len(rejected) == 0,
             f"expected product provider requests served by both ranks; saw {len(front)} / {len(workers)}")
        serials = []
        for index, split_item in enumerate(front):
            worker_item = next((item for item in workers
                                if item.get("requestIndex") == split_item.get("requestIndex")), None)
            must(worker_item is not None
                 and worker_item.get("rank") == 1
                 and worker_item.get("ownedLayerIndices") == list(range(12, 24))
                 and worker_item.get("prefillTokensProcessed") == split_item["promptTokenCount"]
                 and worker_item.get("activationBytesReceived") == split_item["activationBytesToRank1"]
                 and worker_item.get("activationDtype") == split_item["activationDtype"]
                 and worker_item.get("workerProducedNextTokenIds") is True,
                 "rank-1 worker receipt does not prove actual layer execution")
            raw_path = raw_requests / f"request-{split_item['requestId']}.json"
            must(raw_path.is_file(), "adapter did not preserve exact product messages for serial comparison")
            serial_result = run_root / f"serial-reference-{index}.json"
            reference_command = ["/usr/bin/sandbox-exec", "-f", str(mlx_policy), str(python),
                                 str(run_root / "serial_reference.py"), str(raw_path), str(serial_result)]
            reference_env = dict(env)
            reference = subprocess.run(reference_command, cwd=run_root, env=reference_env,
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=120, check=False)
            if reference.returncode != 0:
                raise RuntimeError("upstream serial reference failed: "
                                   + reference.stderr.decode("utf-8", errors="replace")[-1500:])
            serial_item = json.loads(serial_result.read_text())
            must(split_item["renderedPromptSha256"] == serial_item["renderedPromptSha256"]
                 and split_item["promptTokenIdsSha256"] == serial_item["promptTokenIdsSha256"],
                 "serial reference did not use the exact tokenized product messages")
            must(split_item["generatedTokenIdsSha256"] == serial_item["generatedTokenIdsSha256"]
                 and split_item["outputText"] == serial_item["outputText"],
                 "two-rank and upstream serial outputs differ on a product provider request")
            must(FIXED_PROMPT in json.dumps(json.loads(raw_path.read_text()), ensure_ascii=False),
                 "captured product messages do not contain the fixed public prompt")
            serials.append(serial_item)

        split = front[-1]
        worker = next(item for item in workers if item.get("requestIndex") == split.get("requestIndex"))
        serial = serials[-1]
        must(not rejected, "product request unexpectedly exceeded the pinned model's 32,768-position context")

        end_to_end_match = persisted_text == split["outputText"]
        arithmetic_answer = persisted_text.strip().rstrip(".") == "4"
        result_name = (
            "blocked_by_model_context_window" if rejected else
            "passed" if end_to_end_match and arithmetic_answer else
            "model_output_unhelpful" if end_to_end_match else
            "persisted_output_mismatch"
        )
        receipt = {
            "schema": "permagent-split-chat-qwen-acceptance-v1",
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
            "model": {"repo": "mlx-community/Qwen2.5-0.5B-Instruct-4bit",
                      "revision": "a5339a4131f135d0fdc6a5c8b5bbed2753bbe0f3",
                      "weightSha256": "ddffab9cbc7bf6dde941c6724841eeca8981fcfa81ca20ff8efff1396326d153",
                      "downloadedBytes": 289554588,
                      "layers": 24, "maxPositionEmbeddings": 32768,
                      "rank0Layers": list(range(12)), "rank1Layers": list(range(12, 24)),
                      "processCount": 2, "transport": "MLX ring, loopback only",
                      "maxOutputTokens": 16,
                      "prefillChunkTokens": 512,
                      "weightResidency": "both ranks load the full model and then retain their contiguous 12-layer partition"},
            "requests": [{"requestIndex": item["requestIndex"],
                          "promptTokenCount": item["promptTokenCount"],
                          "promptTokenIdsSha256": item["promptTokenIdsSha256"],
                          "renderedPromptSha256": item["renderedPromptSha256"],
                          "toolSchemaCountReceivedButNotInterpreted": item["toolSchemaCountReceivedButNotInterpreted"],
                          "activationDtype": item["activationDtype"],
                          "activationBytesSentToRank1": item["activationBytesToRank1"],
                          "activationBytesReceivedByRank1": workers[index]["activationBytesReceived"],
                          "outputText": item["outputText"],
                          "finishReason": item["finishReason"],
                          "generatedTokenIdsSha256": item["generatedTokenIdsSha256"],
                          "serialOutputText": serials[index]["outputText"],
                          "serialGeneratedTokenIdsSha256": serials[index]["generatedTokenIdsSha256"]}
                         for index, item in enumerate(front)],
            "split": {"requestCount": len(front), "workerCount": len(workers),
                      "workerPrefillChunks": worker["prefillChunkCount"],
                      "workerPrefillTokens": worker["prefillTokensProcessed"],
                      "workerDecodeSteps": worker["decodeSteps"],
                      "workerActivationBytesReceived": worker["activationBytesReceived"],
                      "rank0ActivationBytesSent": front[0]["activationBytesToRank1"],
                      "rank1ActivationBytesReceived": worker["activationBytesReceived"],
                      "activationDtype": front[0]["activationDtype"],
                      "workerProducedTokenIds": worker["workerProducedNextTokenIds"],
                      "elapsedMs": sum(item["elapsedMs"] for item in front)},
            "serialReferences": [{"path": item["upstreamPath"], "outputText": item["outputText"],
                                  "generatedTokenIdsSha256": item["generatedTokenIdsSha256"],
                                  "elapsedMs": item["elapsedMs"]} for item in serials],
            "productContextLimit": {"rejectedProviderRequests": 0,
                                    "withinFixtureContext": True,
                                    "fixtureContextLimit": 32768},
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
                "The 0.5B quantized checkpoint is a local evaluation model; one short synthetic prompt does not establish general answer quality.",
                "The exact assistant output and quality are recorded; passing requires persisted history to match the split model and answer the fixed arithmetic prompt.",
                "Adapter prompt prefill is chunked at 512 tokens; system content is preserved and requests above 32,752 prompt tokens are rejected rather than truncated.",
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
                          "modelPromptTokens": split["promptTokenCount"],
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
