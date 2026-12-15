#!/usr/bin/env python3
"""One full-context and one compact proposed edit per Aider Polyglot Python task."""
import argparse
import datetime as dt
import hashlib
import json
from pathlib import Path
import platform
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "terminal"))
import propose

FIXTURE = HERE / "fixtures/polyglot-python.json"
PIN = "89bff4ad91dfdd3ac0de3d4c2487f8df3fdf2fb84cb40f2e5470437b3cd4476a"
DOCS = ("introduction.md", "instructions.md", "instructions.append.md")
PROFILES = {"full": "d3e73bd2a8ea9deda51e306bbf914e2279257edc6d99e89fc04e5563efb04d20",
            "compact": "b3b8a5671f3851acbf28d3fd14f5277aa3da386db61fd19196a75c95122b5715"}


def tasks(root):
    data = FIXTURE.read_bytes()
    if propose.sha(data) != PIN:
        raise ValueError("Unexpected fixture index")
    files = json.loads(data)["files"]
    for rel, digest in files.items():
        path = root / rel
        if path.is_symlink() or not path.resolve().is_relative_to(root.resolve()):
            raise ValueError(f"Unsafe fixture {rel}")
        content = path.read_bytes()
        if hashlib.sha1(b"blob %d\0" % len(content) + content).hexdigest() != digest:
            raise ValueError(f"Changed fixture {rel}")
    inputs = {}
    for name in sorted({p.split("/")[0] for p in files}):
        folder = root / name
        cfg = json.loads((folder / ".meta/config.json").read_bytes())
        filename, = cfg["files"]["solution"]
        source = (folder / filename).read_text()
        docs = "\n\n".join((folder / ".docs" / d).read_text().strip()
                           for d in DOCS if f"{name}/.docs/{d}" in files)
        inputs[name] = propose.request(filename, source, docs)
    if len(inputs) != 34:
        raise ValueError("Expected all 34 Python exercises")
    return inputs


def order(names):
    # Counterbalance profile order. Group requests for the same prompt prefix.
    for profile, subset in (("full", names[::2]), ("compact", names[1::2]),
                            ("compact", names[::2]), ("full", names[1::2])):
        for name in subset:
            yield name, profile


def file_sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--practice", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=shutil.which("permagent"))
    args = parser.parse_args()
    prompts = tasks(args.practice)
    binary = Path(args.binary).resolve(strict=True)
    manifest = dict(index_sha256=PIN, model=propose.MODEL, model_digest=propose.model_digest(),
                    runner_sha256=file_sha(Path(__file__)), proposal_sha256=file_sha(Path(propose.__file__)),
                    ollama=propose.api("/api/version")["version"], platform=platform.platform(),
                    cli_version=subprocess.check_output([binary, "--version"], text=True).strip(),
                    cli_sha256=file_sha(binary), profiles=PROFILES, timeout=propose.TIMEOUT,
                    order=[list(x) for x in order(list(prompts))])
    args.out.mkdir(parents=True, exist_ok=True)
    info = args.out / "manifest.json"
    if info.exists():
        if json.loads(info.read_bytes()) != manifest:
            raise SystemExit("Identity mismatch. Start a separate run.")
    else:
        with info.open("x") as f:
            json.dump(manifest, f, indent=2)
    fingerprint = binary.stat()
    for i, (name, profile) in enumerate(manifest["order"], 1):
        path = args.out / f"{i:02}.json"
        if path.exists():
            continue
        if propose.model_digest() != manifest["model_digest"] or binary.stat().st_mtime_ns != fingerprint.st_mtime_ns:
            raise SystemExit("Deployment changed")
        claim = dict(task=name, profile=profile, started=dt.datetime.now(dt.timezone.utc).isoformat())
        with path.open("x") as f:
            json.dump(dict(claim, error="interrupted"), f)
        row = propose.generate(binary, prompts[name], profile == "compact")
        row.update(claim)
        temp = path.with_suffix(".tmp")
        temp.write_text(json.dumps(row, indent=2))
        temp.replace(path)
        print(i, profile, name, row.get("error", "ok"), row["seconds"], flush=True)
        if row.get("system_sha256", PROFILES[profile]) != PROFILES[profile]:
            raise SystemExit("Unexpected system prompt digest")
        if i == 1 and not row["verified"]:
            raise SystemExit("Check first request before continuing")
    if file_sha(binary) != manifest["cli_sha256"]:
        raise SystemExit("Executable changed")


if __name__ == "__main__":
    main()
