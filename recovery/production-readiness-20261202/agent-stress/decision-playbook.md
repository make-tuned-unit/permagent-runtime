# Decision Playbook synthetic acceptance

## Result

Passed on candidate daemon SHA256 `f90db5af061c6e6b16aff38e85489cb417d899f855daf6d9e1dbbc1e6de4221a` using an isolated disposable profile, project, and loopback Ollama-API-compatible HTTP stub. This is not an installed Ollama service. The normal Playbook timer was enabled at its 60 second minimum. The stub returned a canned deterministic hint grounded in both synthetic choices; this verifies request routing, parsing, attribution, persistence, and restart behavior, not language-model quality.

The daemon sent one actual `/v1/chat/completions` generation request through the Ollama provider adapter to the local stub. Its captured prompt contained both answered decisions. The canned response became a `permagent.playbook` memory scoped to the synthetic project slug and citing both decision IDs. After a daemon restart against the same profile, the memory retained the same ID and text, remained unique, and the completion request count stayed at one.

## Fixture boundaries

The project was created through `POST /api/projects`. The candidate has no ordinary decision-creation route, so the harness inserted exactly two benign choice rows directly into the disposable `spectral/permagent.db`; both answers then went through the owner-token `POST /api/decisions/{id}/answer` endpoint. The harness records no token. The daemon ran under the existing Seatbelt policy with access to only its own HTTP listener and the fixture's loopback model port; external destinations were denied. The profile and temporary project were removed after the run.

This fixture uses a deterministic OpenAI-compatible HTTP response served locally through the Ollama adapter. It does not assess Gemma or another model, verify the quality of inferred preferences, exercise ordinary user decision creation, or validate product UI controls. Those are outside this acceptance result.

## Evidence

- [`decision-playbook-loopback.py`](decision-playbook-loopback.py) — reproducible, disposable, loopback-confined harness.
- [`decision-playbook-loopback.receipt.json`](decision-playbook-loopback.receipt.json) — sanitized successful run receipt with captured prompt excerpt, memory readback, restart comparison, daemon hash, and log hash.
- [`decision-playbook-loopback-paid-provider-refusal.json`](decision-playbook-loopback-paid-provider-refusal.json) — initial diagnostic: the paid OpenAI provider correctly refused an unpriced synthetic model before a model request. This led to using the local Ollama adapter for the successful bounded run.
- [`decision-playbook-loopback-preflight-failure.json`](decision-playbook-loopback-preflight-failure.json) — harness-only preflight diagnostic from an early `/status` JSON parse assumption; `/status` is plain text with HTTP 200. The harness now accepts the documented response.

The harness was syntax-checked with Python 3 before execution. Successful fixture result: one generation request, one project-scoped memory before and after restart, no duplicate memory, no repeated generation request.
