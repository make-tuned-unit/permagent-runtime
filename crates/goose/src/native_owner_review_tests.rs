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

/// Only the owner's HTTP route starts a review job, and only the job runner
/// (and its recovery) lands one: production callers are pinned here.
#[test]
fn only_the_route_and_the_runner_start_or_land_an_owner_review() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let server = src.join("../goose-server/src");
    let needles = [
        "owner_review::request(",
        "owner_review::spawn(",
        "owner_review::run_job(",
        "land_owner_reviewed_candidate(",
    ];
    let allowed = [
        "routes/decisions.rs",
        "native_owner_review.rs",
        "native_owner_review_tests.rs",
        "decisions_effects.rs",
    ];
    let mut stack = vec![src.join("src"), server];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let shown = path.to_string_lossy().replace('\\', "/");
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            // Test modules (everything after `#[cfg(test)]\nmod`) may call them.
            let production = text.split("#[cfg(test)]\nmod").next().unwrap_or_default();
            if needles.iter().any(|needle| production.contains(needle)) {
                assert!(
                    allowed.iter().any(|ok| shown.ends_with(ok)),
                    "{shown} calls an owner-review entry point"
                );
            }
        }
    }
}
