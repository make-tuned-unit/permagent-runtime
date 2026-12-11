# Local split-inference fixture

This is a bounded research fixture for proving that two separate MLX processes
execute different decoder layers and exchange activations. It is not a product
dispatcher, a general-purpose worker, or a multi-device performance result.

See the separate [pinned SmolLM2 pipeline proof](pretrained/README.md) for a cached local production-model layer-split comparison against upstream MLX-LM.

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
compares full-prefix logits, stage-local KV caching with returned logits,
cached greedy token IDs, and cached token IDs with FP16 activation transport.
The fourth mode restores FP32 before stage two. Each warm-up saves the split
logits in host memory. After measuring split memory, rank 0 loads the serial
reference and checks warm-up logits along each generated sequence. Maximum
absolute error is limited to `1e-5` for FP32 and `1e-2` for the FP16 wire
experiment. Every warm-up and measured sequence must also match both serial
implementations token for token. Either failure aborts the launcher.

Both ranks check their allocated block IDs before the serial phase. Earlier
warm-ups loaded the reference layer on rank 0 and overstated the isolation of
its memory measurement. The current receipt takes the snapshot before the
first reference forward pass.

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
The receipt contains one authorized launch, a benchmark and the second rank's
memory record. Three independent launches on this M4 returned the same greedy
tokens and payload sizes. Batch-one transport used 25,600 bytes for the
full-prefix baseline, 5,888 for cached logits, 3,872 for cached token IDs and
1,952 for cached token IDs with FP16 activations. The latter saved 49.6% over
the cached FP32 transport. Maximum absolute logit error rose from
`1.43e-6` to `7.14e-4` on the fixed input.

In all three launches, cached serial decoding was faster than either split
token-ID mode. Narrowing the wire also slowed the loopback split in all three.
Other release checks shared the host. Use the raw timing distributions in the
receipt for this run. Physical-device RTT, link throughput, a production model
and representative prompts are still required to make a placement decision.
