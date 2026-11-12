#!/usr/bin/env python3
"""Fetch and verify the pinned Laya English checkpoint without loading it."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import sys
from typing import Any

ROOT = Path(os.environ.get("PERMAGENT_LAYA_HOME", "/Volumes/PermagentBuilds/permagent/local-models/laya"))
CHECKPOINT = ROOT / "checkpoints" / "english"
MANIFEST = ROOT / "manifest.json"
MODEL_REPO = "convaiinnovations/laya"
MODEL_REVISION = "55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851"
SOURCE_REPO = "https://github.com/NandhaKishorM/laya.git"
SOURCE_REVISION = "4ac226d5ee88ed6df8db288a05c766d7a34ee682"
RUNTIME_PATTERNS = ("rl_agent_config.json", "model.safetensors", "tokenizer/*", "encoder/*")


def runtime_files(root: Path) -> list[Path]:
    paths: list[Path] = []
    for pattern in RUNTIME_PATTERNS:
        if "*" not in pattern:
            candidate = root / pattern
            if candidate.is_file():
                paths.append(candidate)
        else:
            paths.extend(p for p in (root / pattern.split("/*", 1)[0]).rglob("*") if p.is_file())
    return sorted(set(paths))


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def build_manifest() -> dict[str, Any]:
    files = runtime_files(CHECKPOINT)
    required = {"rl_agent_config.json", "model.safetensors"}
    actual = {p.relative_to(CHECKPOINT).as_posix() for p in files}
    missing = sorted(required - actual)
    if missing or not any(name.startswith("tokenizer/") for name in actual) or not any(
        name.startswith("encoder/") for name in actual
    ):
        raise SystemExit(f"Checkpoint is incomplete (missing required files/directories): {missing}")
    return {
        "schema_version": 1,
        "provisioned_without_model_load": True,
        "source": {"repository": SOURCE_REPO, "revision": SOURCE_REVISION},
        "checkpoint": {"repository": MODEL_REPO, "revision": MODEL_REVISION, "alias": "english"},
        "python": {
            "executable": str(Path(sys.executable).resolve()),
            "version": platform.python_version(),
            "implementation": platform.python_implementation(),
        },
        "runtime_files": {
            p.relative_to(CHECKPOINT).as_posix(): {"sha256": sha256(p), "bytes": p.stat().st_size}
            for p in files
        },
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fetch", action="store_true", help="download the exact pinned Hub revision")
    parser.add_argument("--verify", action="store_true", help="compare files with the recorded manifest")
    args = parser.parse_args()
    if args.fetch:
        from huggingface_hub import HfApi, snapshot_download

        info = HfApi().model_info(MODEL_REPO, revision=MODEL_REVISION)
        if info.sha != MODEL_REVISION:
            raise SystemExit(f"Hub resolved unexpected checkpoint revision: {info.sha}")
        snapshot_download(
            MODEL_REPO,
            revision=MODEL_REVISION,
            local_dir=str(CHECKPOINT),
            allow_patterns=list(RUNTIME_PATTERNS),
            max_workers=1,
        )
        manifest = build_manifest()
        MANIFEST.parent.mkdir(parents=True, exist_ok=True)
        MANIFEST.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
        print(f"Fetched {MODEL_REPO}@{MODEL_REVISION}; manifest: {MANIFEST}")
    if args.verify:
        recorded = json.loads(MANIFEST.read_text())
        current = build_manifest()
        for key in ("source", "checkpoint", "runtime_files"):
            if recorded.get(key) != current.get(key):
                raise SystemExit(f"Manifest verification failed for {key}")
        print(f"Verified {len(current['runtime_files'])} checkpoint files against {MANIFEST}")
    if not args.fetch and not args.verify:
        parser.error("choose --fetch or --verify")


if __name__ == "__main__":
    main()
