#!/usr/bin/env python3
"""Stdlib regression tests for the shard manifest and rank key boundary."""

from __future__ import annotations

import hashlib
import json
import tempfile
import unittest
from pathlib import Path

import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "scripts" / "mesh-stage"))

from shard_manifest import (
    build_manifest,
    canonical_json,
    manifest_sha256,
    stage_bytes,
    stage_source_keys,
    stage_target_key,
    verify_manifest,
    verify_safetensors_header,
)


def write_fixture(path: Path) -> bytes:
    tensor_data = {"model.embed_tokens.weight": b"abcdefgh"}
    for index in range(30):
        tensor_data[f"model.layers.{index}.input_layernorm.weight"] = b"wxyz"
    tensor_data["model.norm.weight"] = b"norm"
    header = {}
    offset = 0
    for name, data in tensor_data.items():
        header[name] = {"dtype": "F16", "shape": [len(data) // 2], "data_offsets": [offset, offset + len(data)]}
        offset += len(data)
    raw_header = json.dumps(header, separators=(",", ":")).encode()
    raw_header += b" " * ((8 - len(raw_header) % 8) % 8)
    payload = len(raw_header).to_bytes(8, "little") + raw_header + b"".join(tensor_data.values())
    path.write_bytes(payload)
    return payload


class ShardManifestTests(unittest.TestCase):
    def test_rank_keys_partition_all_layers_and_include_shared_tied_weights(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "model.safetensors"
            source = write_fixture(path)
            manifest = build_manifest(path, "fixture/model", "fixture-revision", hashlib.sha256(source).hexdigest())
            tensors = manifest["tensors"]
            rank0 = stage_source_keys(tensors, 0)
            rank1 = stage_source_keys(tensors, 1)
            self.assertEqual(len(rank0), 16)
            self.assertEqual(len(rank1), 17)
            self.assertIn("model.embed_tokens.weight", rank0)
            self.assertIn("model.embed_tokens.weight", rank1)
            self.assertNotIn("model.norm.weight", rank0)
            self.assertIn("model.norm.weight", rank1)
            self.assertEqual(sum(key.startswith("model.layers.15.") for key in rank0), 0)
            self.assertEqual(sum(key.startswith("model.layers.15.") for key in rank1), 1)
            self.assertEqual(stage_bytes(tensors, rank0), 8 + 15 * 4)
            self.assertEqual(stage_bytes(tensors, rank1), 8 + 15 * 4 + 4)

    def test_rank_one_layer_weights_remap_to_local_stage_indices(self):
        self.assertEqual(
            stage_target_key("model.layers.15.input_layernorm.weight", 1),
            "model.layers.0.input_layernorm.weight",
        )
        self.assertEqual(
            stage_target_key("model.layers.29.mlp.up_proj.weight", 1),
            "model.layers.14.mlp.up_proj.weight",
        )
        with self.assertRaises(ValueError):
            stage_target_key("model.layers.14.input_layernorm.weight", 1)

    def test_manifest_binds_file_hash_and_every_tensor_payload(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "model.safetensors"
            source = write_fixture(path)
            manifest = build_manifest(path, "fixture/model", "fixture-revision", hashlib.sha256(source).hexdigest())
            manifest_path = Path(directory) / "manifest.json"
            manifest_path.write_bytes(canonical_json(manifest))
            verified = verify_manifest(
                manifest_path, manifest_sha256(manifest), "fixture/model", "fixture-revision",
                len(source), hashlib.sha256(source).hexdigest(),
            )
            self.assertEqual(verified, manifest)
            self.assertEqual(
                manifest["tensors"]["model.layers.0.input_layernorm.weight"]["sha256"],
                hashlib.sha256(b"wxyz").hexdigest(),
            )
            verify_safetensors_header(path, manifest)
            with self.assertRaisesRegex(ValueError, "digest"):
                verify_manifest(manifest_path, "0" * 64, "fixture/model", "fixture-revision", len(source), hashlib.sha256(source).hexdigest())
            with self.assertRaisesRegex(ValueError, "pinned local model"):
                verify_manifest(manifest_path, manifest_sha256(manifest), "wrong/model", "fixture-revision", len(source), hashlib.sha256(source).hexdigest())

            # Preserve tensor data and byte lengths while changing a header
            # shape, proving the stage checks the trusted metadata too.
            raw = path.read_bytes()
            old_header_len = int.from_bytes(raw[:8], "little")
            header = json.loads(raw[8:8 + old_header_len])
            header["model.norm.weight"]["shape"] = [1, 2]
            new_header = json.dumps(header, separators=(",", ":")).encode()
            new_header += b" " * ((8 - len(new_header) % 8) % 8)
            path.write_bytes(len(new_header).to_bytes(8, "little") + new_header + raw[8 + old_header_len:])
            with self.assertRaisesRegex(ValueError, "header no longer matches"):
                verify_safetensors_header(path, manifest)

    def test_rejects_unpinned_or_incomplete_checkpoint(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "model.safetensors"
            source = write_fixture(path)
            with self.assertRaisesRegex(ValueError, "hash mismatch"):
                build_manifest(path, "fixture/model", "fixture-revision", "0" * 64)
            manifest = build_manifest(path, "fixture/model", "fixture-revision", hashlib.sha256(source).hexdigest())
            manifest["tensors"].pop("model.layers.15.input_layernorm.weight")
            with self.assertRaisesRegex(ValueError, "all 30"):
                stage_source_keys(manifest["tensors"], 1)


if __name__ == "__main__":
    unittest.main()
