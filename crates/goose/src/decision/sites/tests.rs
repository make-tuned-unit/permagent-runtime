use super::super::{DecisionJournal, JudgeBilling, QuestionKind};
use super::*;
use crate::session::spectral_schema::apply_decision_journal_schema;
use serde_json::Value;
use std::time::Duration;

fn budget() -> RemainingBudget {
    RemainingBudget {
        cost_usd: 5.0,
        seconds: 600,
        attempts: 2,
    }
}

fn hard_fail() -> FilterResult {
    FilterResult {
        filter_id: "syntax".into(),
        passed: false,
        hard: true,
    }
}

fn soft_fail() -> FilterResult {
    FilterResult {
        filter_id: "style".into(),
        passed: false,
        hard: false,
    }
}

fn attempt() -> AttemptNextFeatures {
    AttemptNextFeatures {
        prior_attempt_count: 1,
        prior_attempt_models: vec!["cand-a".into()],
        diff_size: DiffSize {
            files: 2,
            lines_added: 30,
            lines_removed: 4,
        },
        candidate_ids: vec!["cand-a".into(), "cand-b".into()],
        filter_results: vec![],
        baseline_status: BaselineStatus::Verified,
        reproducer: ReproducerEvidence {
            origin: ReproducerOrigin::IssueDerivedValidated,
            seed_result: TestOutcome::Fail,
            tip_result: TestOutcome::Fail,
        },
        failure_category: FailureCategory::TestFailure,
        turns: 12,
        tool_errors: 1,
        repeated_calls: 0,
        cap_reached: false,
        stalled: false,
        remaining: budget(),
        retained_candidate_ref: Some("cand-ref-1".into()),
        handoff_refs: vec!["handoff-1".into()],
    }
}

fn issue() -> IssueFeatures {
    IssueFeatures {
        expected_behaviour_present: true,
        observed_behaviour_present: true,
        reproduction_details_present: false,
        stated_scope_present: true,
        missing_fields: vec!["reproduction".into()],
        language: Some("rust".into()),
        ecosystem: None,
    }
}

fn record(id: &str, ctx: u32, tools: &[&str], cost: Option<f64>) -> CandidateRecord {
    CandidateRecord {
        candidate_id: id.into(),
        max_context_tokens: ctx,
        supported_tools: tools.iter().map(|t| t.to_string()).collect(),
        estimated_cost_usd: cost,
        capability_score: Some(0.5),
    }
}

fn worker() -> DispatchWorkerFeatures {
    DispatchWorkerFeatures {
        node_role: NodeRole::Implementer,
        contract_ref: Some("contract-1".into()),
        context_tokens_needed: 8000,
        issue: issue(),
        reproducer: None,
        estimated_scope_files: 3,
        dependency_count: 1,
        interface_count: 1,
        tool_needs: vec!["shell".into()],
        scout_evidence_refs: vec![],
        budget: budget(),
        candidates: vec![
            record("small", 4000, &["shell"], Some(0.1)),
            record("tool-less", 32000, &[], Some(0.1)),
            record("pricey", 32000, &["shell"], Some(50.0)),
            record("fit", 32000, &["shell"], Some(0.2)),
        ],
    }
}

fn orchestrator() -> DispatchOrchestratorFeatures {
    DispatchOrchestratorFeatures {
        issue: issue(),
        available_tools: vec!["shell".into()],
        budget: budget(),
    }
}

fn review() -> CandidateReviewFeatures {
    CandidateReviewFeatures {
        pool_size: 3,
        pool_disagreement: Some(0.5),
        filter_results: vec![],
        verification_coverage: 0.4,
        cost_so_far_usd: 1.0,
        expected_review_cost_usd: 0.5,
        remaining_budget_usd: 2.0,
        reviewer_candidates: vec![
            record("rev-cheap", 32000, &[], None),
            record("rev-costly", 32000, &[], Some(9.0)),
        ],
    }
}

fn dag() -> DagParallelismFeatures {
    DagParallelismFeatures {
        ready_antichain_size: 4,
        read_write_conflicts: 0,
        max_conflict_free_width: 4,
        contract_test_coverage: 0.8,
        critical_path_len: 5,
        mean_task_seconds: Some(120.0),
        memory_headroom_mb: 16000,
        disk_headroom_mb: 100000,
        cpu_headroom_cores: 8.0,
        api_concurrency_limit: 8,
        integration_cost_usd: 0.3,
        q4_eligible: true,
    }
}

fn rules() -> AcceptanceRules {
    AcceptanceRules::default()
}

fn excluded<'a>(out: &'a MaskOutcome, id: &str) -> Option<&'a str> {
    out.excluded
        .iter()
        .find(|c| c.action_id == id)
        .map(|c| c.reason.as_str())
}

// ---- ids ----

#[test]
fn site_ids_are_stable_unique_and_serde_matches() {
    let mut seen = std::collections::HashSet::new();
    for site in SiteId::ALL {
        assert!(seen.insert(site.as_str()));
        assert_eq!(SiteId::parse(site.as_str()), Some(site));
        assert_eq!(
            serde_json::to_value(site).unwrap(),
            Value::String(site.as_str().to_string())
        );
    }
    assert_eq!(SiteId::parse("nope"), None);
}

// ---- option map ----

#[test]
fn option_map_is_stable_under_input_permutation() {
    let a = OptionMap::new(["z".to_string(), "a".to_string(), "m".to_string()], 7).unwrap();
    let b = OptionMap::new(["m".to_string(), "z".to_string(), "a".to_string()], 7).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.option_ids, vec!["a", "m", "z"]);
    assert_eq!(a.key_for_action("m").as_deref(), Some("o1"));
    assert_eq!(a.action_for_key("o2"), Some("z"));
    assert_eq!(a.action_for_key("o01"), None);
    assert_eq!(a.action_for_key("o3"), None);
    assert_eq!(a.action_for_key("x1"), None);
}

#[test]
fn option_map_seed_permutes_presentation_not_mapping() {
    let ids: Vec<String> = (0..8).map(|i| format!("act-{i}")).collect();
    let base = OptionMap::new(ids.clone(), 0).unwrap();
    assert_eq!(base.presentation_order(), (0..8).collect::<Vec<_>>());
    let mut orders = std::collections::HashSet::new();
    for seed in 1..20u64 {
        let m = OptionMap::new(ids.clone(), seed).unwrap();
        assert_eq!(m.option_ids, base.option_ids);
        for id in &ids {
            assert_eq!(m.key_for_action(id), base.key_for_action(id));
        }
        let order = m.presentation_order();
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(sorted, (0..8).collect::<Vec<_>>());
        assert_eq!(order, m.presentation_order(), "deterministic per seed");
        orders.insert(order);
    }
    assert!(orders.len() > 1, "seeds must vary the presentation order");
}

#[test]
fn option_map_rejects_bad_input() {
    assert_eq!(
        OptionMap::new(Vec::<String>::new(), 0),
        Err(OptionMapError::Size)
    );
    assert_eq!(
        OptionMap::new(["a".to_string(), "a".to_string()], 0),
        Err(OptionMapError::DuplicateOrEmpty)
    );
    assert_eq!(
        OptionMap::new([String::new()], 0),
        Err(OptionMapError::DuplicateOrEmpty)
    );
}

// ---- questions ----

#[test]
fn action_question_is_a_typed_choice_over_allowed_actions_only() {
    let f = attempt_blocked();
    let mask = mask_actions(SiteFeatures::AttemptNext(&f), &rules());
    let (question, map) = action_question(SiteId::AttemptNext, &mask, 3).unwrap();
    assert_eq!(question.id(), "attempt.next.v1.action");
    let QuestionKind::Choice { options } = question.kind() else {
        panic!("expected choice");
    };
    assert_eq!(options.len(), mask.allowed.len());
    assert!(options
        .iter()
        .all(|(key, _)| map.action_for_key(key).is_some()));
    // Excluded actions are not offered at all.
    assert!(map.key_for_action(action::STOP_RETAIN_CANDIDATE).is_none());
    assert!(map.key_for_action(FALLBACK_ACTION).is_some());
    // Cost and candidate ids never leak into keys.
    assert!(options.iter().all(|(key, _)| key.starts_with('o')));
}

fn attempt_blocked() -> AttemptNextFeatures {
    let mut f = attempt();
    f.filter_results = vec![hard_fail()];
    f
}

#[test]
fn every_site_builds_a_question_from_its_mask() {
    let a = attempt();
    let w = worker();
    let o = orchestrator();
    let r = review();
    let d = dag();
    for features in [
        SiteFeatures::AttemptNext(&a),
        SiteFeatures::DispatchWorker(&w),
        SiteFeatures::DispatchOrchestrator(&o),
        SiteFeatures::CandidateReview(&r),
        SiteFeatures::DagParallelism(&d),
    ] {
        let mask = mask_actions(features, &rules());
        assert!(mask.allowed.contains(&FALLBACK_ACTION.to_string()));
        let (question, _) = action_question(features.site(), &mask, 0).unwrap();
        assert!(question.id().starts_with(features.site().as_str()));
    }
}

#[test]
fn outcome_questions_use_expected_kinds_and_neutral_keys() {
    let binary = binary_outcome_choice(SiteId::AttemptNext, "continue_same_model").unwrap();
    let QuestionKind::Choice { options } = binary.kind() else {
        panic!()
    };
    let keys: Vec<&str> = options.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, vec![OUTCOME_YES_KEY, OUTCOME_NO_KEY]);

    let noul = binary_outcome_noul(SiteId::AttemptNext, "continue_same_model").unwrap();
    assert!(matches!(noul.kind(), QuestionKind::Noul { .. }));

    let paired = paired_outcome_choice(SiteId::DagParallelism, "width:2").unwrap();
    let QuestionKind::Choice { options } = paired.kind() else {
        panic!()
    };
    let keys: Vec<&str> = options.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, PAIRED_KEYS.to_vec());
    // Distinct actions get distinct question ids (the module rejects duplicates).
    let other = paired_outcome_choice(SiteId::DagParallelism, "width:4").unwrap();
    assert_ne!(paired.id(), other.id());
}

#[test]
fn triage_maps_to_branch_through_a_frozen_policy() {
    let q = triage_question().unwrap();
    let QuestionKind::Choice { options } = q.kind() else {
        panic!()
    };
    for t in Triage::ALL {
        assert!(options.iter().any(|(k, _)| k == t.key()));
        assert_eq!(Triage::from_key(t.key()), Some(t));
    }
    assert_eq!(Triage::WellSpecified.branch_action(), action::ROUTINE_START);
    assert_eq!(
        Triage::Underspecified.branch_action(),
        action::EXPLORATION_FIRST
    );
    assert_eq!(Triage::Uncertain.branch_action(), FALLBACK_ACTION);
    let policy = FrozenBranchPolicy {
        version: "p1".into(),
        routine_start: BranchTarget::EligibleTiers(vec!["tier-low".into()]),
        exploration_first: BranchTarget::EligibleTiers(vec!["tier-mid".into()]),
        fallback: BranchTarget::HostOnly,
    };
    assert_eq!(
        policy.target_for(FALLBACK_ACTION),
        Some(&BranchTarget::HostOnly)
    );
    assert_eq!(policy.target_for("bogus"), None);
}

// ---- masking ----

#[test]
fn cannot_land_a_hard_filter_failure() {
    let f = attempt_blocked();
    let out = mask_actions(SiteFeatures::AttemptNext(&f), &rules());
    assert_eq!(
        excluded(&out, action::STOP_RETAIN_CANDIDATE),
        Some("hard_filter_failure")
    );
    assert!(!can_land(&f.filter_results));
    // A soft failure does not block landing.
    let mut soft = attempt();
    soft.filter_results = vec![soft_fail()];
    let out = mask_actions(SiteFeatures::AttemptNext(&soft), &rules());
    assert!(out
        .allowed
        .contains(&action::STOP_RETAIN_CANDIDATE.to_string()));
    assert!(can_land(&soft.filter_results));
}

#[test]
fn cannot_retain_when_nothing_is_retained() {
    let mut f = attempt();
    f.retained_candidate_ref = None;
    let out = mask_actions(SiteFeatures::AttemptNext(&f), &rules());
    assert_eq!(
        excluded(&out, action::STOP_RETAIN_CANDIDATE),
        Some("no_retained_candidate")
    );
}

#[test]
fn cannot_discard_a_required_retained_candidate() {
    let f = attempt();
    let mut r = rules();
    r.retained_candidate_required = true;
    let out = mask_actions(SiteFeatures::AttemptNext(&f), &r);
    assert_eq!(
        excluded(&out, action::STOP_UNRESOLVED),
        Some("required_retained_candidate")
    );
    // Not required: stopping unresolved stays allowed.
    let out = mask_actions(SiteFeatures::AttemptNext(&f), &rules());
    assert!(out.allowed.contains(&action::STOP_UNRESOLVED.to_string()));
}

#[test]
fn cannot_exceed_the_attempt_cap_or_allowance() {
    let mut f = attempt();
    f.prior_attempt_count = 3;
    let out = mask_actions(SiteFeatures::AttemptNext(&f), &rules());
    for id in [
        action::CONTINUE_SAME_MODEL.to_string(),
        action::attempt_with("cand-a"),
        action::attempt_with("cand-b"),
    ] {
        assert_eq!(excluded(&out, &id), Some("attempt_cap_reached"));
    }
    let mut g = attempt();
    g.remaining.attempts = 0;
    let out = mask_actions(SiteFeatures::AttemptNext(&g), &rules());
    assert_eq!(
        excluded(&out, action::CONTINUE_SAME_MODEL),
        Some("attempt_cap_reached")
    );
    let mut h = attempt();
    h.remaining.cost_usd = 0.0;
    let out = mask_actions(SiteFeatures::AttemptNext(&h), &rules());
    assert_eq!(
        excluded(&out, action::CONTINUE_SAME_MODEL),
        Some("budget_exhausted")
    );
}

#[test]
fn optional_reviewer_never_gets_a_veto() {
    let f = review();
    assert!(!optional_reviewer_has_veto(&rules()));
    let out = mask_actions(SiteFeatures::CandidateReview(&f), &rules());
    assert!(out.allowed.contains(&action::OMIT_REVIEW.to_string()));
    assert_eq!(
        excluded(&out, &action::review_with("rev-costly")),
        Some("over_budget")
    );
    assert!(out.allowed.contains(&action::review_with("rev-cheap")));
    // Only an acceptance-mandated review removes the omit option.
    let mut r = rules();
    r.review_required = true;
    let out = mask_actions(SiteFeatures::CandidateReview(&f), &r);
    assert_eq!(excluded(&out, action::OMIT_REVIEW), Some("review_required"));
    assert!(!optional_reviewer_has_veto(&r));
}

#[test]
fn worker_mask_excludes_ineligible_candidates_with_reasons() {
    let f = worker();
    let out = mask_actions(SiteFeatures::DispatchWorker(&f), &rules());
    assert_eq!(
        excluded(&out, &action::worker("small")),
        Some("context_too_short")
    );
    assert_eq!(
        excluded(&out, &action::worker("tool-less")),
        Some("missing_tool:shell")
    );
    assert_eq!(
        excluded(&out, &action::worker("pricey")),
        Some("over_budget")
    );
    assert_eq!(
        out.allowed,
        vec![action::worker("fit"), FALLBACK_ACTION.to_string()]
    );
}

#[test]
fn orchestrator_exploration_needs_budget() {
    let mut f = orchestrator();
    let out = mask_actions(SiteFeatures::DispatchOrchestrator(&f), &rules());
    assert_eq!(
        out.allowed,
        vec![
            action::ROUTINE_START.to_string(),
            action::EXPLORATION_FIRST.to_string(),
            FALLBACK_ACTION.to_string()
        ]
    );
    f.budget.seconds = 0;
    let out = mask_actions(SiteFeatures::DispatchOrchestrator(&f), &rules());
    assert_eq!(
        excluded(&out, action::EXPLORATION_FIRST),
        Some("no_exploration_budget")
    );
}

#[test]
fn parallelism_is_masked_to_feasible_widths() {
    let base = dag();
    let out = mask_actions(SiteFeatures::DagParallelism(&base), &rules());
    assert_eq!(out.allowed.len(), 4);

    let mut f = base.clone();
    f.ready_antichain_size = 2;
    let out = mask_actions(SiteFeatures::DagParallelism(&f), &rules());
    assert_eq!(excluded(&out, "width:4"), Some("exceeds_ready_set"));
    assert!(out.allowed.contains(&"width:2".to_string()));

    let mut f = base.clone();
    f.q4_eligible = false;
    let out = mask_actions(SiteFeatures::DagParallelism(&f), &rules());
    assert_eq!(excluded(&out, "width:2"), Some("q4_ineligible"));
    assert!(out.allowed.contains(&"width:1".to_string()));

    let mut f = base.clone();
    f.max_conflict_free_width = 2;
    let out = mask_actions(SiteFeatures::DagParallelism(&f), &rules());
    assert_eq!(excluded(&out, "width:4"), Some("read_write_conflict"));

    let mut f = base.clone();
    f.api_concurrency_limit = 1;
    let out = mask_actions(SiteFeatures::DagParallelism(&f), &rules());
    assert_eq!(excluded(&out, "width:2"), Some("api_limit"));

    let mut f = base.clone();
    f.cpu_headroom_cores = 1.0;
    let out = mask_actions(SiteFeatures::DagParallelism(&f), &rules());
    assert_eq!(excluded(&out, "width:2"), Some("cpu_headroom"));

    let mut r = rules();
    r.max_parallel_width = 2;
    let out = mask_actions(SiteFeatures::DagParallelism(&base), &r);
    assert_eq!(excluded(&out, "width:4"), Some("exceeds_policy_width"));

    let mut r = rules();
    r.per_worker_memory_mb = 6000;
    let out = mask_actions(SiteFeatures::DagParallelism(&base), &r);
    assert_eq!(excluded(&out, "width:4"), Some("memory_headroom"));
}

#[test]
fn fallback_is_never_masked() {
    let mut f = attempt();
    f.prior_attempt_count = 9;
    f.retained_candidate_ref = None;
    let out = mask_actions(SiteFeatures::AttemptNext(&f), &rules());
    assert!(out.allowed.contains(&FALLBACK_ACTION.to_string()));
    assert!(excluded(&out, FALLBACK_ACTION).is_none());
}

// ---- features ----

fn collect_keys(value: &Value, keys: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                keys.push(k.to_lowercase());
                collect_keys(v, keys);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| collect_keys(v, keys)),
        _ => {}
    }
}

#[test]
fn no_feature_key_names_a_forbidden_signal() {
    let a = attempt();
    let w = worker();
    let o = orchestrator();
    let r = review();
    let d = dag();
    for features in [
        SiteFeatures::AttemptNext(&a),
        SiteFeatures::DispatchWorker(&w),
        SiteFeatures::DispatchOrchestrator(&o),
        SiteFeatures::CandidateReview(&r),
        SiteFeatures::DagParallelism(&d),
    ] {
        let mut keys = Vec::new();
        collect_keys(&features.to_value(), &mut keys);
        assert!(!keys.is_empty());
        for key in &keys {
            for banned in FORBIDDEN_FEATURE_KEYS {
                assert!(!key.contains(banned), "{key} contains {banned}");
            }
        }
    }
}

#[test]
fn state_is_private_deterministic_and_hash_referenced() {
    let a = attempt();
    let f = SiteFeatures::AttemptNext(&a);
    assert_eq!(f.state_text(), f.state_text());
    assert_eq!(f.state_ref(), f.state_ref());
    assert_eq!(
        f.decision_state().class,
        crate::decision::StateClass::Private
    );
    let mut b = attempt();
    b.turns += 1;
    assert_ne!(f.state_ref(), SiteFeatures::AttemptNext(&b).state_ref());
}

// ---- envelope ----

fn sample_envelope() -> DecisionEnvelope {
    let a = attempt();
    let f = SiteFeatures::AttemptNext(&a);
    let mask = mask_actions(f, &rules());
    let (_, map) = action_question(SiteId::AttemptNext, &mask, 5).unwrap();
    let mut e = DecisionEnvelope::new_shadow(
        SiteId::AttemptNext,
        "task-1",
        "run-1",
        1,
        f.state_ref().as_str(),
        "fixed-role-map.v3",
        action::CONTINUE_SAME_MODEL,
    );
    e.goal_id = Some("goal-1".into());
    e.node_id = Some("node-1".into());
    e.candidate_set_version = "cands.v2".into();
    e.inventory_snapshot_id = Some("inv-1".into());
    e.price_snapshot_id = Some("price-1".into());
    e.action_constraints = mask.excluded.clone();
    e.backend = "systemone".into();
    e.backend_checkpoint = Some("ckpt-1".into());
    e.calibration_version = Some("cal-1".into());
    e.latency_ms = Some(120);
    e.cost = DecisionCost {
        measured_usd: Some(0.0),
        predicted_usd: Some(0.4),
    };
    e.action_mapping = Some(map);
    e.with_distribution(
        vec![
            ActionProbability {
                action_id: action::CONTINUE_SAME_MODEL.into(),
                probability: 0.7,
            },
            ActionProbability {
                action_id: FALLBACK_ACTION.into(),
                probability: 0.3,
            },
        ],
        false,
    )
}

#[test]
fn envelope_round_trips_and_defaults_to_not_acting() {
    let e = sample_envelope();
    assert!(!e.acted);
    assert_eq!(e.site, SiteId::AttemptNext);
    assert_eq!(e.question_version, QUESTION_VERSION);
    assert_eq!(e.feature_version, FEATURE_VERSION);
    let json = serde_json::to_string(&e).unwrap();
    let back: DecisionEnvelope = serde_json::from_str(&json).unwrap();
    assert_eq!(back, e);
    let value: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["site"], "attempt.next.v1");
    // Cost is its own field and never part of an action id.
    assert!(value["cost"]["predicted_usd"].is_number());
    assert!(!json.contains("expensive"));
    assert!(uuid::Uuid::parse_str(&e.decision_id).is_ok());
}

#[test]
fn decision_ids_are_unique() {
    let a = sample_envelope();
    let b = sample_envelope();
    assert_ne!(a.decision_id, b.decision_id);
}

// ---- shadow contract ----

#[test]
fn shadow_config_enforces_the_contract() {
    let ok = ShadowConfig::new(8, DropPolicy::DropNewest);
    assert!(!ok.acted);
    assert_eq!(ok.validate(), Ok(()));

    let mut c = ok;
    c.acted = true;
    assert_eq!(c.validate(), Err(ShadowConfigError::Acting));
    assert_eq!(
        ShadowConfig::new(0, DropPolicy::DropOldest).validate(),
        Err(ShadowConfigError::EmptyQueue)
    );
    let mut c = ok;
    c.per_call_timeout.connect = Duration::from_secs(3);
    assert_eq!(c.validate(), Err(ShadowConfigError::ConnectTooLong));
    let mut c = ok;
    c.per_call_timeout.total = Duration::from_secs(6);
    assert_eq!(c.validate(), Err(ShadowConfigError::TotalTooLong));
    let mut c = ok;
    c.per_call_timeout.total = Duration::from_secs(1);
    assert_eq!(c.validate(), Err(ShadowConfigError::TotalBelowConnect));
}

#[test]
fn shadow_backend_must_be_loopback_and_local_free() {
    assert_eq!(
        verify_shadow_backend("http://127.0.0.1:8080", JudgeBilling::LocalFree),
        Ok(())
    );
    assert_eq!(
        verify_shadow_backend("http://localhost:8080", JudgeBilling::LocalFree),
        Ok(())
    );
    assert_eq!(
        verify_shadow_backend("https://api.example.com", JudgeBilling::LocalFree),
        Err(ShadowBackendError::NotLoopback)
    );
    assert_eq!(
        verify_shadow_backend("http://127.0.0.1:8080", JudgeBilling::PaidApi),
        Err(ShadowBackendError::NotLocalFree)
    );
}

#[test]
fn shadow_outcome_serialises_with_reasons() {
    let dropped = serde_json::to_value(ShadowOutcome::Dropped("queue_full".into())).unwrap();
    assert_eq!(dropped["outcome"], "dropped");
    assert_eq!(dropped["reason"], "queue_full");
    assert_eq!(
        serde_json::to_value(ShadowOutcome::TimedOut).unwrap()["outcome"],
        "timed_out"
    );
}

// ---- journal join ----

async fn journal_pool() -> sqlx::Pool<sqlx::Sqlite> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    apply_decision_journal_schema(&pool).await.unwrap();
    pool
}

#[tokio::test]
async fn envelope_migration_is_additive_and_idempotent() {
    let pool = journal_pool().await;
    sqlx::query(
        "INSERT INTO decision_journal (id, ts, site, question_version, state_ref, backend,
            distribution_json, acted, fallback_reason, latency_ms)
         VALUES ('legacy', 't', 'old.site', 'v1', 'ref', 'b', '[]', 1, NULL, 3)",
    )
    .execute(&pool)
    .await
    .unwrap();
    crate::decision::apply_envelope_columns(&pool)
        .await
        .unwrap();
    crate::decision::apply_envelope_columns(&pool)
        .await
        .unwrap();

    let cols: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('decision_journal')")
            .fetch_all(&pool)
            .await
            .unwrap();
    for expected in [
        "decision_id",
        "acting_action_id",
        "action_mapping_json",
        "outcome_ref",
        "backend_checkpoint",
        "is_fallback_distribution",
    ] {
        assert!(cols.iter().any(|c| c == expected), "missing {expected}");
    }
    let (acted, decision_id, fallback): (i64, Option<String>, i64) = sqlx::query_as(
        "SELECT acted, decision_id, is_fallback_distribution FROM decision_journal WHERE id='legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((acted, decision_id, fallback), (1, None, 0));
    // The legacy reader still works on migrated tables.
    let journal = DecisionJournal::new(pool);
    assert_eq!(journal.recent("old.site", 5).await.unwrap().len(), 1);
}

#[tokio::test]
async fn record_envelope_joins_by_decision_id() {
    let pool = journal_pool().await;
    let journal = DecisionJournal::new(pool.clone());
    let e = sample_envelope();
    journal.record_envelope(&e).await.unwrap();

    let (acting, mapping, checkpoint, fallback, acted): (
        String,
        Option<String>,
        Option<String>,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT acting_action_id, action_mapping_json, backend_checkpoint,
                is_fallback_distribution, acted
         FROM decision_journal WHERE decision_id = ?",
    )
    .bind(&e.decision_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(acting, action::CONTINUE_SAME_MODEL);
    assert!(mapping.unwrap().contains("option_ids"));
    assert_eq!(checkpoint.as_deref(), Some("ckpt-1"));
    assert_eq!((fallback, acted), (0, 0));

    assert!(journal
        .set_outcome_ref(&e.decision_id, "outcome-9")
        .await
        .unwrap());
    assert!(!journal.set_outcome_ref("missing", "x").await.unwrap());
    let back = journal.envelope(&e.decision_id).await.unwrap().unwrap();
    assert_eq!(back.outcome_ref.as_deref(), Some("outcome-9"));
    assert_eq!(back.shadow_distribution, e.shadow_distribution);
    assert!(journal.envelope("missing").await.unwrap().is_none());

    // The legacy listing still sees the row under the site string.
    assert_eq!(journal.recent("attempt.next.v1", 5).await.unwrap().len(), 1);
}

#[tokio::test]
async fn duplicate_decision_id_is_rejected() {
    let journal = DecisionJournal::new(journal_pool().await);
    let e = sample_envelope();
    journal.record_envelope(&e).await.unwrap();
    assert!(journal.record_envelope(&e).await.is_err());
    let mut empty = sample_envelope();
    empty.decision_id.clear();
    assert!(journal.record_envelope(&empty).await.is_err());
}

#[tokio::test]
async fn fallback_distributions_are_labelled_not_predictions() {
    let pool = journal_pool().await;
    let journal = DecisionJournal::new(pool.clone());
    let e = sample_envelope().with_distribution(
        vec![ActionProbability {
            action_id: FALLBACK_ACTION.into(),
            probability: 1.0,
        }],
        true,
    );
    journal.record_envelope(&e).await.unwrap();
    let flag: i64 = sqlx::query_scalar(
        "SELECT is_fallback_distribution FROM decision_journal WHERE decision_id = ?",
    )
    .bind(&e.decision_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(flag, 1);
    assert!(
        journal
            .envelope(&e.decision_id)
            .await
            .unwrap()
            .unwrap()
            .is_fallback_distribution
    );
}
