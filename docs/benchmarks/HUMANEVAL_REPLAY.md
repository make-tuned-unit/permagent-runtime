# Replay the Permagent HumanEval results

These instructions apply inside the extracted `permagent-humaneval` folder. Open `index.html` to explore every task, model response and verdict without running Python. The archive contains generated code. Treat it as untrusted data and never run a response directly.

## Check the archive

Compare the ZIP digest with a separately obtained digest from the producer. From inside the extracted folder run

```sh
shasum -a 256 -c SHA256SUMS
```

Stop on a mismatch. These checks detect changed bytes relative to a known digest. They cannot prove who produced the run or whether its training data included these tasks.

## Replay offline

Use a Mac with Apple Command Line Tools, Apple's system Python 3.9, `sandbox-exec` and a Python 3.11+ controller. Read the scripts before running. This needs no model, provider credentials or Permagent installation. Use a disposable environment if the archive is untrusted.

```sh
python3 -B humaneval_score.py --dataset HumanEval.jsonl.gz --replay evidence
```

The script checks the protocol and all 164 generation records, extracts the first eligible code block again, executes the original checks in isolated child processes and compares every sample, verdict and aggregate to the saved bytes. Missing results, duplicate IDs and differences fail the replay. The sandbox refuses to grade on unsupported systems. No unsandboxed fallback is provided.

The grader limits CPU and elapsed time, samples memory and denies network access, file writes and child processes. Generated Python shares an interpreter with the benchmark check. The sandbox does not establish resistance to deliberate test tampering. Different Python versions, timeouts and machine load can change outcomes.

## Cross-check with OpenAI's aggregation code

For the optional second pass, use a separate Python 3.12 environment with NumPy and tqdm. The original run used NumPy 2.5.5 and tqdm 4.70.1. With those packages already cached you can run

```sh
uv run --offline --no-project --python 3.12 --with numpy==2.5.5 --with tqdm==4.70.1 \
  python -B humaneval_upstream.py --upstream openai --dataset HumanEval.jsonl.gz --evidence evidence
```

This checks the hashes of OpenAI's `data.py` and `evaluation.py` at [revision b9453e8](https://github.com/openai/human-eval/tree/b9453e8f1865df0a0057a1383767caa400acfbcf). It uses their task loader, functional correctness loop and pass@1 estimator. Both passes use the same macOS execution adapter. This is a local cross-check. No benchmark maintainer has certified the result.

## Inspect the evidence

- `PROTOCOL.md` describes the one-attempt rules frozen before generation in Permagent commit `338a527bb`.
- `evidence/manifest.json` identifies the installed executable, model digest, recipe, task order and generator. The generator uses a dedicated single-function recipe and an isolated profile per task.
- `evidence/answers.jsonl` stores original answers with selected ledger fields and request checks. These are self-recorded receipts. The archive excludes full profile logs, credentials and local project paths.
- `evidence/samples.jsonl` contains one completion per task in OpenAI format. Complete functions follow the original stub as a new definition. The first eligible code block is used, with no test-guided repair.
- `evidence/verdicts.jsonl`, `summary.json` and `crosscheck.json` contain the per-task and aggregate results and integrity checks. Costs represent local API charges only. Failed attempts count toward token totals.
- `HumanEval.jsonl.gz` and `openai/` come from OpenAI under the included MIT license. Permagent scripts use the included Apache 2.0 license.

This evaluates a historical Python generation benchmark. No claim is made about comparative model performance, routing savings, multi-file editing or autonomous repository repair. A new generation run may differ even at temperature zero.
