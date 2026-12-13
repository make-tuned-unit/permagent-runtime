#!/usr/bin/env python3
"""Generalized N-rank MLX pipeline stage server & client for Permagent Mesh.

Supports:
- Any MLX-LM causal transformer (Qwen2, Qwen3, Llama, Gemma, etc.), including
  4-bit / 8-bit quantized checkpoints and abliterated 27B models.
- Arbitrary N >= 2 ranks with asymmetric contiguous layer slices [layer_start, layer_end):
  - Rank 0 (initiator): embed_tokens + layers[0..L0) — raw prompt never leaves rank 0.
  - Middle ranks 1..N-2: layers[L_{r-1}..L_r) only (no embeddings, no lm_head).
  - Last rank N-1: layers[L_{N-2}..total) + norm + lm_head (or tied embed_tokens).
- Shard-only safetensors loading from both single-file `model.safetensors` and
  multi-shard `model.safetensors.index.json` (each device only opens shards
  containing its assigned layers).
- Persistent binary TCP with TCP_NODELAY, optional int8 per-token wire compression,
  1-shot prefill, and multi-token speculative verification with N-rank KV cache trim.
"""
from __future__ import annotations

import argparse
import importlib
import json
import socket
import struct
import time
from pathlib import Path


def required_weight_keys(
    all_keys: list[str],
    layer_start: int,
    layer_end: int,
    *,
    is_first: bool,
    is_last: bool,
    tie_word_embeddings: bool,
) -> dict[str, str]:
    """Return {source_key: target_key} for tensors needed by this rank slice."""
    mapping: dict[str, str] = {}
    for key in all_keys:
        if key.startswith("model.embed_tokens."):
            if is_first or (is_last and tie_word_embeddings):
                mapping[key] = key
        elif key.startswith("lm_head."):
            if is_last and not tie_word_embeddings:
                mapping[key] = key
        elif key.startswith("model.norm."):
            if is_last:
                mapping[key] = key
        elif key.startswith("model.layers."):
            parts = key.split(".")
            idx = int(parts[2])
            if layer_start <= idx < layer_end:
                parts[2] = str(idx - layer_start)
                mapping[key] = ".".join(parts)
    return mapping


def resolve_shard_files(model_dir: Path, needed_source_keys: set[str]) -> dict[Path, list[str]]:
    """Map each needed safetensors file path to the source keys to read from it."""
    index_path = model_dir / "model.safetensors.index.json"
    if index_path.is_file():
        weight_map: dict[str, str] = json.loads(index_path.read_text())["weight_map"]
        by_file: dict[Path, list[str]] = {}
        for key in needed_source_keys:
            fname = weight_map.get(key)
            if fname is None:
                raise KeyError(f"Weight key {key!r} missing from {index_path}")
            by_file.setdefault(model_dir / fname, []).append(key)
        return by_file
    single = model_dir / "model.safetensors"
    if not single.is_file():
        raise FileNotFoundError(f"No model.safetensors or index found in {model_dir}")
    return {single: sorted(needed_source_keys)}


def list_checkpoint_keys(model_dir: Path) -> list[str]:
    index_path = model_dir / "model.safetensors.index.json"
    if index_path.is_file():
        return list(json.loads(index_path.read_text())["weight_map"].keys())
    from safetensors import safe_open
    with safe_open(str(model_dir / "model.safetensors"), framework="mlx") as archive:
        return list(archive.keys())


def load_pipeline_stage(
    model_dir: Path,
    layer_start: int,
    layer_end: int,
    *,
    is_first: bool,
    is_last: bool,
):
    """Instantiate and load only this rank's layers from a single- or multi-shard MLX model."""
    import ml_dtypes
    import mlx.core as mx
    import mlx.nn as nn
    from mlx_lm.utils import load_config
    from safetensors import safe_open

    _ = ml_dtypes.bfloat16
    raw_config = load_config(model_dir)
    model_type = raw_config["model_type"]
    tie_emb = bool(raw_config.get("tie_word_embeddings", True))

    # Load the matching mlx_lm model architecture module dynamically.
    arch_mod = importlib.import_module(f"mlx_lm.models.{model_type}")
    model_args = arch_mod.ModelArgs.from_dict(raw_config)
    full_model = arch_mod.Model(model_args)

    # Apply quantization structure BEFORE loading weights if the checkpoint is quantized.
    quant = raw_config.get("quantization")
    if isinstance(quant, dict):
        group_size = int(quant.get("group_size", 64))
        bits = int(quant.get("bits", 4))
        nn.quantize(full_model, group_size=group_size, bits=bits)

    # Slice layers in-place so only [layer_start, layer_end) exist in this rank.
    full_model.model.layers = full_model.model.layers[layer_start:layer_end]
    if not is_first and not (is_last and tie_emb):
        full_model.model.embed_tokens = None
    if not is_last:
        full_model.model.norm = None
        if hasattr(full_model, "lm_head"):
            full_model.lm_head = None

    all_keys = list_checkpoint_keys(model_dir)
    key_map = required_weight_keys(
        all_keys,
        layer_start,
        layer_end,
        is_first=is_first,
        is_last=is_last,
        tie_word_embeddings=tie_emb,
    )
    shard_plan = resolve_shard_files(model_dir, set(key_map.keys()))

    weights = []
    loaded_bytes = 0
    for shard_path, src_keys in shard_plan.items():
        with safe_open(str(shard_path), framework="mlx") as archive:
            for src_key in src_keys:
                tensor = archive.get_tensor(src_key)
                loaded_bytes += int(tensor.nbytes)
                weights.append((key_map[src_key], tensor))

    full_model.load_weights(weights, strict=True)
    full_model.eval()
    mx.eval(full_model.parameters())
    mx.synchronize()
    return full_model, raw_config, loaded_bytes


def make_stage_cache(stage_model):
    from mlx_lm.models.cache import make_prompt_cache
    return make_prompt_cache(stage_model)


def run_stage_layers(stage_model, hidden, cache):
    from mlx_lm.models.base import create_attention_mask
    mask = create_attention_mask(hidden, cache[0]) if hidden.shape[1] > 1 else None
    for layer, layer_cache in zip(stage_model.model.layers, cache):
        hidden = layer(hidden, mask, cache=layer_cache)
    return hidden


def project_argmax(stage_model, hidden, tie_word_embeddings: bool):
    import mlx.core as mx
    normed = stage_model.model.norm(hidden)
    if tie_word_embeddings or not hasattr(stage_model, "lm_head") or stage_model.lm_head is None:
        logits = stage_model.model.embed_tokens.as_linear(normed)
    else:
        logits = stage_model.lm_head(normed)
    return mx.argmax(logits[0], axis=-1)


def pack_activation(hidden, use_int8: bool) -> bytes:
    import mlx.core as mx
    import numpy as np
    if not use_int8:
        return np.asarray(hidden.astype(mx.bfloat16).view(mx.uint16), dtype="<u2").tobytes()
    hf = hidden.astype(mx.float32)
    scales = mx.maximum(mx.max(mx.abs(hf), axis=-1, keepdims=True) / 127.0, 1e-6)
    q = mx.clip(mx.round(hf / scales), -127, 127).astype(mx.int8)
    return np.asarray(scales.astype(mx.float16), dtype="<f2").tobytes() + np.asarray(q, dtype=np.int8).tobytes()


def unpack_activation(raw: bytes, n_pos: int, hidden_size: int, use_int8: bool):
    import mlx.core as mx
    import numpy as np
    if use_int8:
        scales = np.frombuffer(raw, dtype="<f2", count=n_pos).reshape(1, n_pos, 1)
        q = np.frombuffer(raw, dtype=np.int8, offset=n_pos * 2).reshape(1, n_pos, hidden_size)
        return mx.array(q).astype(mx.bfloat16) * mx.array(scales).astype(mx.bfloat16)
    bits = np.frombuffer(raw, dtype="<u2").reshape(1, n_pos, hidden_size)
    return mx.array(bits).view(mx.bfloat16)


def recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray(n)
    view = memoryview(buf)
    got = 0
    while got < n:
        chunk = sock.recv_into(view[got:])
        if not chunk:
            raise EOFError("connection closed")
        got += chunk
    return bytes(buf)


def serve_worker(
    host: str,
    port: int,
    model_dir: Path,
    layer_start: int,
    layer_end: int,
    *,
    is_last: bool,
    next_host: str | None = None,
    next_port: int | None = None,
):
    """Serve a middle rank (forwards to next_host:next_port) or last rank (computes tokens)."""
    import mlx.core as mx

    stage, raw_config, loaded_bytes = load_pipeline_stage(
        model_dir, layer_start, layer_end, is_first=False, is_last=is_last
    )
    hidden_size = int(raw_config["hidden_size"])
    tie_emb = bool(raw_config.get("tie_word_embeddings", True))
    cache = None

    next_sock = None
    if not is_last:
        if not next_host or not next_port:
            raise ValueError("Middle rank requires --next-host and --next-port")
        next_sock = socket.create_connection((next_host, next_port), timeout=30)
        next_sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    head_fn = None
    if is_last:
        @mx.compile
        def _compiled_head(h):
            return project_argmax(stage, h, tie_emb)
        head_fn = _compiled_head

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((host, port))
    srv.listen(4)
    print(json.dumps({
        "ready": True,
        "port": port,
        "layerStart": layer_start,
        "layerEnd": layer_end,
        "isLast": is_last,
        "loadedBytes": loaded_bytes,
    }), flush=True)

    # Wire protocol (big-endian):
    # Req header: !BBHII -> cmd (1=reset, 2=step, 3=verify, 9=shutdown), flags (bit1=int8), n_draft, n_pos, payload_len
    # Resp header: !IIf -> count_tokens, trim_n, compute_ms + count_tokens * int32
    while True:
        conn, _ = srv.accept()
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            while True:
                hdr = recv_exact(conn, 12)
                cmd, flags, n_draft, n_pos, payload_len = struct.unpack("!BBHII", hdr)
                if cmd == 9:
                    if next_sock is not None:
                        next_sock.sendall(struct.pack("!BBHII", 9, 0, 0, 0, 0))
                        recv_exact(next_sock, 12)
                        next_sock.close()
                    conn.sendall(struct.pack("!IIf", 0, 0, 0.0))
                    conn.close()
                    srv.close()
                    return
                if cmd == 1:
                    cache = make_stage_cache(stage)
                    if next_sock is not None:
                        next_sock.sendall(struct.pack("!BBHII", 1, 0, 0, 0, 0))
                        recv_exact(next_sock, 12)
                    conn.sendall(struct.pack("!IIf", 0, 0, 0.0))
                    continue

                payload = recv_exact(conn, payload_len)
                t0 = time.perf_counter()
                is_int8 = bool(flags & 2)

                if cmd == 3:
                    draft_bytes = payload[:n_draft * 4]
                    draft_ids = list(struct.unpack(f"!{n_draft}i", draft_bytes))
                    act_bytes = payload[n_draft * 4:]
                else:
                    draft_bytes = b""
                    draft_ids = []
                    act_bytes = payload

                hidden = unpack_activation(act_bytes, n_pos, hidden_size, is_int8)
                hidden = run_stage_layers(stage, hidden, cache)

                if is_last:
                    if cmd == 2:
                        tok_arr = head_fn(hidden[:, -1:, :])
                        mx.eval(tok_arr)
                        emitted = [int(tok_arr[0].item())]
                        trim_n = 0
                    else:
                        toks_arr = head_fn(hidden)
                        mx.eval(toks_arr)
                        target_toks = [int(x) for x in toks_arr.tolist()]
                        accepted = 0
                        for i in range(n_draft):
                            if target_toks[i] == draft_ids[i]:
                                accepted += 1
                            else:
                                break
                        emitted = target_toks[:accepted + 1]
                        trim_n = n_draft - accepted
                        if trim_n > 0:
                            for lc in cache:
                                lc.trim(trim_n)
                    c_ms = (time.perf_counter() - t0) * 1000.0
                    conn.sendall(struct.pack(f"!IIf{len(emitted)}i", len(emitted), trim_n, c_ms, *emitted))
                else:
                    # Middle rank: forward activations to next rank, then trim local KV cache if requested.
                    fwd_payload = draft_bytes + pack_activation(hidden, is_int8)
                    c_ms = (time.perf_counter() - t0) * 1000.0
                    next_sock.sendall(struct.pack("!BBHII", cmd, flags, n_draft, n_pos, len(fwd_payload)) + fwd_payload)
                    count, trim_n, down_ms = struct.unpack("!IIf", recv_exact(next_sock, 12))
                    tok_bytes = recv_exact(next_sock, 4 * count)
                    if trim_n > 0:
                        for lc in cache:
                            lc.trim(trim_n)
                    conn.sendall(struct.pack("!IIf", count, trim_n, c_ms + down_ms) + tok_bytes)
        except EOFError:
            conn.close()


def main():
    ap = argparse.ArgumentParser(description="Permagent Mesh N-rank MLX pipeline worker")
    ap.add_argument("--model-dir", type=Path, required=True)
    ap.add_argument("--layer-start", type=int, required=True)
    ap.add_argument("--layer-end", type=int, required=True)
    ap.add_argument("--last", action="store_true", help="This rank is the final stage (computes logits/tokens)")
    ap.add_argument("--host", default="0.0.0.0")
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--next-host", default=None)
    ap.add_argument("--next-port", type=int, default=None)
    args = ap.parse_args()
    serve_worker(
        args.host,
        args.port,
        args.model_dir,
        args.layer_start,
        args.layer_end,
        is_last=args.last,
        next_host=args.next_host,
        next_port=args.next_port,
    )


if __name__ == "__main__":
    main()
