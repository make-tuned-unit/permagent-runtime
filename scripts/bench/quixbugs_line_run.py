#!/usr/bin/env python3
"""Capture a single local line suggestion for each pinned QuixBugs Python module."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import platform
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "terminal"))
import repair_line as line
if __package__:
    from . import quixbugs as study
else:
    import quixbugs as study

MODEL = "qwen2.5-coder:7b"
DIGEST = "dae161e27b0e90dd1856c8bb3209201fd6736d8eb66298e75ed87571486f4364"
BINARY = "ab381de86ea78d6e33817bd8e4e98fb8f8e56adafb5f7ddd7a352ea94f34d01c"
FIRST = "8e7d8ed6fc35aa1b2956829d9a894ac845a646390ac6a27771af7e48b9d2f877"


def file_sha(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for part in iter(lambda: f.read(1048576), b""):
            h.update(part)
    return h.hexdigest()


def scripts():
    return {p.name: file_sha(p) for p in map(Path, [
        __file__, line.__file__, line.client(MODEL).__file__, study.__file__,
        study.repair.__file__, study.repair.sandbox.__file__])}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--suite", required=True, type=Path)
    cli.add_argument("--out", required=True, type=Path)
    cli.add_argument("--binary", required=True, type=Path)
    args = cli.parse_args()
    binary = args.binary.resolve(strict=True)
    index, data = study.fixtures(args.suite)
    study.require(file_sha(binary) == BINARY and line.deployment(MODEL) == DIGEST, "Deployment changed")
    manifest = dict(model=MODEL, model_digest=DIGEST, binary_sha256=BINARY, revision=index["commit"],
                    baseline=FIRST, scripts=scripts(), order=list(data), platform=platform.platform(),
                    ollama=line.api("/api/version")["version"], python=platform.python_version())
    args.out.mkdir(parents=True, exist_ok=True)
    info = args.out / "manifest.json"
    if not info.exists():
        with info.open("x") as f:
            json.dump(manifest, f, indent=2)
    study.require(json.loads(info.read_bytes()) == manifest, "Run identity changed")
    stamp = binary.stat().st_mtime_ns
    for i, (name, (source, _, _)) in enumerate(data.items(), 1):
        path = args.out / f"{i:02}.json"
        if path.exists():
            continue
        study.require(binary.stat().st_mtime_ns == stamp, "Binary changed")
        claim = dict(task=name, started=datetime.now(timezone.utc).isoformat(),
                     prompt_sha256=study.digest(line.prompt(source).encode()))
        with path.open("x") as f:
            json.dump(dict(claim, error="interrupted"), f)
        row = line.generate(binary, MODEL, source, DIGEST)
        study.require(row["prompt_sha256"] == claim["prompt_sha256"], "Prompt changed")
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps(dict(row, **claim), sort_keys=True))
        tmp.replace(path)
        print(i, name, row.get("error", "ok"), row["seconds"], flush=True)
        if i == 1:
            study.require(row["verified"], "Check first receipt")
    study.require(file_sha(binary) == BINARY and scripts() == manifest["scripts"], "Run changed")


if __name__ == "__main__":
    main()
