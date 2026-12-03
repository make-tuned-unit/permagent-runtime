#!/usr/bin/env python3
"""Small, dependency-free safetensors inventory for the pinned split fixture."""

from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path
from typing import BinaryIO

SCHEMA_VERSION = 1
EXPECTED_LAYERS = 30
SHARED_TIED_WEIGHT = "model.embed_tokens.weight"
FINAL_NORM_WEIGHT = "model.norm.weight"
_DTYPE_BYTES = {
    "BOOL": 1,
    "U8": 1,
    "I8": 1,
    "U16": 2,
    "I16": 2,
    "F16": 2,
    "BF16": 2,
    "U32": 4,
    "I32": 4,
    "F32": 4,
    "U64": 8,
    "I64": 8,
    "F64": 8,
}
_LAYER_KEY = re.compile(r"^model\.layers\.(\d+)\.(.+)$")


def canonical_json(value: object) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def read_safetensors_header(path: Path) -> tuple[int, dict[str, object], int]:
    file_size = path.stat().st_size
    with path.open("rb") as handle:
        prefix = handle.read(8)
        if len(prefix) != 8:
            raise ValueError("safetensors file is shorter than its header prefix")
        header_bytes = int.from_bytes(prefix, "little")
        if header_bytes <= 0 or header_bytes > min(file_size - 8, 64 * 1024 * 1024):
            raise ValueError(f"invalid safetensors header length: {header_bytes}")
        raw = handle.read(header_bytes)
        if len(raw) != header_bytes:
            raise ValueError("safetensors header is truncated")
    header = json.loads(raw)
    if not isinstance(header, dict):
        raise ValueError("safetensors header is not an object")
    return 8 + header_bytes, header, file_size


def _tensor_intervals(header: dict[str, object], data_start: int, file_size: int):
    records = []
    for name, raw in header.items():
        if name == "__metadata__":
            continue
        if not isinstance(raw, dict):
            raise ValueError(f"invalid metadata for tensor {name!r}")
        dtype = raw.get("dtype")
        shape = raw.get("shape")
        offsets = raw.get("data_offsets")
        if dtype not in _DTYPE_BYTES or not isinstance(shape, list) or not isinstance(offsets, list) or len(offsets) != 2:
            raise ValueError(f"unsupported or invalid tensor metadata for {name!r}")
        if any(not isinstance(axis, int) or axis < 0 for axis in shape):
            raise ValueError(f"invalid tensor shape for {name!r}")
        start, end = offsets
        if not isinstance(start, int) or not isinstance(end, int) or start < 0 or end < start:
            raise ValueError(f"invalid data offsets for {name!r}")
        nbytes = end - start
        elements = 1
        for axis in shape:
            elements *= axis
        if elements * _DTYPE_BYTES[dtype] != nbytes:
            raise ValueError(f"tensor byte length does not match shape/dtype for {name!r}")
        if data_start + end > file_size:
            raise ValueError(f"tensor data extends beyond file for {name!r}")
        records.append({
            "name": name,
            "dtype": dtype,
            "shape": shape,
            "dataOffsets": [start, end],
            "byteLength": nbytes,
            "absoluteStart": data_start + start,
            "absoluteEnd": data_start + end,
        })
    records.sort(key=lambda item: (item["absoluteStart"], item["absoluteEnd"]))
    cursor = data_start
    for item in records:
        if item["absoluteStart"] != cursor:
            raise ValueError("safetensors data ranges contain a gap or overlap")
        cursor = item["absoluteEnd"]
    if cursor != file_size:
        raise ValueError("safetensors file has trailing or unindexed tensor bytes")
    return records


def _stream_hashes(path: Path, records: list[dict[str, object]]) -> tuple[str, dict[str, str]]:
    full_digest = hashlib.sha256()
    tensor_digests = {str(item["name"]): hashlib.sha256() for item in records}
    cursor = 0
    record_index = 0
    with path.open("rb") as handle:
        while chunk := handle.read(4 * 1024 * 1024):
            chunk_end = cursor + len(chunk)
            full_digest.update(chunk)
            while record_index < len(records):
                record = records[record_index]
                start = int(record["absoluteStart"])
                end = int(record["absoluteEnd"])
                if start >= chunk_end:
                    break
                overlap_start = max(cursor, start)
                overlap_end = min(chunk_end, end)
                if overlap_start < overlap_end:
                    tensor_digests[str(record["name"])].update(
                        chunk[overlap_start - cursor:overlap_end - cursor]
                    )
                if end <= chunk_end:
                    record_index += 1
                else:
                    break
            cursor = chunk_end
    return full_digest.hexdigest(), {key: value.hexdigest() for key, value in tensor_digests.items()}


def build_manifest(path: Path, model_repo: str, revision: str, expected_file_sha256: str) -> dict[str, object]:
    data_start, header, file_size = read_safetensors_header(path)
    records = _tensor_intervals(header, data_start, file_size)
    file_hash, tensor_hashes = _stream_hashes(path, records)
    if file_hash != expected_file_sha256:
        raise ValueError(f"pinned safetensors file hash mismatch: {file_hash}")
    tensors = {}
    for item in records:
        key = str(item["name"])
        tensors[key] = {
            "dtype": item["dtype"],
            "shape": item["shape"],
            "dataOffsets": item["dataOffsets"],
            "byteLength": item["byteLength"],
            "sha256": tensor_hashes[key],
        }
    return {
        "schemaVersion": SCHEMA_VERSION,
        "modelRepo": model_repo,
        "revision": revision,
        "weightFile": path.name,
        "weightFileBytes": file_size,
        "dataOffset": data_start,
        "weightFileSha256": file_hash,
        "tensors": tensors,
    }


def manifest_sha256(manifest: dict[str, object]) -> str:
    return hashlib.sha256(canonical_json(manifest)).hexdigest()


def verify_manifest(path: Path, expected_sha256: str, model_repo: str, revision: str,
                    weight_file_bytes: int, weight_file_sha256: str) -> dict[str, object]:
    raw = path.read_bytes()
    actual_sha = hashlib.sha256(raw).hexdigest()
    if actual_sha != expected_sha256:
        raise ValueError("shard manifest digest does not match the reference-process receipt")
    manifest = json.loads(raw)
    if canonical_json(manifest) != raw:
        raise ValueError("shard manifest is not in canonical JSON form")
    if (manifest.get("schemaVersion") != SCHEMA_VERSION
            or manifest.get("modelRepo") != model_repo
            or manifest.get("revision") != revision
            or manifest.get("weightFile") != "model.safetensors"
            or manifest.get("weightFileBytes") != weight_file_bytes
            or manifest.get("weightFileSha256") != weight_file_sha256):
        raise ValueError("shard manifest does not identify the pinned local model distribution")
    return manifest


def verify_safetensors_header(path: Path, manifest: dict[str, object]) -> None:
    data_start, header, file_size = read_safetensors_header(path)
    if data_start != manifest.get("dataOffset") or file_size != manifest.get("weightFileBytes"):
        raise ValueError("safetensors header or file length changed after reference verification")
    records = _tensor_intervals(header, data_start, file_size)
    actual = {
        str(item["name"]): {
            "dtype": item["dtype"],
            "shape": item["shape"],
            "dataOffsets": item["dataOffsets"],
            "byteLength": item["byteLength"],
        }
        for item in records
    }
    expected = {
        key: {field: value[field] for field in ("dtype", "shape", "dataOffsets", "byteLength")}
        for key, value in manifest["tensors"].items()
    }
    if actual != expected:
        raise ValueError("safetensors tensor header no longer matches the trusted shard manifest")


def stage_source_keys(tensors: dict[str, object], rank: int) -> list[str]:
    if rank not in (0, 1):
        raise ValueError(f"unsupported rank: {rank}")
    present_layers = set()
    for key in tensors:
        match = _LAYER_KEY.match(key)
        if match:
            present_layers.add(int(match.group(1)))
    if present_layers != set(range(EXPECTED_LAYERS)):
        raise ValueError("pinned checkpoint does not contain all 30 expected Llama layers")
    start, end = (0, 15) if rank == 0 else (15, 30)
    selected = [SHARED_TIED_WEIGHT]
    selected.extend(key for key in tensors if (match := _LAYER_KEY.match(key)) and start <= int(match.group(1)) < end)
    if rank == 1:
        selected.append(FINAL_NORM_WEIGHT)
    missing = set(selected) - set(tensors)
    if missing:
        raise ValueError(f"checkpoint is missing required rank-{rank} tensors: {sorted(missing)}")
    # A tied model must not try to load a duplicate output head.
    if "lm_head.weight" in tensors:
        raise ValueError("pinned tied-embedding fixture unexpectedly includes an lm_head tensor")
    return sorted(selected)


def stage_target_key(source_key: str, rank: int) -> str:
    match = _LAYER_KEY.match(source_key)
    if not match:
        return source_key
    start = 0 if rank == 0 else 15
    layer_index = int(match.group(1))
    if layer_index not in range(start, start + 15):
        raise ValueError(f"rank {rank} does not own source tensor {source_key!r}")
    return f"model.layers.{layer_index - start}.{match.group(2)}"


def stage_bytes(tensors: dict[str, dict[str, object]], keys: list[str]) -> int:
    return sum(int(tensors[key]["byteLength"]) for key in keys)
