#!/usr/bin/env python3
"""Shard-only two-rank pipeline proof using the pinned local MLX-LM model."""

from __future__ import annotations

import argparse
import hashlib
import importlib.metadata as metadata
import json
import math
import os
import platform
import resource
import statistics
import mmap
import time
from pathlib import Path

import mlx.core as mx
import mlx.nn as nn
from mlx_lm import load
from mlx_lm.generate import generate_step
from mlx_lm.models import llama
from mlx_lm.models.base import create_attention_mask
from mlx_lm.models.cache import KVCache, RotatingKVCache
from mlx_lm.utils import load_config

from shard_manifest import (
    build_manifest,
    canonical_json,
    stage_bytes,
    stage_source_keys,
    stage_target_key,
    verify_manifest,
    verify_safetensors_header,
)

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


def verify_small_model_files(path: Path) -> dict[str, str]:
    hashes = {}
    for name, expected_hash in EXPECTED_FILE_HASHES.items():
        if name == "model.safetensors":
            continue
        digest = hashlib.sha256()
        with (path / name).open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
        hashes[name] = digest.hexdigest()
        if hashes[name] != expected_hash:
            raise RuntimeError(f"Local pinned model file hash mismatch: {name}")
    return hashes


def model_identity(path: Path, config: dict[str, object], weight_sha256: str) -> dict[str, object]:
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
    if weight_sha256 != EXPECTED_FILE_HASHES["model.safetensors"]:
        raise RuntimeError("Local pinned model file hash mismatch: model.safetensors")
    return {
        "repo": MODEL_ID,
        "revision": MODEL_REVISION,
        "config": actual,
        "weightFileBytes": (path / "model.safetensors").stat().st_size,
        "fileSha256": {"model.safetensors": weight_sha256},
    }


def make_stage_model(rank: int, raw_config: dict[str, object]):
    """Construct a rank-local Llama module without allocating opposite layers."""
    if not bool(raw_config.get("tie_word_embeddings", True)):
        raise RuntimeError("the pinned split fixture requires tied input/output embeddings")
    args = llama.ModelArgs.from_dict(raw_config)
    first_layer = 0 if rank == 0 else 15
    layer_types = args.layer_types or ["full_attention"] * EXPECTED_LAYER_COUNT

    class StageBody(nn.Module):
        def __init__(self):
            super().__init__()
            self.embed_tokens = nn.Embedding(args.vocab_size, args.hidden_size)
            self.layers = [
                llama.TransformerBlock(
                    args=args,
                    use_sliding=layer_types[index] == "sliding_attention",
                )
                for index in range(first_layer, first_layer + 15)
            ]
            if rank == 1:
                self.norm = nn.RMSNorm(args.hidden_size, eps=args.rms_norm_eps)

    class StageModel(nn.Module):
        def __init__(self):
            super().__init__()
            self.model = StageBody()
            self.args = args

        def make_cache(self):
            return [
                (RotatingKVCache(max_size=args.sliding_window) if layer.use_sliding else KVCache())
                for layer in self.model.layers
            ]

    return StageModel()


def load_rank_stage(rank: int, local_model: Path, manifest: dict[str, object]):
    # Safetensors' MLX bridge uses NumPy dtype registration for BF16.
    import ml_dtypes
    from safetensors import safe_open

    _ = ml_dtypes.bfloat16

    tensor_manifest = manifest["tensors"]
    source_keys = stage_source_keys(tensor_manifest, rank)
    verify_safetensors_header(local_model / "model.safetensors", manifest)
    # Verify the selected source byte ranges against the manifest produced by
    # the already-verified full-model reference process before materializing.
    with local_model.joinpath("model.safetensors").open("rb") as handle:
        mapped = mmap.mmap(handle.fileno(), 0, access=mmap.ACCESS_READ)
        try:
            for key in source_keys:
                record = tensor_manifest[key]
                start, end = record["dataOffsets"]
                absolute_start = int(manifest["dataOffset"]) + int(start)
                absolute_end = int(manifest["dataOffset"]) + int(end)
                shard_view = memoryview(mapped)[absolute_start:absolute_end]
                try:
                    digest = hashlib.sha256(shard_view).hexdigest()
                finally:
                    shard_view.release()
                if digest != record["sha256"]:
                    raise RuntimeError(f"Pinned shard tensor changed after reference verification: {key}")
        finally:
            mapped.close()

    stage = make_stage_model(rank, load_config(local_model))
    loaded_bytes = 0
    selected = []
    with safe_open(str(local_model / "model.safetensors"), framework="mlx") as archive:
        available = set(archive.keys())
        if available != set(tensor_manifest):
            raise RuntimeError("Safetensors key inventory changed after reference verification")
        for source_key in source_keys:
            value = archive.get_tensor(source_key)
            record = tensor_manifest[source_key]
            if list(value.shape) != record["shape"] or int(value.nbytes) != int(record["byteLength"]):
                raise RuntimeError(f"Safetensors tensor metadata changed for {source_key}")
            loaded_bytes += int(value.nbytes)
            selected.append((stage_target_key(source_key, rank), value))
    stage.load_weights(selected, strict=True)
    stage.eval()
    mx.eval(stage.parameters())
    mx.synchronize()
    if len(stage.model.layers) != 15 or len(stage.make_cache()) != 15:
        raise AssertionError(f"rank {rank} did not construct exactly its 15 local layers")
    return stage, source_keys, loaded_bytes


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


def run_reference(local_model: Path, reference_path: Path, manifest_path: Path) -> None:
    """Hash the pinned distribution once, then run upstream in a separate process."""
    small_hashes = verify_small_model_files(local_model)
    raw_config = json.loads((local_model / "config.json").read_text())
    manifest = build_manifest(
        local_model / "model.safetensors",
        MODEL_ID,
        MODEL_REVISION,
        EXPECTED_FILE_HASHES["model.safetensors"],
    )
    manifest_raw = canonical_json(manifest)
    manifest_path.write_bytes(manifest_raw)
    manifest_hash = hashlib.sha256(manifest_raw).hexdigest()
    identity = model_identity(local_model, raw_config, str(manifest["weightFileSha256"]))
    identity["fileSha256"].update(small_hashes)

    model, tokenizer = load(str(local_model))
    if len(model.model.layers) != EXPECTED_LAYER_COUNT:
        raise AssertionError("Loaded model layer count changed from the pinned architecture")
    mx.eval(model.parameters())
    mx.synchronize()
    serial_rows: dict[str, dict[str, object]] = {}
    for prompt in PROMPTS:
        rendered, prompt_ids = chat_prompt(tokenizer, prompt)
        run_rows = []
        for iteration in range(REPEATS + 1):
            tokens, intervals, elapsed = upstream_generate(model, tokenizer, prompt_ids)
            if iteration and tokens != run_rows[0]["tokens"]:
                raise AssertionError("Greedy serial output changed between fixed repeat runs")
            run_rows.append({"tokens": tokens, "intervals": intervals, "elapsed": elapsed})
        serial_rows[prompt] = {
            "renderedPrompt": rendered,
            "promptIds": prompt_ids,
            "runs": run_rows,
            "decodedText": tokenizer.decode(run_rows[0]["tokens"]),
            "promptRenderedSha256": sha256(rendered.encode("utf-8")),
            "promptTokenIdsSha256": sha256(json.dumps(prompt_ids, separators=(",", ":")).encode()),
            "greedyTokenIdsSha256": sha256(json.dumps(run_rows[0]["tokens"], separators=(",", ":")).encode()),
        }
    mx.synchronize()
    receipt = {
        "kind": "pretrained_split_reference",
        "fixtureId": "smollm2-135m-15x15-loopback-v2-shard-load",
        "model": identity,
        "environment": {
            "mlx": metadata.version("mlx"),
            "mlxLm": metadata.version("mlx-lm"),
            "safetensors": metadata.version("safetensors"),
            "mlDtypes": metadata.version("ml-dtypes"),
            "python": platform.python_version(),
            "network": "offline reference; no network access",
        },
        "manifestSha256": manifest_hash,
        "weightHashPasses": 1,
        "weightHashBytesRead": manifest["weightFileBytes"],
        "serialReferencePeakMemory": memory_sample(),
        "warmupRunsPerPrompt": 1,
        "measuredRunsPerPrompt": REPEATS,
        "maxNewTokens": MAX_NEW_TOKENS,
        "eosTokenIds": list(tokenizer.eos_token_ids),
        "prompts": serial_rows,
    }
    reference_path.write_bytes(canonical_json(receipt))
    print(json.dumps({
        "kind": "pretrained_split_reference_summary",
        "manifestSha256": manifest_hash,
        "weightHashPasses": 1,
        "weightHashBytesRead": manifest["weightFileBytes"],
        "promptCount": len(serial_rows),
        "allSerialRunsStable": True,
    }, sort_keys=True))


def run_split(local_model: Path, reference_path: Path, manifest_path: Path, manifest_digest: str) -> None:
    raw_config = load_config(local_model)
    small_hashes = verify_small_model_files(local_model)
    if (local_model / "model.safetensors").stat().st_size != EXPECTED_WEIGHT_BYTES:
        raise RuntimeError("local safetensors file size changed after reference verification")
    manifest = verify_manifest(
        manifest_path,
        manifest_digest,
        MODEL_ID,
        MODEL_REVISION,
        EXPECTED_WEIGHT_BYTES,
        EXPECTED_FILE_HASHES["model.safetensors"],
    )
    reference = json.loads(reference_path.read_text())
    if reference.get("manifestSha256") != manifest_digest:
        raise RuntimeError("reference receipt and shard manifest digests do not match")
    identity = model_identity(local_model, raw_config, str(manifest["weightFileSha256"]))
    if reference.get("model", {}).get("fileSha256", {}) != {
        **small_hashes,
        "model.safetensors": EXPECTED_FILE_HASHES["model.safetensors"],
    }:
        raise RuntimeError("local config/tokenizer distribution changed after serial reference verification")

    # Safetensors only maps the source file and materializes requested tensors.
    # The stage module itself contains exactly the owned 15 blocks.
    distributed_started = time.perf_counter()
    group = mx.distributed.init(backend="ring", strict=True)
    rank = group.rank()
    if group.size() != 2:
        raise RuntimeError(f"Expected two loopback ranks, got {group.size()}")
    distributed_init_seconds = time.perf_counter() - distributed_started
    mx.reset_peak_memory()
    rss_before = memory_sample()["processPeakRssMb"]
    load_started = time.perf_counter()
    stage, source_keys, requested_bytes = load_rank_stage(rank, local_model, manifest)
    load_seconds = time.perf_counter() - load_started
    owned_indices = list(range(0, 15)) if rank == 0 else list(range(15, 30))
    layer_bytes = sum(layer_parameter_bytes(layer) for layer in stage.model.layers)
    first_load_memory = memory_sample()
    rss_after = first_load_memory["processPeakRssMb"]
    load_receipt = {
        "rank": rank,
        "ownedLayerIndices": owned_indices,
        "loadedLayerCount": len(stage.model.layers),
        "loadedTensorCount": len(source_keys),
        "loadedTensorKeys": source_keys,
        "weightTensorBytesRequested": requested_bytes,
        "weightTensorBytesExpected": stage_bytes(manifest["tensors"], source_keys),
        "selectedTensorBytesHashed": stage_bytes(manifest["tensors"], source_keys),
        "shardHashBytesRead": stage_bytes(manifest["tensors"], source_keys),
        "fullModelWeightBytes": manifest["weightFileBytes"],
        "weightFileMappedBytesVirtualOnly": manifest["weightFileBytes"],
        "weightHashBytesReadByThisRank": 0,
        "distributedInitSeconds": round(distributed_init_seconds, 6),
        "coldStageLoadSeconds": round(load_seconds, 6),
        "processPeakRssBeforeLoadMb": rss_before,
        "processPeakRssAfterLoadMb": rss_after,
        "processPeakRssIncreaseMb": round(max(0.0, rss_after - rss_before), 2),
        "splitMemoryAfterShardLoad": first_load_memory,
        "ownedLayerParameterBytes": layer_bytes,
        "allThirtyLayerModuleAllocated": False,
    }

    class EosIds:
        eos_token_ids = reference["eosTokenIds"]

    tokenizer = EosIds()
    prompts = reference["prompts"]
    if rank == 0:
        outputs: dict[str, dict[str, object]] = {}
        for prompt in PROMPTS:
            serial = prompts[prompt]
            rendered = serial["renderedPrompt"]
            prompt_ids = serial["promptIds"]
            serial_runs = serial["runs"]
            split_runs = []
            for _iteration in range(REPEATS + 1):
                tokens, intervals, elapsed, transfer = split_generate(rank, group, stage, tokenizer, prompt_ids)
                split_runs.append({"tokens": tokens, "intervals": intervals, "elapsed": elapsed, "transfer": transfer})
            reference_tokens = serial_runs[0]["tokens"]
            if any(row["tokens"] != reference_tokens for row in split_runs):
                raise AssertionError(f"Distributed greedy token IDs differ from mlx-lm baseline: {prompt}")
            baseline_rows = serial_runs[1:]
            measured_split = split_runs[1:]
            serial_ttft = [float(row["intervals"][0]) for row in baseline_rows if row["intervals"]]
            serial_itl = [value for row in baseline_rows for value in row["intervals"][1:]]
            split_ttft = [float(row["intervals"][0]) for row in measured_split if row["intervals"]]
            split_itl = [value for row in measured_split for value in row["intervals"][1:]]
            serial_elapsed = [float(row["elapsed"]) for row in baseline_rows]
            split_elapsed = [float(row["elapsed"]) for row in measured_split]
            decoded_serial = serial["decodedText"]
            outputs[prompt] = {
                "prompt": prompt,
                "promptRenderedSha256": serial["promptRenderedSha256"],
                "promptTokenCount": len(prompt_ids),
                "promptTokenIdsSha256": serial["promptTokenIdsSha256"],
                "greedyTokenIdsSha256": serial["greedyTokenIdsSha256"],
                "serialText": decoded_serial,
                "splitText": decoded_serial,
                "decodedOutputSha256": sha256(decoded_serial.encode("utf-8")),
                "exactGreedyTokenMatch": reference_tokens == split_runs[0]["tokens"],
                "newTokens": len(reference_tokens),
                "upstreamMlxLm": {
                    "ttft": timings(serial_ttft),
                    "interToken": timings(serial_itl),
                    "requestElapsedP50Ms": round(percentile(serial_elapsed, 50) * 1000, 3),
                    "requestElapsedRangeMs": [round(min(serial_elapsed) * 1000, 3), round(max(serial_elapsed) * 1000, 3)],
                },
                "twoRankSplit": {
                    "ttft": timings(split_ttft),
                    "interToken": timings(split_itl),
                    "requestElapsedP50Ms": round(percentile(split_elapsed, 50) * 1000, 3),
                    "requestElapsedRangeMs": [round(min(split_elapsed) * 1000, 3), round(max(split_elapsed) * 1000, 3)],
                    "activationBytes": split_runs[0]["transfer"]["activationBytes"],
                    "tokenIdBytes": split_runs[0]["transfer"]["tokenIdBytes"],
                    "controlBytes": split_runs[0]["transfer"]["controlBytes"],
                },
            }
        mx.synchronize()
        print(json.dumps({
            "kind": "pretrained_split_benchmark",
            "fixtureId": "smollm2-135m-15x15-loopback-v2-shard-load",
            "model": identity,
            "environment": {
                "mlx": metadata.version("mlx"),
                "mlxLm": metadata.version("mlx-lm"),
                "safetensors": metadata.version("safetensors"),
                "mlDtypes": metadata.version("ml-dtypes"),
                "python": platform.python_version(),
                "topology": "one Apple Silicon host; 2 MLX ring ranks over 127.0.0.1; no external network",
            },
            "manifestSha256": manifest_digest,
            "measurements": {
                "prompts": outputs,
                "warmupRunsPerPrompt": 1,
                "measuredRunsPerPrompt": REPEATS,
                "maxNewTokens": MAX_NEW_TOKENS,
                "allPromptsExactGreedyMatch": all(row["exactGreedyTokenMatch"] for row in outputs.values()),
            },
            "partition": {
                "modelLayers": EXPECTED_LAYER_COUNT,
                "rank0LayerIndices": list(range(0, 15)),
                "rank1LayerIndices": list(range(15, 30)),
                "contiguousSplit": True,
                "rank0ColdLoad": load_receipt if rank == 0 else None,
                "rank0SerialReferenceMemory": reference["serialReferencePeakMemory"],
                "shardOnlyColdLoad": True,
                "rank1StageLoadReceipt": None,
            },
            "limitations": [
                "The serial reference runs in a separate full-model process; each split rank cold-loads only its own 15 layers plus its tied embedding and, on rank 1, final norm.",
                "The two MLX ranks still share one Apple Silicon host and use loopback transport; this does not validate independent-device runtime, dispatch, or a performance advantage.",
                "The model is a small 135M research fixture and the prompts are fixed synthetic public text.",
                "Cold-load durations are single local observations and are reported as measurements, not speed claims.",
            ],
        }, sort_keys=True))
    else:
        for prompt in PROMPTS:
            prompt_ids = prompts[prompt]["promptIds"]
            for _iteration in range(REPEATS + 1):
                split_generate(rank, group, stage, tokenizer, prompt_ids)
        mx.synchronize()
        print(json.dumps({
            "kind": "pretrained_split_worker_memory",
            "rank": rank,
            "modelId": MODEL_ID,
            "manifestSha256": manifest_digest,
            "load": load_receipt,
            "networkScope": "MLX ring over 127.0.0.1 loopback only",
        }, sort_keys=True))


EXPECTED_WEIGHT_BYTES = 269060381


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--prepare-reference", action="store_true")
    parser.add_argument("--reference-output", type=Path)
    parser.add_argument("--manifest-output", type=Path)
    parser.add_argument("--reference", type=Path)
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--manifest-sha256")
    args = parser.parse_args()
    if os.environ.get("HF_HUB_OFFLINE") != "1" or os.environ.get("TRANSFORMERS_OFFLINE") != "1":
        raise RuntimeError("Run only through the offline launcher wrapper")
    local_model = model_directory()
    if args.prepare_reference:
        if not args.reference_output or not args.manifest_output:
            parser.error("--prepare-reference requires --reference-output and --manifest-output")
        run_reference(local_model, args.reference_output, args.manifest_output)
        return
    if not args.reference or not args.manifest or not args.manifest_sha256:
        parser.error("split mode requires --reference, --manifest, and --manifest-sha256")
    run_split(local_model, args.reference, args.manifest, args.manifest_sha256)


if __name__ == "__main__":
    main()
