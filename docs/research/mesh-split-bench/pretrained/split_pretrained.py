#!/usr/bin/env python3
"""Bounded two-rank pipeline proof with one already-cached local MLX-LM model."""

from __future__ import annotations

import gc
import hashlib
import importlib.metadata as metadata
import json
import math
import os
import platform
import resource
import statistics
import time
from pathlib import Path

import mlx.core as mx
from mlx_lm import load
from mlx_lm.generate import generate_step
from mlx_lm.models.base import create_attention_mask

MODEL_ID = "mlx-community/SmolLM2-135M-Instruct"
MODEL_REVISION = "422de227b90002f443a21a58b1087f6ee7632731"
EXPECTED_LAYER_COUNT = 30
EXPECTED_WIDTH = 576
MAX_NEW_TOKENS = 16
REPEATS = 2
EXPECTED_FILE_HASHES = {
    "config.json": "f5365fe3a752f61675ac4822e102cf34ab56ad92af8ed9c3ebc26b57a691a6e3",
    "tokenizer.json": "7d27c493c729a66ecefc837280b05d948b1ed50d130eebdbf911b1b36cf38ed7",
    "tokenizer_config.json": "a27f638bd2831f5c3dea654a75838930f2b11fbe550c4d4e1d5d7bd07157b2ee",
    "special_tokens_map.json": "2b7379f3ae813529281a5c602bc5a11c1d4e0a99107aaa597fe936c1e813ca52",
    "model.safetensors": "989e3ef746b41999ca096055a60c87057b8e842824253391bc0d9ed8dfc6936e",
}
PROMPTS = (
    "What is 2 + 2? Answer with one number.",
    "Complete this sentence: A rainbow has colors such as red, orange, yellow, green, blue, and __.",
    "In one short sentence, explain what a telescope does.",
)


def percentile(values: list[float], p: float) -> float:
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, math.ceil(p / 100 * len(ordered)) - 1)]


def timings(values: list[float]) -> dict[str, float]:
    if not values:
        return {"count": 0, "p50_ms": 0.0, "p95_ms": 0.0, "mean_ms": 0.0}
    return {
        "count": len(values),
        "p50_ms": round(percentile(values, 50) * 1000, 3),
        "p95_ms": round(percentile(values, 95) * 1000, 3),
        "mean_ms": round(statistics.fmean(values) * 1000, 3),
    }


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def model_directory() -> Path:
    value = os.environ.get("MESH_PRETRAINED_MODEL_DIR", "")
    if not value:
        raise RuntimeError("MESH_PRETRAINED_MODEL_DIR must point to the provisioned local model directory")
    path = Path(value).resolve(strict=True)
    if not (path / "config.json").is_file() or not (path / "model.safetensors").is_file():
        raise RuntimeError("The fixed local model directory is incomplete")
    return path


def verify_model_files(path: Path) -> dict[str, object]:
    config = json.loads((path / "config.json").read_text())
    expected = {
        "model_type": "llama",
        "num_hidden_layers": EXPECTED_LAYER_COUNT,
        "hidden_size": EXPECTED_WIDTH,
        "num_attention_heads": 9,
        "num_key_value_heads": 3,
        "torch_dtype": "bfloat16",
    }
    actual = {key: config.get(key) for key in expected}
    if actual != expected:
        raise RuntimeError(f"Local model config does not match the pinned fixture: {actual}")
    file_hashes = {}
    for name, expected_hash in EXPECTED_FILE_HASHES.items():
        digest = hashlib.sha256()
        with (path / name).open("rb") as handle:
            for chunk in iter(lambda: handle.read(4 * 1024 * 1024), b""):
                digest.update(chunk)
        file_hashes[name] = digest.hexdigest()
        if file_hashes[name] != expected_hash:
            raise RuntimeError(f"Local pinned model file hash mismatch: {name}")
    return {
        "repo": MODEL_ID,
        "revision": MODEL_REVISION,
        "config": actual,
        "weightFileBytes": (path / "model.safetensors").stat().st_size,
        "fileSha256": file_hashes,
    }


def memory_sample() -> dict[str, object]:
    native_peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    rss_peak_mb = native_peak / (1024 * 1024) if platform.system() == "Darwin" else native_peak / 1024
    active_mb = mx.get_active_memory() / (1024 * 1024)
    mlx_peak_mb = mx.get_peak_memory() / (1024 * 1024)
    return {
        "processPeakRssMb": round(rss_peak_mb, 2),
        "mlxPeakMemoryMb": round(mlx_peak_mb, 2) if mlx_peak_mb >= active_mb else None,
        "mlxPeakMemoryValid": mlx_peak_mb >= active_mb,
        "mlxPeakMemoryRawAfterResetMb": round(mlx_peak_mb, 2),
        "mlxActiveMemoryMb": round(active_mb, 2),
    }


def layer_parameter_bytes(layer) -> int:
    def walk(value):
        if isinstance(value, dict):
            for child in value.values():
                yield from walk(child)
        elif isinstance(value, (list, tuple)):
            for child in value:
                yield from walk(child)
        elif hasattr(value, "nbytes"):
            yield int(value.nbytes)

    return sum(walk(layer.parameters()))


def chat_prompt(tokenizer, user_text: str) -> tuple[str, list[int]]:
    rendered = tokenizer.apply_chat_template(
        [{"role": "user", "content": user_text}],
        tokenize=False,
        add_generation_prompt=True,
    )
    add_special_tokens = tokenizer.bos_token is None or not rendered.startswith(tokenizer.bos_token)
    return rendered, tokenizer.encode(rendered, add_special_tokens=add_special_tokens)


def upstream_generate(model, tokenizer, prompt_ids: list[int]) -> tuple[list[int], list[float], float]:
    """Use mlx-lm's own cached generate_step and default greedy sampler."""
    cache = model.make_cache()
    sequence = mx.array(prompt_ids, dtype=mx.int32)
    token_ids: list[int] = []
    intervals: list[float] = []
    started = time.perf_counter()
    stepper = generate_step(sequence, model, prompt_cache=cache, max_tokens=MAX_NEW_TOKENS)
    for _ in range(MAX_NEW_TOKENS):
        tick = time.perf_counter()
        try:
            token, _logprobs = next(stepper)
        except StopIteration:
            break
        if hasattr(token, 'item'):
            mx.eval(token)
            token_id = int(token.item())
        else:
            token_id = int(token)
        intervals.append(time.perf_counter() - tick)
        if token_id in tokenizer.eos_token_ids:
            break
        token_ids.append(token_id)
    mx.synchronize()
    return token_ids, intervals, time.perf_counter() - started


def activate_stage(model, hidden: mx.array, layers: list, caches: list) -> mx.array:
    for layer, cache in zip(layers, caches, strict=True):
        mask = create_attention_mask(hidden, cache)
        hidden = layer(hidden, mask, cache=cache)
    return hidden


def split_generate(rank: int, group, model, tokenizer, prompt_ids: list[int]) -> tuple[list[int], list[float], float, dict[str, int]]:
    stage_layers = model.model.layers
    start_layer = 0 if rank == 0 else 15
    end_layer = 15 if rank == 0 else 30
    local_layers = stage_layers
    cache = model.make_cache()
    if len(local_layers) != 15 or len(cache) != 15:
        raise AssertionError(f"rank {rank} must own exactly 15 layers and caches, got {len(local_layers)}/{len(cache)}")
    activation_dtype = model.model.embed_tokens.weight.dtype
    generated: list[int] = []
    step_times: list[float] = []
    transfer = {"activationBytes": 0, "controlBytes": 0, "tokenIdBytes": 0}
    started = time.perf_counter()

    if rank == 0:
        for step in range(MAX_NEW_TOKENS + 1):
            if step >= MAX_NEW_TOKENS or (generated and generated[-1] in tokenizer.eos_token_ids):
                mx.eval(mx.distributed.send(mx.array([0], dtype=mx.int32), 1, group=group))
                transfer["controlBytes"] += 4
                break
            tick = time.perf_counter()
            chunk = prompt_ids if step == 0 else [generated[-1]]
            input_ids = mx.array([chunk], dtype=mx.int32)
            hidden = model.model.embed_tokens(input_ids)
            hidden = activate_stage(model, hidden, local_layers, cache)
            mx.eval(mx.distributed.send(mx.array([1], dtype=mx.int32), 1, group=group))
            mx.eval(mx.distributed.send(hidden, 1, group=group))
            transfer["controlBytes"] += 4
            transfer["activationBytes"] += int(hidden.nbytes)
            returned = mx.distributed.recv((1,), mx.int32, 1, group=group)
            mx.eval(returned)
            transfer["tokenIdBytes"] += 4
            token_id = int(returned.item())
            if token_id in tokenizer.eos_token_ids:
                generated.append(token_id)
            else:
                generated.append(token_id)
            step_times.append(time.perf_counter() - tick)
    else:
        for step in range(MAX_NEW_TOKENS + 1):
            active = mx.distributed.recv((1,), mx.int32, 0, group=group)
            mx.eval(active)
            if int(active.item()) == 0:
                break
            chunk_len = len(prompt_ids) if step == 0 else 1
            hidden = mx.distributed.recv((1, chunk_len, EXPECTED_WIDTH), activation_dtype, 0, group=group)
            mx.eval(hidden)
            hidden = activate_stage(model, hidden, local_layers, cache)
            hidden = model.model.norm(hidden)
            logits = model.model.embed_tokens.as_linear(hidden[:, -1:, :])[:, 0, :]
            next_token = mx.argmax(logits, axis=-1).astype(mx.int32)
            mx.eval(mx.distributed.send(next_token, 0, group=group))
    mx.synchronize()
    total = time.perf_counter() - started if rank == 0 else 0.0
    # Upstream stream_generate excludes the EOS token from rendered output.
    visible = generated[:-1] if generated and generated[-1] in tokenizer.eos_token_ids else generated
    return visible, step_times, total, transfer


def main() -> None:
    if os.environ.get("HF_HUB_OFFLINE") != "1" or os.environ.get("TRANSFORMERS_OFFLINE") != "1":
        raise RuntimeError("Run only through the offline launcher wrapper")
    local_model = model_directory()
    model_identity = verify_model_files(local_model)
    model, tokenizer = load(str(local_model))
    if len(model.model.layers) != EXPECTED_LAYER_COUNT:
        raise AssertionError("Loaded model layer count changed from the pinned architecture")
    mx.eval(model.parameters())
    mx.synchronize()

    group = mx.distributed.init(backend="ring", strict=True)
    rank = group.rank()
    if group.size() != 2:
        raise RuntimeError(f"Expected two loopback ranks, got {group.size()}")

    reference: dict[str, dict[str, object]] = {}
    serial_peak_memory = None
    prepared_prompts = [(prompt, *chat_prompt(tokenizer, prompt)) for prompt in PROMPTS]
    if rank == 0:
        for prompt, rendered, prompt_ids in prepared_prompts:
            run_rows = []
            for iteration in range(REPEATS + 1):
                tokens, intervals, elapsed = upstream_generate(model, tokenizer, prompt_ids)
                if iteration == 0:
                    warmup_tokens = tokens
                elif tokens != warmup_tokens:
                    raise AssertionError("Greedy serial output changed between fixed repeat runs")
                run_rows.append({"tokens": tokens, "intervals": intervals, "elapsed": elapsed})
            reference[prompt] = {"renderedPrompt": rendered, "promptIds": prompt_ids, "runs": run_rows}
        serial_peak_memory = memory_sample()

    # Rank 1 waits while rank 0 completes the genuine single-rank mlx-lm baseline.
    barrier = mx.distributed.all_sum(mx.array([1], dtype=mx.int32), group=group)
    mx.eval(barrier)

    original_layers = model.model.layers
    total_layers = len(original_layers)
    owned_range = range(0, 15) if rank == 0 else range(15, 30)
    kept = [original_layers[index] for index in owned_range]
    del original_layers
    model.model.layers = kept
    gc.collect()
    mx.clear_cache()
    if len(model.model.layers) != 15 or len(model.make_cache()) != 15:
        raise AssertionError("Opposite 15-layer stage was not released before split evaluation")
    mx.reset_peak_memory()
    mx.eval(model.parameters())
    mx.synchronize()
    owned_indices = list(owned_range)
    owned_parameter_bytes = sum(layer_parameter_bytes(layer) for layer in model.model.layers)
    retained_layers_before_eval = len(model.model.layers)
    split_memory = memory_sample()

    if rank == 0:
        if total_layers != 30 or owned_indices != list(range(0, 15)):
            raise AssertionError("Coordinator layer partition is not the first contiguous 15 layers")
        outputs: dict[str, dict[str, object]] = {}
        for prompt, rendered, prompt_ids in prepared_prompts:
            split_runs = []
            for _iteration in range(REPEATS + 1):
                tokens, intervals, elapsed, transfer = split_generate(rank, group, model, tokenizer, prompt_ids)
                split_runs.append({"tokens": tokens, "intervals": intervals, "elapsed": elapsed, "transfer": transfer})
            reference_tokens = reference[prompt]["runs"][0]["tokens"]
            if any(row["tokens"] != reference_tokens for row in split_runs):
                raise AssertionError(f"Distributed greedy token IDs differ from mlx-lm baseline: {prompt}")
            if split_runs[0]["tokens"] != reference_tokens:
                raise AssertionError("Warm-up split token IDs differed from serial reference")
            baseline_rows = reference[prompt]["runs"][1:]
            measured_split = split_runs[1:]
            serial_ttft = [float(row["intervals"][0]) for row in baseline_rows if row["intervals"]]
            serial_itl = [value for row in baseline_rows for value in row["intervals"][1:]]
            split_ttft = [float(row["intervals"][0]) for row in measured_split if row["intervals"]]
            split_itl = [value for row in measured_split for value in row["intervals"][1:]]
            serial_elapsed = [float(row["elapsed"]) for row in baseline_rows]
            split_elapsed = [float(row["elapsed"]) for row in measured_split]
            decoded_serial = tokenizer.decode(reference_tokens)
            decoded_split = tokenizer.decode(split_runs[0]["tokens"])
            outputs[prompt] = {
                "prompt": prompt,
                "promptRenderedSha256": sha256(rendered.encode("utf-8")),
                "promptTokenCount": len(prompt_ids),
                "promptTokenIdsSha256": sha256(json.dumps(prompt_ids, separators=(",", ":")).encode()),
                "greedyTokenIdsSha256": sha256(json.dumps(reference_tokens, separators=(",", ":")).encode()),
                "serialText": decoded_serial,
                "splitText": decoded_split,
                "decodedOutputSha256": sha256(decoded_serial.encode("utf-8")),
                "exactGreedyTokenMatch": reference_tokens == split_runs[0]["tokens"],
                "newTokens": len(reference_tokens),
                "upstreamMlxLm": {
                    "ttft": timings(serial_ttft),
                    "interToken": timings(serial_itl),
                    "requestElapsedP50Ms": round(percentile(serial_elapsed, 50) * 1000, 3),
                    "tokensPerSecondP50": round(percentile([len(reference_tokens) / elapsed for elapsed in serial_elapsed], 50), 3),
                },
                "twoRankSplit": {
                    "ttft": timings(split_ttft),
                    "interToken": timings(split_itl),
                    "requestElapsedP50Ms": round(percentile(split_elapsed, 50) * 1000, 3),
                    "tokensPerSecondP50": round(percentile([len(reference_tokens) / elapsed for elapsed in split_elapsed], 50), 3),
                    "activationBytes": split_runs[0]["transfer"]["activationBytes"],
                    "tokenIdBytes": split_runs[0]["transfer"]["tokenIdBytes"],
                    "controlBytes": split_runs[0]["transfer"]["controlBytes"],
                },
            }
        mx.synchronize()
        print(json.dumps({
            "kind": "pretrained_split_benchmark",
            "fixtureId": "smollm2-135m-15x15-loopback-v1",
            "model": model_identity,
            "environment": {
                "mlx": metadata.version('mlx'),
                "mlxLm": metadata.version('mlx-lm'),
                "python": platform.python_version(),
                "topology": "one Apple Silicon host; 2 MLX ring ranks over 127.0.0.1; no external network",
            },
            "measurements": {
                "prompts": outputs,
                "warmupRunsPerPrompt": 1,
                "measuredRunsPerPrompt": REPEATS,
                "maxNewTokens": MAX_NEW_TOKENS,
                "allPromptsExactGreedyMatch": all(row["exactGreedyTokenMatch"] for row in outputs.values()),
            },
            "partition": {
                "modelLayers": total_layers,
                "rank0LayerIndices": owned_indices,
                "rank1LayerIndices": list(range(15, 30)),
                "contiguousSplit": True,
                "rank0ParametersAfterTrimBytes": owned_parameter_bytes,
                "rank0RetainedLayersBeforeEval": retained_layers_before_eval,
                "rank0SplitMemoryAfterOppositeStageRelease": split_memory,
                "rank0SerialReferenceMemoryBeforeTrim": serial_peak_memory,
                "oppositeLayerWeightsReleasedBeforeSplitEval": True,
            },
            "limitations": [
                "Both processes transiently load the pinned local checkpoint before dropping the opposite 15-layer stage.",
                "The serial upstream reference runs on rank zero before stage trimming; split memory is recorded after pruning and cache clearing.",
                "This is one Mac with loopback transport, not a multi-device performance or production model-serving claim.",
                "The model is a small 135M research fixture and the prompts are fixed synthetic public text.",
            ],
        }, sort_keys=True))
    else:
        if total_layers != 30 or owned_indices != list(range(15, 30)):
            raise AssertionError("Worker layer partition is not the last contiguous 15 layers")
        # The same fixed prompts and repeat count ensure rank 1's send/recv loop matches rank 0.
        for _prompt, _rendered, prompt_ids in prepared_prompts:
            for _iteration in range(REPEATS + 1):
                split_generate(rank, group, model, tokenizer, prompt_ids)
        mx.synchronize()
        print(json.dumps({
            "kind": "pretrained_split_worker_memory",
            "rank": rank,
            "modelId": MODEL_ID,
            "rank1LayerIndices": owned_indices,
            "retainedLayersBeforeEval": retained_layers_before_eval,
            "ownedLayerParameterBytes": owned_parameter_bytes,
            "splitMemoryAfterOppositeStageRelease": split_memory,
            "allThirtyLoadedInitially": total_layers == EXPECTED_LAYER_COUNT,
            "networkScope": "MLX ring over 127.0.0.1 loopback only",
        }, sort_keys=True))


if __name__ == "__main__":
    main()
