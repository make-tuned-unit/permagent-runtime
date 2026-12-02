#!/usr/bin/env python3
"""Small deterministic MLX ring pipeline-parallel decoder for local measurement.

This is an operational proof, not a model-quality or multi-device claim. Two
MLX processes own distinct transformer blocks and exchange intermediate hidden
states over the MLX ring backend. We intentionally use tiny fixed weights built
from fixed Python RNG seeds; nothing is downloaded or read from a user model cache.
"""

from __future__ import annotations

import argparse
import json
import math
import platform
import random
import resource
import statistics
import time

import mlx.core as mx


VOCAB = 64
WIDTH = 64
HEADS = 4
LAYERS = 2
MAX_LEN = 64
SEED = 20261202
DTYPE = mx.float32
_SHARED: tuple[mx.array, mx.array, mx.array] | None = None
_SPLIT_BLOCK: dict[int, dict[str, mx.array]] = {}
_REFERENCE_BLOCK1: dict[str, mx.array] | None = None
PARITY_TOLERANCE = 1e-5
FP16_WIRE_TOLERANCE = 0.01
MODES = ("full_prefix_logits", "stage_kv_logits", "stage_kv_token_ids", "stage_kv_token_ids_fp16_wire")


def percentile(values: list[float], p: float) -> float:
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, math.ceil((p / 100) * len(ordered)) - 1)]


def stats(values: list[float]) -> dict[str, float]:
    return {
        "count": len(values),
        "p50_ms": round(percentile(values, 50) * 1000, 3),
        "p95_ms": round(percentile(values, 95) * 1000, 3),
        "mean_ms": round(statistics.fmean(values) * 1000, 3),
    }


def fixed_array(seed: int, shape: tuple[int, ...], scale: float) -> mx.array:
    rng = random.Random(seed)
    if len(shape) == 1:
        values = [rng.gauss(0.0, scale) for _ in range(shape[0])]
    else:
        values = [[rng.gauss(0.0, scale) for _ in range(shape[1])] for _ in range(shape[0])]
    return mx.array(values, dtype=DTYPE)


def make_block(layer: int) -> dict[str, mx.array]:
    seed = SEED + layer * 10
    h = WIDTH
    ff = WIDTH * 4
    return {
        "n1": mx.ones((h,), dtype=DTYPE),
        "q": fixed_array(seed + 1, (h, h), h**-0.5),
        "k": fixed_array(seed + 2, (h, h), h**-0.5),
        "v": fixed_array(seed + 3, (h, h), h**-0.5),
        "o": fixed_array(seed + 4, (h, h), h**-0.5),
        "n2": mx.ones((h,), dtype=DTYPE),
        "up": fixed_array(seed + 5, (h, ff), h**-0.5),
        "down": fixed_array(seed + 6, (ff, h), ff**-0.5),
    }


def make_shared() -> tuple[mx.array, mx.array, mx.array]:
    embedding = fixed_array(SEED, (VOCAB, WIDTH), WIDTH**-0.5)
    positions = fixed_array(SEED + 100, (MAX_LEN, WIDTH), 0.02)
    output_norm = mx.ones((WIDTH,), dtype=DTYPE)
    return embedding, positions, output_norm


def shared_parameters() -> tuple[mx.array, mx.array, mx.array]:
    global _SHARED
    if _SHARED is None:
        _SHARED = make_shared()
    return _SHARED


def split_parameters(rank: int) -> tuple[mx.array, mx.array, mx.array, dict[str, mx.array]]:
    """Materialize one split partition per worker process, never both blocks."""
    if rank not in _SPLIT_BLOCK:
        _SPLIT_BLOCK[rank] = make_block(rank)
    embedding, positions, output_norm = shared_parameters()
    return embedding, positions, output_norm, _SPLIT_BLOCK[rank]


def reference_block1() -> dict[str, mx.array]:
    """Load the reference-only second block lazily on rank 0 after split runs."""
    global _REFERENCE_BLOCK1
    if _REFERENCE_BLOCK1 is None:
        _REFERENCE_BLOCK1 = make_block(1)
    return _REFERENCE_BLOCK1


def rms_norm(x: mx.array, scale: mx.array) -> mx.array:
    return x * mx.rsqrt(mx.mean(x * x, axis=-1, keepdims=True) + 1e-5) * scale


def transformer_block(x: mx.array, weights: dict[str, mx.array]) -> mx.array:
    batch, seq, _ = x.shape
    head_dim = WIDTH // HEADS
    z = rms_norm(x, weights["n1"])
    q = (z @ weights["q"]).reshape(batch, seq, HEADS, head_dim).transpose(0, 2, 1, 3)
    k = (z @ weights["k"]).reshape(batch, seq, HEADS, head_dim).transpose(0, 2, 1, 3)
    v = (z @ weights["v"]).reshape(batch, seq, HEADS, head_dim).transpose(0, 2, 1, 3)
    scores = (q @ k.transpose(0, 1, 3, 2)) / math.sqrt(head_dim)
    causal = mx.arange(seq)[:, None] >= mx.arange(seq)[None, :]
    scores = mx.where(causal[None, None, :, :], scores, -1e9)
    attention = mx.softmax(scores, axis=-1) @ v
    attention = attention.transpose(0, 2, 1, 3).reshape(batch, seq, WIDTH)
    x = x + attention @ weights["o"]
    z = rms_norm(x, weights["n2"])
    # GELU feed-forward block: a conventional decoder layer, with no KV cache
    # so every tiny request stays transparent and deterministic.
    ff = z @ weights["up"]
    ff = 0.5 * ff * (1.0 + mx.erf(ff / math.sqrt(2.0)))
    return x + ff @ weights["down"]


def transformer_block_cached(
    x: mx.array, weights: dict[str, mx.array], cache: dict[str, mx.array] | None,
) -> tuple[mx.array, dict[str, mx.array]]:
    """Run a causal chunk with a stage-local K/V cache, returning the new cache."""
    batch, seq, _ = x.shape
    head_dim = WIDTH // HEADS
    z = rms_norm(x, weights["n1"])
    q = (z @ weights["q"]).reshape(batch, seq, HEADS, head_dim).transpose(0, 2, 1, 3)
    k_new = (z @ weights["k"]).reshape(batch, seq, HEADS, head_dim).transpose(0, 2, 1, 3)
    v_new = (z @ weights["v"]).reshape(batch, seq, HEADS, head_dim).transpose(0, 2, 1, 3)
    past_len = 0 if cache is None else cache["k"].shape[2]
    if cache is None:
        keys, values = k_new, v_new
    else:
        keys = mx.concatenate((cache["k"], k_new), axis=2)
        values = mx.concatenate((cache["v"], v_new), axis=2)
    scores = (q @ keys.transpose(0, 1, 3, 2)) / math.sqrt(head_dim)
    causal = mx.arange(seq)[:, None] + past_len >= mx.arange(past_len + seq)[None, :]
    scores = mx.where(causal[None, None, :, :], scores, -1e9)
    attention = mx.softmax(scores, axis=-1) @ values
    attention = attention.transpose(0, 2, 1, 3).reshape(batch, seq, WIDTH)
    x = x + attention @ weights["o"]
    z = rms_norm(x, weights["n2"])
    ff = z @ weights["up"]
    ff = 0.5 * ff * (1.0 + mx.erf(ff / math.sqrt(2.0)))
    return x + ff @ weights["down"], {"k": keys, "v": values}


def forward_serial(tokens: list[list[int]]) -> mx.array:
    embedding, positions, output_norm, block0 = split_parameters(0)
    block1 = reference_block1()
    x = embedding[mx.array(tokens, dtype=mx.int32)] + positions[None, : len(tokens[0]), :]
    x = transformer_block(x, block0)
    x = transformer_block(x, block1)
    x = rms_norm(x, output_norm)
    return x @ embedding.T


def prompt_for(batch: int, prompt_len: int) -> list[list[int]]:
    return [[(position + i * 7 + 3) % VOCAB for position in range(prompt_len)] for i in range(batch)]


def serial_generate(batch: int, prompt_len: int, tokens_to_generate: int) -> tuple[list[list[int]], float]:
    tokens = prompt_for(batch, prompt_len)
    outputs: list[list[int]] = []
    start = time.perf_counter()
    for _ in range(tokens_to_generate):
        logits = forward_serial(tokens)[:, -1, :]
        mx.eval(logits)
        next_array = mx.argmax(logits, axis=-1)
        mx.eval(next_array)
        next_ids = [int(value) for value in next_array.tolist()]
        outputs.append(next_ids)
        tokens = [row + [next_ids[i]] for i, row in enumerate(tokens)]
    mx.synchronize()
    return outputs, time.perf_counter() - start


def serial_generate_cached(
    batch: int, prompt_len: int, tokens_to_generate: int,
) -> tuple[list[list[int]], list[float], float]:
    embedding, positions, output_norm, block0 = split_parameters(0)
    block1 = reference_block1()
    tokens = prompt_for(batch, prompt_len)
    cache0: dict[str, mx.array] | None = None
    cache1: dict[str, mx.array] | None = None
    outputs: list[list[int]] = []
    step_times: list[float] = []
    start = time.perf_counter()
    for step in range(tokens_to_generate):
        tick = time.perf_counter()
        if step == 0:
            token_chunk = mx.array(tokens, dtype=mx.int32)
            pos_start = 0
        else:
            token_chunk = mx.array([[row[-1]] for row in tokens], dtype=mx.int32)
            pos_start = prompt_len + step - 1
        x = embedding[token_chunk] + positions[None, pos_start:pos_start + token_chunk.shape[1], :]
        x, cache0 = transformer_block_cached(x, block0, cache0)
        x, cache1 = transformer_block_cached(x, block1, cache1)
        logits = rms_norm(x[:, -1:, :], output_norm)[:, 0, :] @ embedding.T
        next_array = mx.argmax(logits, axis=-1)
        mx.eval(next_array)
        next_ids = [int(value) for value in next_array.tolist()]
        outputs.append(next_ids)
        tokens = [row + [next_ids[i]] for i, row in enumerate(tokens)]
        step_times.append(time.perf_counter() - tick)
    mx.synchronize()
    return outputs, step_times, time.perf_counter() - start


def distributed_generate(
    rank: int,
    group: mx.distributed.Group,
    batch: int,
    prompt_len: int,
    tokens_to_generate: int,
    mode: str,
    warmup_logits: list[list[list[float]]] | None,
) -> tuple[list[float], list[float], list[list[int]], float, int]:
    if mode not in MODES:
        raise ValueError(f"unknown benchmark mode {mode}")
    wire_dtype = mx.float16 if mode == "stage_kv_token_ids_fp16_wire" else DTYPE
    # Warm-ups return full logits for the later numerical check. Timed runs
    # use the negotiated return representation and exclude diagnostic traffic.
    return_ids = mode.startswith("stage_kv_token_ids") and warmup_logits is None
    embedding, positions, output_norm, block = split_parameters(rank)
    tokens = prompt_for(batch, prompt_len) if rank == 0 else None
    outputs: list[list[int]] = []
    token_times: list[float] = []
    transfer_bytes = 0
    start = time.perf_counter()
    cache: dict[str, mx.array] | None = None

    for step in range(tokens_to_generate):
        tick = time.perf_counter()
        if rank == 0:
            assert tokens is not None
            if mode == "full_prefix_logits":
                token_chunk = mx.array(tokens, dtype=mx.int32)
                pos_start = 0
                x = embedding[token_chunk] + positions[None, : len(tokens[0]), :]
                x = transformer_block(x, block)
            else:
                if step == 0:
                    token_chunk = mx.array(tokens, dtype=mx.int32)
                    pos_start = 0
                else:
                    token_chunk = mx.array([[row[-1]] for row in tokens], dtype=mx.int32)
                    pos_start = prompt_len + step - 1
                x = embedding[token_chunk] + positions[None, pos_start:pos_start + token_chunk.shape[1], :]
                x, cache = transformer_block_cached(x, block, cache)
            wire = x.astype(wire_dtype)
            mx.eval(mx.distributed.send(wire, 1, group=group))
            transfer_bytes += wire.nbytes
            if return_ids:
                returned = mx.distributed.recv((batch,), mx.int32, 1, group=group)
                transfer_bytes += batch * 4
                mx.eval(returned)
                next_ids = [int(value) for value in returned.tolist()]
            else:
                logits = mx.distributed.recv((batch, VOCAB), DTYPE, 1, group=group)
                transfer_bytes += batch * VOCAB * 4
                mx.eval(logits)
                if warmup_logits is not None:
                    warmup_logits.append(logits.tolist())
                next_array = mx.argmax(logits, axis=-1)
                mx.eval(next_array)
                next_ids = [int(value) for value in next_array.tolist()]
            outputs.append(next_ids)
            tokens = [row + [next_ids[i]] for i, row in enumerate(tokens)]
            token_times.append(time.perf_counter() - tick)
        else:
            if mode == "full_prefix_logits":
                shape = (batch, prompt_len + step, WIDTH)
                x = mx.distributed.recv(shape, DTYPE, 0, group=group)
                mx.eval(x)
                x = transformer_block(x, block)
            else:
                input_seq = prompt_len if step == 0 else 1
                x = mx.distributed.recv((batch, input_seq, WIDTH), wire_dtype, 0, group=group).astype(DTYPE)
                mx.eval(x)
                x, cache = transformer_block_cached(x, block, cache)
            logits = rms_norm(x[:, -1:, :], output_norm)[:, 0, :] @ embedding.T
            if return_ids:
                returned = mx.argmax(logits, axis=-1)
                mx.eval(mx.distributed.send(returned, 0, group=group))
            else:
                mx.eval(mx.distributed.send(logits, 0, group=group))

    mx.synchronize()
    total = time.perf_counter() - start if rank == 0 else 0.0
    if rank == 0:
        # The first token includes prompt evaluation and is TTFT; subsequent
        # intervals are inter-token latency.
        return token_times[:1], token_times[1:], outputs, total, transfer_bytes
    return [], [], [], 0.0, 0


def memory_receipt() -> dict[str, float]:
    peak_native = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    peak_mb = peak_native / (1024 * 1024) if platform.system() == "Darwin" else peak_native / 1024
    return {
        "process_peak_rss_mb": round(peak_mb, 2),
        "mlx_peak_memory_mb": round(mx.get_peak_memory() / (1024 * 1024), 2),
        "mlx_active_memory_mb": round(mx.get_active_memory() / (1024 * 1024), 2),
    }


def block_parameter_count(weights: dict[str, mx.array]) -> int:
    return sum(math.prod(int(dim) for dim in value.shape) for value in weights.values())


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--prompt-len", type=int, default=8)
    parser.add_argument("--decode-tokens", type=int, default=8)
    parser.add_argument("--repeats", type=int, default=7)
    parser.add_argument("--batches", type=int, nargs="+", choices=(1, 2, 4), default=[1, 4])
    args = parser.parse_args()

    if not 1 <= args.prompt_len <= 32:
        raise ValueError("--prompt-len is bounded to 1..32")
    if not 1 <= args.decode_tokens <= 32:
        raise ValueError("--decode-tokens is bounded to 1..32")
    if not 1 <= args.repeats <= 25:
        raise ValueError("--repeats is bounded to 1..25")

    group = mx.distributed.init(backend="ring", strict=True)
    rank = group.rank()
    if group.size() != 2:
        raise RuntimeError(f"expected 2 ranks, found {group.size()}")
    if args.prompt_len + args.decode_tokens > MAX_LEN:
        raise ValueError(f"prompt plus decode exceeds bounded max length {MAX_LEN}")

    modes = MODES
    # Each process creates only its own decoder block before split timing.
    split_parameters(rank)
    mx.reset_peak_memory()

    if rank == 0:
        measured: dict[str, dict[str, object]] = {}
        sample_outputs: dict[tuple[str, int], list[list[list[int]]]] = {}
        warmup_traces: dict[tuple[str, int], list[list[list[float]]]] = {}
        for mode in modes:
            for batch in args.batches:
                key = (mode, batch)
                ttft: list[float] = []
                itl: list[float] = []
                totals: list[float] = []
                payload: int | None = None
                outputs: list[list[list[int]]] = []
                warmup_traces[key] = []
                # One warm-up followed by bounded measured requests. Reference
                # weights are deliberately not materialized in this phase.
                for iteration in range(args.repeats + 1):
                    first, between, generated, elapsed, transferred = distributed_generate(
                        rank, group, batch, args.prompt_len, args.decode_tokens, mode,
                        warmup_logits=warmup_traces[key] if iteration == 0 else None,
                    )
                    outputs.append(generated)
                    payload = transferred
                    if iteration > 0:
                        ttft.extend(first)
                        itl.extend(between)
                        totals.append(elapsed)
                sample_outputs[key] = outputs
                measured[f"{mode}:{batch}"] = {
                    "split_ttft": stats(ttft),
                    "split_inter_token": stats(itl),
                    "split_request_elapsed_p50_ms": round(percentile(totals, 50) * 1000, 3),
                    "split_batch_throughput_tokens_per_second_p50": round(
                        percentile([batch * args.decode_tokens / t for t in totals], 50), 3
                    ),
                    "ring_activation_and_return_bytes_per_request": payload,
                }

        # Capture the true sharded footprint before rank 0 loads any reference
        # weights. Rank 1 never builds the other block.
        split_layers = sorted(_SPLIT_BLOCK)
        if split_layers != [0] or _REFERENCE_BLOCK1 is not None:
            raise AssertionError("coordinator materialized reference weights during the split")
        split_memory = memory_receipt()
        reference_extra_memory_start = mx.get_active_memory()
        split_block_params = block_parameter_count(_SPLIT_BLOCK[0])
        reference_block_params: int | None = None
        logit_error_by_mode: dict[str, float] = {}
        reference_metrics: dict[str, dict[str, list[float]]] = {}
        for mode in modes:
            for batch in args.batches:
                key = (mode, batch)
                samples = sample_outputs[key]
                tokens = prompt_for(batch, args.prompt_len)
                max_error = 0.0
                for step, split_logits in enumerate(warmup_traces[key]):
                    target = forward_serial(tokens)[:, -1, :].tolist()
                    errors = [
                        abs(a - b)
                        for actual, expected in zip(split_logits, target, strict=True)
                        for a, b in zip(actual, expected, strict=True)
                    ]
                    if not all(map(math.isfinite, errors)):
                        raise AssertionError("non-finite reference parity error")
                    max_error = max(max_error, max(errors))
                    tokens = [row + [samples[0][step][i]] for i, row in enumerate(tokens)]
                tolerance = FP16_WIRE_TOLERANCE if mode == "stage_kv_token_ids_fp16_wire" else PARITY_TOLERANCE
                if len(warmup_traces[key]) != args.decode_tokens or max_error > tolerance:
                    raise AssertionError(f"logit parity failed for {mode}: {max_error}")
                logit_error_by_mode[mode] = max(max_error, logit_error_by_mode.get(mode, 0.0))
                full_times: list[float] = []
                cached_ttft: list[float] = []
                cached_itl: list[float] = []
                cached_totals: list[float] = []
                for iteration, split_output in enumerate(samples):
                    full_output, full_elapsed = serial_generate(batch, args.prompt_len, args.decode_tokens)
                    cached_output, cached_steps, cached_elapsed = serial_generate_cached(
                        batch, args.prompt_len, args.decode_tokens,
                    )
                    if reference_block_params is None:
                        reference_block_params = block_parameter_count(reference_block1())
                    if split_output != full_output or split_output != cached_output:
                        raise AssertionError(f"greedy output differs at {mode}, batch {batch}, run {iteration}")
                    if iteration > 0:
                        full_times.append(full_elapsed)
                        cached_ttft.extend(cached_steps[:1])
                        cached_itl.extend(cached_steps[1:])
                        cached_totals.append(cached_elapsed)
                reference_metrics[f"{mode}:{batch}"] = {
                    "serial_full_prefix_ms": full_times,
                    "serial_kv_ttft_ms": cached_ttft,
                    "serial_kv_inter_token_ms": cached_itl,
                    "serial_kv_elapsed_ms": cached_totals,
                }

        results: dict[str, object] = {}
        for mode in modes:
            results[mode] = {}
            for batch in args.batches:
                key = f"{mode}:{batch}"
                measured_row = measured[key]
                reference = reference_metrics[key]
                full_times = reference["serial_full_prefix_ms"]
                cached_times = reference["serial_kv_elapsed_ms"]
                assert full_times and cached_times
                measured_row.update({
                    "greedy_match_full_prefix_reference": True,
                    "greedy_match_serial_kv_reference": True,
                    "serial_full_prefix_elapsed_p50_ms": round(percentile(full_times, 50) * 1000, 3),
                    "serial_full_prefix_batch_throughput_tokens_per_second_p50": round(
                        percentile([batch * args.decode_tokens / t for t in full_times], 50), 3
                    ),
                    "serial_kv_ttft": stats(reference["serial_kv_ttft_ms"]),
                    "serial_kv_inter_token": stats(reference["serial_kv_inter_token_ms"]),
                    "serial_kv_elapsed_p50_ms": round(percentile(cached_times, 50) * 1000, 3),
                    "serial_kv_batch_throughput_tokens_per_second_p50": round(
                        percentile([batch * args.decode_tokens / t for t in cached_times], 50), 3
                    ),
                })
                results[mode][str(batch)] = measured_row
        mx.synchronize()
        mx.eval(mx.array([0], dtype=mx.int32))
        reference_memory = memory_receipt()
        reference_memory["active_memory_delta_mb_after_reference"] = round(
            max(0.0, (mx.get_active_memory() - reference_extra_memory_start) / (1024 * 1024)), 2,
        )
        print(json.dumps({
            "kind": "split_benchmark",
            "fixture_id": "synthetic-split-transformer-v1",
            "input_class": "synthetic-fixed-token-pattern",
            "network_scope": "MLX ring over 127.0.0.1 loopback only",
            "executed_ranks": [0, 1],
            "mlx_version": getattr(mx, "__version__", "unknown"),
            "backend": "ring",
            "world_size": group.size(),
            "topology": "one Apple M4; two local MLX processes; two decoder blocks partitioned rank0/rank1; ring TCP loopback activation/logit transfer",
            "model": {"architecture": "2-layer causal decoder; RMSNorm, 4-head causal attention, GELU MLP", "vocab": VOCAB, "width": WIDTH, "heads": HEADS, "layers": LAYERS, "dtype": "float32", "weights": "fixed Python RNG seeds; generated locally"},
            "prompt_len": args.prompt_len,
            "decode_tokens": args.decode_tokens,
            "repeats": args.repeats,
            "warmup_requests_per_mode_batch": 1,
            "verified_serial_greedy_parity": True,
            "max_abs_logit_error": max(error for name, error in logit_error_by_mode.items()
                                       if name != "stage_kv_token_ids_fp16_wire"),
            "max_abs_logit_error_by_mode": logit_error_by_mode,
            "fp16_wire_tolerance": FP16_WIRE_TOLERANCE,
            "parity_tolerance": PARITY_TOLERANCE,
            "modes": results,
            "partitioning": {
                "rank0_layers_during_split": split_layers,
                "rank1_layers_during_split": [1],
                "rank0_reference_extra_layer_loaded_after_split": [1],
                "serial_reference_storage_measured_separately": True,
                "split_block_parameter_elements_per_rank": split_block_params,
                "split_block_parameter_bytes_per_rank": split_block_params * 4,
                "rank0_serial_reference_extra_parameter_elements": reference_block_params,
                "rank0_serial_reference_extra_parameter_bytes": None if reference_block_params is None else reference_block_params * 4,
            },
            "split_memory_before_reference": split_memory,
            "memory_after_serial_reference": reference_memory,
        }, sort_keys=True))
    else:
        for mode in modes:
            for batch in args.batches:
                for _iteration in range(args.repeats + 1):
                    distributed_generate(
                        rank, group, batch, args.prompt_len, args.decode_tokens, mode,
                        warmup_logits=[] if _iteration == 0 else None,
                    )
        mx.synchronize()
        if sorted(_SPLIT_BLOCK) != [rank] or _REFERENCE_BLOCK1 is not None:
            raise AssertionError("worker loaded weights outside its assigned stage")
        print(json.dumps({
            "kind": "worker_memory", "rank": rank, "partition_layers": sorted(_SPLIT_BLOCK),
            "split_memory_before_reference": memory_receipt(),
        }, sort_keys=True))


if __name__ == "__main__":
    main()
