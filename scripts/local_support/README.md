# Local support worker

A small, local-only helper for a larger task. It returns structured results; it does not execute generated code, change source files, contact cloud models, or choose its own follow-up work. No Python dependencies beyond the standard library.

The existing server must be running at `http://127.0.0.1:18081`, serving `local-code-split`. Start it with `python3 ~/.local/llama/local-code-server.py start` if needed.

## Use from the coding harness

Call this from the harness's shell tool for one bounded subtask:

```sh
python3 scripts/local_support/worker.py \
  --kind extraction \
  --task scripts/local_support/examples/task.txt \
  --fields scripts/local_support/examples/fields.json \
  --check scripts/local_support/examples/check.py \
  --output /tmp/local-support-result.json
```

The example checker validates that particular fixture. Supply a trusted checker appropriate to the real task; it reads result JSON from stdin, exits 0 on acceptance, and emits a short rejection reason otherwise. Generated model output is never used as the checker. A weak checker can approve incorrect output.

Exit codes and JSON status:

- **0 / validated:** output passed the caller's checker. The caller decides whether to apply it.
- **3 / candidate:** shape-valid output with no semantic checker. Do not treat this as approved work.
- **2 / handoff:** rejected, truncated, timed out, or unavailable. Keep the parent task in control. No automatic paid fallback.

For Python callers: import `support` from `scripts.local_support.worker`, pass task text, a field map, and optionally `checker(value, remaining_seconds)`. The checker returns `None` to accept or an error string to reject; it must honor the supplied deadline. Check the returned status explicitly.

## Choose a narrow role

| Kind | Intended work | Host behavior |
|---|---|---|
| `extraction` | Explicit fields from supplied text; missing-value rules | Required fields and exact types; caller verifies facts |
| `normalization` | Small lists with explicit trim/case/deduplication rules | Caller verifies transformation |
| `triage` | First relevant log error and a supplied action mapping | Caller verifies source and mapping |
| `summary` | Extractive, source-grounded summaries | Caller verifies selection and source grounding |
| `planning` | Extract dependencies from a small task list | Python sorts the graph; rejects invalid nodes/cycles |
| `json_key_rename` | Mechanical nested JSON key renames | Python preserves values and rejects collisions |
| `general` | Other small structured candidates | No capability/reliability claim; require a strong checker |

`planning` requires fields `{"steps":"string[]"}`. Edges internally mean dependent → prerequisite. Host sorting breaks ties alphabetically; use a different caller path if that is not appropriate. The model still may extract the wrong graph, so check dependencies against the source.

`json_key_rename` requires fields `{"content":"string"}` and `--source-json PATH`. Task text describes the requested rename. The model extracts only the old/new names; Python transforms the source, including nested arrays, and preserves strings and decimal values. Duplicate source keys, name collisions and no-op renames are rejected. The source is not sent to the model. This is not a general code-editing engine.

Field types: `string`, `integer`, `boolean`, and arrays such as `string[]`. All declared fields are required; extra fields are rejected.

## Bounds and acceptance

Defaults: temperature 0, 700 output tokens, at most 2 calls (one correction), 45-second request/validation budget, and 12,000 task characters. Socket timeout and token cap bound generation; late results are rejected. Python callbacks must enforce their own execution timeout; the CLI checker is run with a subprocess timeout. Local HTTP requests bypass proxies and refuse redirects.

The result includes per-attempt timings, served alias, token usage, raw model output, validation feedback and any deterministic host result. Treat these local logs as containing task data. No result is applied automatically. Network failure, wrong-model responses and truncation hand back immediately; semantic failures get at most one correction attempt.

Split larger work before calling this helper. Keep architecture decisions, open-ended research, broad refactors and high-consequence judgments with the parent. The 2B model is a support component, not a universal autonomous worker.

## Evidence and repeatability

See [MEASUREMENTS.md](MEASUREMENTS.md): 24/24 on the tuned suite, 10/12 on new held-out runs, with two extraction failures rejected. These are small synthetic cases repeated twice at temperature zero. They do not establish reliability across all tasks. The score improvements include host algorithms, not just prompt changes.

```sh
python3 -m unittest discover -s scripts/local_support -p 'test_*.py' -v
python3 scripts/local_support/suite.py --output /tmp/local-support-suite
python3 scripts/local_support/holdout.py /tmp/local-support-heldout
```

This adds an explicit CLI/library integration point. It does not change Permagent's automatic role routing, install a desktop update, or send task contents to paid reviewers.
