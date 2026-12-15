#!/usr/bin/env python3
"""One alternate local deployment on each frozen compact repair request."""
import argparse
import datetime as dt
import importlib.util
import json
from pathlib import Path
import shlex
import shutil
import tempfile

if __package__:
    from . import polyglot_repair as repair
else:
    import polyglot_repair as repair

score = repair.score
require = score.require
SAME = "049bdb1de0fbaaa176711d3c53503cabe2baf118f1ae23f61704d0dcb82b977b"
MODEL = "gemma4:e4b-it-qat"
DIGEST = "ee665637121887cf3befff38abbb1be4ee117c7db867d97a67e29049ecd7e15f"
SYSTEM = "113c8140a20f8e11dc8ef3a20c8a529fc83a03c36e93366259b945252bb93aaa"


def local_helper():
    # Separate module instance so the frozen comparator keeps its original model.
    spec = importlib.util.spec_from_file_location("alternate_proposal", repair.propose.__file__)
    helper = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper)
    helper.MODEL = MODEL
    return helper


def requests(first, practice):
    prompts, manifest, originals = repair.originals(first, practice)
    folder = first / "repair"
    data = (folder / "summary.json").read_bytes()
    require(score.sha(data) == SAME, "Changed comparator")
    for name, expected in json.loads(data)["files"].items():
        require(score.sha((folder / name).read_bytes()) == expected, "Comparator digest mismatch")
    rows = list(map(json.loads, (folder / "answers.jsonl").read_bytes().splitlines()))
    require(len(rows) == len(prompts) == 34, "Need every original request")
    for name, row in zip(prompts, rows):
        source = repair.propose.replacement(originals[name]["answer"])
        require(row["first_source_sha256"] == score.sha(source.encode()), "Changed first proposal")
        prompts[name] = repair.repair_prompt(prompts[name], source, row["feedback"])
        score.validate(row, name, "compact", prompts[name])
    return prompts, manifest


def identity(prompts, manifest):
    return dict(tasks=list(prompts), first_sha256=repair.BASE, same_sha256=SAME, model=MODEL,
                model_digest=DIGEST, system_sha256=SYSTEM, cli_sha256=manifest["cli_sha256"],
                ollama=manifest["ollama"], reasoning_effort="none", timeout=repair.propose.TIMEOUT,
                runner=score.sha(Path(__file__).read_bytes()),
                repair=score.sha(Path(repair.__file__).read_bytes()))


def validate(row, task, prompt):
    require(row["task"] == task and row["profile"] == "alternate"
            and row["prompt_sha256"] == score.sha(prompt.encode()), "Wrong alternate request")
    if row.get("error"):
        return
    require(row["compact"] is True and row["verified"] is True and row["exit_code"] == 0
            and row["requests"] == len(row["calls"]) == 1 and row["system_sha256"] == SYSTEM
            and 0 <= row["seconds"] < 10000 and isinstance(row["answer"], str)
            and 0 < len(row["answer"]) < 100000, "Malformed request receipt")
    call, = row["calls"]
    require(call["model"] == MODEL and call["provider"] == "ollama" and call["cost_tier"] == "local_free"
            and call["cost_usd"] == 0 and call["tool_call_count"] == 0
            and all(type(call[k]) is int and call[k] > 0 for k in ("input_tokens", "output_tokens")),
            "Invalid alternate deployment or usage")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--practice", type=Path, required=True)
    p.add_argument("--first", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=shutil.which("permagent"))
    args = p.parse_args()
    prompts, manifest = requests(args.first, args.practice)
    helper = local_helper()
    binary = Path(args.binary).resolve(strict=True)
    meta = identity(prompts, manifest)
    require(score.pair.file_sha(binary) == meta["cli_sha256"], "CLI changed")
    require(helper.api("/api/version")["version"] == meta["ollama"], "Ollama changed")
    args.out.mkdir(exist_ok=True, parents=True)
    path = args.out / "run.json"
    if path.exists():
        require(json.loads(path.read_bytes()) == meta, "Settings changed")
    else:
        with path.open("x") as f:
            json.dump(meta, f)
    with tempfile.TemporaryDirectory(prefix="perm-switch-") as tmp:
        # propose.generate constructs a clean environment. Set only this model's
        # reasoning option inside that sandbox, then replace the shell with the CLI.
        launcher = Path(tmp).resolve() / "launch"
        launcher.write_text("#!/bin/sh\nexport PERMAGENT_REASONING_EFFORT=none\nexec "
                            + shlex.quote(str(binary)) + ' "$@"\n')
        launcher.chmod(0o700)
        for i, (task, prompt) in enumerate(prompts.items(), 1):
            slot = args.out / f"{i:02}.json"
            if slot.exists():
                validate(json.loads(slot.read_bytes()), task, prompt)
                continue
            require(helper.model_digest() == DIGEST, "Local deployment changed")
            claim = dict(task=task, profile="alternate", started=dt.datetime.now(dt.timezone.utc).isoformat(),
                         prompt_sha256=score.sha(prompt.encode()))
            with slot.open("x") as f:
                json.dump(dict(claim, error="interrupted"), f)
            row = dict(claim)
            row.update(helper.generate(launcher, prompt, True))
            temp = slot.with_suffix(".tmp")
            temp.write_bytes(score.encode(row))
            temp.replace(slot)
            print(i, task, row.get("error", "ok"), row["seconds"], flush=True)
            validate(row, task, prompt)
    require(score.pair.file_sha(binary) == meta["cli_sha256"], "CLI changed during run")


if __name__ == "__main__":
    main()
