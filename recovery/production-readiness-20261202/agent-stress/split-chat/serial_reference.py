#!/usr/bin/env python3
"""Run the exact captured OpenAI messages through upstream serial MLX-LM."""

from __future__ import annotations

import hashlib
import json
import os
import sys
import time
from pathlib import Path

import mlx.core as mx
from mlx_lm import load
from mlx_lm.generate import generate_step

EXPECTED_MODEL_SHA256 = "989e3ef746b41999ca096055a60c87057b8e842824253391bc0d9ed8dfc6936e"


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit("usage: serial_reference.py <captured-request.json> <result.json>")
    if os.environ.get("HF_HUB_OFFLINE") != "1" or os.environ.get("TRANSFORMERS_OFFLINE") != "1":
        raise RuntimeError("serial reference must run offline")
    request_path, output_path = map(Path, sys.argv[1:])
    request = json.loads(request_path.read_text())
    model_dir = Path(os.environ["MESH_PRETRAINED_MODEL_DIR"]).resolve(strict=True)
    digest = hashlib.sha256()
    with (model_dir / "model.safetensors").open("rb") as handle:
        for chunk in iter(lambda: handle.read(4 * 1024 * 1024), b""):
            digest.update(chunk)
    if digest.hexdigest() != EXPECTED_MODEL_SHA256:
        raise RuntimeError("local serial-reference weight hash differs from the pinned model")
    model, tokenizer = load(str(model_dir))
    rendered = tokenizer.apply_chat_template(request["messages"], tokenize=False, add_generation_prompt=True)
    add_special_tokens = tokenizer.bos_token is None or not rendered.startswith(tokenizer.bos_token)
    prompt_ids = [int(value) for value in tokenizer.encode(rendered, add_special_tokens=add_special_tokens)]
    if not prompt_ids or len(prompt_ids) > 8128:
        raise RuntimeError(f"captured actual chat has {len(prompt_ids)} tokens; prompt limit is 8128 of 8192 positions")
    max_tokens = min(64, int(request["max_tokens"]))
    started = time.perf_counter()
    generated: list[int] = []
    stepper = generate_step(mx.array(prompt_ids, dtype=mx.int32), model,
                            prompt_cache=model.make_cache(), max_tokens=max_tokens)
    for _ in range(max_tokens):
        try:
            token, _logprobs = next(stepper)
        except StopIteration:
            break
        mx.eval(token)
        token_id = int(token.item()) if hasattr(token, "item") else int(token)
        if token_id in tokenizer.eos_token_ids:
            break
        generated.append(token_id)
    mx.synchronize()
    text = tokenizer.decode(generated, skip_special_tokens=True)
    result = {
        "kind": "serial_chat_reference",
        "model": "mlx-community/SmolLM2-135M-Instruct",
        "revision": "422de227b90002f443a21a58b1087f6ee7632731",
        "promptTokenCount": len(prompt_ids),
        "promptTokenIdsSha256": hashlib.sha256(json.dumps(prompt_ids, separators=(",", ":")).encode()).hexdigest(),
        "renderedPromptSha256": hashlib.sha256(rendered.encode("utf-8")).hexdigest(),
        "generatedTokenIds": generated,
        "generatedTokenIdsSha256": hashlib.sha256(json.dumps(generated, separators=(",", ":")).encode()).hexdigest(),
        "outputText": text,
        "maxTokens": max_tokens,
        "elapsedMs": round((time.perf_counter() - started) * 1000, 3),
        "upstreamPath": "mlx_lm.generate_step with model.make_cache; same captured messages as ordinary product request",
    }
    output_path.write_text(json.dumps(result, sort_keys=True, indent=2) + "\n")
    os.chmod(output_path, 0o600)
    print(json.dumps({"kind": result["kind"], "generatedTokenIdsSha256": result["generatedTokenIdsSha256"],
                      "promptTokenIdsSha256": result["promptTokenIdsSha256"], "elapsedMs": result["elapsedMs"]},
                     sort_keys=True))


if __name__ == "__main__":
    main()
