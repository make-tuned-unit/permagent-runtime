//! Stress scenarios: git_steward. The sweep loop lives in the `permagentd` BIN
//! crate (`steward_sweep.rs`, not in the lib), so its scenarios are compiled
//! into the bin's test binary from `steward_bin.rs` via a `#[path]` module in
//! `src/steward_sweep.rs`. Run: `cargo test -p permagent-daemon --bin permagentd stress_d`.
//! Decision/effect scenarios that need only public API are in `goal_engine.rs`.
