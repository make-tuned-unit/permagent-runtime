"""Load and evaluate the pinned SmolLM2 pipeline stage on this device."""
from __future__ import annotations

import hashlib
import mmap
from pathlib import Path

import mlx.core as mx
import mlx.nn as nn
from mlx_lm.models import llama
from mlx_lm.models.base import create_attention_mask
from mlx_lm.models.cache import KVCache, RotatingKVCache
from mlx_lm.utils import load_config

from shard_manifest import stage_source_keys, stage_target_key, verify_safetensors_header


MODEL_ID = "mlx-community/SmolLM2-135M-Instruct"
MODEL_REVISION = "422de227b90002f443a21a58b1087f6ee7632731"
EXPECTED_LAYER_COUNT = 30
EXPECTED_WIDTH = 576
EXPECTED_FILE_HASHES = {
    "config.json": "f5365fe3a752f61675ac4822e102cf34ab56ad92af8ed9c3ebc26b57a691a6e3",
    "tokenizer.json": "7d27c493c729a66ecefc837280b05d948b1ed50d130eebdbf911b1b36cf38ed7",
    "tokenizer_config.json": "a27f638bd2831f5c3dea654a75838930f2b11fbe550c4d4e1d5d7bd07157b2ee",
    "special_tokens_map.json": "2b7379f3ae813529281a5c602bc5a11c1d4e0a99107aaa597fe936c1e813ca52",
    "model.safetensors": "989e3ef746b41999ca096055a60c87057b8e842824253391bc0d9ed8dfc6936e",
}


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


def chat_prompt(tokenizer, user_text: str) -> tuple[str, list[int]]:
    rendered = tokenizer.apply_chat_template(
        [{"role": "user", "content": user_text}],
        tokenize=False,
        add_generation_prompt=True,
    )
    add_special_tokens = tokenizer.bos_token is None or not rendered.startswith(tokenizer.bos_token)
    return rendered, tokenizer.encode(rendered, add_special_tokens=add_special_tokens)


def activate_stage(model, hidden: mx.array, layers: list, caches: list) -> mx.array:
    for layer, cache in zip(layers, caches, strict=True):
        mask = create_attention_mask(hidden, cache)
        hidden = layer(hidden, mask, cache=cache)
    return hidden
