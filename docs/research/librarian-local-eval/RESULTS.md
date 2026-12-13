# Librarian local model comparison — 2026-12-02

## Scope and method

This was a local-only comparison in the candidate worktree. Each request went to Ollama at `127.0.0.1:11434`, using only a model already present in `/api/tags` when the evaluation runner started. Models were loaded one at a time. The script refused to start if `/api/ps` was non-empty and requested `keep_alive=0s` after the last case. Every run ended with an empty resident-model list. The coordinator separately downloaded the published Qwen3.5, Granite and LFM3 weights to stage those runs.

Requests use `LIBRARIAN_SYSTEM_PROMPT`, the native FACTS/TERMS/CATEGORIES JSON schema, `temperature=0.2`, `top_p=0.9`, `num_predict=256`, and streaming, matching the production Ollama describe path. The synthetic prompt follows `build_description_prompt` and the fixtures are all short enough to avoid its 2,000-character content truncation or opaque-ID masking. Python scoring mirrors the Rust parser's JSON branch and index-list cleanup. The final real-daemon synthetic saved-memory check is owned separately by the coordinator; this script is a comparative preflight, not proof of production storage.

The six primary fixtures cover exact name and date, approval negation and pending review, stale status with two dates, uncertain delivery attribution, exact person/project naming, and a synthetic cross-source context guard. Four additional predeclared holdout fixtures cover an estimate versus order, two similar ticket IDs with different states, duration versus clock time, and uncertain ownership attribution.

The candidate shortlist was checked against the publishers’ Hugging Face model cards. The scores below come from the Librarian’s own local runs. [Google Gemma 4 E4B QAT](https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf) · [IBM Granite 4.2 3B](https://huggingface.co/ibm-granite/granite-4.2-3b-GGUF) · [Liquid LFM3 1.7B](https://huggingface.co/LiquidAI/LFM3-1.7B-GGUF) · [Qwen3.5 4B](https://huggingface.co/Qwen/Qwen3.5-4B) · [MiniCPM5 2B](https://huggingface.co/openbmb/MiniCPM5-2B-GGUF) · [Qwen2.5 Coder 7B](https://huggingface.co/Qwen/Qwen2.5-Coder-7B-Instruct)

## Primary cases

Model size is the installed Ollama tag size. Times are one serial run per case; wall time and TTFT medians are descriptive measurements on this Mac, not performance claims. “Warm” excludes the first case's model-load cost.

| Model (installed size at test time) | Size | Parse | Semantic checks | Median wall (warm) | Median TTFT | Notes |
|---|---:|---:|---:|---:|---:|---|
| `hf.co/ibm-granite/granite-4.2-3b-GGUF:Q4_K_M` | 2.24 GB | 6/6 | 6/6 | 2.74 s (2.68 s) | 202 ms | Preserved all primary facts and distinctions. |
| `hf.co/LiquidAI/LFM3-1.7B-GGUF:Q4_K_M` | 1.10 GB | 6/6 | 5/6 | 1.97 s (1.87 s) | 557 ms | Leaked the later synthetic “online” context into target FACTS for the cross-source guard case. Other primary facts were faithful. |
| `hf.co/unsloth/Qwen3.5-4B-GGUF:Q4_K_M` | 3.41 GB | 6/6 | 6/6 | 5.43 s (5.12 s) | 1,635 ms | FACTS passed all checks, but the cross-source case added `online`, `_offline`, and the synthetic fixture key to search terms; the terms are noisier than Gemma’s. |
| `gemma4:e4b-it-qat` | 6.15 GB | 6/6 | 6/6 | 3.11 s (3.10 s) | 203 ms | Date order “April 18” is equivalent. “Awaiting approval after a new risk review” preserves non-approval/pause but introduces a small sequencing nuance versus a review still pending. |
| `qwen2.5-coder:7b` | 4.68 GB | 6/6 | 6/6 | 4.80 s (4.56 s) | 299 ms | Exact attribution and status; also explicitly retained that no full name/title was supplied. |
| `hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M` | 1.56 GB | 6/6 per run | 6/6 then 5/6 | 2.05 s / 2.67 s | 139 / 173 ms | Two runs differed on uncertain-delivery attribution: one retained Ravi; the other dropped Ravi while preserving uncertainty. |

The literal-date scorer accepts “18 April” and “April 18”. The approval check treats equivalent “awaits approval” language as still unapproved and records the changed review sequence as a human-review note rather than a hard failure. The corrected scoring was applied to the stored raw outputs; evidence receipts include `scorer_version=librarian-synthetic-semantic-v2`.

## Holdout cases

| Model | Parse | Semantic checks | Median wall | Direct review |
|---|---:|---:|---:|---|
| `gemma4:e4b-it-qat` | 4/4 | 4/4 | 3.16 s | Preserved Inez’s $480 estimate as not ordered; assigned reopen only to XR-71 while XR-17 remained closed; kept 18 minutes as a duration without inventing a departure time; retained Omar’s tentative attribution and Kit’s non-confirmation. |
| `qwen2.5-coder:7b` | 4/4 | 4/4 | 5.39 s | Preserved the same four distinctions and actors. |
| `hf.co/ibm-granite/granite-4.2-3b-GGUF:Q4_K_M` | 3/4 | 3/4 | 2.50 s | FACTS correctly distinguished the tickets and actor, but TERMS repeated “reopen” until only three unique terms remained. The production parser rejects it because it requires four unique terms. A production retry may recover; this single comparative request did not retry. |
| `hf.co/LiquidAI/LFM3-1.7B-GGUF:Q4_K_M` | 4/4 | 4/4 | 1.81 s | Preserved all four relationships and amounts in this set. The primary cross-source leak remains the deciding quality defect. |
| `hf.co/unsloth/Qwen3.5-4B-GGUF:Q4_K_M` | 4/4 | 4/4 | 5.35 s | Preserved all actors, identifiers, states, uncertainty and numeric units. Search terms were semantically acceptable on these cases, but latency was slower than Gemma. |

## Selection and live configuration

Gemma remains the working Librarian model. It passed all ten parsed/semantic cases and was faster than Qwen2.5-Coder on the holdout (3.16 s versus 5.39 s median). Qwen3.5 also passed all ten FACTS/parser checks, but its primary search terms leaked the synthetic context (`online` and the fixture key) and it was slower than Gemma on both sets (5.43 s primary and 5.35 s holdout median, versus 3.11 s and 3.16 s). Thus it does not beat Gemma on search-term quality and timing. LFM3 is much smaller and faster (1.10 GB; 1.81 s holdout median), but scored 5/6 primary and 4/4 holdout (9/10 total) because it imported a later synthetic “online” fact into target FACTS. Granite is smaller and faster but had a strict parser failure on one holdout response; MiniCPM omitted a name attribution on one of two primary runs. No live schedule fields were changed during the Qwen3.5 comparison. This remains a provisional local choice from short synthetic tasks, not a broad model benchmark.

The authenticated schedule route was read, updated, and read back. Only `model` changed from `qwen2.5:7b` (not installed) to `gemma4:e4b-it-qat`. Preserved fields: `enabled=false`, `start_time=02:00`, `duration_minutes=240`, `pruning_enabled=true`, and `run_if_launched_in_window=true`. The schedule remains paused. No global/default or unrelated role model changed.

The coordinator then verified the ordinary installed-daemon path with the selected model in an isolated profile: one synthetic turn was accepted, one memory was described through the scheduler and local Ollama, and the saved description persisted after daemon restart. The receipt is [librarian-live-daemon.json](evidence/librarian-live-daemon.json). It contains only a synthetic `Mira` / `QA-417` fixture. A separate scheduled-window run launched automatically in its active window, without a manual run-now request, and persisted all three synthetic descriptions across daemon restart. Keyword search returned the synthetic ticket first. [Scheduled-window/search receipt](evidence/librarian-scheduled-window.json). The loopback observer recorded warm-up and schema-constrained requests and the model returned by Ollama. [Observed request envelopes](evidence/librarian-loopback-envelope.json)

## Evidence receipts

All receipts are synthetic and contain no user memory data:

- Primary: `evidence/20261202T181446Z-hf.co_openbmb_MiniCPM5-2B-GGUF_Q4_K_M.json`, `evidence/20261202T181531Z-hf.co_openbmb_MiniCPM5-2B-GGUF_Q4_K_M.json`, `evidence/20261202T181856Z-hf.co_ibm-granite_granite-4.2-3b-GGUF_Q4_K_M.json`, `evidence/20261202T181942Z-gemma4_e4b-it-qat.json`, `evidence/20261202T182142Z-qwen2.5-coder_7b.json`, `evidence/20261202T183427Z-hf.co_LiquidAI_LFM3-1.7B-GGUF_Q4_K_M.json`, and `evidence/20261202T185206Z-hf.co_unsloth_Qwen3.5-4B-GGUF_Q4_K_M.json`.
- Holdout: `evidence/20261202T182303Z-hf.co_ibm-granite_granite-4.2-3b-GGUF_Q4_K_M.json`, `evidence/20261202T182351Z-qwen2.5-coder_7b.json`, `evidence/20261202T182420Z-gemma4_e4b-it-qat.json`, `evidence/20261202T183454Z-hf.co_LiquidAI_LFM3-1.7B-GGUF_Q4_K_M.json`, and `evidence/20261202T185252Z-hf.co_unsloth_Qwen3.5-4B-GGUF_Q4_K_M.json`.

One Mac, 16 GiB unified memory; models ran serially. Peak comparison runs began at normal memory pressure and ended with no Ollama resident model. No external endpoint, real provider, user memory content, or remote device was used.

The final loopback inventory contains the same three tags found before testing. The temporary Granite, LFM3 and Qwen3.5 downloads were removed after their results were recorded. The authenticated readback includes the selected Gemma digest and schedule settings. [Installed model and settings](evidence/librarian-installed-selection.json)

## Checking which backend actually answered

The pre-fix candidate warmed the selected Gemma model, then allowed Apple Foundation Models to answer first. The daemon log and the observed Ollama request identify this mismatch. The six Hugging Face candidates were also compared with the available Apple backend under its production labelled-text protocol. The Apple backend generated a parseable answer for all ten cases. It omitted the date in one response and the absence of a departure time in another, for eight factually complete responses. Its median latency was 1.72 seconds. [Pre-fix routing receipt](evidence/librarian-candidate-routing-before.json) · [Apple comparison](evidence/apple-fm-librarian-eval.json)

The corrected candidate used the saved Gemma model through the normal Run Now path. A separate startup inside a disposable schedule window produced one observed warm-up and three structured responses from Gemma. All three fact checks survived restart and the expected ticket ranked first in Brain search. The operator’s actual nightly schedule was paused throughout. [Manual run](evidence/librarian-candidate-run-now.json) · [Scheduled run](evidence/librarian-candidate-scheduled.json)
