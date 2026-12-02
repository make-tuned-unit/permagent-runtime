# Cached SmolLM2 two-rank fixture

This local research fixture runs the pinned, already-cached
`mlx-community/SmolLM2-135M-Instruct` checkpoint (`422de227b90002f443a21a58b1087f6ee7632731`)
through two MLX ring ranks on one Apple Silicon Mac. It uses three fixed public
synthetic prompts and compares greedy token IDs/text with the upstream
`mlx_lm.generate_step` single-rank path. The split assigns layers 0–14 to rank
0 and layers 15–29 to rank 1. Both processes load the local checkpoint, then
drop the opposite stage and clear its cache before split evaluation. The
receipt reports per-rank layer indices, retained parameter bytes, RSS/MLX
memory, activation/token transfer bytes, and p50/p95 TTFT and inter-token
timing against the serial baseline.

Prepare an isolated directory on an Apple Silicon Mac with Python 3.12. The
following commands use the upstream model snapshot and MLX-LM version in the
receipt. The final command runs from the repository root.

```sh
export PERMAGENT_MLX_BENCH_DIR="$(mktemp -d)"
python3.12 -m venv "$PERMAGENT_MLX_BENCH_DIR/venv"
"$PERMAGENT_MLX_BENCH_DIR/venv/bin/pip" install mlx==0.32.5 mlx-lm==0.32.2
"$PERMAGENT_MLX_BENCH_DIR/venv/bin/hf" download mlx-community/SmolLM2-135M-Instruct \
  --revision 422de227b90002f443a21a58b1087f6ee7632731 \
  --local-dir "$PERMAGENT_MLX_BENCH_DIR/model"
python3 docs/research/mesh-split-bench/pretrained/run_local_fixture.py
```

The launcher checks the local model hashes, sets Hugging Face and Transformers
to offline mode, binds two MLX ranks to loopback and enforces a 120-second
timeout. A successful run refreshes the JSONL receipt in this directory. The
initial local model load transiently materializes all 30 layers in each
process before the opposite 15 layers are released; recorded split-memory
measurements are taken only after that release. Rank 0 runs the upstream
single-rank reference before pruning, then benchmarks the split. The machine
has one shared GPU, so this is not a multi-device or speedup claim.

Run from the repository root:

```sh
python3 docs/research/mesh-split-bench/pretrained/run_local_fixture.py
```

The generated receipt is
[`smollm2-135m-2rank.jsonl`](smollm2-135m-2rank.jsonl).
The provisioned 269 MB weights and isolated venv are removed after the verified
run to release disk. The setup above restores the pinned files and runtime.
Outputs are short and may be odd because this is a 135M model; exact token
parity establishes stage correctness, not answer quality. There are no
private prompts or production model claims.

## Recorded local run

The pinned weight file is 269,060,381 bytes (`989e3ef746b41999ca096055a60c87057b8e842824253391bc0d9ed8dfc6936e`); config and
tokenizer hashes are also checked before loading. MLX 0.32.5, MLX-LM 0.32.2,
and Python 3.12.14 were used. All three prompts matched upstream greedy token
IDs exactly. Each mode had one warm-up and two timed runs. The fixture uses
nearest-rank percentiles. With two observations, request p50 is the shorter
observed time and p95 is the longer one.

| Prompt | Serial elapsed p50 | Split elapsed p50 | Serial ITL p50 | Split ITL p50 |
| --- | ---: | ---: | ---: | ---: |
| `2 + 2` | 60.8 ms | 63.3 ms | 5.0 ms | 6.5 ms |
| Rainbow completion | 92.3 ms | 115.4 ms | 4.2 ms | 6.9 ms |
| Telescope explanation | 92.8 ms | 118.6 ms | 4.8 ms | 7.4 ms |

For these short prompts, split TTFT p50 was lower (10.1–13.1 ms versus
19.3–21.0 ms), while split inter-token latency was higher and two of three
total request times were about 25–28% slower. The tiny two-sample timing set
does not establish a performance advantage. Each rank retained 15 layers
(106,202,880 parameter bytes); post-prune MLX active memory was 155.75 MiB and
process peak RSS was 465.06 MiB on rank zero / 455.34 MiB on rank one. MLX's
post-reset peak metric reported zero despite nonzero active memory, so the
receipt marks that peak metric invalid instead of using it as a memory claim.
