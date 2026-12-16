"""Offline quality check of the research wire codec on production stage boundaries.

Compares against the committed greedy reference. Both stages run sequentially
in one process, with no socket, browser, prompt history or network access.
"""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import time
from uuid import uuid4

import mlx.core as mx
import numpy as np

from pipeline_stage import pack_activation, unpack_activation
from runner import BadRequest, Stage

REFERENCE = (Path(__file__).resolve().parents[2] / "docs/research/mesh-split-bench/pretrained"
             / "smollm2-135m-2rank-shard-only.jsonl")


def digest(ids):
    return hashlib.sha256(json.dumps(ids, separators=(",", ":")).encode()).hexdigest()


def check_closed(stage, request):
    job = request["jobId"]
    if not stage.job or stage.job["id"] != job or not stage.job["position"]:
        raise ValueError("Cancellation must exercise an active stage")
    sequence = stage.job["sequence"]
    if stage.close(job) != {"closed": True} or stage.job is not None:
        raise ValueError("Stage retained the cancelled job")
    try:
        stage.step(job, {"sequence": sequence})
    except BadRequest as error:
        if str(error) != "This job expired or was closed.":
            raise
    else:
        raise ValueError("Stage processed a late step")
    try:
        stage.start(request)
    except BadRequest:
        if time.time_ns() >= request["expiresAt"] * 1_000_000:
            raise ValueError("Lease expired before replay check") from None
    else:
        raise ValueError("Stage admitted a cancelled job again")


def run(front, back, ref, limit, mode, *, cancel_during=None):
    job = str(uuid4())
    request = dict(jobId=job, model=front.pin, maxOutputTokens=limit, maxPromptTokens=512,
                   expiresAt=int(time.time() * 1000) + 110_000)
    first = dict(request, role="rank0", prompt=ref["prompt"])
    second = dict(request, role="rank1")
    front.start(first)
    back.start(second)
    if digest(front.job["ids"]) != ref["promptTokenIdsSha256"]:
        raise ValueError("Tokenizer or template drift")
    wire_bytes = 0
    ids = []
    returned = {}
    for seq in range(64 + limit + 1):
        step = front.step(job, dict(sequence=seq, **returned))
        if step.get("done"):
            back.close(job)
            if cancel_during:
                raise ValueError(f"Job finished before the {cancel_during} cancellation check")
            if len(ids) != step["generatedTokens"]:
                raise ValueError("Inconsistent token count")
            return dict(tokens=len(ids), activation_bytes=wire_bytes, greedy_sha256=digest(ids),
                        matches_reference=digest(ids) == ref["greedyTokenIdsSha256"])
        frame = step["frame"]
        n = frame["positionCount"]
        raw = base64.b64decode(frame["bytes"], validate=True)
        hidden = mx.array(np.frombuffer(raw, dtype="<u2").reshape(1, n, 576)).view(mx.bfloat16)
        compress = mode == "int8" or (mode == "int8_prefill" and frame["phase"] == "prefill")
        payload = pack_activation(hidden, compress)
        wire_bytes += len(payload)
        restored = unpack_activation(payload, n, 576, compress)
        data = np.asarray(restored.view(mx.uint16), dtype="<u2").tobytes()
        if not compress and data != raw:
            raise ValueError("BF16 must be bit exact")
        token = back.step(job, dict(frame, bytes=base64.b64encode(data).decode("ascii")))
        if frame["phase"] == cancel_during and not frame["finalPrefill"]:
            check_closed(front, first)
            check_closed(back, second)
            return dict(sequence=seq, both_jobs_closed=True, late_steps_rejected=True, replay_rejected=True)
        returned = {}
        if frame["returnToken"]:
            token_id = token["tokenId"]
            returned = {"tokenId": token_id}
            if token_id not in front.tokenizer.eos_token_ids:
                ids.append(token_id)
    raise ValueError("Stage did not finish within budget")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", type=Path)
    parser.add_argument("--cpu", action="store_true")
    parser.add_argument("--check-cancellation", action="store_true",
                        help="Interrupt prefill and decode before replaying the reference prompts")
    args = parser.parse_args()
    if args.cpu:
        mx.set_default_device(mx.cpu)
    front, back = [Stage(args.model, rank) for rank in (0, 1)]
    archive = json.loads(REFERENCE.read_text().splitlines()[1])
    if archive["manifestSha256"] != front.pin["manifestSha256"]:
        raise ValueError("Reference model mismatch")
    measurements = archive["measurements"]
    checks = {}
    if args.check_cancellation:
        ref = next(iter(measurements["prompts"].values()))
        checks["cancellation"] = {phase: run(front, back, ref, measurements["maxNewTokens"],
                                             "bf16", cancel_during=phase)
                                  for phase in ("prefill", "decode")}
    results = {prompt: {mode: run(front, back, ref, measurements["maxNewTokens"], mode)
                        for mode in ("bf16", "int8_prefill", "int8")}
               for prompt, ref in measurements["prompts"].items()}
    print(json.dumps(dict(device=str(mx.default_device()), mlx=mx.__version__,
                          topology="two stages in one process, payload only", model=front.pin,
                          results=results, **checks), indent=2))
    return 0 if all(row["bf16"]["matches_reference"] for row in results.values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
