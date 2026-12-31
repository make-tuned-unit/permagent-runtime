//! Permagent agent stress suite ($0 part of Phase B).
//!
//! One integration-test binary so the daemon links once. Every scenario goes
//! through `permagent_stress::scenario!`: it re-executes this binary in a fresh
//! sandbox (own `PERMAGENT_PATH_ROOT`, scrubbed env, recording shims, hard
//! timeout), see `crates/permagent-stress/src/lib.rs`.
//!
//! No scenario calls a model. Provider calls go to `common::ScriptedProvider`
//! wrapped in the existing `permagent::providers::testprovider::TestProvider`.
//!
//! Conventions:
//! * a scenario asserts the CORRECT behaviour. Where the build is known to be
//!   broken the test carries `#[ignore = "known-broken: <ref>"]`; run them with
//!   `-- --ignored` to see the failing assert that names the bug;
//! * the pass criterion is an observable (rows, files, HTTP bodies, calls to a
//!   fake), never "no error";
//! * external seams are faked by injection, never by the real service.

#[ctor::ctor(unsafe)]
fn arm_side_effect_gate() {
    // Do NOT pin the config root here: each scenario child gets its own root
    // from the harness. Only arm the gate that makes launchd/pip/trading-bot
    // code refuse.
    permagent::config::base::forbid_real_side_effects();
}

mod common;

mod selftest;

mod concierge;
mod council;
mod financier;
mod forecaster;
mod goal_engine;
mod initiative;
mod librarian;
mod meetings;
mod playbook;
mod scheduler;
mod steward;
mod strix;
mod watcher;
