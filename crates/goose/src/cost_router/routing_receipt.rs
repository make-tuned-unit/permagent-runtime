//! Process-wide cost-routing counters, emitted once by the headless exit sink.
//!
//! Lane R22b (M24 `dschat-select-existing-roadmap-resumes-not-redecomposes`
//! forensics): `record`/`set_planner` are called unconditionally from the
//! ONE shared dispatch seam every caller goes through
//! (`orchestrator::dispatch_goal_fn` — reached by the decompose→
//! `create_roadmap` nudge-dispatch hook, `resume_roadmap`'s
//! `dispatch_eligible_goals`, and `goal_advance(dispatch)`'s
//! `dispatch_goal_to` alike), so a dispatch through any of those three paths
//! already increments the SAME counters. Unlike [`crate::receipts::Registry`],
//! these counters had no [`reset`] at all — process-wide, and never zeroed
//! between runs — so a process that ran more than one headless session
//! (unlike today's one-shot-per-invocation `permagent-eval` subprocess model)
//! would leak a prior run's dispatch counts into the next run's printed
//! line. [`reset`] closes that gap; [`crate::receipts::begin_run`] calls it
//! alongside its own `Registry::reset()` so a fresh headless run always
//! starts this receipt at a genuine zero, not an inherited one.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

static DISPATCHES: AtomicU64 = AtomicU64::new(0);
static CHEAPEST_CAPABLE: AtomicU64 = AtomicU64::new(0);
static PACK_HONORED: AtomicU64 = AtomicU64::new(0);
static PLANNER: Mutex<String> = Mutex::new(String::new());
// R48b (HARNESS_LOOP_LOG.md "A45 design", Addendum (c) / Q5): appended at
// the END of the existing `cost_routing` line (RECEIPT CONTRACT v1.3) —
// `routed_local`/`routed_cloud` count each dispatch's classified provider
// (`cost_router::is_local_provider`, the SAME classification the
// coordinator-visible routing roster uses), and `fallbacks` counts a goal
// redispatched once from a LOCAL worker tier to the coordinator/cloud tier
// after a context-exceeded, wall/turn-ceiling, or verify-failed-with-no-
// commit attempt. `dispatches`/`cheapest_capable`/`pack_honored`'s existing
// semantics are unchanged — these are pure additions.
static ROUTED_LOCAL: AtomicU64 = AtomicU64::new(0);
static ROUTED_CLOUD: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
// J1 (2026-09-29 benchmark forensics): the receipt said `fallbacks=0` while
// the planner ranking had fallen back in 3 of 3 runs, and the run was
// labelled with one model although four roles ran on three. `fallbacks` now
// also counts every planner fallback hop (`record_planner_fallback`), and the
// separate `role_models` line names the models each role ACTUALLY called,
// read off the cost ledger as each call settles (`observe_ledger_call`).
static PLANNER_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static ROLE_MODELS: Mutex<RoleModels> = Mutex::new(RoleModels::new());

/// Most distinct models one role lists; a longer run's extra models are
/// counted in `+N more`.
const ROLE_MODELS_MAX_PER_ROLE: usize = 6;

/// The models each role called this run, in first-call order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleModels {
    pub coordinator: Vec<String>,
    pub planner: Vec<String>,
    pub worker: Vec<String>,
    pub reviewer: Vec<String>,
    /// Set when this run's roadmap was synthesized in host code: the reason.
    pub planner_skipped: Option<String>,
    /// AR4: the `provider/model`s a goal's escalated final attempt was
    /// dispatched to ([`record_worker_escalation`]); empty when no goal was
    /// escalated. The same call also lands under `worker` when the ledger
    /// settles it, so `worker` still names every model a worker ran on.
    pub worker_escalation: Vec<String>,
    /// Models past [`ROLE_MODELS_MAX_PER_ROLE`], per role, not listed. Index
    /// order: coordinator, planner, worker, reviewer, worker_escalation.
    pub overflow: [usize; 5],
}

impl RoleModels {
    const fn new() -> Self {
        Self {
            coordinator: Vec::new(),
            planner: Vec::new(),
            worker: Vec::new(),
            reviewer: Vec::new(),
            planner_skipped: None,
            worker_escalation: Vec::new(),
            overflow: [0; 5],
        }
    }
}

impl RoleModels {
    /// Note `label` (`provider/model`) under `role` (a [`ledger_call_role`]
    /// value). Returns whether anything changed.
    pub fn observe(&mut self, role: &str, label: String) -> bool {
        let slot = match role {
            "planner" => 1,
            "worker" => 2,
            "reviewer" => 3,
            crate::cost_router::worker_escalation::WORKER_ESCALATION_ROLE => 4,
            _ => 0,
        };
        let Self {
            coordinator,
            planner,
            worker,
            reviewer,
            worker_escalation,
            overflow,
            ..
        } = self;
        let list = match slot {
            1 => planner,
            2 => worker,
            3 => reviewer,
            4 => worker_escalation,
            _ => coordinator,
        };
        if list.contains(&label) {
            false
        } else if list.len() >= ROLE_MODELS_MAX_PER_ROLE {
            overflow[slot] += 1;
            true
        } else {
            list.push(label);
            true
        }
    }
}

impl Default for RoleModels {
    fn default() -> Self {
        Self::new()
    }
}

/// The role a settled provider call played, from facts the ledger row
/// already carries: its purpose (`planning` → planner, `verification` →
/// reviewer) and whether its session has a parent (a dispatched worker) or
/// not (the top-level coordinator). Pure.
pub fn ledger_call_role(call_purpose: &str, has_parent_session: bool) -> &'static str {
    match call_purpose {
        "planning" => "planner",
        "verification" => "reviewer",
        _ if has_parent_session => "worker",
        _ => "coordinator",
    }
}

/// Measured prompt-cache behaviour per provider (never reset between runs:
/// it is a fact about the provider, not about one run). `(calls with a large
/// enough prompt to cache, calls that read from the cache)`.
static CACHE_OBSERVATIONS: Mutex<Option<std::collections::BTreeMap<String, (u64, u64)>>> =
    Mutex::new(None);

/// Prompt size (input tokens) at or above which a call counts as one a
/// caching provider would have cached.
const CACHEABLE_INPUT_TOKENS: i64 = 2_048;

/// Cacheable calls with zero cache reads after which a provider's lack of
/// prompt caching counts as MEASURED.
const CACHE_ABSENCE_MIN_CALLS: u64 = 3;

/// Lane R22b: zero every counter and clear the planner, for the start of a
/// fresh headless CLI run — called from [`crate::receipts::begin_run`].
/// Mirrors `receipts::Registry::reset()`'s per-run contract; unlike that
/// registry, this module has no `known`/`unknown` distinction to reset,
/// since cost_routing is never `unknown` — see [`snapshot`]'s own doc
/// comment for why an unrouted run still prints an honest zero.
pub fn reset() {
    DISPATCHES.store(0, Ordering::Relaxed);
    CHEAPEST_CAPABLE.store(0, Ordering::Relaxed);
    PACK_HONORED.store(0, Ordering::Relaxed);
    ROUTED_LOCAL.store(0, Ordering::Relaxed);
    ROUTED_CLOUD.store(0, Ordering::Relaxed);
    FALLBACKS.store(0, Ordering::Relaxed);
    PLANNER_FALLBACKS.store(0, Ordering::Relaxed);
    *PLANNER.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
    *ROLE_MODELS.lock().unwrap_or_else(|e| e.into_inner()) = RoleModels::new();
}

pub fn record(area: &str, key: &str) {
    if area != "cost_routing" {
        return;
    }
    let counter = match key {
        "dispatches" => &DISPATCHES,
        "cheapest_capable" => &CHEAPEST_CAPABLE,
        "pack_honored" => &PACK_HONORED,
        "routed_local" => &ROUTED_LOCAL,
        "routed_cloud" => &ROUTED_CLOUD,
        "fallbacks" => &FALLBACKS,
        _ => return,
    };
    counter.fetch_add(1, Ordering::Relaxed);
    // Lane R17a: cost_routing is one of the four RECEIPT CONTRACT v1 lines
    // the receipts sidecar mirrors — refresh it on every counter change too,
    // not just the other three areas (`crate::receipts::write_sidecar` is a
    // no-op unless `PERMAGENT_RECEIPTS_SIDECAR` is set for this run).
    crate::receipts::write_sidecar();
}

/// Lane R63c: count ONE delegate child dispatch on the same counters a goal
/// dispatch increments (`orchestrator::dispatch_goal_fn`): `dispatches`, then
/// `cheapest_capable`/`pack_honored` per the audit, then `routed_local`/
/// `routed_cloud` by the same `is_local_route` classification. The line's
/// keys are unchanged — a delegate child that runs a model is a dispatch, so
/// the existing `cheapest_capable == dispatches && pack_honored ==
/// dispatches` gate now sees it. `fallbacks` is goal-redispatch-only and is
/// not touched here.
pub fn record_delegate_dispatch(audit: super::delegate::DelegateCostAudit, provider: &str) {
    record_delegate_route(audit, provider, "");
}

pub(crate) fn record_delegate_route(
    audit: super::delegate::DelegateCostAudit,
    provider: &str,
    model: &str,
) {
    record("cost_routing", "dispatches");
    if audit.cheapest_capable {
        record("cost_routing", "cheapest_capable");
    }
    if audit.pack_honored {
        record("cost_routing", "pack_honored");
    }
    if super::is_local_route(provider, model) {
        record("cost_routing", "routed_local");
    } else {
        record("cost_routing", "routed_cloud");
    }
}

/// J1: one planner fallback hop (the ranking moved past a planner that could
/// not plan). Counted in `fallbacks` on the `cost_routing` line — which also
/// counts a goal's local→cloud redispatch — and on its own as
/// `planner_fallbacks` on the `role_models` line.
pub fn record_planner_fallback() {
    PLANNER_FALLBACKS.fetch_add(1, Ordering::Relaxed);
    record("cost_routing", "fallbacks");
}

/// J1: this run's roadmap was synthesized in host code (no planner call).
pub fn set_planner_skipped(reason: &str) {
    ROLE_MODELS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .planner_skipped = Some(reason.to_string());
    crate::receipts::write_sidecar();
}

/// J1: note the model a settled provider call ran on under its role
/// ([`ledger_call_role`]), and its prompt-cache behaviour. Called by the
/// cost ledger once per inserted row, so the receipt reflects what actually
/// ran, never what was intended.
pub fn observe_ledger_call(
    provider: Option<&str>,
    model: Option<&str>,
    call_purpose: &str,
    has_parent_session: bool,
    input_tokens: i64,
    cache_read_tokens: i64,
) {
    let (Some(provider), Some(model)) = (
        provider.filter(|p| !p.is_empty()),
        model.filter(|m| !m.is_empty()),
    ) else {
        return;
    };
    if input_tokens >= CACHEABLE_INPUT_TOKENS {
        let mut guard = CACHE_OBSERVATIONS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .get_or_insert_with(Default::default)
            .entry(provider.to_ascii_lowercase())
            .or_default();
        entry.0 += 1;
        if cache_read_tokens > 0 {
            entry.1 += 1;
        }
    }
    let label = format!("{provider}/{model}");
    let changed = ROLE_MODELS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .observe(ledger_call_role(call_purpose, has_parent_session), label);
    if changed {
        crate::receipts::write_sidecar();
    }
}

/// `true` only when this process has MEASURED that `provider` does not cache
/// prompts: at least [`CACHE_ABSENCE_MIN_CALLS`] calls large enough to cache
/// and not one cache read among them. Unknown (too few calls) is `false` — a
/// provider is never reported as non-caching on no evidence.
pub fn cache_absence_measured(provider: &str) -> bool {
    CACHE_OBSERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&provider.to_ascii_lowercase()).copied())
        .is_some_and(|(calls, hits)| calls >= CACHE_ABSENCE_MIN_CALLS && hits == 0)
}

/// AR4: note that a goal's final attempt was dispatched to the escalation
/// worker `provider/model` (`orchestrator::dispatch_goal_fn`). Shown as
/// `worker_escalation=` on the `role_models` line.
pub fn record_worker_escalation(provider: &str, model: &str) {
    let changed = ROLE_MODELS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .observe(
            crate::cost_router::worker_escalation::WORKER_ESCALATION_ROLE,
            format!("{provider}/{model}"),
        );
    if changed {
        crate::receipts::write_sidecar();
    }
}

/// This run's per-role models.
pub fn role_models() -> RoleModels {
    ROLE_MODELS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

impl RoleModels {
    /// `receipt role_models coordinator=<p/m,…|none> planner=<p/m,…|skipped(reason)|none>
    /// worker=… reviewer=… planner_fallbacks=N worker_escalation=<p/m,…|none>` —
    /// one line, space-separated, every value free of spaces. A separate line
    /// from `cost_routing`, whose format is a parsed contract, so no existing
    /// parser changes. AR4: `worker_escalation=` is the last field, so a
    /// reader written before it (which stops at `planner_fallbacks=`) and the
    /// eval parser (which accepts both shapes) each keep working.
    pub fn format_line(&self, planner_fallbacks: u64) -> String {
        fn join(list: &[String], overflow: usize) -> String {
            if list.is_empty() {
                return "none".to_string();
            }
            let mut out = list.join(",");
            if overflow > 0 {
                out.push_str(&format!(",+{overflow}more"));
            }
            out
        }
        let planner = match (&self.planner_skipped, self.planner.is_empty()) {
            (Some(reason), true) => format!("skipped({reason})"),
            (Some(reason), false) => format!(
                "{},skipped({reason})",
                join(&self.planner, self.overflow[1])
            ),
            (None, _) => join(&self.planner, self.overflow[1]),
        };
        format!(
            "receipt role_models coordinator={} planner={} worker={} reviewer={} \
             planner_fallbacks={planner_fallbacks} worker_escalation={}",
            join(&self.coordinator, self.overflow[0]),
            planner.replace(' ', "_"),
            join(&self.worker, self.overflow[2]),
            join(&self.reviewer, self.overflow[3]),
            join(&self.worker_escalation, self.overflow[4]),
        )
    }
}

/// The `role_models` receipt line for this run.
pub fn role_models_line() -> String {
    role_models().format_line(PLANNER_FALLBACKS.load(Ordering::Relaxed))
}

/// What the `planner=` field prints when no decompose call answered this run
/// (r64 s5): an explicit value, not an unresolved planner.
pub const PLANNER_NONE: &str = "none";

/// Record the planner that physically ANSWERED this run's decompose call —
/// `provider` and the model its response named — never an intended route or
/// the coordinator. `decompose_roadmap` is the only caller.
pub fn set_planner(provider: &str, model: &str) {
    {
        let mut planner = PLANNER.lock().unwrap_or_else(|e| e.into_inner());
        *planner = format!("{provider}/{model}");
    }
    crate::receipts::write_sidecar();
}

#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub dispatches: u64,
    pub cheapest_capable: u64,
    pub pack_honored: u64,
    pub planner: String,
    /// R48b: dispatches this run routed to a local/on-device worker tier.
    pub routed_local: u64,
    /// R48b: dispatches this run routed to a metered cloud worker tier.
    pub routed_cloud: u64,
    /// R48b: goals redispatched once from a LOCAL worker tier to the
    /// coordinator/cloud tier after a context-exceeded, wall/turn-ceiling,
    /// or verify-failed-with-no-commit attempt. J1: plus every planner
    /// fallback hop ([`record_planner_fallback`]).
    pub fallbacks: u64,
}

/// Lane R22b: an unrouted run (no dispatch went through
/// `orchestrator::dispatch_goal_fn` this run) reads every counter as a real,
/// observed zero here — never `unknown` — because `record`/`set_planner`
/// have no gate to fail open on: the shared dispatch seam calls them
/// unconditionally on every successful spawn, so zero genuinely means "this
/// run dispatched nothing," the same honest reading Lane R18c's `NoEvidence`
/// handling and R20a's honest-escalate rule already give a zero-dispatch
/// coding-harness task (a `resume_roadmap` that finds nothing newly eligible,
/// or an `escalate`d task) credit for.
pub fn snapshot() -> Snapshot {
    let planner = PLANNER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Snapshot {
        dispatches: DISPATCHES.load(Ordering::Relaxed),
        cheapest_capable: CHEAPEST_CAPABLE.load(Ordering::Relaxed),
        pack_honored: PACK_HONORED.load(Ordering::Relaxed),
        planner: if planner.is_empty() {
            PLANNER_NONE.into()
        } else {
            planner
        },
        routed_local: ROUTED_LOCAL.load(Ordering::Relaxed),
        routed_cloud: ROUTED_CLOUD.load(Ordering::Relaxed),
        fallbacks: FALLBACKS.load(Ordering::Relaxed),
    }
}

impl Snapshot {
    pub fn format_line(&self) -> String {
        format!(
            "receipt cost_routing dispatches={} cheapest_capable={} pack_honored={} planner={} \
             routed_local={} routed_cloud={} fallbacks={}",
            self.dispatches,
            self.cheapest_capable,
            self.pack_honored,
            self.planner,
            self.routed_local,
            self.routed_cloud,
            self.fallbacks
        )
    }
}

pub fn format_line() -> String {
    snapshot().format_line()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_receipt_format_contract() {
        let receipt = Snapshot {
            dispatches: 3,
            cheapest_capable: 2,
            pack_honored: 3,
            planner: "provider/model".into(),
            routed_local: 2,
            routed_cloud: 1,
            fallbacks: 1,
        };
        assert_eq!(
            receipt.format_line(),
            "receipt cost_routing dispatches=3 cheapest_capable=2 pack_honored=3 \
             planner=provider/model routed_local=2 routed_cloud=1 fallbacks=1"
        );
    }

    /// Lane R22b: `Snapshot::format_line`'s zero-value shape, exactly as
    /// [`snapshot`] returns it for a freshly-[`reset`] (or never-dispatched)
    /// run — a plain literal check, like `routing_receipt_format_contract`
    /// above, so it can assert the exact zero line without touching the
    /// real process-wide statics (see the test below for that). This is the
    /// line a zero-dispatch coding-harness task (a `resume_roadmap` that
    /// found nothing newly eligible, or an honest `escalate`) must still
    /// print — never omitted — matching `permagent-eval`'s `harness_log.rs`
    /// cost_routing regex, which distinguishes "no evidence was ever
    /// produced" (no line at all) from "this run genuinely routed zero
    /// dispatches" (a line with every count `0`).
    #[test]
    fn routing_receipt_zero_dispatch_format_contract() {
        let receipt = Snapshot {
            dispatches: 0,
            cheapest_capable: 0,
            pack_honored: 0,
            planner: PLANNER_NONE.into(),
            routed_local: 0,
            routed_cloud: 0,
            fallbacks: 0,
        };
        assert_eq!(
            receipt.format_line(),
            "receipt cost_routing dispatches=0 cheapest_capable=0 pack_honored=0 \
             planner=none routed_local=0 routed_cloud=0 fallbacks=0"
        );
    }

    /// Lane R63c (M47 r63 s5): a delegate child is a dispatch. The s5 shape —
    /// one goal dispatch that was cheapest/pack-honoured, plus a reviewer
    /// delegate that ran on `claude-fable-5` against DeepSeek-pinned packs —
    /// must read `dispatches=2 cheapest_capable=1 pack_honored=1`, which the
    /// qualification gate (`cheapest_capable == dispatches`) now fails,
    /// instead of the `1/1/1` the record actually printed.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn a_delegate_child_is_counted_as_a_dispatch_with_its_own_audit() {
        reset();
        // The goal dispatch, exactly as `orchestrator::dispatch_goal_fn` records it.
        record("cost_routing", "dispatches");
        record("cost_routing", "cheapest_capable");
        record("cost_routing", "pack_honored");
        record("cost_routing", "routed_cloud");

        record_delegate_dispatch(
            super::super::delegate::DelegateCostAudit {
                cheapest_capable: false,
                pack_honored: false,
            },
            "anthropic",
        );
        let after = snapshot();
        assert!(after.dispatches >= 2, "{after:?}");
        assert!(
            after.cheapest_capable < after.dispatches,
            "an expensive delegate must not read as cheapest-capable: {after:?}"
        );
        assert!(
            after.pack_honored < after.dispatches,
            "a pin-leaving delegate must not read as pack-honoured: {after:?}"
        );
        assert!(after.routed_cloud >= 2, "{after:?}");

        // A cheapest, pack-honoured local delegate increments all three and
        // `routed_local`, never `fallbacks`.
        let before = snapshot();
        record_delegate_dispatch(
            super::super::delegate::DelegateCostAudit {
                cheapest_capable: true,
                pack_honored: true,
            },
            "ollama",
        );
        let local = snapshot();
        assert!(local.dispatches > before.dispatches);
        assert!(local.cheapest_capable > before.cheapest_capable);
        assert!(local.pack_honored > before.pack_honored);
        assert!(local.routed_local > before.routed_local);
        assert_eq!(local.fallbacks, before.fallbacks);
        record_delegate_route(
            super::super::delegate::DelegateCostAudit {
                cheapest_capable: false,
                pack_honored: true,
            },
            "ollama",
            "qwen3:cloud",
        );
        let hosted = snapshot();
        assert_eq!(hosted.routed_local, local.routed_local);
        assert_eq!(hosted.routed_cloud, local.routed_cloud + 1);
        reset();
    }

    /// Lane R22b (M24 `dschat-select-existing-roadmap-resumes-not-
    /// redecomposes` forensics): exercises the REAL global `reset`/`record`/
    /// `snapshot`/`format_line` API — the same statics
    /// `orchestrator::dispatch_goal_fn` mutates from every dispatch path
    /// (the decompose→`create_roadmap` nudge-dispatch hook, `resume_roadmap`'s
    /// `dispatch_eligible_goals`, and `goal_advance(dispatch)`'s
    /// `dispatch_goal_to` alike — all three share that one seam) and that
    /// [`crate::receipts::begin_run`] now also resets. Tagged with the SAME
    /// named lock `crate::receipts`'s own global-registry tests use
    /// (`receipts_global_registry`) because `begin_run` — exercised by those
    /// tests — now touches these exact statics too; see that module's own
    /// doc comment for why a shared key is required once two test groups
    /// touch the same global state. The post-`record` assertions are
    /// delta/floor checks (`>=`), not exact equality, so a concurrent
    /// production dispatch from an unrelated test elsewhere in this binary
    /// (a different, unnamed-key lock domain this test deliberately does not
    /// also claim) can only ever push the counters higher, never trip a
    /// false failure.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn reset_and_record_operate_on_the_real_process_wide_counters() {
        reset();
        let baseline = snapshot();
        assert_eq!(
            baseline,
            Snapshot {
                dispatches: 0,
                cheapest_capable: 0,
                pack_honored: 0,
                planner: PLANNER_NONE.into(),
                routed_local: 0,
                routed_cloud: 0,
                fallbacks: 0,
            },
            "reset() must zero every counter and clear the planner"
        );

        record("cost_routing", "dispatches");
        record("cost_routing", "cheapest_capable");
        record("cost_routing", "pack_honored");
        let after = snapshot();
        assert!(
            after.dispatches > baseline.dispatches,
            "record() must be additive: {after:?}"
        );
        assert!(after.cheapest_capable > baseline.cheapest_capable);
        assert!(after.pack_honored > baseline.pack_honored);

        // NOTE: a `\`-newline continuation does NOT join lines inside a RAW
        // string — the backslash, newline and indentation all become literal
        // regex characters and nothing matches. Keep this pattern on one line.
        let re = regex::Regex::new(
            r"^receipt cost_routing dispatches=\d+ cheapest_capable=\d+ pack_honored=\d+ planner=\S+ routed_local=\d+ routed_cloud=\d+ fallbacks=\d+$",
        )
        .unwrap();
        let line = format_line();
        assert!(
            re.is_match(&line),
            "must still parse after record(): {line}"
        );

        reset();
        assert_eq!(
            snapshot(),
            Snapshot {
                dispatches: 0,
                cheapest_capable: 0,
                pack_honored: 0,
                planner: PLANNER_NONE.into(),
                routed_local: 0,
                routed_cloud: 0,
                fallbacks: 0,
            },
            "reset() must fully clear the planner along with the counters, leaving the \
             binary's shared statics clean for any later test"
        );
    }

    /// r64 s5: the planner field names exactly what `set_planner` was given
    /// (the decompose call's answering provider and model), and `none` once
    /// reset with no decompose call.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn planner_field_names_the_answering_planner_or_none() {
        reset();
        assert_eq!(snapshot().planner, PLANNER_NONE);
        assert!(
            format_line().contains(" planner=none "),
            "{}",
            format_line()
        );
        set_planner("anthropic", "claude-haiku-4-5-20251001");
        assert_eq!(snapshot().planner, "anthropic/claude-haiku-4-5-20251001");
        reset();
        assert_eq!(snapshot().planner, PLANNER_NONE);
    }

    /// R48b: a plain local dispatch (no fallback) increments `routed_local`
    /// once and leaves `routed_cloud`/`fallbacks` at zero — the shape
    /// `dispatch_goal_fn` produces for an ordinary goal that started, and
    /// stayed, on the LOCAL worker tier. `begin_run()` (not a bare
    /// `reset()`) per this lane's own contract: it is the one entry point a
    /// real headless run calls, and it resets `receipts::Registry`
    /// alongside this module's own statics, exercising the same seam a
    /// live run does.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn a_local_dispatch_with_no_fallback_records_routed_local_only() {
        crate::receipts::begin_run();
        let baseline = snapshot();

        record("cost_routing", "dispatches");
        record("cost_routing", "routed_local");

        let after = snapshot();
        assert_eq!(after.dispatches, baseline.dispatches + 1);
        assert_eq!(after.routed_local, baseline.routed_local + 1);
        assert_eq!(after.routed_cloud, baseline.routed_cloud);
        assert_eq!(after.fallbacks, baseline.fallbacks);

        reset();
    }

    /// R48b: a fallback re-dispatch (local tier → coordinator/cloud tier)
    /// records `fallbacks=1` AND `routed_cloud=1` for the SAME dispatch —
    /// mirroring the two independent `record()` calls `dispatch_goal_fn`
    /// makes at its one recording point: the provider classification
    /// (`routed_cloud`, since the fallback always targets the coordinator/
    /// cloud `Orchestrate` tier) and the fallback flag (`fallbacks`) are
    /// both driven off `worker_fallback_applied`/the resolved provider,
    /// never off each other, so this test drives them independently too.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn a_fallback_dispatch_records_fallbacks_and_routed_cloud() {
        crate::receipts::begin_run();
        let baseline = snapshot();

        record("cost_routing", "dispatches");
        record("cost_routing", "routed_cloud");
        record("cost_routing", "fallbacks");

        let after = snapshot();
        assert_eq!(after.dispatches, baseline.dispatches + 1);
        assert_eq!(after.routed_cloud, baseline.routed_cloud + 1);
        assert_eq!(after.fallbacks, baseline.fallbacks + 1);
        assert_eq!(after.routed_local, baseline.routed_local);

        reset();
    }

    /// J1: a planner fallback hop is counted in `fallbacks` and on the
    /// `role_models` line; the per-role models are what the ledger saw run.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn planner_fallbacks_are_counted_and_role_models_name_what_ran() {
        reset();
        let before = snapshot().fallbacks;
        record_planner_fallback();
        record_planner_fallback();
        // Floor checks: a concurrent dispatch elsewhere can only add.
        assert!(snapshot().fallbacks >= before + 2);
        assert!(role_models_line().contains(" planner_fallbacks="));

        // The global path: a settled ledger call lands under its role.
        observe_ledger_call(
            Some("rr-probe"),
            Some("plan-7d2"),
            "planning",
            false,
            100,
            0,
        );
        assert!(role_models()
            .planner
            .contains(&"rr-probe/plan-7d2".to_string()));
        reset();

        // The line's exact shape, on a local value.
        let mut roles = RoleModels::default();
        for (role, label) in [
            ("coordinator", "p1/coord-m"),
            ("coordinator", "p1/coord-m"),
            ("planner", "p2/plan-a"),
            ("planner", "p3/plan-b"),
            ("worker", "p1/work-m"),
            ("reviewer", "p2/rev-m"),
        ] {
            roles.observe(role, label.to_string());
        }
        assert_eq!(
            roles.format_line(2),
            "receipt role_models coordinator=p1/coord-m planner=p2/plan-a,p3/plan-b \
             worker=p1/work-m reviewer=p2/rev-m planner_fallbacks=2 worker_escalation=none"
        );
        roles.observe(
            crate::cost_router::worker_escalation::WORKER_ESCALATION_ROLE,
            "p4/strong-m".to_string(),
        );
        assert!(
            roles
                .format_line(2)
                .ends_with(" planner_fallbacks=2 worker_escalation=p4/strong-m"),
            "{}",
            roles.format_line(2)
        );
        let skipped = RoleModels {
            planner_skipped: Some("routine_named_file".to_string()),
            ..Default::default()
        };
        assert_eq!(
            skipped.format_line(0),
            "receipt role_models coordinator=none planner=skipped(routine_named_file) \
             worker=none reviewer=none planner_fallbacks=0 worker_escalation=none"
        );
        let mut many = RoleModels::default();
        for i in 0..(ROLE_MODELS_MAX_PER_ROLE + 2) {
            many.observe("worker", format!("p/m{i}"));
        }
        assert!(
            many.format_line(0).contains(",+2more "),
            "{}",
            many.format_line(0)
        );
    }

    #[test]
    fn ledger_roles_come_from_purpose_and_parentage() {
        assert_eq!(ledger_call_role("planning", false), "planner");
        assert_eq!(ledger_call_role("planning", true), "planner");
        assert_eq!(ledger_call_role("verification", true), "reviewer");
        assert_eq!(ledger_call_role("user_response", false), "coordinator");
        assert_eq!(ledger_call_role("unknown", true), "worker");
    }

    /// The cache warning's evidence: absence is claimed only after enough
    /// cacheable calls with no cache read; one read, or too few calls, is
    /// never absence.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn cache_absence_is_measured_never_assumed() {
        let caching = "cache-probe-caching-7c1";
        let silent = "cache-probe-silent-7c1";
        assert!(!cache_absence_measured(caching), "no calls: unknown");
        for _ in 0..3 {
            observe_ledger_call(
                Some(caching),
                Some("m"),
                "tool_continuation",
                true,
                9_000,
                0,
            );
            observe_ledger_call(Some(silent), Some("m"), "tool_continuation", true, 9_000, 0);
        }
        observe_ledger_call(
            Some(caching),
            Some("m"),
            "tool_continuation",
            true,
            9_000,
            8_192,
        );
        // Small prompts never count.
        observe_ledger_call(
            Some("cache-probe-small-7c1"),
            Some("m"),
            "unknown",
            true,
            10,
            0,
        );
        assert!(!cache_absence_measured(caching));
        assert!(cache_absence_measured(silent));
        assert!(!cache_absence_measured("cache-probe-small-7c1"));
    }

    /// An unrecognized counter key (typo, or a key from an unrelated area)
    /// must be a silent no-op, exactly like the four pre-existing keys
    /// already guarantee — R48b's three new keys must not weaken that.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn record_ignores_unknown_keys_and_areas() {
        reset();
        let baseline = snapshot();
        record("cost_routing", "not_a_real_counter");
        record("some_other_area", "routed_local");
        assert_eq!(snapshot(), baseline);
    }
}
