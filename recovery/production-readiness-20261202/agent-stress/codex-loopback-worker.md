# Codex overnight worker compatibility check

## Source configuration

- The default Codex worker is configured in [agent_identity.rs](../../../crates/goose/src/config/agent_identity.rs#L900) as `bin: codex` with `exec --approve-for-me -s workspace-write {prompt}` and subscription billing.
- Goal CLI lookup uses `GOOSE_SEARCH_PATHS` plus built-in Homebrew, mise, npm and conventional paths. The launched child inherits its environment and gets the isolated goal worktree as cwd: [goal_engine.rs](../../../crates/goose/src/agents/platform_extensions/goal_engine.rs#L3440).
- `CODEX_COMMAND` is the interactive Codex provider setting; goal workers use the independent `agent.yaml` roster command/args. The per-project goal-context MCP bridge is intentionally not attached to Codex because its configuration is considered machine-global: [goal_context_mcp.rs](../../../crates/goose/src/agents/platform_extensions/goal_context_mcp.rs#L68).

## Installed CLI result

The installed CLI package is `@openai/codex` 0.173.0. Its top-level and `exec` help says `--approve-for-me` routes approvals through automatic review using the `workspace-write` sandbox. A real invocation of the prior shipped flags, `codex exec --approve-for-me -s workspace-write <prompt>`, exits 2 with `--approve-for-me` incompatible with `--sandbox`.

The scoped source fix removes only explicit `-s workspace-write` from the default args. A narrow in-memory config migration changes saved profiles only when the Codex bin and argument vector exactly match that former shipped default; custom bin/argument vectors are preserved. Capability reporting treats `--approve-for-me` as both review-gated and workspace-write sandboxed. A focused regression test pins that migration and custom-args preservation.

## Local provider attempt

I launched the actual installed native CLI under macOS Seatbelt with a fresh `/private/tmp` `HOME`/`CODEX_HOME`, a mode-0600 Codex config pointing at one deterministic OpenAI Responses-compatible loopback server, a dummy fixture-only API key, and a synthetic git project. The sandbox denied all external networking and allowed outbound only to the mock port. No scanner, real account, user config, key, repo, or project was read or changed.

The exact corrected `codex exec --approve-for-me <prompt>` flags passed argument parsing, but the client failed before contacting the mock with `thread/start: ... Failed to synchronize managed preferences (code -32600)`. The mock received zero requests, and the disposable repo stayed clean. `codex doctor --json` on the fixture home reported the fixture provider selected; its default update check attempted a GitHub probe, which Seatbelt denied. I disabled `check_for_update_on_startup` in the final fixture retry; the managed-preferences error persisted. No external request escaped.

Receipt: [codex-loopback-worker-receipt.json](codex-loopback-worker-receipt.json). The scratch profiles were disposable and are not retained.

## Acceptance limit

The candidate’s default argument conflict is fixed in source, but this host did not provide enough evidence for a positive Codex model completion or local file edit. The CLI start failure occurs before the provider request and appears to require a host managed-preferences service outside the disposable fixture. Keep the real overnight Codex worker acceptance boundary open until the exact corrected command reaches a deterministic local provider in a supported host configuration. No Codex CLI settings or managed preferences were changed.
