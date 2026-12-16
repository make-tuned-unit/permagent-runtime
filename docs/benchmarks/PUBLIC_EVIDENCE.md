# Permagent benchmark evidence

A successful solve requires a passing test verdict. Total cost per solve includes spending on every unsuccessful task and escalation. A result with missing charges has unknown cost per solve. Local inference reports separately from paid inference. Token counts include all recorded input and output, even on failed attempts.

## 2026-12-15 · One local model suggestion after offline repair

**The offline search was the stronger first step.** On the same 40 Python programs, local search alone passed five. Asking Qwen2.5-Coder 7B for a single replacement line on every program passed two. Both were additional test passes. Follow-up checks found that one of those two patches regressed behavior.

| Strategy | Passes out of 40 | Model attempts | Input | Output | Total tokens |
| --- | ---: | ---: | ---: | ---: | ---: |
| Original offline search | 5 | 0 | 0 | 0 | 0 |
| Model on every task, measured | 2 | 40 | 62,780 | 591 | 63,371 |
| Offline first with model fallback, simulated | 7 | 29 | 45,717 | 443 | 46,160 |
| Same simulation with the later return check | 6 | 29 | 45,717 | 443 | 46,160 |

We froze the [protocol](QUIXBUGS_LINE_PROTOCOL.md), [prompt and parser](../../scripts/terminal/repair_line.py) and generation runner in `817300325`. The prior preview sent one source-only request per task. The source can contain examples. No separate tests, feedback or reference solutions were in the prompts. The last input had a mixed line ending. We normalized it for the prompt before sending the final request and preserved the first 39 responses. We committed all [answers and receipts](../../scripts/bench/results/quixbugs-line-20261215/answers.jsonl) in `48c2a2c72` before grading.

All 40 requests had verified local receipts. Eleven answers produced changed, parseable one-line candidates. We kept the remaining 29 in the denominator and token total. The 40 reference solutions passed the adapted tests in the original run. Each credited patch required a completed failing baseline and two fresh passing checks. The model made no tool calls.

The simulation reuses the exact corresponding answers. It would have avoided 17,211 tokens (27.2%). The five offline successes account for 7,825 of those tokens. Skipping **six incomplete baselines** accounts for the other 9,386. Those six receive no credit. Search and verification still use time and compute. The study does not measure financial savings or establish a best model across providers.

### Why a passing patch was rejected

We [checked both new patches](../../scripts/bench/quixbugs_line_checks.py) after seeing the results. The parentheses validator passed all 2,047 strings of length zero through ten. The linked-list patch passed the supplied tests because they accepted a false-like return value. It returned `None` on all 32 acyclic lists in the 560-case follow-up. Both references passed these additional checks. See the [case counts](../../scripts/bench/results/quixbugs-line-20261215/extra.json).

The new [terminal fallback](../../scripts/terminal/repair_local.py) rejects changes that introduce a detectable implicit return path or alter function parameters. We designed this check after the study. The fourth row shows its effect on the recorded proposals. It is a development estimate, and this check does not prove correctness.

The first two offline replays reproduced the scores and patches. **Strict replay did not match.** In both, the failed `find_in_sorted` suggestion returned two failing cases where its first check was incomplete. The `levenshtein` reference previously passed and did not complete on either replay. It was already ineligible due to an incomplete baseline. See the [saved comparison](../../scripts/bench/results/quixbugs-line-20261215/audit.json).

The [third replay](../../scripts/bench/results/quixbugs-line-20261215/audit-3.json) reproduced the scores and patches. Both checks reached the four-second limit, leaving only the `levenshtein` reference different from the original. The [replay diagnostic](../../scripts/bench/quixbugs_line_audit.py) checks all 40 records against the frozen study. Exit code 0 means identical bytes. Code 2 reports differences limited to rejected checks or incomplete references on ineligible tasks. Code 1 signals a verification error, including any changed patch or credited result. The original scorer still requires an exact match.

Separately, we installed the rebuilt preview from its ZIP in a temporary home. Two fresh local requests reproduced the parentheses patch and rejected the cycle change. This [installation check](../../scripts/bench/results/quixbugs-line-20261215/installed.json) used another 2,871 tokens outside the frozen experiment. Files and user configuration remained unchanged. The preview uses the `--local-model` fallback only by explicit request.

[Run identity](../../scripts/bench/results/quixbugs-line-20261215/manifest.json) · [Per-task checks](../../scripts/bench/results/quixbugs-line-20261215/verdicts.jsonl) · [Paired totals](../../scripts/bench/results/quixbugs-line-20261215/summary.json)

The offline `permagent-line-study.zip` has SHA-256 `5d5432a92523675bba24d4b30b07fc7c208979b6a112c7e02c926702624d6c33`. Open `index.html` after extraction. From either the repository root or the extracted folder, recount the saved records without executing generated code.

```sh
python3 -B scripts/bench/quixbugs_line_score.py --results scripts/bench/results/quixbugs-line-20261215 --recount
```

From the repository, compare a saved replay with `python3 -B scripts/bench/quixbugs_line_audit.py --verdicts path/to/verdicts.jsonl`. To generate a fresh comparison on macOS with Apple Command Line Tools, use `/usr/bin/python3 -B scripts/bench/quixbugs_line_audit.py --suite path/to/permagent-line-study/suite` in a disposable environment. This executes the frozen suggestions in the sandbox and makes no model requests.

## 2026-12-15 · Local Python repair

### QuixBugs

**5 of 40 programs passed twice with zero model calls.** The frozen repair engine proposed 230 single edits across the Python programs in [QuixBugs](https://github.com/jkoppel/QuixBugs/tree/4257f44b0ff1181dedaedee6a447e133219fcebf). Each candidate could use feedback from visible tests. The tool returns a diff for review. It never applies a change.

We froze the [engine](../../scripts/terminal/repair.py) in `02cd71ffd` before fetching the suite and the [evaluation protocol](QUIXBUGS_PROTOCOL.md) in `7339d39b9` before running it. The adapter used 276 cases, preserving the two upstream default skips. All 40 reference programs passed. Six buggy baselines did not finish successfully under the resource limits. They remain in the denominator along with 29 other programs without a verified change.

| Program | Initial failures | Edits attempted | Additional comparisons |
| --- | ---: | ---: | ---: |
| gcd | 5/6 | 1 | 4,096 |
| knapsack | 6/9 | 8 | 3,069 |
| next_permutation | 8/8 | 7 | 867 |
| quicksort | 1/13 | 1 | 3,280 |
| rpn_eval | 3/6 | 1 | 4,032 |

**Full reference syntax tree matches were 0 of 5.** The whole-file comparison includes trailing documentation strings. For gcd and knapsack the executable fixes match the references. The other patches reverse a comparison, assign equal keys to the opposite quicksort partition, or swap operands at a different call site.

After inspecting the patches we wrote [additional checks](../../scripts/bench/quixbugs_checks.py) against arithmetic, standard library functions and exhaustive enumeration. Each original program failed its group of checks. The five proposed patches and the five references each passed all 15,344 comparisons. These post-study checks use the recorded patch hashes and do not affect the score. They cannot establish correctness on untested inputs.

A repeat matched all 230 candidate hashes, 40 verdicts and five patches. **Strict byte replay failed.** In a saved repeat the third rejected edit for each of `get_factors`, `kth` and `possible_change` produced 10, 7 and 9 failures respectively where the original checks did not complete. The [diagnostic](../../scripts/bench/results/quixbugs-python-20261215/audit.json) contains both run digests. The original records are unchanged.

The [Apple silicon preview comparison](../../scripts/bench/results/quixbugs-python-20261215/cli.json) reproduced all 40 exit codes and diffs, including all five passing patches. **39 of 40 matched the complete CLI criteria.** The original `mergesort` baseline was incomplete. The CLI tried six edits and found no verified change. The first strict CLI replay stopped at this mismatch. The [full comparison](../../scripts/bench/quixbugs_cli.py) records all 40 outcomes on the rebuilt executable, preserving the mismatch. Source and test files were unchanged and no profiles were created.

The offline `permagent-quixbugs.zip` archive contains the pinned files, licenses, local HTML review, results and reproduction scripts. Its SHA-256 is `66da94cd4d3a24207cb073afae2b5d86d85662bc3f3b78bbd3ecce1899ecf881`. Open `index.html` or see `README.txt` after extracting. To [build the bundle](../../scripts/bench/quixbugs_bundle.py) from the checkout, use the pinned suite in the protocol.

```sh
/usr/bin/python3 -B scripts/bench/quixbugs_bundle.py --suite "$suite" --out permagent-quixbugs.zip
```

[Original results and diffs](../../scripts/bench/results/quixbugs-python-20261215/results.jsonl) · [Study summary](../../scripts/bench/results/quixbugs-python-20261215/summary.json) · [Additional checks](../../scripts/bench/results/quixbugs-python-20261215/extra.json)

This measures local repair of small standalone programs using trusted tests. It does not establish leaderboard standing, model quality, routing savings or performance on repository tasks. Execution consumes CPU and time even with zero inference tokens.

### Repair after a compact Aider Polyglot proposal

**1 of 34 Python exercises passed after local repair.** The 34 earlier compact first proposals used 77,079 tokens and initially solved none. The [follow-up](POLYGLOT_LOCAL_SEARCH.md) tried 235 edits without further model calls. Swapping the fold arguments in `list-ops` passed all 24 tests twice and passed the separate pinned grader. Three baselines were incomplete. We had inspected earlier failures including this exercise before designing the operators. This is development evidence with visible tests.

The original score and attempt counts matched on replay. The detailed logs were not byte-identical. On a saved repeat, the eleventh rejected edit for `sgf-parsing` returned no failure count instead of 20 failures. Its [candidate hash and rejection](../../scripts/bench/results/polyglot-python-20261214/local-search/audit.json) were unchanged. The [original records](../../scripts/bench/results/polyglot-python-20261214/local-search/results.jsonl) and [original summary](../../scripts/bench/results/polyglot-python-20261214/local-search/summary.json) preserve the first run.

## 2026-12-14 · Aider Polyglot Python

**Both one-turn profiles solved 0 of 34 exercises.** Compact used 55.9% fewer total tokens. With no solves in either profile, cost per solve is undefined. We have no evidence here for selecting this model as an unattended editor.

| Workflow | Solved | Input | Output | Total tokens | Tokens per solve |
|---|---:|---:|---:|---:|---:|
| Full system prompt | 0/34 | 163,458 | 11,260 | 174,718 | Undefined |
| Compact system prompt | 0/34 | 67,256 | 9,823 | 77,079 | Undefined |
| Compact plus one repair, both rounds combined | 0/34 | 159,181 | 20,384 | 179,565 | Undefined |

The [paired protocol](POLYGLOT_PAIR_PROTOCOL.md) was frozen in `a60fc9b3e`. Each profile saw the same exercise instructions and starter file, with no test cases or reference answers. All 34 reference solutions passed the 584 tests. All 34 starter modules failed. The 68 first answers included 61 failing test suites, four import failures and three timeouts. The original [answers](../../scripts/bench/results/polyglot-python-20261214/answers.jsonl), [verdicts](../../scripts/bench/results/polyglot-python-20261214/verdicts.jsonl) and [summary](../../scripts/bench/results/polyglot-python-20261214/summary.json) are preserved in `a12272943`.

**The extra turn cost 102,486 tokens and solved no additional tasks.** We planned this [separate follow-up](POLYGLOT_REPAIR_PROTOCOL.md) after seeing the first results and froze it in `10dd928f3` before any retries. Each compact answer got one fresh turn with the previous code and a bounded test failure report. There were 32 failing test suites, one import failure and one timeout. Fourteen of the 34 calls repeated the original Python source byte for byte after code extraction. Those calls used 45,144 tokens. The combined workflow used 4,847 more tokens than the one-turn full profile. For this configuration we recommend against automatic retries with the same model and prompt strategy.

[Repair answers and feedback](../../scripts/bench/results/polyglot-python-20261214/repair/answers.jsonl) · [Repair verdicts](../../scripts/bench/results/polyglot-python-20261214/repair/verdicts.jsonl) · [Both-round costs](../../scripts/bench/results/polyglot-python-20261214/repair/summary.json)

We used the installed Permagent 1.31.0 CLI and Qwen2.5-Coder 7B on local Ollama, with zero API charges. Hardware, energy and time still have a cost. The experiment tests the single-file proposal helper with one model. It cannot show how the multi-model router or an autonomous repository agent would perform. Ten tasks appeared in the earlier [pilot](POLYGLOT_PUBLIC.md). This is a local development measurement on one language. [Aider's benchmark](https://aider.chat/2024/12/21/polyglot.html) spans 225 exercises in six languages.

### Switching the repair model

**Gemma 4 E4B QAT solved 0 of 34 after the same Qwen first attempts.** We froze this [follow-up protocol](POLYGLOT_SWITCH_PROTOCOL.md) in `887ecacba`. The installed CLI used the same 34 user prompts, previous proposals and feedback as the Qwen repair run. The alternate configuration had a different system template and reasoning effort set to none. All 25 responses changed the code. Twenty-four failed tests and one could not be imported. Nine attempts timed out at 180 seconds and remain in the denominator.

Usage receipts cover the 34 original calls (77,079 tokens) and 25 completed alternate calls (94,276 tokens). The remaining nine charges are unknown. The 171,355 measured tokens span two tokenizers. We cannot report total cost or tokens per solve. Machine load varied substantially, including concurrent builds. These results do not justify preferring either repair deployment. The comparison tests a fixed fallback, and the CLI predates the routing changes in this branch.

[Run identity](../../scripts/bench/results/polyglot-python-20261214/alternate/run.json) · [Responses and receipts](../../scripts/bench/results/polyglot-python-20261214/alternate/answers.jsonl) · [Verdicts](../../scripts/bench/results/polyglot-python-20261214/alternate/verdicts.jsonl) · [Paired statistics](../../scripts/bench/results/polyglot-python-20261214/alternate/summary.json)

### Verify the Python study

The combined `permagent-python-study.zip` archive has SHA-256 `7427370c790983f5833827b7a94a610d778a44e958b4b10d62ba525b85e5c2d7`.

The expanded `permagent-repair-study.zip` includes the alternate deployment and has SHA-256 `319a277262ec5a675a4adc5db4150c19e79851a16ac10544b1b339df834c79c0`. The portable counter covers the original two configurations and same-model repair. The alternate scorer checks all 34 prompt hashes and recalculates both deployment totals in the sandboxed replay.

From the repository root, recount calls and tokens with standard Python on any platform. To run the tests on macOS with Apple Command Line Tools, use a disposable environment, inspect the evaluator and follow the remaining commands. The scorers verify exercise blobs before executing generated Python in the sandbox. See [replay instructions](POLYGLOT_PAIR_REPLAY.md) for limitations and the offline archive layout.

```sh
set -e
study=scripts/bench/results/polyglot-python-20261214
python3 -IB scripts/bench/polyglot_receipts.py "$study" --repair "$study/repair"

suite=$(mktemp -d)/polyglot
git clone https://github.com/Aider-AI/polyglot-benchmark.git "$suite"
git -C "$suite" checkout --detach 7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f
practice="$suite/python/exercises/practice"
/usr/bin/python3 -B scripts/bench/polyglot_score.py --practice "$practice" --replay "$study"
/usr/bin/python3 -B scripts/bench/polyglot_repair_score.py --practice "$practice" \
  --first "$study" --replay "$study/repair" --check-feedback
/usr/bin/python3 -B scripts/bench/polyglot_switch_score.py --practice "$practice" \
  --first "$study" --replay "$study/alternate"
```

## 2026-12-14 · 144 of 164 HumanEval tasks passed

**87.8% pass@1** with the installed Permagent 1.31.0 CLI, Ollama 0.40.18 and Qwen2.5-Coder 7B on Apple silicon. One fresh local generation per task. All 164 have matching model receipts and complete function definitions. No retries, operational failures or dropped tasks. The installed binary predates the most recent routing changes.

| Measured | Result |
|---|---:|
| Input tokens | 687,195 |
| Output tokens | 22,311 |
| Total tokens including failed tasks | 709,506 |
| Tokens consumed by the 20 failed tasks | 87,629 |
| Total tokens per solve | 4,927.125 |
| Summed CLI generation time | 43 min 40 s |
| Median CLI generation time | 13.74 s |
| Local API charges | $0.00 |

Eighteen solutions failed assertions. One raised a name error and one an index error. The grader passed 164 reference solutions and rejected 164 empty stubs. OpenAI's aggregation code matched all 164 verdicts using the same macOS execution adapter. Both checks reproduced exactly from the extracted evidence archive. This is a local reproduction of a historical benchmark. No certification, leaderboard placement or cost advantage over another agent is implied. Model exposure to public tasks is unknown.

[Run manifest](../../scripts/bench/results/humaneval-20261214/manifest.json) · [Raw answers and receipts](../../scripts/bench/results/humaneval-20261214/answers.jsonl) · [OpenAI-format completions](../../scripts/bench/results/humaneval-20261214/samples.jsonl) · [Verdicts](../../scripts/bench/results/humaneval-20261214/verdicts.jsonl) · [Summary](../../scripts/bench/results/humaneval-20261214/summary.json) · [Cross-check](../../scripts/bench/results/humaneval-20261214/crosscheck.json)

The protocol was committed in `338a527bb` before generation. Replay scripts are at `8e82570df`. Treat model output as untrusted data. The OpenAI materials are covered by the [included MIT license](../../scripts/bench/results/humaneval-20261214/OPENAI-LICENSE). To replay from the repository, obtain the pinned dataset as shown below, then run

```sh
python3 -B scripts/bench/humaneval_score.py --dataset target/credibility/HumanEval.jsonl.gz \
  --replay scripts/bench/results/humaneval-20261214
```

The SHA-256 of the local replay ZIP is `b2c149851cb37f89fa0e4d79b768a5c9f4d0890f79a6e0921f5a3f6cf61c7fc5`.

## What each measurement covers

| Workload | Interpretation | Can it establish a routing advantage? |
|---|---|---|
| [HumanEval](HUMANEVAL_PROTOCOL.md) | Full historical Python set, single-function recipe, one model, one turn | No. This isolates generation and accounting. |
| [Aider Polyglot](POLYGLOT_PAIR_PROTOCOL.md) | All 34 Python tasks, one model, two prompts, then a separate repair study | No. The language coverage and protocol differ from the public leaderboard. |
| [SWE-bench Verified](https://www.swebench.com/) | An archived 30-task development slice of 500, selected for earlier harness work | No. Tasks were reused in development and have no fresh official grading here. |

OpenAI [marks HumanEval as historical](https://github.com/openai/human-eval) and has [documented concerns with SWE-bench Verified](https://openai.com/index/why-we-no-longer-evaluate-swe-bench-verified/). Use the measurements to reproduce specific claims about the tested configuration. Do not project them onto new releases or unseen repositories.

## Reproduce the local Python run

Use an Apple silicon Mac, Apple Command Line Tools, Python 3.11+, a local Ollama server with the exact model tag and the recorded Permagent CLI. The run is sequential. It creates new temporary profiles, restricts CLI network access to localhost port 11434, and never loads the user's configured models. The scorer executes generated Python only inside the macOS sandbox. Use a disposable environment and inspect the scripts before running any untrusted artifacts.

From the repository root, start with an unused output folder. The generator verifies the compressed dataset before accepting any prompts. The cross-check also pins the two upstream Python modules by SHA-256.

```sh
set -e
root=target/credibility
rev=b9453e8f1865df0a0057a1383767caa400acfbcf
src=https://raw.githubusercontent.com/openai/human-eval/$rev
mkdir -p "$root/openai/human_eval"
curl -fsSL "$src/data/HumanEval.jsonl.gz" -o "$root/HumanEval.jsonl.gz"
for file in LICENSE human_eval/data.py human_eval/evaluation.py; do
  curl -fsSL "$src/$file" -o "$root/openai/$file"
done
python3 -B scripts/bench/test_humaneval_grade.py
python3 -B scripts/bench/humaneval_run.py --dataset "$root/HumanEval.jsonl.gz" \
  --out "$root/he-qwen" --model qwen2.5-coder:7b --binary "$(command -v permagent)"
python3 -B scripts/bench/humaneval_score.py --dataset "$root/HumanEval.jsonl.gz" \
  --run "$root/he-qwen" --export "$root/scored"
uv run --no-project --python 3.12 --with numpy==2.5.5 --with tqdm==4.70.1 \
  python -B scripts/bench/humaneval_upstream.py --dataset "$root/HumanEval.jsonl.gz" \
  --evidence "$root/scored" --upstream "$root/openai" --write "$root/scored/crosscheck.json"
python3 -B scripts/bench/humaneval_bundle.py --root "$root" \
  --evidence "$root/scored" --out "$root/permagent-humaneval.zip"
```

The first invocation fixes the executable, model, recipe, dataset and generator digests. Resume generation with the same command and output folder. Each attempt reserves its slot before dispatch. Wait for the generator to exit before scoring. An interrupted attempt stays in the denominator. Never replace a failed row. Reproduction of answers from a new generation run is separate from [replay of the original answers](HUMANEVAL_REPLAY.md).

## Historical cost audit

Run `python3 -B scripts/bench/polyglot_audit.py` to verify the tracked Aider pilot. Each arm covered the same ten tasks and 183 unittest cases. The archived receipts show these ledger identities and costs.

| Model recorded | Solved | Recorded total | USD per solve |
|---|---:|---:|---:|
| DeepSeek V4 Flash | 9/10 | $1.610465 | $0.178941 |
| Claude Haiku 4.5 | 10/10 | $2.345496 | $0.234550 |

The paired 95% bootstrap interval for the per-solve difference spans zero. A single additional miss shifts the observed success rate by ten points. Neither superiority nor equivalence follows. The audit checks internal consistency of archived metadata, with no fresh execution or invoice verification.

For retained private SWE-bench archives, `scripts/bench/swe_evidence.py` checks original hashes, task membership, test counts, model provenance, fetch flags and cost settlement. The C2 export can be checked using `python3 -B scripts/bench/swe_evidence.py --verify-export` where that export is present. Missing evidence fails the check. The retained C2 evidence reports 22/30, $0.563507 total and $0.025614 per solve, including $0.212687 on failed tasks. One empty prediction counted as a failure. The original local archive became unavailable during this review. The retained C2 files are private and excluded from the replay ZIP. An independent [official SWE-bench evaluation](https://www.swebench.com/SWE-bench/guides/evaluation/) would require the predictions and a working container engine.

## Before making a comparative claim

Freeze an unseen repository workload, public task IDs, model versions, route policy, prices, retry limits and spend ceilings before starting either run. Compare a strong fixed model with routing enabled on exactly the same tasks. Keep environment images, time limits and tools identical. Include every failure, timeout, fallback and paid retry in the denominator. Preserve patches, per-task verifier outcomes and actual billed models. Report paired disagreements, uncertainty, latency, total cost, cost per solve and missing-data counts. Do not use development results to train a router and then report performance on those same tasks as held-out evidence.
