#!/usr/bin/env python3
"""Research-only M4 <-> M1 split inference launcher for isolated test links.
Its raw TCP transport lacks the verified Agora room's protections. Use public
fixtures only. For offline Wi-Fi comparisons use office_plan.py.

Combines:
  - placement.py (capacity fit, BF16 by default)
  - shard_download.py (downloads ONLY each device's assigned safetensors shards)
  - pipeline_stage.py (persistent binary TCP with TCP_NODELAY, 1-shot prefill, compiled head)

Example (once Thunderbolt Bridge is set to 10.10.0.1 / 10.10.0.2):
  python3 scripts/mesh-stage/tb_launch.py \
    --repo mlx-community/Qwen2.5-27B-Instruct-4bit \
    --m1-host 10.10.0.2 --m1-ssh m1 \
    --prompt "Summarize the advantages of pipeline parallelism on Apple Silicon."
"""
from __future__ import annotations

import argparse
import json
import socket
import struct
import subprocess
import time
from pathlib import Path

from placement import DeviceProfile, ModelSpec, QWEN_27B_4BIT_SPEC, plan_group_placement
from pipeline_stage import (
    load_pipeline_stage,
    make_stage_cache,
    pack_activation,
    recv_exact,
    run_stage_layers,
)

GIB = 1024 ** 3


def probe_rtt_ms(host: str, fallback_ms: float = 15.0) -> float:
    try:
        out = subprocess.check_output(["ping", "-c", "3", "-W", "1000", host], text=True, stderr=subprocess.DEVNULL)
        for line in out.splitlines():
            if "round-trip" in line and "=" in line:
                # min/avg/max/stddev
                parts = line.split("=")[1].strip().split("/")
                return float(parts[1])
    except Exception:
        pass
    return fallback_ms


def build_two_mac_plan(
    spec: ModelSpec,
    rtt_ms: float,
    m4_usable_gb: float = 11.5,
    m1_usable_gb: float = 10.5,
    *, experimental_int8: bool = False,
):
    is_tb = rtt_ms < 2.0
    bw_mbps = 20000.0 if is_tb else 300.0
    m4 = DeviceProfile("m4", "Apple M4", int(m4_usable_gb * GIB), speed_score=1.75, rtt_ms=0.0, bandwidth_mbps=bw_mbps, is_initiator=True)
    m1 = DeviceProfile("m1", "Apple M1", int(m1_usable_gb * GIB), speed_score=1.0, rtt_ms=rtt_ms, bandwidth_mbps=bw_mbps)
    return plan_group_placement([m4, m1], spec, experimental_int8=experimental_int8)


def model_spec_from_local_config(model_dir: Path, repo_id: str, max_context: int = 8192) -> ModelSpec:
    cfg = json.loads((model_dir / "config.json").read_text())
    layers = int(cfg["num_hidden_layers"])
    hidden = int(cfg["hidden_size"])
    kv_heads = int(cfg.get("num_key_value_heads", cfg.get("num_attention_heads", 8)))
    head_dim = int(cfg.get("head_dim", hidden // int(cfg["num_attention_heads"])))
    kv_per_layer_tok = kv_heads * head_dim * 2 * 2  # K+V in fp16

    index_path = model_dir / "model.safetensors.index.json"
    if index_path.is_file():
        meta = json.loads(index_path.read_text()).get("metadata", {})
        total_bytes = int(meta.get("total_size", 0))
    else:
        total_bytes = 0
    if total_bytes <= 0:
        # Estimate from existing safetensors or fallback to 4-bit heuristic
        st_files = list(model_dir.glob("*.safetensors"))
        total_bytes = sum(f.stat().st_size for f in st_files) or QWEN_27B_4BIT_SPEC.total_weight_bytes

    emb_bytes = min(int(total_bytes * 0.06), int(1.0 * GIB))
    return ModelSpec(
        model_id=repo_id,
        total_layers=layers,
        hidden_size=hidden,
        total_weight_bytes=total_bytes,
        embedding_bytes=emb_bytes,
        kv_bytes_per_layer_per_token=kv_per_layer_tok,
        max_context_tokens=max_context,
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo", default=QWEN_27B_4BIT_SPEC.model_id, help="HF repo ID (or local model label)")
    ap.add_argument("--m4-model-dir", type=Path, default=None, help="Local model dir on M4")
    ap.add_argument("--m1-model-dir", default=None, help="Model dir path on M1")
    ap.add_argument("--m1-host", default="10.10.0.2", help="M1 IP (10.10.0.2 for Thunderbolt Bridge)")
    ap.add_argument("--m1-ssh", default="m1", help="SSH host alias for M1")
    ap.add_argument("--m1-python", default="/Users/jessesharratt/Library/Application Support/Permagent/MeshStage/managed/version-jrwms1le/venv/bin/python")
    ap.add_argument("--port", type=int, default=39950)
    ap.add_argument("--prompt", default="Explain in two sentences why Thunderbolt beats Wi-Fi for split LLM inference.")
    ap.add_argument("--max-tokens", type=int, default=64)
    ap.add_argument("--plan-only", action="store_true", help="Print the placement plan & shard commands without running")
    ap.add_argument("--rtt-ms", type=float, default=None, help="Override RTT probe (ms)")
    ap.add_argument("--experimental-int8", action="store_true",
                    help="Lossy activation transport for parity experiments. Can change the answer.")
    args = ap.parse_args()

    rtt_ms = args.rtt_ms if args.rtt_ms is not None else probe_rtt_ms(args.m1_host)
    if args.m4_model_dir and (args.m4_model_dir / "config.json").is_file():
        spec = model_spec_from_local_config(args.m4_model_dir, args.repo)
    else:
        spec = QWEN_27B_4BIT_SPEC

    plan = build_two_mac_plan(spec, rtt_ms, experimental_int8=args.experimental_int8)
    if args.plan_only or not plan.feasible:
        print(json.dumps({"rttMs": rtt_ms, "plan": plan.to_dict()}, indent=2), flush=True)
        return 0 if plan.feasible else 1

    if not args.m4_model_dir or not args.m1_model_dir:
        raise SystemExit("Pass --m4-model-dir and --m1-model-dir (or use --plan-only).")

    stages = plan.replicas[0].stages
    if len(stages) == 1:
        raise SystemExit("The model fits on the initiating Mac. Use local inference or --plan-only.")
    s0, s1 = stages[0], stages[1]
    use_int8 = plan.replicas[0].wire_policy.activation_dtype == "int8"
    flags = 2 if use_int8 else 0

    stage_py = Path(__file__).with_name("pipeline_stage.py")
    subprocess.run(["scp", "-q", str(stage_py), f"{args.m1_ssh}:/tmp/pipeline_stage.py"], check=True)
    r1 = subprocess.Popen(
        [
            "ssh", "-o", "BatchMode=yes", args.m1_ssh,
            f"'{args.m1_python}' -B /tmp/pipeline_stage.py --model-dir '{args.m1_model_dir}' "
            f"--layer-start {s1.layer_start} --layer-end {s1.layer_end} --last --port {args.port}",
        ],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    ready_line = r1.stdout.readline()
    if not ready_line:
        raise RuntimeError(f"M1 worker failed: {r1.stderr.read()}")
    ready_info = json.loads(ready_line)

    import mlx.core as mx
    from mlx_lm.utils import load_tokenizer

    tokenizer = load_tokenizer(args.m4_model_dir, {"local_files_only": True, "trust_remote_code": False})
    front, _, front_bytes = load_pipeline_stage(args.m4_model_dir, s0.layer_start, s0.layer_end, is_first=True, is_last=False)
    sock = socket.create_connection((args.m1_host, args.port), timeout=30)
    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    try:
        eos = set(tokenizer.eos_token_ids)
        rendered = tokenizer.apply_chat_template([{"role": "user", "content": args.prompt}], tokenize=False, add_generation_prompt=True)
        add_bos = tokenizer.bos_token is None or not rendered.startswith(tokenizer.bos_token)
        ids = tokenizer.encode(rendered, add_special_tokens=add_bos)
        cache = make_stage_cache(front)

        sock.sendall(struct.pack("!BBHII", 1, 0, 0, 0, 0))
        recv_exact(sock, 12)

        t0 = time.perf_counter()
        h = front.model.embed_tokens(mx.array([ids], dtype=mx.int32))
        h = run_stage_layers(front, h, cache)
        p = pack_activation(h, use_int8)
        sock.sendall(struct.pack("!BBHII", 2, flags, 0, len(ids), len(p)) + p)
        count, _, m1_ms = struct.unpack("!IIf", recv_exact(sock, 12))
        tok, = struct.unpack("!i", recv_exact(sock, 4 * count))
        t_first = time.perf_counter()

        out = []
        m1_total_ms = m1_ms
        while tok not in eos and len(out) < args.max_tokens:
            out.append(tok)
            if len(out) >= args.max_tokens:
                break
            h = front.model.embed_tokens(mx.array([[tok]], dtype=mx.int32))
            h = run_stage_layers(front, h, cache)
            p = pack_activation(h, use_int8)
            sock.sendall(struct.pack("!BBHII", 2, flags, 0, 1, len(p)) + p)
            count, _, c_ms = struct.unpack("!IIf", recv_exact(sock, 12))
            m1_total_ms += c_ms
            tok, = struct.unpack("!i", recv_exact(sock, 4 * count))
        t_end = time.perf_counter()
        decode_tps = (len(out) - 1) / (t_end - t_first) if len(out) > 1 and t_end > t_first else None
        print(json.dumps({
            "rttMs": rtt_ms,
            "wireDtype": "int8" if use_int8 else "bfloat16",
            "m4Layers": [s0.layer_start, s0.layer_end],
            "m1Layers": [s1.layer_start, s1.layer_end],
            "m4LoadedMB": round(front_bytes / 1e6, 1),
            "m1LoadedMB": round(ready_info["loadedBytes"] / 1e6, 1),
            "ttftMs": round((t_first - t0) * 1000, 1),
            "totalMs": round((t_end - t0) * 1000, 1),
            "m1ComputeMs": round(m1_total_ms, 1),
            "decodeTokPerSec": round(decode_tps, 1) if decode_tps is not None else None,
            "generatedTokens": len(out),
            "answer": tokenizer.decode(out, skip_special_tokens=True),
        }, indent=2), flush=True)
    finally:
        sock.sendall(struct.pack("!BBHII", 9, 0, 0, 0, 0))
        recv_exact(sock, 12)
        sock.close()
        r1.wait(timeout=5)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
