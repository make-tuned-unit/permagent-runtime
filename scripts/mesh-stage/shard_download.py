#!/usr/bin/env python3
"""Shard-only Hugging Face downloader for Permagent Mesh N-rank MLX stages.

Downloads only config/tokenizer/index metadata first (~100 KB), computes the
exact subset of `.safetensors` shards required for `[layer_start, layer_end)`,
and downloads only those shard files. This allows a 16 GiB Mac with ~10 GiB
free disk (e.g. M1 tail rank) to run a 27B 4-bit model (~15.6 GiB total) by
fetching only its ~6-7 GiB tail shards.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

from pipeline_stage import required_weight_keys


METADATA_FILES = (
    "config.json",
    "tokenizer.json",
    "tokenizer_config.json",
    "special_tokens_map.json",
    "generation_config.json",
)


def select_shards_for_slice(
    index_json: dict,
    config_json: dict,
    layer_start: int,
    layer_end: int,
    *,
    is_first: bool,
    is_last: bool,
) -> list[str]:
    """Return sorted unique safetensors shard filenames needed for this rank slice."""
    weight_map: dict[str, str] = index_json["weight_map"]
    tie_emb = bool(config_json.get("tie_word_embeddings", True))
    needed_keys = required_weight_keys(
        list(weight_map.keys()),
        layer_start,
        layer_end,
        is_first=is_first,
        is_last=is_last,
        tie_word_embeddings=tie_emb,
    )
    return sorted({weight_map[k] for k in needed_keys})


def download_stage_shards(
    repo_id: str,
    local_dir: Path,
    layer_start: int,
    layer_end: int,
    *,
    is_first: bool,
    is_last: bool,
    revision: str | None = None,
) -> dict:
    from huggingface_hub import hf_hub_download

    local_dir.mkdir(parents=True, exist_ok=True)
    downloaded_meta = []
    for fname in METADATA_FILES:
        try:
            hf_hub_download(
                repo_id=repo_id,
                filename=fname,
                revision=revision,
                local_dir=str(local_dir),
            )
            downloaded_meta.append(fname)
        except Exception:
            if fname == "config.json":
                raise

    config_json = json.loads((local_dir / "config.json").read_text())
    shards: list[str]
    try:
        hf_hub_download(
            repo_id=repo_id,
            filename="model.safetensors.index.json",
            revision=revision,
            local_dir=str(local_dir),
        )
        index_json = json.loads((local_dir / "model.safetensors.index.json").read_text())
        shards = select_shards_for_slice(
            index_json, config_json, layer_start, layer_end, is_first=is_first, is_last=is_last
        )
    except Exception:
        # Single-file checkpoint fallback
        shards = ["model.safetensors"]

    total_bytes = 0
    for shard in shards:
        path = Path(
            hf_hub_download(
                repo_id=repo_id,
                filename=shard,
                revision=revision,
                local_dir=str(local_dir),
            )
        )
        total_bytes += path.stat().st_size

    return {
        "repoId": repo_id,
        "revision": revision,
        "localDir": str(local_dir),
        "layerStart": layer_start,
        "layerEnd": layer_end,
        "isFirst": is_first,
        "isLast": is_last,
        "metadataFiles": downloaded_meta,
        "shardsDownloaded": shards,
        "totalShardBytes": total_bytes,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo", required=True, help="Hugging Face MLX repo ID (e.g. mlx-community/...)")
    ap.add_argument("--revision", default=None)
    ap.add_argument("--local-dir", type=Path, required=True)
    ap.add_argument("--layer-start", type=int, required=True)
    ap.add_argument("--layer-end", type=int, required=True)
    ap.add_argument("--first", action="store_true")
    ap.add_argument("--last", action="store_true")
    args = ap.parse_args()
    receipt = download_stage_shards(
        args.repo,
        args.local_dir,
        args.layer_start,
        args.layer_end,
        is_first=args.first,
        is_last=args.last,
        revision=args.revision,
    )
    print(json.dumps(receipt, indent=2), flush=True)


if __name__ == "__main__":
    main()
