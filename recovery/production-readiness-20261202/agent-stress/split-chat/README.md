# Ordinary Chat through a two-rank local model split

These fixtures exercise the product's existing user-configured OpenAI-compatible
provider route. They do not exercise Mesh group job dispatch. Each run used a
new disposable daemon profile, registered a loopback provider, selected it for
Chat, created a normal session, submitted the fixed public prompt, read the
terminal SSE event, and checked persisted assistant history.

## Models and outcomes

| Fixture | Profile | Exact model prompt tokens | Split / serial time | Result |
| --- | --- | ---: | ---: | --- |
| SmolLM2 135M | default | 17,924 | First compacted request: 524 tokens | The complete request exceeds the model's 8,192-token context. The ordinary call retries and persists a generic failure response. |
| SmolLM2 135M | text-only, 33 optional extensions disabled | 9,566–9,592 | Not dispatched | Still exceeds 8,192 tokens; the adapter rejects it without truncation. |
| Qwen2.5 0.5B 4-bit | text-only, 33 optional extensions disabled | 9,019 | 3.80s / 3.49s | Split and serial token IDs match; product persists the model answer, but it is unhelpful/truncated (`**Model: custom_split_chat_acceptance_fixture/qwen25-05`). |
| Qwen2.5 0.5B 4-bit | default, all extensions enabled | 16,672 | 8.56s / 8.28s | Split and serial token IDs match; product persists the model answer, but it repeats system instructions and does not answer the prompt. 67 tool schemas were sent but not interpreted. |

The Qwen model fits its configured 32,768-token context in both profiles. Its
poor answers are recorded as failed quality outcomes, despite correct transport,
parity and history persistence. Text-only mode is a product config that disables
33 optional extensions in the disposable profile; it does not remove or shorten
the product system prompt. The default run keeps the complete default profile.

## Reproducibility and boundaries

The Qwen fixture uses `mlx-community/Qwen2.5-0.5B-Instruct-4bit` at revision
`a5339a4131f135d0fdc6a5c8b5bbed2753bbe0f3`, with weight SHA-256
`ddffab9cbc7bf6dde941c6724841eeca8981fcfa81ca20ff8efff1396326d153`. The
SmolLM2 fixture uses its separately pinned local model. Both scripts share
`harness_common.py` for daemon/profile APIs, local-only sandbox checks, and
session readback. Model-specific adapters tokenize the exact messages received
from product Chat and compare greedy output against upstream MLX serial
inference on those same messages. Rank 0 owns the first contiguous half of the
transformer layers; rank 1 owns the second half and produces token IDs. The
Qwen receipt verifies activation dtype and equal sender/receiver byte counts.
Both ranks load the full model before retaining their own layer partition, so
this is a local correctness/protocol fixture rather than memory sharding or a
multi-device speed claim.

The provider is marked `local_free` only in the disposable fixture. Adapter
prefill is chunked at 512 tokens; inputs above 32,752 tokens are rejected rather
than truncated. The adapter supports plain text messages only and does not
interpret tool schemas, execute tools, or stream responses. No external provider,
user profile, hosted API, or Mesh compute job is involved.

After a candidate with the explicit billing-tier API is built, run
`verify_provider_billing.py` for the no-model normal-API acceptance. It creates,
reads, updates and deletes disposable custom providers only through the
product's `/config/custom-providers` routes; it does not edit provider files or
send inference requests. It checks that a private-LAN endpoint can be owner-
declared self-hosted while remaining `remote` for adapter locality, that a
loopback endpoint with no billing declaration remains on the Paid API default,
that an omitted update tier preserves the stored value, and that unsupported
engines/schemes are rejected. The UI form has a focused payload test for the
explicit tier selection.

Run only after the coordinator confirms the candidate daemon and offline MLX
runtime are ready:

```sh
python3 recovery/production-readiness-20261202/agent-stress/split-chat/run_acceptance.py
python3 recovery/production-readiness-20261202/agent-stress/split-chat/run_qwen_acceptance.py --minimal-text-config
python3 recovery/production-readiness-20261202/agent-stress/split-chat/run_qwen_acceptance.py
python3 recovery/production-readiness-20261202/agent-stress/split-chat/verify_provider_billing.py
```

The committed JSON receipts preserve prompt/output hashes, synthetic answer,
model pin, configuration mode, timings, rank work and product persistence. They
do not contain the product system prompt.
