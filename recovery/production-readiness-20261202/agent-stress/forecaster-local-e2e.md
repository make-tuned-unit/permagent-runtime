# Forecaster ordinary Chat stress check

## Scope and source fix

All runs use a disposable `PERMAGENT_PATH_ROOT`, a synthetic project, and generated series only. The daemon sandbox denied external network egress; the live-model runs allowed only loopback Ollama, and the deterministic run allowed only its in-process loopback provider plus the daemon port. No collector, external market source, account, remote TimesFM host, or operator setting was used.

`forecaster_forecast` requires `series_id`, but `forecaster_series` previously omitted it while its description told the model to get the ID from that listing. The candidate change in `crates/goose/src/agents/platform_extensions/forecaster.rs` prints the exact ID in each listing row, documents that contract, and adds a rendering regression assertion. The parent compiled the fixed candidate used below; this worker did not run Cargo.

## Model-authored Chat results

Candidate daemon SHA-256: `5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3`.

The first real run used installed `gemma4:e4b-it-qat` with the ordinary default set of 33 extensions. It was rejected by provider context checks at an estimated 35,200 prompt tokens against the 32,768-token app window; no Forecaster calls or forecast rows were made. Receipt: [forecaster-live-20261202.json](forecaster-live-20261202.json).

The bounded MiniCPM5 run used the same candidate, a 16,384-token per-session context, and removed the other 32 extensions through `/agent/remove_extension` before Chat. Ollama reported the model supports tools and a trained context of 131,072; the actual request was 10,262 prompt tokens. It returned empty/truncated `length` responses, retried, and never emitted a terminal Chat event before the 240-second stream deadline. There were no Forecaster calls or saved forecasts. The harness stopped MiniCPM5; `ollama ps` was empty after release. Receipt: [forecaster-minicpm-bounded-20261202.json](forecaster-minicpm-bounded-20261202.json).

These are failed model-authored acceptances. They do not establish model quality or that either model can produce the answer reliably.

## Advertised tool-discovery and deterministic product check

The product’s ordinary interactive session was `goose_mode=auto`, `session_type=user`. Source inspection explains why an early attempt sent only three `platform__*` tools to Ollama: Auto chat intentionally tiers tools. Keeping only Forecast hid the `Extension Manager` discovery tools; `/agent/tools` returns the available catalog, not necessarily the smaller set in each provider request. The correct ordinary path retains `Extension Manager` and Forecast, then discovers and enables deferred tools.

A bounded in-process loopback Ollama-protocol fixture exercised that actual product path without loading any model. In each Auto-mode session it requested only tools advertised in that step:

1. `extensionmanager__find_tools` returned the deferred Forecaster tool names.
2. `extensionmanager__enable_tools` enabled the exact listed `forecaster_series` and `forecaster_forecast` schemas.
3. The provider then advertised and called `forecaster_series` followed by `forecaster_forecast` with the UUID returned by the series listing.

For the 210-point synthetic series, the daemon created a seven-step ETS forecast row; the tool output reported point `677`, 80% range `678–679`, and ETS, with 8/8 backtest wins and MASE 0.144. The deterministic assistant response quoted the actual tool output and explicitly says it is not model-authored. For the 40-point series, the actual tool refused (`40 of 180 points`) and wrote no forecast row. The positive session text and forecast receipt remained readable after the fixture daemon restarted; the short-history session was read before restart, not re-read afterward.

This is product dispatch/persistence coverage only; it is not a substitute for the failed model-authored check. The completed disposable run is at `/private/tmp/permagent-forecaster-runs/forecaster-7m2onjds`. Its standalone JSON was overwritten by a later safety preflight that stopped when `/private/tmp` fell below the harness’s 1 GiB reserve. The evidence JSON [forecaster-discovery-reconstructed-20261202.json](forecaster-discovery-reconstructed-20261202.json) was reconstructed from that completed run’s isolated SQLite messages, series, and forecast rows plus daemon access logs. The concise provider tool-name stages were observed in the successful fixture output; the raw request bodies were not retained and are omitted. The later aborted attempt is preserved as [forecaster-discovery-disk-preflight-20261202.json](forecaster-discovery-disk-preflight-20261202.json); it did not start a daemon or model.

## Reproduction

Real model attempt (one model slot; already completed):

```sh
python3 recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py \
  --daemon /private/tmp/permagent-agent-validation/permagentd \
  --launcher /private/tmp/permagent-agent-validation/launch \
  --expected-sha256 5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3 \
  --output recovery/production-readiness-20261202/agent-stress/forecaster-minicpm-bounded-20261202.json \
  --cases both --model hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M
```

Deterministic advertised-tool check (no inference):

```sh
python3 recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py \
  --daemon /private/tmp/permagent-agent-validation/permagentd \
  --launcher /private/tmp/permagent-agent-validation/launch \
  --expected-sha256 5581a906c946eb030377d0aacd0446dbe223d6bef60736173c7e566b84cdefc3 \
  --output recovery/production-readiness-20261202/agent-stress/forecaster-discovery-final-20261202.json \
  --cases both --deterministic-fixture
```

`python3 -m py_compile recovery/production-readiness-20261202/agent-stress/forecaster-local-e2e.py` passed. The deterministic fixture passed both cases before the later disk preflight. The parent owns Rust tests and final integration validation.
