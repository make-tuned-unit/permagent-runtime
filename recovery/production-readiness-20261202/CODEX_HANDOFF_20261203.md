# Codex Handoff — 2026-12-03

This handoff records the starting state at `38ea150fd`. The [release assessment](RELEASE.md) tracks the completed follow-up and remaining gates. The [native regression receipt](agent-stress/native-regressions-20261203.json) records the requested core and daemon runs.

Resuming from Codex session `01a2375e-52f8-7ee1-b5cc-447f71b76f2d` (stopped at `2026-12-03T02:34:25Z` on usage limit).

## Active Worktree & Branch
- **Worktree**: `/Users/j/Developer/permagent-runtime/.codex-worktrees/dogfood-20261201`
- **Branch**: `app/dogfood-20261201`
- **HEAD**: `38ea150fd` (`docs(qa): record isolated native bundle review`)

## Uncommitted Changes in Worktree
1. `crates/goose/src/agents/platform_extensions/developer/verify.rs` (2 targeted fixes made during handoff):
   - Added `Serialize` to `#[derive(...)]` on `VerificationObservation` (line 72), fixing the `E0277` compile failure in `orchestrator.rs:54032` (`native_completion_requires_authoritative_nonvacuous_unchanged_genuine_check`) that stopped Codex's final `cargo test --no-run`.
   - Added `(allow file-read* (subpath {scratch}))` in `guard_completion_sandbox_profile` (line 4193, using the previously unused `scratch` binding from line 4168), fixing `guard_completion_sandbox_writes_only_scratch_and_candidate_files` when `TMPDIR` is inside an isolated `HOME` (as in `/private/tmp/permagent-current-native-tests.py`).
2. `recovery/production-readiness-20261202/RELEASE.md`:
   - Updated Desktop install gate with local Developer ID availability / unconfigured notarization & updater signing note.
   - Updated Browser, Home, and Calendar with the real local Z-Image Turbo MFlux neural draft receipt (`1200x627`, 128 s, byte-identical after restart).
3. `recovery/production-readiness-20261202/release-workflow-checks.json`:
   - Added `calendarImageService.actualNeuralDraft` and `signingPreflight`. Validated as clean JSON.
4. `recovery/production-readiness-20261202/agent-stress/claude-roadmap-local-ollama.py`:
   - Upgraded offline Guard fixture with `normalize_label` wheel behavior, `test_fixture_wheelhouse.py`, and stricter AST assertions. Validated with `py_compile`.
5. Untracked: `ui/command-center/pnpm-lock.yaml` (from Dec 2 13:24 — decide whether to remove or keep).

## Verification Status
- `permagent` lib test binary built cleanly (`permagent-d1089ada1a8bac1e`) with `/private/tmp/permagent-verified-goal-cargo test --locked --offline -j 1 -p permagent --lib --no-default-features --features rustls-tls --no-run`.
- `python3 /private/tmp/permagent-current-native-tests.py core` **passed 100% (exit 0, all 16 groups / 110 tests)**:
  - `config::base` (1), `config::extensions` (1), `config::gmail_oauth` (6), `config::declarative_providers` (1), `goal_engine` (2), `guard_completion_` (3), `guard_native_test_command_` (2), `native_completion_requires_authoritative_nonvacuous` (1), `native_completion_receipt_rejects_stale` (1), `native_exit_code_from_summary` (1), `forecaster` (7), `grow_media::` (42), `council::debate` (18), `council::preparation` (7), `growth::sweep` (17).
  - Receipt written to `/private/tmp/permagent-verified-core-test-summary.json`.
- `permagentd` test binary is not yet built in `/private/tmp/permagent-verified-goal-target/debug/deps` (`permagent-current-native-tests.py daemon` reported `No matching Rust test binary`).

## Immediate Next Steps for Codex
1. **Build & run the daemon Rust regression suite**:
   - Build `permagentd` test binary (`cargo test --locked --offline -j 1 -p permagent-server --no-run` or matching package) and run `python3 /private/tmp/permagent-current-native-tests.py daemon`.
2. **Commit the clean `verify.rs` fixes + release evidence updates** (`RELEASE.md`, `release-workflow-checks.json`, `claude-roadmap-local-ollama.py`), and dispose of or ignore untracked `ui/command-center/pnpm-lock.yaml`.
3. **Continue the remaining locally-actionable release work** from `RELEASE.md`:
   - **Whole-profile backup/restore** (where Codex was reading `crates/goose/src/backup.rs` and `ui/command-center/src/components/settings/BackupsSection.tsx` right before stopping): include attachment bytes and configuration in whole-profile recovery.
   - **Native desktop browser bridge acceptance** (`agent-stress/native-desktop-bridge-acceptance-20261202-v1.md`): verify `POST /api/browser/navigate` and `POST /api/browser/content/read` through an attached frontend `/events` listener (or focused WKWebView harness using real `get_page_content`).
   - **Local model-authored Guard / Forecaster reliability**: re-run `claude-roadmap-local-ollama.py` and get a verified model-authored repair / Forecaster tool execution.
   - **Check `world_focus` subagent thread**: `/root/world_focus` aborted with `usage_limit_exceeded` right at `2026-12-03T02:34:25Z` — check if any World focus work remains uncommitted or unmerged.

## External Release Gates (Require Signing / Hardware / Live Accounts)
- Signed DMG + updater signing + notarization + Gatekeeper on a clean Mac
- Controlled live social account (OAuth, scheduled delivery, published link)
- Physical cross-owner Agora & split-model runs on separate devices
- iPhone/Watch hardware validation (`devicectl` had 0 connected devices)
