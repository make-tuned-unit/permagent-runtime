# Permagent · paired Python edit experiment

Open `index.html` in the extracted folder to inspect the results without running anything. Each row contains the original responses from the full and compact system prompts. The machine-readable report is in `evidence/summary.json`. Treat generated code as untrusted input.

## Recount the receipts on any platform

Check the ZIP digest against a separately supplied digest and inspect the scripts before use. From the extracted folder, run this with standard Python 3.9 or later. Omit `--repair repair` for an archive without the follow-up.

```sh
python3 -IB scripts/bench/polyglot_receipts.py evidence --repair repair
```

This reads JSON as data. It checks file digests, matches each attempt with its receipt and verdict, verifies that both profiles used identical user prompts, and recomputes totals from the recorded calls. It cannot authenticate the original inference or establish that the code passed its tests. For fresh grading use the sandboxed replay below.

## Recheck the result offline

Compare the ZIP digest with a separately supplied digest. Then from inside the extracted `permagent-python-pair` directory on macOS with Apple Command Line Tools and `sandbox-exec`, run

```sh
shasum -a 256 -c SHA256SUMS &&
  /usr/bin/python3 -B scripts/bench/polyglot_score.py \
    --practice suite/python/exercises/practice --replay evidence
```

The scorer reads the saved answers, checks the fixture digests and request records, reconstructs the proposed replacement modules, reruns all 34 reference solutions and 34 starters, and grades the 68 proposals against the original tests. It then compares the reports byte for byte, including paired statistics. Replay requires no model, API keys, network connection or Permagent installation.

The supervisor refuses to grade without the supported macOS sandbox. Each candidate and its tests share an isolated Python interpreter. The tests use anonymous in-memory modules with a compressed 16 KiB transport limit. The supervisor limits CPU, elapsed time and memory. These measures do not rule out deliberate test tampering. Never run proposal files directly. Only run a trusted copy of the evaluator and consider a disposable machine for third-party submissions.

## What this measures

This compares a single change to a dedicated one-file editing recipe in the installed Permagent CLI. Both profiles saw the same request, supplied starter file and exercise instructions with no test or example answers. They used the same local model and one turn. The compact mode substitutes a short system template. First-pass verdicts are direct measurements. The two fallback orders are **simulations** using the already generated answers and a hypothetical trusted check. Neither order invokes a live router or asks the second attempt to diagnose test failures.

The task selection covers the entire Python track of [Aider Polyglot](https://github.com/Aider-AI/polyglot-benchmark/tree/7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f/python/exercises/practice). Ten exercises appeared in an earlier Permagent pilot. The test runner uses Python unittest, and proposals have a single generation opportunity. This is a local study, with no official leaderboard submission or independent certification. Other languages, multi-file work, autonomous agents and other models may behave differently.

See `docs/benchmarks/POLYGLOT_PAIR_PROTOCOL.md` for the plan committed before dispatch. Costs refer only to local API charges. Hardware, energy, labor and test execution are excluded. Tokens per solve includes the cost of failed attempts.

## Try a proposal

With an installed Permagent CLI, Apple silicon Mac and trusted local Ollama server already serving `qwen2.5-coder:7b`, you can request a fresh edit for a single file. The following command prints a unified diff. It does not apply the diff or run the proposal.

```sh
/usr/bin/python3 -IB scripts/terminal/propose.py /path/to/module.py "Describe the change"
```

Use `--full` to retain the normal system prompt. The CLI is launched with an isolated temporary profile. Only provide code and task descriptions you intend to send to the local model. The tool rejects template delimiters and prompts over 32,000 bytes. A fresh response may differ from the recorded one.

Permagent scripts are distributed under the included Apache 2.0 license. Exercise content comes from Exercism via Aider. See `suite/README.md` and `suite/PYTHON-LICENSE` for provenance and attribution.

## Separate repair experiment

When the archive includes a `repair` directory, replay the original comparison first. Then run

```sh
/usr/bin/python3 -B scripts/bench/polyglot_repair_score.py \
  --practice suite/python/exercises/practice --first evidence --replay repair
```

The second study was planned only after we saw that neither one-turn profile solved a complete task. Every compact answer received one additional generation using its original instructions, previous code and bounded test feedback. The scorer verifies the prompt hash against the saved diagnostics and reruns the unchanged tests on each repair. Differences from the first pass confound additional compute with failure feedback. Costs for this study include every compact call in both rounds. The full prompt arm belongs only to the initial comparison.

Add `--check-feedback` to the second command to regenerate the 34 diagnostic reports in the sandbox and compare them byte for byte with the recorded inputs. Diagnostic text can depend on Python version and timeout behavior. Diagnostics fix the random seed and use an early CPU timer to identify stalled tests. Verdicts always use the original grader. Neither command regenerates model responses.
