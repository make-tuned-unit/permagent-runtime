#!/usr/bin/env python3
"""OpenAI-compatible acceptance adapter backed by two local Qwen MLX ranks.

Rank zero owns embeddings/layers 0..11 and serves HTTP; rank one owns layers
12..23 and produces next-token IDs. Prompt prefill transfers in bounded
chunks. This is a test adapter, not a general model server.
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
from mlx_lm.models.cache import KVCache

MODEL_ID = "mlx-community/Qwen2.5-0.5B-Instruct-4bit"
MODEL_REVISION = "a5339a4131f135d0fdc6a5c8b5bbed2753bbe0f3"
MODEL_WEIGHT_SHA256 = "ddffab9cbc7bf6dde941c6724841eeca8981fcfa81ca20ff8efff1396326d153"
LAYERS = 24
WIDTH = 896
RANK0_LAYERS = list(range(0, 12))
RANK1_LAYERS = list(range(12, 24))
PREFILL_CHUNK_TOKENS = 512
PORT = int(os.environ.get("MESH_CHAT_PORT", "18081"))
MODEL_ALIAS = os.environ.get("MESH_CHAT_MODEL_ALIAS", "qwen25-05b-split")
MAX_POSITION_EMBEDDINGS = 32768
MAX_OUTPUT_TOKENS = 16
MAX_PROMPT_TOKENS = MAX_POSITION_EMBEDDINGS - MAX_OUTPUT_TOKENS
MODEL_DIR = Path(os.environ["MESH_PRETRAINED_MODEL_DIR"]).resolve(strict=True)
RAW_REQUEST_DIR = Path(os.environ["MESH_CHAT_RAW_REQUEST_DIR"]).resolve(strict=True)
RECEIPT_PATH = Path(os.environ["MESH_CHAT_RECEIPT_PATH"]).resolve()
EXPECTED_FILE_HASHES = {
    "config.json": "b045e57ea90b8f1b35f89f954b176a5c1faa02bd0af2c89bcec191239d66cef4",
    "tokenizer.json": "a8506e7111b80c6d8635951a02eab0f4e1a8e4e5772da83846579e97b16f61bf",
    "tokenizer_config.json": "f7c61e32b7a17d19bf8e7037dcb74079a833e53ea9801f24008cac68458f03b7",
    "special_tokens_map.json": "76862e765266b85aa9459767e33cbaf13970f327a0e88d1c65846c2ddd3a1ecd",
    "vocab.json": "ca10d7e9fb3ed18575dd1e277a2579c16d108e32f27439684afa0e10b1440910",
    "merges.txt": "8831e4f1a044471340f7c0a83d7bd71306a5b867e95fd870f74d0c5308a904d5",
    "added_tokens.json": "58b54bbe36fc752f79a24a271ef66a0a0830054b4dfad94bde757d851968060b",
    "model.safetensors": MODEL_WEIGHT_SHA256,
}


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def verify_model_files() -> None:
    config = json.loads((MODEL_DIR / "config.json").read_text())
    expected_config = {"model_type": "qwen2", "num_hidden_layers": LAYERS, "hidden_size": WIDTH,
                       "num_attention_heads": 14, "num_key_value_heads": 2,
                       "max_position_embeddings": MAX_POSITION_EMBEDDINGS}
    if any(config.get(key) != value for key, value in expected_config.items()):
        raise RuntimeError("local model configuration differs from the pinned Qwen2.5 fixture")
    if config.get("quantization", {}).get("bits") != 4:
        raise RuntimeError("the pinned fixture is no longer the expected 4-bit quantization")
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


def make_cache(layers):
    # Qwen2 in mlx-lm exposes layers directly but no model-specific make_cache;
    # this config has no sliding-window layers, so ordinary KVCache is exact.
    return [KVCache() for _ in layers]


class SplitRuntime:
    def __init__(self, rank, group, model, tokenizer):
        self.rank = rank
        self.group = group
        self.model = model
        self.tokenizer = tokenizer
        self.layers = model.model.layers
        sample = model.model.embed_tokens(mx.array([[0]], dtype=mx.int32))
        mx.eval(sample)
        self.activation_dtype = sample.dtype
        self.activation_bytes_per_token = int(sample.nbytes)
        self.request_index = 0

    def generate(self, request_id: str, messages: list[dict[str, str]], max_tokens: int,
                 tool_schema_count: int):
        rendered, prompt_ids = encoded_prompt(self.tokenizer, messages)
        raw_path = RAW_REQUEST_DIR / f"request-{request_id}.json"
        raw_path.write_text(json.dumps({"messages": messages, "max_tokens": max_tokens}, ensure_ascii=False))
        os.chmod(raw_path, 0o600)
        prompt_hash = sha(rendered.encode("utf-8"))
        token_ids: list[int] = []
        cache = make_cache(self.layers)
        sent_activation_bytes = 0
        tick_started = time.perf_counter()

        mx.eval(mx.distributed.send(mx.array([len(prompt_ids), max_tokens], dtype=mx.int32),
                                    1, group=self.group))
        mx.synchronize()
        next_id = None
        for offset in range(0, len(prompt_ids), PREFILL_CHUNK_TOKENS):
            chunk = prompt_ids[offset:offset + PREFILL_CHUNK_TOKENS]
            final_prefill_chunk = offset + len(chunk) == len(prompt_ids)
            input_ids = mx.array([chunk], dtype=mx.int32)
            hidden = self.model.model.embed_tokens(input_ids)
            hidden = activate(hidden, self.layers, cache)
            if hidden.dtype != self.activation_dtype:
                raise RuntimeError(f"rank 0 activation dtype changed: {hidden.dtype} != {self.activation_dtype}")
            sent_activation_bytes += int(hidden.nbytes)
            mx.eval(mx.distributed.send(hidden, 1, group=self.group))
            if final_prefill_chunk:
                next_id = mx.distributed.recv((1,), mx.int32, 1, group=self.group)
                mx.eval(next_id)
        saw_eos = False
        for step in range(max_tokens):
            token_id = int(next_id.item())
            if token_id in self.tokenizer.eos_token_ids:
                saw_eos = True
            elif not saw_eos:
                token_ids.append(token_id)
            if step + 1 == max_tokens:
                break
            chunk = [token_id]
            input_ids = mx.array([chunk], dtype=mx.int32)
            hidden = self.model.model.embed_tokens(input_ids)
            hidden = activate(hidden, self.layers, cache)
            if hidden.dtype != self.activation_dtype:
                raise RuntimeError(f"rank 0 decode activation dtype changed: {hidden.dtype} != {self.activation_dtype}")
            sent_activation_bytes += int(hidden.nbytes)
            mx.eval(mx.distributed.send(hidden, 1, group=self.group))
            next_id = mx.distributed.recv((1,), mx.int32, 1, group=self.group)
            mx.eval(next_id)
        expected_activation_bytes = self.activation_bytes_per_token * (len(prompt_ids) + max_tokens - 1)
        if sent_activation_bytes != expected_activation_bytes:
            raise RuntimeError(
                f"rank 0 activation byte count mismatch: sent={sent_activation_bytes} "
                f"expected={expected_activation_bytes}"
            )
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
            "rank0LayerIndices": RANK0_LAYERS,
            "rank1LayerIndices": RANK1_LAYERS,
            "promptTokenCount": len(prompt_ids),
            "promptTokenIdsSha256": sha(json.dumps(prompt_ids, separators=(",", ":")).encode()),
            "renderedPromptSha256": prompt_hash,
            "generatedTokenIds": token_ids,
            "generatedTokenIdsSha256": sha(json.dumps(token_ids, separators=(",", ":")).encode()),
            "outputText": text,
            "maxTokens": max_tokens,
            "finishReason": "stop" if len(token_ids) < max_tokens else "length",
            "activationBytesToRank1": sent_activation_bytes,
            "expectedActivationBytes": expected_activation_bytes,
            "activationDtype": str(self.activation_dtype),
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
            self.send_json(200, {"ok": True, "model": MODEL_ALIAS, "ranks": 2, "layers": [12, 12]})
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
    owned = RANK0_LAYERS if rank == 0 else RANK1_LAYERS
    model.model.layers = [original[index] for index in owned]
    del original
    if len(model.model.layers) != len(owned) or len(make_cache(model.model.layers)) != len(owned):
        raise RuntimeError(f"rank {rank} does not own its expected 12 layers")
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
                      "rank0LayerIndices": owned, "rank1LayerIndices": RANK1_LAYERS,
                      "prefillChunkTokens": PREFILL_CHUNK_TOKENS,
                      "fullLoadThenPrune": True}), flush=True)
    server.serve_forever(poll_interval=0.25)


def worker_loop(group, model, tokenizer) -> None:
    layers = model.model.layers
    sample = model.model.embed_tokens(mx.array([[0]], dtype=mx.int32))
    mx.eval(sample)
    activation_dtype = sample.dtype
    activation_bytes_per_token = int(sample.nbytes)
    request_index = 0
    while True:
        start = mx.distributed.recv((2,), mx.int32, 0, group=group)
        mx.eval(start)
        prompt_len, max_tokens = int(start[0].item()), int(start[1].item())
        if prompt_len < 1 or prompt_len > MAX_PROMPT_TOKENS or max_tokens < 1 or max_tokens > MAX_OUTPUT_TOKENS:
            raise RuntimeError(f"rank 1 received invalid request dimensions: {prompt_len}/{max_tokens}")
        cache = make_cache(layers)
        received_prompt_tokens = 0
        prefill_chunks = 0
        decode_steps = 0
        activation_bytes = 0

        def process_activation(chunk_len: int, produce_token: bool) -> None:
            nonlocal activation_bytes, received_prompt_tokens, prefill_chunks, decode_steps
            hidden = mx.distributed.recv((1, chunk_len, WIDTH), activation_dtype, 0, group=group)
            mx.eval(hidden)
            if hidden.dtype != activation_dtype:
                raise RuntimeError(f"rank 1 activation dtype mismatch: {hidden.dtype} != {activation_dtype}")
            activation_bytes += int(hidden.nbytes)
            hidden = activate(hidden, layers, cache)
            if received_prompt_tokens < prompt_len:
                received_prompt_tokens += chunk_len
                prefill_chunks += 1
            else:
                decode_steps += 1
            if produce_token:
                hidden = model.model.norm(hidden)
                logits = model.model.embed_tokens.as_linear(hidden[:, -1:, :])[:, 0, :]
                token = mx.argmax(logits, axis=-1).astype(mx.int32)
                mx.eval(mx.distributed.send(token, 0, group=group))
            else:
                # Materialize the non-final prefill state now so the graph for
                # this chunk does not remain live while rank 0 computes the next.
                mx.eval(hidden)

        while received_prompt_tokens < prompt_len:
            chunk_len = min(PREFILL_CHUNK_TOKENS, prompt_len - received_prompt_tokens)
            final_prefill_chunk = received_prompt_tokens + chunk_len == prompt_len
            process_activation(chunk_len, final_prefill_chunk)
        for _ in range(max_tokens - 1):
            process_activation(1, True)
        expected_activation_bytes = activation_bytes_per_token * (prompt_len + max_tokens - 1)
        if activation_bytes != expected_activation_bytes:
            raise RuntimeError(
                f"rank 1 activation byte count mismatch: received={activation_bytes} "
                f"expected={expected_activation_bytes}"
            )
        request_index += 1
        append_jsonl(RECEIPT_PATH, {
            "kind": "split_chat_worker_completed",
            "rank": 1,
            "requestIndex": request_index,
            "model": MODEL_ID,
            "revision": MODEL_REVISION,
            "ownedLayerIndices": RANK1_LAYERS,
            "ownedLayerCount": len(layers),
            "promptTokenCount": prompt_len,
            "prefillChunkCount": prefill_chunks,
            "prefillTokensProcessed": received_prompt_tokens,
            "decodeSteps": decode_steps,
            "activationBytesReceived": activation_bytes,
            "expectedActivationBytes": expected_activation_bytes,
            "activationDtype": str(activation_dtype),
            "workerProducedNextTokenIds": True,
        })


if __name__ == "__main__":
    try:
        main()
    except Exception:
        traceback.print_exc()
        raise
