# Shared spend governor isolated-source test run

This is a leaf-level `rustc --test` validation of the current `spend_governor.rs` source, not a Cargo build and not final runtime/integration acceptance.

- Worktree: `/Users/j/Documents/dev/permagent-worktrees/harness-fix-20260928`
- Test wrapper: `/tmp/permagent-spend-isolated-current.rs` (SHA-256 `1152143da25fc6991cf991ee0aed92076b22c76bb65087ff4f34035e48545eda`)
- Source: `crates/goose/src/cost_router/spend_governor.rs`
- `rustc --edition=2021 --test` linked cached `.rlib`s from `/Volumes/PermagentBuilds/permagent/targets/harness-fix-20260928/debug/deps`; no dependency rebuild was requested.
- Run: `/tmp/permagent-spend-isolated-current-tests --test-threads=1`
- Result: 16 passed, 0 failed, 1 ignored (the ignored helper is spawned explicitly by the two OS-process tests).
- Test binary SHA-256: `117f7188d5d48702bdb3c648b70b0d23f7d2789755896f4bed73384c195bcac9`

Included regressions cover separate OS processes racing near a cap, a killed process retaining its unsettled hold across restart, durable run-stop latching, atomic dispatch-reserve refusal, retry extension behavior, restart/settlement, and SQLite initialization contention. This isolated compile does not validate crate-level integration, provider adapters, eval runner behavior, or nested executor tests.
