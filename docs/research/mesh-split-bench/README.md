# Local split-inference fixture

This is a bounded research fixture for proving that two separate MLX processes
execute different decoder layers and exchange activations. It is not a product
dispatcher, a general-purpose worker, or a multi-device performance result.

## Fixed entry point

On the configured Apple Silicon research Mac, run:

```sh
docs/research/mesh-split-bench/run_local_fixture.sh
```

The wrapper accepts no arguments and uses a fixed synthetic workload: two local
ring ranks, prompt length 8, 8 generated tokens, five measured repeats, and
batches 1 and 4. The Python module also bounds direct CLI use to prompt/decode
lengths 1–32, repeats 1–25, batches 1/2/4, and total context at most 64. It
does not accept a model path, prompt text, shell command, endpoint, or worker
plugin. The wrapper asks `mlx.launch --print-python` for its own interpreter,
so it does not pin a Homebrew Python path. The launcher binds the two ranks to
`127.0.0.1`; no listening service
is exposed on a LAN interface. The only model weights are generated locally
from fixed Python RNG seeds, and token inputs use a fixed synthetic pattern.

The workload has two causal decoder blocks. Rank 0 owns block 0 and the token
embedding; rank 1 owns block 1 and the final norm/logit projection. The receipt
compares three modes: `full_prefix_logits` (original baseline),
`stage_kv_logits` (layer-local KV cache, full logits returned), and
`stage_kv_token_ids` (same cache, rank 1 returns only greedy token IDs). It
also reports a single-rank cached serial reference beside the full-prefix serial
reference. A serial reference pass checks generated tokens for every sample;
logit-mode warmups check maximum absolute error no greater than `1e-5`.

Each split rank materializes only its own block during split measurements. The
rank-0 serial reference lazily loads rank 1's deterministic block afterward;
the receipt separates pre-reference split memory from post-reference memory.

The small smoke run normally takes seconds. Save its stdout as an evidence
receipt, for example:

```sh
docs/research/mesh-split-bench/run_local_fixture.sh \
  > docs/research/mesh-split-bench/evidence/local-fixture.jsonl
```

The receipt contains one `split_benchmark` JSON record on rank 0 and one
`worker_memory` JSON record on rank 1; the lines may arrive in either order.
Expected fields include:

- fixture and input class, loopback-only network scope, participating ranks;
- MLX version, backend, process count, declared topology, model shape and dtype,
  plus per-mode/per-batch output and parity;
- parity result, observed maximum logit error and tolerance;
- per-batch p50/p95 TTFT and inter-token latency, split and serial throughput,
  elapsed times, and activation/logit transfer bytes;
- process RSS and MLX active/peak memory for both ranks.

The [verified-group integration test](../../../ui/command-center/src/services/verifiedAgentGroup.fixture.integration.test.ts) authorizes the fixed `synthetic-split-transformer-v1` job before launching the ranks. It requires both owner-issued compute eligibility and a challenge-bound signature from each device holder opting into participation. It rechecks the lease when collecting their result. The combined receipt records the group epoch, bound room and session, synthetic peer IDs, signed participant opt-ins, and lease lifetime. The MLX child reports computation and transfer measurements. This test-only fixture does not exercise product dispatch or user-data sharing.

To repeat the authorized run from `ui/command-center`, use the command below. It regenerates the local benchmark receipt.

```sh
RUN_MLX_LOCAL_FIXTURE=1 ./node_modules/.bin/vitest run src/services/verifiedAgentGroup.fixture.integration.test.ts --maxWorkers=1 --minWorkers=1
```

Two local processes on one M4 exercise real rank partitioning and activation
transfer, but not device-to-device networking, independent resource ceilings,
or a multi-device speedup. Report it only as a local protocol/computation
fixture. Larger sweeps, model downloads, user prompts, open network interfaces,
and general command execution are outside this entry point.

## Current comparison

The verifier-gated local run is in
[`evidence/verified-group-local.json`](evidence/verified-group-local.json).
It contains one launcher invocation, one benchmark record and one rank-1
memory record. For batch 1, cached token-ID splitting transferred 3,872 bytes
per request and measured 1,127.667 tokens/s, while the same run's cached
single-rank serial reference measured 2,151.815 tokens/s. The split therefore
remains slower on this one M4. The full-prefix/logit mode transferred 25,600
bytes and measured 763.107 tokens/s. These tiny-model measurements validate
the cache/transport variants and their parity; they do not support a speedup
claim. The observed maximum logit error was `1.43e-6`, within `1e-5`.
