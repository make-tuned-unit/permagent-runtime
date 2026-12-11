# Local Laya runtime

These scripts provision the pinned English Laya checkpoint and expose it over a foreground-only loopback HTTP server. They do not install a system Python, register an autostart service, call a hosted model, or run inference during setup.

The default Laya integration mode is off. `PERMAGENT_LAYA_MODE=shadow` opts the harness into sending eligible decisions to the local endpoint for comparison; it does not authorize model dispatch or replace the existing route. Automatic application remains a separate policy decision and requires a published decision-time inventory, at least two graduated local candidates that can actually use tools, and an honest record of unknown context. A local Laya proposal is not evidence that a route is qualified.

## Provision and inspect

Run from the harness checkout:

```sh
scripts/local-laya/setup.sh
scripts/local-laya/status.sh
```

`setup.sh` prefers `/opt/homebrew/opt/python@3.12/bin/python3.12` when uv accepts it and otherwise uses `uv python find 3.12`. It records the selected venv interpreter and version. The environment, uv cache, Hugging Face cache, model, manifest, and logs default to `/Volumes/PermagentBuilds/permagent/local-models/laya`; set `PERMAGENT_LAYA_HOME` to move that tree.

The Python requirements are hash-locked in `requirements.lock`, including the Laya source commit `4ac226d5ee88ed6df8db288a05c766d7a34ee682`. Setup downloads only the English checkpoint files the pinned loader uses from `convaiinnovations/laya` at revision `55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851`: its config, safetensors weights, tokenizer, and encoder. It writes per-file SHA-256 digests and exact revisions to `manifest.json`. A rerun reuses a valid Python 3.12 venv and the external uv/Hugging Face caches. Setup may use the network for pinned public packages and checkpoint files; serving is configured offline after provisioning.

`status.sh` checks the dependency-lock hash, verifies every manifest-listed runtime file, and makes a read-only health request if a server is already listening. It does not load the model or send a decision request. Provisioning and package-import checks do not constitute a model smoke test, routing-quality validation, or proof that MPS is in use.

## Start explicitly

After the host has capacity for model loading, run this in a foreground terminal:

```sh
scripts/local-laya/serve.sh
```

The server binds only `127.0.0.1:8000` by default. It remaps the explicit `english` alias to the local checkpoint path and verifies the manifest digests before loading model files. It sets Hugging Face and Transformers offline mode, limits the router to one resident checkpoint and one concurrent request, sets PyTorch threads to 2, and disables preload. It requests MPS by default; choose `cpu` for a CPU-only trial with `PERMAGENT_LAYA_DEVICE=cpu scripts/local-laya/serve.sh`. Only `cpu` and `mps` are accepted, and the default remains `mps`. Upstream may fall back to CPU if MPS is unavailable; inspect `/health` for the device actually used after a model request. The server remains in the foreground and exits with the terminal; no daemon or startup item is installed.

Before evaluating shadow decisions, run the manual, loopback-only protocol/inference smoke from another terminal:

```sh
python3 scripts/local-laya/smoke.py
```

It checks health, submits one fixed typed-choice fixture pinned to `english`, then checks health again and prints JSON with elapsed time, the actual routing alias, choice probabilities, abstention-gate diagnostics, token/truncation usage, and available device details. Its bounded request timeout defaults to 120 seconds to allow a cold first model load; it sends no provider API requests and refuses DNS names, non-loopback addresses, proxies, and redirects. A successful smoke only confirms the HTTP/inference protocol and observed diagnostics. It does not test routing quality, calibration, cost savings, or production task correctness. The foreground server uses `LAYA_PRELOAD=0`, while the harness shadow request timeout defaults to 1500 ms, so this manual smoke also warms the model before short-timeout shadow evaluation.

Observed on this host on 2026-10-15: the cold checkpoint load on the external-volume-backed setup exceeded the smoke's 120-second deadline. Health still showed no loaded checkpoint at that timeout, then showed the checkpoint on MPS roughly seven minutes after the first request. A later request received `503` while the server's single admission slot remained occupied. This does not establish an MPS deadlock: a client disconnect may have no Uvicorn access-log entry, and the `503` only indicates that the slot was busy. After selecting CPU explicitly, one warm protocol/inference smoke completed in 0.415 seconds. For this host, `PERMAGENT_LAYA_DEVICE=cpu scripts/local-laya/serve.sh` is the validated path; the script default remains MPS. The smoke's reported answer confidence was 0.6148 at threshold 0.0, which is one observed output, not calibration or routing-quality evidence.

The HTTP server is not an automatic router. The harness client supplies explicit requests and enforces its own timeout, length, diagnostics, eligibility-label, and confidence checks. In shadow mode, failures or abstentions leave the already selected route unchanged. The local endpoint supplies routing signal only; this setup does not establish quality, calibration, cost savings, or suitability for unattended tool execution. Evaluate against held-out tasks and qualified alternatives before changing policy.

Operational limits are intentionally conservative: only the `english` checkpoint is provisioned; `max_loaded=1`, `max_concurrent=1`, and two CPU threads; the English model should not be trusted on unsupported scripts or incomplete decision context. The caller must report missing context instead of treating it as known. Do not expose this unauthenticated local endpoint on a network interface.
