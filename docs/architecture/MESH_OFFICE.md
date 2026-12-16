# MESH · One model across an office

Engineering decision and experiment log, 15 December 2026

**Recommendation.** Build a private, opt-in pool on the office network. Keep one warm model on the fastest eligible host when that wins. When the model needs more memory, split it into contiguous groups of layers on the best connected machines. Use spare machines for other conversations. Keep verification and revocation in Permagent. Skip a new blockchain.

A laptop can participate over Wi-Fi. The access point has to allow device-to-device traffic, and both owners have to consent. A guest network with client isolation can block a direct path. Adding every machine to a single request can make it much slower. The owner should see why each machine was included, the estimated wait and what each participant can learn before approving a job.

## What works in this checkout

| Path | What it does | Boundary |
|---|---|---|
| [Verified room](../../ui/command-center/src/components/world/forum/meshRoom.ts) and [managed runner](../../scripts/mesh-stage/README.md) | Two enrolled devices, one accepted prompt, two pinned 15-layer stages of SmolLM2-135M-Instruct. The first stage tokenizes. The second sees hidden states, computes the final distribution and returns token IDs. | Apple Silicon, 512 templated input tokens, 64 output tokens, one job, up to two minutes or remaining consent lifetime. Direct WebRTC or explicitly configured relay. No automatic routing of ordinary Chat. |
| [Pool](../../crates/goose/src/mesh/pool.rs) | Routes a complete request to a peer. | That host must be allowed to read the prompt. A pool of endpoints does not combine their memory. |
| [Capacity planner](../../scripts/mesh-stage/placement.py) | Picks a feasible minimum-stage primary, with a fixed initiator, then greedily packs disjoint replicas. Accounts for endpoint weights, runtime reserve and context. | Approximate per-layer sizes. Only requester-relative link samples. Replica placement is a proposal for separate jobs with their own authorized first rank. |
| [Office comparison](../../scripts/mesh-stage/office_plan.py) | Evaluates complete directed paths, the return channel, stage assignment, per-device memory and local execution on up to ten devices. | Offline estimates for one warm request. No peer discovery, downloads, remote command or compute grant. |
| [Research pipeline](../../scripts/mesh-stage/pipeline_stage.py) | Experiments with stage-local caches, contiguous slices, binary frames and quantized transfers. | Raw test transport. Never expose its listener to an office network. It lacks the room's authenticated job and consent controls. The two-Mac launcher does not implement a speculative draft client. |

**Try the existing pair.** Open Quick actions with ⌘⇧K or Ctrl+Shift+K and search for “share a model”. At the Mesh Agora gate enter intentionally. Follow [device enrollment](PERMAGENT_ID.md) and the [runner instructions](../../scripts/mesh-stage/README.md) on two approved Macs. Use rank 0 on the requesting Mac and rank 1 on the second. Do not open the loopback runner ports to the LAN. In a fresh verified session, inspect the connection, try a public prompt and have the second holder approve the job. Open Run details on the requester. Withdrawing compute should stop further work. The pair is a research feature. No four-device 70B deployment is implied.

## Three separate performance goals

| Goal | First candidate | Deciding metric |
|---|---|---|
| One interactive answer | A warm local model or the fastest trusted whole host. Also compare small stage groups if profiles suggest a gain. | p95 time to first token and gaps between visible tokens, at equivalent quality |
| Fit a larger model | Few contiguous stages, resident in memory, with KV cache on the stage that owns the layers | Largest useful context without swap, pressure on the desktop, or failed generations |
| Serve an office | Disjoint copies or pipelines, affinity to cached conversations, short bounded queues | Completed requests/s, aggregate output tokens/s and per-user tail wait at concurrency 1, 4 and 8 |

For one stream, token two depends on token one. It pays the sum of the stages and transfers. For independent streams, successive requests can occupy different stages at the same time. In that case balance bottleneck stage times, cap queueing and amount of in-flight KV, then measure the shared radio under load. Two replicas on one congested access point can compete. Twice the replicas does not guarantee twice the throughput.

[PRIMA.CPP](https://arxiv.org/abs/2504.08791) reports 674 ms per generated token for a 70B run across four consumer devices, about 1.48 tokens/s. That is a useful reality check for capacity versus speed. Its separate 32B speculative result cannot be extrapolated to 70B. [Petals](https://arxiv.org/abs/2312.08361) provides precedents for uneven devices, disconnects and routing across the Internet. Neither result establishes a Permagent throughput figure.

## Sizing a real wireless cluster

Consider the [MLX Community 4-bit Llama 3.1 70B files](https://huggingface.co/mlx-community/Meta-Llama-3.1-70B-4bit/tree/main) and [configuration](https://huggingface.co/mlx-community/Meta-Llama-3.1-70B-4bit/blob/main/config.json). The listing at revision 97913cb is about 39.7 decimal GB, or 37.0 GiB. This is a sizing example, not a model recommendation or a supported Agora pin.

* 80 layers, 8 KV heads, 128 values per head, two bytes per cached value. Per token, keys and values consume 2 × 80 × 8 × 128 × 2 = 327,680 bytes across the model. One 8,192-position slot reserves **2.5 GiB**. Four slots reserve **10 GiB**. A 131,072-position slot alone would be 40 GiB with this dense cache.
* At 8,192 positions the one-slot floor is roughly 39.5 GiB across devices before work buffers and endpoint imbalance. Four computers each offering 11 GiB leave about 4.5 GiB collectively. That is a candidate to profile, not a fit guarantee. Four such slots already exceed the aggregate budget. Three 16 GiB laptops with 10 GiB truly free each also fall short.
* Count each device's available memory **after** the operating system, other applications and a safety reserve. Never add unified RAM and its GPU view together. Use exact tensor sizes by layer, quantization metadata, embedding and output matrices, peak scratch, prompt chunk and KV allocation at admission. Decline if any individual rank would exceed its cap. Recheck pressure while running. The [earlier 30B trial](../research/MESH_M0_RESULTS.md) hit a busy machine's memory limit.

### Where the time goes

A BF16 activation for the 8,192-wide example weighs 16 KiB per position **at each split**. A 2,048-position prompt moves 32 MiB per boundary. The next generated token needs only 16 KiB plus a small return if sampled at the last stage. These are payload calculations for a binary transport.

| Assumed direct link | Prompt serialization, one boundary | One later token, one boundary and return |
|---|---:|---:|
| 50 Mbps, 15 ms RTT | 5.37 s | 17.62 ms |
| 250 Mbps, 6 ms RTT | 1.07 s | 6.52 ms |
| 600 Mbps, 3 ms RTT | 0.45 s | 3.22 ms |

These are scenarios, excluding compute, contention, packet headers and retransmission. Goodput is measured application payload per second, never the Wi-Fi badge speed. A four-stage chain carries three copies of each activation on its forward path. Do not assume every boundary is a full RTT. Cost each directed link and the small return to rank zero. Chunked prefill can overlap compute and transmission. Single-stream decode typically pays for each dependency in sequence.

The current room uses a different shape. One SmolLM2 position is 576 × 2 = 1,152 bytes. Base64 expands that to 1,536 bytes. For P prompt and G positive output tokens without early stop, there are ceil(P / 8) prompt packets, G − 1 later activations and G returns. The UI now separates prompt and decode estimates and uses the actual limits. [Browser bitrate](https://developer.mozilla.org/en-US/docs/Web/API/RTCIceCandidatePairStats/availableOutgoingBitrate) is a hint, not a measured data-channel transfer rate. Run details records actual sent activation message bytes and local elapsed times. It excludes peer approval time and never stores prompt text or token IDs in timing data.

## Run a placement comparison

From the repository root, the planner needs only Python 3.10+ and the standard library.

```sh
python3 -B scripts/mesh-stage/office_plan.py scripts/mesh-stage/office_example.json
python3 -B -m unittest discover -s scripts/mesh-stage
```

The [synthetic example](../../scripts/mesh-stage/office_example.json) has a 64-layer, 5,120-wide model, four devices and uneven links. **Desk → Studio** wins with 27 and 37 layers. The initiator alone cannot fit the model. A nearer laptop offers only 45 Mbps. The strongest signal by latency alone has just 0.5 GiB available. The two-stage prediction is 5.13 s to the first token and 67.63 ms for each subsequent token, including 677 ms and 6.33 ms of network time respectively. The best three-stage option is slower at 6.69 s and 72.42 ms. These are simulated costs, not hardware measurements.

To substitute a team's measurements, copy the example outside the repository. Use pseudonymous device IDs, one common model manifest and per-device memory ceilings in bytes. Profile each stage after warmup at the **same** prompt, context, batch size, power and load. Supply the time for a layer to process the whole prompt, the time per layer for one more token and the final head time. For each permitted direction supply loaded small-message RTT and sustained payload Mbps. Omit blocked or unknown directions. Reserve KV slots for simultaneous contexts. The tool scores one stream, even when reserving several.

The comparator retains the cheapest route for each visited subset and last rank. It requires a return link. For uniform blocks it assigns one layer per participating device and fills spare capacity by lowest combined time per layer. It ranks alternatives by predicted warm request time. For a zero-hop candidate, use the same model locally. It can return no feasible path. It never makes a network request or silently sends the job elsewhere.

```text
first = sum(stage prefill) + forward(prompt) + final head + token return
next  = sum(stage decode)  + forward(1)      + final head + token return
total = first + (output tokens − 1) × next
link  = RTT / 2 + 8 × bytes / directional goodput
```

The additive model assumes symmetric propagation, a non-overlapped prefill, a binary BF16 path, a four-byte return and resident weights. It charges the endpoint allowance on each end and once for a single machine. It averages block size and excludes driver, input embedding time, scheduling and thermal variation. Measure actual tensor sizes and a matched end-to-end sample before reserving anything. Missing residency, a shared access point, mixture-of-experts routing, asymmetric queues or a large fixed per-message cost can change the winner. The subset search is bounded to ten devices. Partition a larger office into measured candidate groups and compare them. Never treat this simulation as a signed ability to run.

## What to optimize first

1. **Protect the desktop and avoid cold starts.** Keep pinned model slices warm under revocable memory leases. Stage immutable tensors locally once and verify hashes. Avoid re-downloading full weights for each job. Pin compatible tokenizer, chat template, model revision, quantization, context convention, execution backend and wire format. Preflight actual peak allocation on each holder. Pause or drain when the owner needs the machine.
2. **Measure the actual route.** After consent, sample a small request/return, a decode-sized payload and a bounded prefill burst in both directions. Measure direct and relay paths separately. Compare p50/p95 at idle and during office traffic, record missing samples and reconnects. Keep the path stable for a job. Never convert a ping time into a bandwidth figure. Hide a peer that loses eligibility. Prefer the same AP or a fast backhaul only when the measurements agree.
3. **Cut transfer work without changing answers.** Negotiate a binary capability in the verified session, preserve the existing maximum message size, sequence, binding and lease checks, and use bounded fragmentation and backpressure. Binary BF16 would save 25% of the base64 payload. The 70B example already exceeds the current 16,000-character envelope in one raw position. Stream prompt chunks through adjacent stages while the next chunk computes. Benchmark several chunk sizes. Keep decode messages small and avoid sending vocabulary logits.
4. **Preserve locality.** Keep each layer's KV on its device for the request. Retain exact prefix state only under a separate policy scoped to group, caller, session, model, layout and expiry. Never share caches across owners by default. For a long conversation compare queueing on its warm placement with the full cost of rebuilding elsewhere.
5. **Test verified speculation.** Keep a small draft model near the requester. Compare K = 0, 2, 4 and 6. Verify blocks against the target, reconcile rejected suffixes and trim every stage's KV consistently. Benchmark accepted tokens per round including draft time and extra memory. Use an exact acceptance method for sampling and compare greedy parity separately. Select K > 0 only when time per accepted token improves on held-out prompts. See [Leviathan et al.](https://proceedings.mlr.press/v202/leviathan23a.html) and the [split lookahead experiment](https://arxiv.org/abs/2602.16760).
6. **Use parallelism where it pays.** On Wi-Fi start with contiguous layers. Tensor sharding synchronizes repeatedly within layers. Test it within a fast island only after measuring collective latency and throughput. [MLX distributed communication](https://ml-explore.github.io/mlx/build/html/usage/distributed.html) distinguishes its ring backend and low-latency Thunderbolt RDMA. Keep that an optional comparison. The office design requires no direct cable between computers.

### What we measured here

The [earlier pair study](../research/MESH_M0_RESULTS.md) recorded 76 tokens/s for a small 0.6B split and a separate 14B single-Mac speculative gain from 12.1 to 16.9 tokens/s with a first-token penalty. The [December room evidence](AGORA_MESH_DELIVERY.md) is narrower. It demonstrates a verified, explicitly accepted same-host job. Neither predicts 70B wireless performance.

On 15 December, [the codec experiment](../../scripts/mesh-stage/check_wire.py) used the real managed runner's chunking, pinned tokenizer and weights plus the research pipeline's pack/unpack functions. MLX 0.32.5 ran both stages serially in one CPU process. The archived [single-model greedy reference](../research/mesh-split-bench/pretrained/smollm2-135m-2rank-shard-only.jsonl) supplies three public prompts and token hashes. [Raw comparison](../research/mesh-split-bench/evidence/stage-wire-cpu.json)

| Activation format | Rainbow | Telescope | Arithmetic | Exact sequences |
|---|---:|---:|---:|---:|
| BF16 | 78,336 B | 64,512 B | 58,752 B | 3 of 3 |
| INT8 prompt only | 47,914 B | 40,978 B | 34,070 B | 3 of 3 |
| INT8 throughout | 39,304 B | 32,368 B | 28,900 B | 2 of 3 |

Counts exclude headers and replies. The last arithmetic run returned seven visible tokens instead of eight. A changed sequence alone does not establish a wrong answer. It disqualifies lossless equivalence. The sample is much too small to certify prompt-only compression. Keep the baseline lossless. The research launcher now requires explicit opt-in to lossy transfers. No speed result is inferred from smaller messages.

On a Mac with the [managed model installed](../../scripts/mesh-stage/README.md), reproduce the offline check with

```sh
runner="$HOME/Library/Application Support/Permagent/MeshStage/managed/current"
HF_HUB_OFFLINE=1 TOKENIZERS_PARALLELISM=false "$runner/venv/bin/python" -B \
  scripts/mesh-stage/check_wire.py --cpu --check-cancellation "$runner/model"
```

The optional cancellation check stops both stages after the first prompt chunk and again during token generation. It checks that each stage drops the job, rejects the next step and refuses to readmit the same ID while the original lease is valid. Fresh requests then run on the same loaded stages. The three lossless token hashes must match the reference. This exercises local runner state only. The two-device trial still needs to measure how quickly a withdrawal reaches the other Mac over Wi-Fi.

## From a room to an office

The following is a proposed production architecture. The current two-party room cannot schedule a cluster by itself.

**Create an office group.** A designated owner creates a private group. Members compare the issuer and owner fingerprints over an independent channel, enroll each [Permagent ID](PERMAGENT_ID.md) and approve devices. Scope group policy to model digests, data classes, permitted submitters and quotas. A device holder separately sets a memory cap, quiet hours, AC-power requirement and pause control. Presence is never enough to receive work.

**Find peers without a central inventory.** With local discovery enabled, advertise an opaque short-lived service on the LAN via [Bonjour](https://developer.apple.com/bonjour/index.html). Ask for local network permission only when needed. Never advertise user names, model choices, workloads or stable device IDs. Use an invitation or organization-run rendezvous across isolated subnets when permitted by network policy. Keep guest mode separate. A direct path over the existing access point needs no cable between participants. If policy forbids client-to-client traffic, explain that the path is unavailable. Disclose and require explicit permission for a relay and remeasure it.

**Admit a job.** Elect or configure one available coordinator per group, with no unilateral access to devices. Give it short-lived signed availability with memory after reserve, supported runtime and hashes, benchmark age, power state and current load. Route only among fresh, eligible offers. Each holder independently verifies a signed proposal binding job nonce, requester, group and roster epoch, specific neighboring keys and transport session, exact layer intervals and manifest, context and token caps, time limit and data policy. Acquire all reservations before sending the first activation. Release all on partial failure. A coordinator restart invalidates pending work. A stale lease cannot resume a new connection.

**Keep compute off the coordinator.** Each rank establishes an authenticated encrypted channel to its actual neighbor. The last returns the sampled token to the first. The coordinator receives only coarse timings and state. Keep [WebRTC data channels](https://www.rfc-editor.org/rfc/rfc8831.html) for the first trusted pilot. Benchmark a native authenticated binary stream later on the same hardware. Keep the model runner loopback-only. Never accept a job-supplied executable, arbitrary model loader or remote shell command. Verify signed, pinned artifacts and confirm local model access and redistribution terms before provisioning.

**Protect the requester.** The last rank sees generated token IDs. Intermediate activations can reveal original text, as illustrated by [split inference inversion experiments](https://arxiv.org/abs/2602.16760). Transport encryption protects data in transit. It cannot prevent a participating machine from inspecting its own memory or manipulating its outputs. Keep confidential work on approved local hardware by default. Start with synthetic or public prompts and never automatically include files, memories, recordings, tool results or Chat history. Treat returned text as untrusted. Tool approvals stay with the requester. For higher assurance, assess attested runtimes and independently verify their measurements before allowing sensitive inputs.

**Keep control visible.** A future Chat selector should show Local, Trusted host and Office group, the model hash, participating owners, direct or relayed path, expected range and sharing scope. Show “capacity gain” when no individual host fits. Only label something “faster” after a matched trial. Show waiting for approval, loading weights, processing prompt, generated tokens, stop and receipt. If someone leaves, immediately stop forwarding, release caches and show the interrupted step. For the pilot, restart only with fresh authorization. Later, reconstruct state by replaying the approved prompt and committed token prefix on a replacement group, with duplicate emission and billing suppressed. Never fail over to cloud silently.

## Blockchain decision

**Do not build a chain for office inference.** The holders need fast local consent checks, membership freshness and revocation during a job. A validator network cannot test whether a GPU performed the requested math or whether the operator read the hidden states. It adds public metadata, availability dependencies and transaction costs. [Ethereum transaction lifecycle](https://ethereum.org/en/developers/docs/transactions/)

| Requirement | Default solution | When to reconsider |
|---|---|---|
| Enrollment and withdrawal | Signed group roster, current epoch, device challenge and bounded per-job lease. Keep live owner attestation for new verified sessions. | Owner recovery and delegated administration need a separately reviewed policy. Offline compute admission remains disabled. |
| Contributions and cost sharing | Countersigned receipts with job nonce, model digest, admitted budget, completion status, accepted token counts and coarse timing. Keep local quotas and deduplicate job IDs. | Separate organizations may need an independent dispute process. A receipt attests what signers claimed. |
| Cross-organization audit | Private, append-only signed events with periodic consistency checks between participants. | If organizations cannot agree on one log operator, optionally publish a salted batch root to an existing chain, outside the request path. |

Permagent already has a [Solidity checkpoint and local Anvil test](../research/mesh-checkpoint/README.md) plus a [read-only roster verifier](../../ui/command-center/src/services/meshCheckpoint.ts). A valid inclusion witness proves a specific commitment at a particular finalized revision. It cannot establish that the signer has published all later revocations. Keep proofs, roster, device addresses, identity, prompts, activations, caches and per-job receipts off public ledgers. No new token, wallet, public deployment or payment system is required for this pilot.

## Release gates

| Step | Evidence before expanding |
|---|---|
| Two physical Macs, trusted room | On two independently approved machines run a fixed public test set at 128 and up to 512 templated positions. Match greedy IDs with one-device reference, record EOS, first token, inter-token gaps, allocation and bytes. Disconnect or withdraw in prefill and decode. Verify both caches close and a stale replay fails. |
| Larger same-owner model | Verify the pinned loader and manifest on each device. Compare serial, two-stage and disjoint replicas with the same prompt, sampling policy and output ceiling at 128, 2,048 and 8,192 positions where supported. Collect warm and cold trials separately. Include thermal and memory pressure. |
| Four devices on office Wi-Fi | Compare 2/3/4 stages plus a non-contributing laptop. Replay at idle, busy hour and during a slow hop, sleep, handoff or link loss. Run concurrency 1/4/8. Test a denied route, expired consent, owner absence, duplicate result and cancelled setup. |
| Two organizations | Separate administrative owners, policy review, verified enrollment and revocation, explicit per-job sharing, resource abuse limits, independent transport review and documented recovery. Only then evaluate settlement. |

Use at least 30 measured requests per condition for screening and 100+ for tail comparisons. Report distributions and uncertainty alongside sample counts. Count timeouts and refusals. Use the [existing speed gate](AGORA_MESH_DELIVERY.md) of ≥20% lower p95 inter-token delay with p95 first-token time no more than 10% worse than the best eligible baseline at equivalent quality. A capacity-only result is useful and must be labeled separately. The next milestone is **a reproducible two-physical-device run over direct Wi-Fi with peer withdrawal**, before any shared private office work.
