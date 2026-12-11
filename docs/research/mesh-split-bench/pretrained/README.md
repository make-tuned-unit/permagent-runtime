# Cached SmolLM2 two-rank fixture

This local research fixture runs the pinned, already-cached
`mlx-community/SmolLM2-135M-Instruct` checkpoint (`422de227b90002f443a21a58b1087f6ee7632731`)
through two MLX ring ranks on one Apple Silicon Mac. It uses three fixed public
synthetic prompts and compares greedy token IDs/text with an upstream
`mlx_lm.generate_step` single-rank reference process. The split assigns layers
0–14 to rank 0 and layers 15–29 to rank 1. Each split process constructs only
its 15 local blocks and reads only those block tensors plus the tied embedding;
rank 1 also reads the final norm used for logits. The upstream reference runs
separately and exits before the two split ranks start.

Prepare an isolated directory on an Apple Silicon Mac with Python 3.12. The
following commands use the upstream model snapshot and MLX-LM version in the
receipt. The final command runs from the repository root.

```sh
export PERMAGENT_MLX_BENCH_DIR="$(mktemp -d)"
python3.12 -m venv "$PERMAGENT_MLX_BENCH_DIR/venv"
"$PERMAGENT_MLX_BENCH_DIR/venv/bin/pip" install mlx==0.32.5 mlx-lm==0.32.2 safetensors==0.8.0 ml-dtypes==0.5.4
"$PERMAGENT_MLX_BENCH_DIR/venv/bin/hf" download mlx-community/SmolLM2-135M-Instruct \
  --revision 422de227b90002f443a21a58b1087f6ee7632731 \
  --local-dir "$PERMAGENT_MLX_BENCH_DIR/model"
python3 docs/research/mesh-split-bench/pretrained/run_local_fixture.py
```

The driver starts a separate offline reference process. That process checks the
pinned model files, streams the full safetensors file once to build and hash a
trusted tensor manifest, then runs upstream serial generation. It exits before
the launcher starts the two split ranks. Each rank validates the manifest
digest, re-reads the on-disk Safetensors header and checks its keys, dtypes,
shapes, and offsets against the trusted manifest before checking its selected
tensor hashes and requesting only its own MLX tensors. The driver binds the
ranks to loopback and enforces separate
120-second timeouts. The inference run is offline; no provider or external job
is involved.

Run from the repository root:

```sh
python3 docs/research/mesh-split-bench/pretrained/run_local_fixture.py
```

The original materialize-then-prune measurement remains in
[`smollm2-135m-2rank.jsonl`](smollm2-135m-2rank.jsonl). The shard-only run
writes a separate receipt,
[`smollm2-135m-2rank-shard-only.jsonl`](smollm2-135m-2rank-shard-only.jsonl),
so the earlier baseline is preserved. Its first record reports the full-model
hash pass from the reference process; the rank records list exactly which
tensor names and bytes each shard materialized, plus first-load RSS and cold
load duration.
The isolated 269 MB weights and venv used for this acceptance remain available
for the separate chat fixture, then are removed to release disk. The setup above
restores the pinned files and runtime.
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

## Shard-only cold-load run

The follow-up run uses the same pinned weights with MLX 0.32.5, MLX-LM 0.32.2,
Safetensors 0.8.0, `ml-dtypes` 0.5.4, and Python 3.12.14. The prior
materialize-then-prune receipt above is unchanged. The separate shard-only
receipt is [`smollm2-135m-2rank-shard-only.jsonl`](smollm2-135m-2rank-shard-only.jsonl).
All three prompts matched upstream greedy token IDs exactly.

The reference process streamed the 269,060,381-byte weight file once to
authenticate its distribution and build the per-tensor manifest. Each split
rank instantiated 15 layers, not 30. Rank 0 requested 136 tensors totalling
162,825,984 bytes (its 15 layers and tied embedding); rank 1 requested 137
tensors totalling 162,827,136 bytes (its 15 layers, tied output embedding,
and final norm). Each rank also hashed its selected byte ranges, the same
162,825,984 / 162,827,136 bytes, before Safetensors materialized the arrays.
These are separate logical reads: physical storage I/O was not measured, and
the hash pass can warm the OS page cache. The full 269 MB file is mapped
virtually, but only manifest-selected tensors are authenticated and requested
as MLX arrays by each stage.

In the final run with the on-disk header guard, process peak RSS was 491.05 MiB
for rank 0 and 491.11 MiB for rank 1, increasing 373.02 MiB / 372.17 MiB from
each worker's pre-load peak. Post-load MLX active memory was 155.75 MiB per
rank. The earlier materialize-then-prune run measured 465.06 / 455.34 MiB, so
this result establishes selective materialization, not lower process RSS.
Measured cold stage loads were 0.252 seconds for rank 0 and 0.245 seconds for
rank 1, excluding distributed initialization (0.0081 / 0.0073 seconds).

The two measured request-time ranges were:

| Prompt | Upstream serial range | Two-rank range |
| --- | ---: | ---: |
| `2 + 2` | 72.799–74.366 ms | 162.296–233.317 ms |
| Rainbow completion | 116.699–130.542 ms | 214.140–241.445 ms |
| Telescope explanation | 116.219–117.850 ms | 239.939–245.594 ms |

This is one run with two measured requests per prompt; the wide range on the
arithmetic prompt and one shared GPU make these samples unsuitable for a speed
claim. This shows selective tensor materialization, not a memory or latency
improvement. The follow-on Permagent chat fixture is separate; retain the
provisioned scratch until all acceptance runs are complete, then remove that
scratch directory.
