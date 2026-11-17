use super::*;

#[test]
fn a_legacy_candidate_and_an_unknown_worker_family_are_named_for_the_owner() {
    let legacy = format!(
        "{} (attempt 1)",
        goal_candidates::DISPATCH_COVERAGE_INCOMPLETE
    );
    assert_eq!(evidence_refusal(&legacy), LEGACY_CANDIDATE);
    let unknown = format!(
        "{} (worker route custom_alias/claude-haiku-5-5)",
        goal_candidates::WORKER_FAMILY_UNKNOWN
    );
    assert_eq!(evidence_refusal(&unknown), unknown);
    assert!(evidence_refusal("Paid hold has no matching authorization")
        .starts_with("cannot pick an independent reviewer: "));
}

#[test]
fn only_an_explicit_approve_is_not_a_failure_state() {
    assert_eq!(state_for_outcome("request_changes"), STATE_NOT_APPROVED);
    assert_eq!(state_for_outcome("uncertain"), STATE_UNCERTAIN);
    for outcome in [
        "unreachable",
        "budget",
        "diff_too_large",
        "refused",
        "interrupted",
        "approved",
    ] {
        // `approved` never reaches this mapping: an approval without its
        // binding is a failure, never a landing.
        assert_eq!(state_for_outcome(outcome), STATE_FAILED, "{outcome}");
    }
}

#[test]
fn the_review_time_limit_is_the_reviewer_gate_budget() {
    let limit = review_time_limit();
    assert!(limit.as_secs() > 0);
}
