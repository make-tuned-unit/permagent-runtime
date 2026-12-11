# Local support measurements

Tested on the existing local-code-split endpoint (MiniCPM5-2B Q4_K_M), warm server. All calls were local, with $0 paid API cost. These are short synthetic support tasks, not a general benchmark or full native goal/reviewer pipeline.

| Family | Selected suite | First attempt | Median seconds | Held-out |
|---|---:|---:|---:|---:|
| Mechanical JSON edits | 4/4 | 4/4 | 0.653 | 2/2 |
| extraction | 4/4 | 4/4 | 0.525 | 0/2 |
| normalization | 4/4 | 4/4 | 0.53 | 2/2 |
| planning | 4/4 | 4/4 | 0.695 | 2/2 |
| summary | 4/4 | 4/4 | 0.377 | 2/2 |
| triage | 4/4 | 4/4 | 0.535 | 2/2 |

Initial generic helper: 14/24 checks passed; 34 model calls. Selected helper: 24/24 passed on the first attempt; 24 calls, 13.349 seconds total. This improvement includes deterministic host processing for key renames and dependency sorting—not just better model prompts.

Held-out set: 10/12 passed. Two extraction runs failed and were handed back; the held-out cases were not used for further prompt tuning. The same six new cases were repeated twice, so this is 6 unique held-out tasks, not 12 independent tasks. Likewise the selected suite has 12 unique cases repeated twice. Temperature is zero; different seeds do not establish sampling diversity.

No failed result was returned as validated in these gold-answer tests. That does not establish a zero false-acceptance rate in general: a weak caller-supplied checker can still approve wrong content. Without a checker the status is candidate, never validated.

Median selected-task latency: 0.53 seconds. Timings exclude model startup, include warm-prefix caching, and are not comparable to the earlier 32-second tool-using coding task.

16 offline regression tests cover schema rejection, wrong models, truncation, deadlines, checker timeouts, one-retry limits, malformed graphs, collisions, decimal preservation, and failure handoff.

Raw runs and failed experiments are retained under ~/.local/llama/harness-tasks/local-support-*. The selected run is local-support-suite-selected; unseen-case run is local-support-heldout.
