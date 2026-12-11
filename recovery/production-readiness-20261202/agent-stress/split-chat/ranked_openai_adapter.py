#!/usr/bin/env python3
"""Test-only OpenAI-compatible server backed by two real MLX layer ranks.

The endpoint accepts one ordinary text chat-completions request at a time.
Rank zero owns embeddings/layers 0..14 and serves HTTP; rank one owns layers
15..29 and produces the next token. Activations cross MLX ring between two
processes. This is an acceptance adapter, not a general model server.
"""

from __future__ import annotations

import hashlib
import json
import os
import platform
import time
import traceback
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from typing import Any

import mlx.core as mx
from mlx_lm import load
from mlx_lm.models.base import create_attention_mask

MODEL_ID = "mlx-community/SmolLM2-135M-Instruct"
MODEL_REVISION = "422de227b90002f443a21a58b1087f6ee7632731"
LAYERS = 30
WIDTH = 576
PORT = int(os.environ.get("MESH_CHAT_PORT", "18081"))
MODEL_ALIAS = os.environ.get("MESH_CHAT_MODEL_ALIAS", "smollm2-135m-split")
MAX_POSITION_EMBEDDINGS = 8192
MAX_OUTPUT_TOKENS = 64
MAX_PROMPT_TOKENS = MAX_POSITION_EMBEDDINGS - MAX_OUTPUT_TOKENS
MODEL_DIR = Path(os.environ["MESH_PRETRAINED_MODEL_DIR"]).resolve(strict=True)
RAW_REQUEST_DIR = Path(os.environ["MESH_CHAT_RAW_REQUEST_DIR"]).resolve(strict=True)
RECEIPT_PATH = Path(os.environ["MESH_CHAT_RECEIPT_PATH"]).resolve()
EXPECTED_FILE_HASHES = {
    "config.json": "f5365fe3a752f61675ac4822e102cf34ab56ad92af8ed9c3ebc26b57a691a6e3",
    "tokenizer.json": "7d27c493c729a66ecefc837280b05d948b1ed50d130eebdbf911b1b36cf38ed7",
    "tokenizer_config.json": "a27f638bd2831f5c3dea654a75838930f2b11fbe550c4d4e1d5d7bd07157b2ee",
    "special_tokens_map.json": "2b7379f3ae813529281a5c602bc5a11c1d4e0a99107aaa597fe936c1e813ca52",
    "model.safetensors": "989e3ef746b41999ca096055a60c87057b8e842824253391bc0d9ed8dfc6936e",
}


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def verify_model_files() -> None:
    config = json.loads((MODEL_DIR / "config.json").read_text())
    expected_config = {"model_type": "llama", "num_hidden_layers": 30, "hidden_size": 576,
                       "num_attention_heads": 9, "num_key_value_heads": 3, "torch_dtype": "bfloat16"}
    if any(config.get(key) != value for key, value in expected_config.items()):
        raise RuntimeError("local model configuration differs from the pinned SmolLM2 fixture")
    for name, expected in EXPECTED_FILE_HASHES.items():
        digest = hashlib.sha256()
        with (MODEL_DIR / name).open("rb") as handle:
            for chunk in iter(lambda: handle.read(4 * 1024 * 1024), b""):
                digest.update(chunk)
        if digest.hexdigest() != expected:
            raise RuntimeError(f"pinned model file hash mismatch: {name}")


def append_jsonl(path: Path, record: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    data = (json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n").encode()
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    try:
        os.write(fd, data)
        os.fsync(fd)
    finally:
        os.close(fd)


def plain_messages(raw: Any) -> list[dict[str, str]]:
    if not isinstance(raw, list) or not raw or len(raw) > 32:
        raise ValueError("messages must contain 1..32 entries")
    messages: list[dict[str, str]] = []
    total_chars = 0
    for item in raw:
        if not isinstance(item, dict) or item.get("role") not in {"system", "user", "assistant"}:
            raise ValueError("the fixture supports system, user and assistant text messages only")
        content = item.get("content")
        if not isinstance(content, str):
            raise ValueError("the fixture does not support image or structured content")
        total_chars += len(content)
        if total_chars > 128_000:
            raise ValueError("chat text exceeds the fixture's 128,000 character safety limit")
        messages.append({"role": item["role"], "content": content})
    return messages


def tokenize_prompt(tokenizer, messages: list[dict[str, str]]) -> tuple[str, list[int]]:
    rendered = tokenizer.apply_chat_template(messages, tokenize=False, add_generation_prompt=True)
    add_special_tokens = tokenizer.bos_token is None or not rendered.startswith(tokenizer.bos_token)
    prompt_ids = tokenizer.encode(rendered, add_special_tokens=add_special_tokens)
    return rendered, [int(token) for token in prompt_ids]


def encoded_prompt(tokenizer, messages: list[dict[str, str]]) -> tuple[str, list[int]]:
    rendered, prompt_ids = tokenize_prompt(tokenizer, messages)
    if not prompt_ids or len(prompt_ids) > MAX_PROMPT_TOKENS:
        raise ValueError(
            f"rendered chat has {len(prompt_ids)} tokens; fixture prompt limit is {MAX_PROMPT_TOKENS} "
            f"for {MAX_POSITION_EMBEDDINGS} positions with {MAX_OUTPUT_TOKENS} output tokens"
        )
    return rendered, prompt_ids


def activate(hidden, layers, cache):
    for layer, layer_cache in zip(layers, cache, strict=True):
        hidden = layer(hidden, create_attention_mask(hidden, layer_cache), cache=layer_cache)
    return hidden


class SplitRuntime:
    def __init__(self, rank, group, model, tokenizer):
        self.rank = rank
        self.group = group
        self.model = model
        self.tokenizer = tokenizer
        self.layers = model.model.layers
        self.dtype = model.model.embed_tokens.weight.dtype
        self.request_index = 0

    def generate(self, request_id: str, messages: list[dict[str, str]], max_tokens: int,
                 tool_schema_count: int):
        rendered, prompt_ids = encoded_prompt(self.tokenizer, messages)
        raw_path = RAW_REQUEST_DIR / f"request-{request_id}.json"
        raw_path.write_text(json.dumps({"messages": messages, "max_tokens": max_tokens}, ensure_ascii=False))
        os.chmod(raw_path, 0o600)
        prompt_hash = sha(rendered.encode("utf-8"))
        token_ids: list[int] = []
        cache = self.model.make_cache()
        sent_activation_bytes = 0
        tick_started = time.perf_counter()

        mx.eval(mx.distributed.send(mx.array([1, len(prompt_ids)], dtype=mx.int32), 1, group=self.group))
        for step in range(max_tokens):
            chunk = prompt_ids if step == 0 else [token_ids[-1]]
            input_ids = mx.array([chunk], dtype=mx.int32)
            hidden = self.model.model.embed_tokens(input_ids)
            hidden = activate(hidden, self.layers, cache)
            sent_activation_bytes += int(hidden.nbytes)
            mx.eval(mx.distributed.send(mx.array([2, len(chunk)], dtype=mx.int32), 1, group=self.group))
            mx.eval(mx.distributed.send(hidden, 1, group=self.group))
            next_id = mx.distributed.recv((1,), mx.int32, 1, group=self.group)
            mx.eval(next_id)
            token_id = int(next_id.item())
            if token_id in self.tokenizer.eos_token_ids:
                break
            token_ids.append(token_id)
        mx.eval(mx.distributed.send(mx.array([0, 0], dtype=mx.int32), 1, group=self.group))
        mx.synchronize()
        elapsed_ms = round((time.perf_counter() - tick_started) * 1000, 3)
        text = self.tokenizer.decode(token_ids, skip_special_tokens=True)
        self.request_index += 1
        append_jsonl(RECEIPT_PATH, {
            "kind": "split_chat_frontend_request",
            "requestIndex": self.request_index,
            "requestId": request_id,
            "model": MODEL_ID,
            "revision": MODEL_REVISION,
            "modelAlias": MODEL_ALIAS,
            "rank0LayerIndices": list(range(15)),
            "rank1LayerIndices": list(range(15, 30)),
            "promptTokenCount": len(prompt_ids),
            "promptTokenIdsSha256": sha(json.dumps(prompt_ids, separators=(",", ":")).encode()),
            "renderedPromptSha256": prompt_hash,
            "generatedTokenIds": token_ids,
            "generatedTokenIdsSha256": sha(json.dumps(token_ids, separators=(",", ":")).encode()),
            "outputText": text,
            "maxTokens": max_tokens,
            "activationBytesToRank1": sent_activation_bytes,
            "elapsedMs": elapsed_ms,
            "toolSchemaCountReceivedButNotInterpreted": tool_schema_count,
        })
        return text, prompt_ids, token_ids, elapsed_ms


class Handler(BaseHTTPRequestHandler):
    runtime: SplitRuntime

    def log_message(self, _format: str, *_args) -> None:
        # Request URLs and message content are deliberately not logged.
        return

    def send_json(self, status: int, value: dict[str, Any]) -> None:
        body = json.dumps(value, separators=(",", ":")).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        if self.path == "/health":
            self.send_json(200, {"ok": True, "model": MODEL_ALIAS, "ranks": 2, "layers": [15, 15]})
        elif self.path == "/v1/models":
            self.send_json(200, {"object": "list", "data": [{"id": MODEL_ALIAS, "object": "model"}]})
        else:
            self.send_error(404)

    def do_POST(self) -> None:
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if size <= 0 or size > 1_000_000:
                raise ValueError("request body must be between 1 and 1,000,000 bytes")
            request = json.loads(self.rfile.read(size))
            if request.get("model") != MODEL_ALIAS:
                raise ValueError("unknown model alias")
            if request.get("stream") is True:
                raise ValueError("fixture accepts non-streaming requests only")
            messages = plain_messages(request.get("messages"))
            requested = request.get("max_tokens", request.get("max_completion_tokens", 16))
            if not isinstance(requested, int) or requested < 1:
                raise ValueError("max_tokens must be a positive integer")
            max_tokens = min(requested, MAX_OUTPUT_TOKENS)
            request_id = f"split-{int(time.time_ns())}"
            tools = request.get("tools", [])
            if not isinstance(tools, list):
                raise ValueError("tools must be an array when present")
            text, prompt_ids, token_ids, elapsed_ms = self.runtime.generate(
                request_id, messages, max_tokens, len(tools))
            # A single response is emitted only after all tokens came from the
            # rank-1 layer process; no canned/fallback answer path exists.
            self.send_json(200, {
                "id": f"chatcmpl-{request_id}", "object": "chat.completion",
                "created": int(time.time()), "model": MODEL_ALIAS,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": text},
                             "finish_reason": "stop" if len(token_ids) < max_tokens else "length"}],
                "usage": {"prompt_tokens": len(prompt_ids), "completion_tokens": len(token_ids),
                          "total_tokens": len(prompt_ids) + len(token_ids)},
                "x_fixture_elapsed_ms": elapsed_ms,
            })
        except ValueError as error:
            message = str(error)
            if "rendered chat has" in message:
                # Record only bounded metadata and hashes for an oversized
                # actual product request; never persist its prompt text.
                try:
                    tokenized_messages = plain_messages(request.get("messages"))
                    rendered, prompt_ids = tokenize_prompt(self.runtime.tokenizer, tokenized_messages)
                    append_jsonl(RECEIPT_PATH, {
                        "kind": "split_chat_request_rejected",
                        "reason": "model_context_limit",
                        "model": MODEL_ID,
                        "revision": MODEL_REVISION,
                        "messageCount": len(tokenized_messages),
                        "messageChars": sum(len(item["content"]) for item in tokenized_messages),
                        "renderedPromptTokenCount": len(prompt_ids),
                        "renderedPromptSha256": sha(rendered.encode("utf-8")),
                        "promptTokenIdsSha256": sha(json.dumps(prompt_ids, separators=(",", ":")).encode()),
                        "fixtureContextLimit": MAX_POSITION_EMBEDDINGS,
                        "fixturePromptLimit": MAX_PROMPT_TOKENS,
                    })
                except Exception:
                    pass
            self.send_json(400, {"error": {"message": message, "type": "fixture_request_error"}})
        except Exception as error:
            self.send_json(400, {"error": {"message": str(error), "type": "fixture_request_error"}})


def main() -> None:
    if os.environ.get("HF_HUB_OFFLINE") != "1" or os.environ.get("TRANSFORMERS_OFFLINE") != "1":
        raise RuntimeError("Run only from the offline acceptance harness")
    verify_model_files()
    model, tokenizer = load(str(MODEL_DIR))
    if len(model.model.layers) != LAYERS:
        raise RuntimeError(f"expected {LAYERS} model layers")
    mx.eval(model.parameters())
    mx.synchronize()
    group = mx.distributed.init(backend="ring", strict=True)
    if group.size() != 2:
        raise RuntimeError(f"expected exactly two MLX ranks, got {group.size()}")
    rank = group.rank()
    original = model.model.layers
    owned = list(range(0, 15)) if rank == 0 else list(range(15, 30))
    model.model.layers = [original[index] for index in owned]
    del original
    if len(model.model.layers) != 15 or len(model.make_cache()) != 15:
        raise RuntimeError(f"rank {rank} does not own exactly 15 layers")
    mx.synchronize()
    if rank == 1:
        worker_loop(group, model, tokenizer)
        return
    runtime = SplitRuntime(rank, group, model, tokenizer)
    Handler.runtime = runtime
    server = HTTPServer(("127.0.0.1", PORT), Handler)
    print(json.dumps({"kind": "split_chat_adapter_ready", "port": PORT, "model": MODEL_ID,
                      "revision": MODEL_REVISION, "ranks": 2,
                      "python": platform.python_version(),
                      "rank0LayerIndices": owned, "rank1LayerIndices": list(range(15, 30))}), flush=True)
    server.serve_forever(poll_interval=0.25)


def worker_loop(group, model, tokenizer) -> None:
    layers = model.model.layers
    dtype = model.model.embed_tokens.weight.dtype
    request_index = 0
    while True:
        start = mx.distributed.recv((2,), mx.int32, 0, group=group)
        mx.eval(start)
        if int(start[0].item()) == -1:
            break
        if int(start[0].item()) != 1:
            raise RuntimeError("rank 1 received an invalid request-start message")
        prompt_len = int(start[1].item())
        cache = model.make_cache()
        steps = 0
        activation_bytes = 0
        while True:
            control = mx.distributed.recv((2,), mx.int32, 0, group=group)
            mx.eval(control)
            kind, chunk_len = int(control[0].item()), int(control[1].item())
            if kind == 0:
                break
            if kind != 2 or chunk_len < 1 or chunk_len > max(prompt_len, 1):
                raise RuntimeError("rank 1 received an invalid activation header")
            hidden = mx.distributed.recv((1, chunk_len, WIDTH), dtype, 0, group=group)
            mx.eval(hidden)
            activation_bytes += int(hidden.nbytes)
            hidden = activate(hidden, layers, cache)
            hidden = model.model.norm(hidden)
            logits = model.model.embed_tokens.as_linear(hidden[:, -1:, :])[:, 0, :]
            token = mx.argmax(logits, axis=-1).astype(mx.int32)
            mx.eval(mx.distributed.send(token, 0, group=group))
            steps += 1
        request_index += 1
        append_jsonl(RECEIPT_PATH, {
            "kind": "split_chat_worker_completed",
            "rank": 1,
            "requestIndex": request_index,
            "model": MODEL_ID,
            "revision": MODEL_REVISION,
            "ownedLayerIndices": list(range(15, 30)),
            "ownedLayerCount": len(layers),
            "promptTokenCount": prompt_len,
            "generatedSteps": steps,
            "activationBytesReceived": activation_bytes,
            "workerProducedNextTokenIds": True,
        })


if __name__ == "__main__":
    try:
        main()
    except Exception:
        traceback.print_exc()
        raise
