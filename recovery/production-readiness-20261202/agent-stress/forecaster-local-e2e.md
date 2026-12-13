# Forecaster ordinary Chat stress check

## Scope and source fix

All runs use a disposable `PERMAGENT_PATH_ROOT`, a synthetic project, and generated series only. The daemon sandbox denied external network egress; the live-model runs allowed only loopback Ollama, and the deterministic run allowed only its in-process loopback provider plus the daemon port. No collector, external market source, account, remote TimesFM host, or operator setting was used.

`forecaster_forecast` requires `series_id`, but `forecaster_series` previously omitted it while its description told the model to get the ID from that listing. The candidate change in `crates/goose/src/agents/platform_extensions/forecaster.rs` prints the exact ID in each listing row, documents that contract, and adds a rendering regression assertion. The parent compiled the fixed candidate used below; this worker did not run Cargo.

## Model-authored Chat results

Candidate daemon SHA-256: `5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3`.

The first real run used installed `gemma4:e4b-it-qat` with the ordinary default set of 33 extensions. It was rejected by provider context checks at an estimated 35,200 prompt tokens against the 32,768-token app window; no Forecaster calls or forecast rows were made. Receipt: [forecaster-live-20261202.json](forecaster-live-20261202.json).

The bounded MiniCPM5 run used the same candidate, a 16,384-token per-session context, and removed the other 32 extensions through `/agent/remove_extension` before Chat. Ollama reported the model supports tools and a trained context of 131,072; the actual request was 10,262 prompt tokens. It returned empty/truncated `length` responses, retried, and never emitted a terminal Chat event before the 240-second stream deadline. There were no Forecaster calls or saved forecasts. The harness stopped MiniCPM5; `ollama ps` was empty after release. Receipt: [forecaster-minicpm-bounded-20261202.json](forecaster-minicpm-bounded-20261202.json).

These are failed model-authored acceptances. They do not establish model quality or that either model can produce the answer reliably.

One additional bounded run used the same MiniCPM5 build, this time retaining the actual advertised `Extension Manager` discovery extension alongside Forecast in ordinary Auto mode. Granite 4.2 3B was not installed, so this already-installed tool-capable 2.52B Q4 model was used without downloads. The session requested 16,384 tokens and the model reports 131,072 trained context; while resident, `ollama ps` reported a 32,768-token runner context. The isolated daemon log shows five `extensionmanager__find_tools` and two `extensionmanager__search_available_extensions` calls, with counted prompt tokens growing from 11,510 to 23,055. It did not reach `forecaster_series` or `forecaster_forecast`, and no terminal Chat event arrived within 240 seconds. The harness stopped the model and `ollama ps` was empty afterward. This is a failed Auto-mode model acceptance and also leaves a context-size mismatch to investigate; no model-authored forecast was produced. The receipt [forecaster-minicpm-autodiscovery-20261202.json](forecaster-minicpm-autodiscovery-20261202.json) labels the runner/log observations as reconstructed; raw provider prompt bodies were not retained.

A focused real Chat attempt used installed `qwen2.5-coder:7b` (7.6B, Q4_K_M, native tools capability; 32,768 trained context) after checking 77% free memory and 33 GiB free disk. It set `text_chat_tool_allowlist` to exactly `forecaster_series` and `forecaster_forecast` via `/config/upsert` in the disposable profile, verified config readback, and removed every session extension except Forecast, including Extension Manager. Auto mode and the session’s 16,384-token context were confirmed. Both model-authored turns completed, but returned fenced JSON mentioning `forecaster_series` instead of executable tool calls. The durable conversation has zero tool-call events, no forecast row, and no short-history refusal. The model was stopped and the resident model list was empty afterward. This acceptance failed. The session inventory contained the Forecaster tools, but raw Ollama request bodies were not retained, so the receipt does not claim a captured provider schema list. See [forecaster-qwen-focused-20261202.json](forecaster-qwen-focused-20261202.json).

## December 3 model-authored Chat acceptance

Gemma 4 E4B QAT executed the series listing and forecast through the ordinary Chat API. The first focused run saved the seven-step forecast and gave the correct short-history refusal. Its final growth-series answer omitted the requested figures. The short-history answer used eligibility information from the real series listing and did not attempt a forecast.

A second run explicitly asked for the figures in the final answer and asked Chat to try the short-history forecast. The isolated daemon requested reasoning effort `none`. Each assistant independently selected the listed series ID and invoked the forecast tool. The growth-series session saved one seven-step ETS forecast and reported the day-seven point of 677 and bounds of 678 and 679. The short-series assistant reported 40 observations against the required 180, after the forecast tool refused it. The short series had zero forecast rows. The growth-series answer and its single row survived a daemon restart. Both terminal events named the local model and reported zero provider cost. The model was unloaded after the run. [Machine receipt](forecaster-gemma-focused-20261203.json)

The seventh-step database values were 677.366275 for the point, 678.287198 for p10 and 679.070697 for p90. The reported lower bound exceeds the point even before rounding. The ETS implementation adds signed one-step residual quantiles, scaled by the square root of the horizon, to the unadjusted point. Here both residual quantiles were positive, approximately 0.348076 and 0.644211. The model faithfully reported the tool values. This acceptance measured model dispatch, answer fidelity and persistence. Forecast calibration on held-out series remains unmeasured. [Residual interval calculation](../../../crates/goose/src/forecaster/baseline.rs)

A repeat on the rebuilt daemon `177f9e40` again saved one seven-step forecast, reported the exact numbers, and preserved them across restart. Its short-history reply gave the correct 40-versus-180 refusal using only the listing. Gemma skipped the requested forecast call, so the strict dispatch rubric failed on the repeat. [Rebuilt candidate receipt](forecaster-gemma-repeat-20261203.json)

The run used a temporary profile with the Forecaster tools explicitly allowed. It covers two synthetic series on one machine. An additional Auto-discovery run on the rebuilt daemon retained all 33 stock session extensions and the default tool allowlist. Its catalog contained 175 tools. The daemon counted 36,350 prompt tokens for the initial request in a 32,768-token session and reported an oversized prompt after compaction. Chat ended with zero tool calls and zero forecast rows. The same harness reproduces this case with `--cases forecast-only --default-discovery --model gemma4:e4b-it-qat`. [Stock Auto-discovery receipt](forecaster-gemma-default-discovery-20261203.json)

```sh
python3 recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py \
  --daemon /private/tmp/permagent-verified-goal-target/debug/permagentd \
  --launcher /private/tmp/permagent-20261202-verified-goal-candidate \
  --expected-sha256 bf2a2f9c8a6b36cea455b099d0377ccde9842ae51a7a41070d2d510eba116f51 \
  --output /private/tmp/forecaster-local-result.json \
  --cases both --focused-real-chat --model gemma4:e4b-it-qat
```

## Advertised tool-discovery and deterministic product check

The product’s ordinary interactive session was `goose_mode=auto`, `session_type=user`. Source inspection explains why an early attempt sent only three `platform__*` tools to Ollama: Auto chat intentionally tiers tools. Keeping only Forecast hid the `Extension Manager` discovery tools; `/agent/tools` returns the available catalog, not necessarily the smaller set in each provider request. The correct ordinary path retains `Extension Manager` and Forecast, then discovers and enables deferred tools.

A bounded in-process loopback Ollama-protocol fixture exercised that actual product path without loading any model. Its updated fixture parses the series ID from the real `forecaster_series` tool result; it does not inject a preselected ID. In each Auto-mode session it requested only tools advertised in that step:

1. `extensionmanager__find_tools` returned the deferred Forecaster tool names.
2. `extensionmanager__enable_tools` enabled the exact listed `forecaster_series` and `forecaster_forecast` schemas.
3. The provider then advertised and called `forecaster_series` followed by `forecaster_forecast` with the UUID returned by the series listing.

For the 210-point synthetic series, the daemon created a seven-step ETS forecast row; the tool output reported point `677`, 80% range `678–679`, and ETS, with 8/8 backtest wins and MASE 0.144. The deterministic assistant response quoted the actual tool output and explicitly says it is not model-authored. For the 40-point series, the actual tool refused (`40 of 180 points`) and wrote no forecast row. The positive session text and forecast receipt remained readable after the fixture daemon restarted. The complete machine receipt is [forecaster-deterministic-final-20261202.json](forecaster-deterministic-final-20261202.json); it records successful advertised discovery and enable, exact list-ID-to-forecast handoff, short-history refusal without a forecast row, and persisted positive-session result after daemon restart.

This is deterministic product dispatch/persistence coverage only; it does not substitute for the failed model-authored check. The earlier reconstructed receipt is retained as historical evidence; the new full machine receipt supersedes it for reproducibility and acceptance details. The later disk preflight receipt remains an aborted run that did not start a daemon or model.

## Reproduction

Real model attempt (one model slot; already completed):

```sh
python3 recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py \
  --daemon /private/tmp/permagent-agent-validation/permagentd \
  --launcher /private/tmp/permagent-agent-validation/launch \
  --expected-sha256 5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3 \
  --output recovery/production-readiness-20261202/agent-stress/forecaster-minicpm-autodiscovery-20261202.json \
  --cases forecast-only --model hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M
```

Deterministic advertised-tool check (no inference):

```sh
python3 recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py \
  --daemon /private/tmp/permagent-agent-validation/permagentd \
  --launcher /private/tmp/permagent-agent-validation/launch \
  --expected-sha256 5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3 \
  --output recovery/production-readiness-20261202/agent-stress/forecaster-deterministic-final-20261202.json \
  --cases both --deterministic-fixture
```

Focused model attempt (already completed; failed without tool events):

```sh
python3 recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py \
  --daemon /private/tmp/permagent-agent-validation/permagentd \
  --launcher /private/tmp/permagent-agent-validation/launch \
  --expected-sha256 5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3 \
  --output recovery/production-readiness-20261202/agent-stress/forecaster-qwen-focused-20261202.json \
  --cases both --focused-real-chat --model qwen2.5-coder:7b
```

`python3 -m py_compile recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py` passed. The fresh deterministic fixture passed both cases; the two real-model focused/default attempts did not produce model-owned Forecaster events. The parent owns Rust tests and final integration validation.
