//! Lane C (iter 28, research lane 2): the issue-reconstruction critic.
//!
//! Run once per filter-judged candidate that is not an outright acceptance
//! (`Unverified`), with the cheap Review role model (`PERMAGENT_ROLE_REVIEW_*`).
//! Call 1 is shown only the diff and writes the issue it fixes; call 2 is shown
//! the real issue and that reconstruction and lists what the real issue asks
//! that the reconstruction does not cover (`uncovered`) and what the
//! reconstruction adds that the issue never asked for (`extra`). Fixes that
//! satisfy the worker's own reproducer but not the hidden tests (django-11790,
//! django-12774, pytest-10051, sympy-18211) are the target.
//!
//! The prompts, the parsers, the one-band score drop and the brief lines are
//! pure and live in [`permagent_eval::critic_replay`], shared with
//! `permagent-eval swe-critic-replay`; this module holds the model call, the
//! per-goal cap and the effect on a [`CandidateAcceptance`].
//!
//! It is NEVER a veto (ruling: filters decide, reviewers score): a flagged
//! finding lowers the reviewer score by one band and reaches the next
//! attempt's brief only when the goal has an attempt left; otherwise it is
//! logged and the candidate lands as it would have. Off unless
//! [`ISSUE_CRITIC_KEY`] is set, until the offline replay clears its bar.

use std::path::Path;

use permagent_eval::critic_replay::{
    blind_prompt, compare_prompt, lower_band, parse_comparison, parse_reconstruction,
    IssueCriticRecord, BLIND_SYSTEM_PROMPT, COMPARE_SYSTEM_PROMPT,
};

use super::acceptance_landing::CandidateAcceptance;

/// The config key (or environment variable) that turns the critic on.
pub const ISSUE_CRITIC_KEY: &str = "PERMAGENT_ISSUE_CRITIC";

/// The key of the critic's record on a candidate-log entry.
pub const ISSUE_CRITIC_ENTRY_KEY: &str = "issue_critic";

/// Pure: whether a config value turns the critic on.
pub fn parse_enabled(text: Option<&str>) -> bool {
    matches!(
        text.map(|t| t.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// Whether the critic is configured on.
pub fn enabled() -> bool {
    #[cfg(test)]
    {
        if STUB.with(|stub| stub.borrow().is_some()) {
            return true;
        }
    }
    let cfg = crate::config::Config::global();
    match cfg.get_param::<serde_json::Value>(ISSUE_CRITIC_KEY) {
        Ok(serde_json::Value::String(text)) => parse_enabled(Some(&text)),
        Ok(serde_json::Value::Bool(on)) => on,
        Ok(serde_json::Value::Number(n)) => parse_enabled(Some(&n.to_string())),
        _ => false,
    }
}

/// Pure: how many candidates of the goal the critic has already examined (the
/// log entries carrying an `issue_critic` record). Read from the card, so the
/// per-goal cap survives a restart.
pub fn examined_count(meta: &serde_json::Value) -> usize {
    meta.get("candidate_log")
        .and_then(|v| v.as_array())
        .map(|entries| {
            entries
                .iter()
                .filter(|e| e.get(ISSUE_CRITIC_ENTRY_KEY).is_some_and(|v| !v.is_null()))
                .count()
        })
        .unwrap_or(0)
}

/// Pure: whether the critic already examined this tip (the plan is re-run
/// after an escalation; the model is not asked twice).
pub fn already_examined(meta: &serde_json::Value, tip: &str) -> bool {
    meta.get("candidate_log")
        .and_then(|v| v.as_array())
        .is_some_and(|entries| {
            entries.iter().any(|e| {
                e.get("tip").and_then(|t| t.as_str()) == Some(tip)
                    && e.get(ISSUE_CRITIC_ENTRY_KEY).is_some_and(|v| !v.is_null())
            })
        })
}

/// Pure: apply a finding to a candidate's acceptance record. With a flagged
/// finding and an attempt left, the reviewer score drops one band and the
/// lists go on the record the next brief is built from; the record notes the
/// score before and after. Otherwise nothing changes (the finding is only
/// logged). Returns whether the effect applied.
pub fn apply_effect(
    acceptance: &mut CandidateAcceptance,
    record: &mut IssueCriticRecord,
    attempt_left: bool,
) -> bool {
    if !attempt_left || !record.flags() {
        return false;
    }
    let after = lower_band(acceptance.score);
    record.score_before = acceptance.score;
    record.score_after = Some(after);
    record.applied = true;
    acceptance.score = Some(after);
    acceptance.critic_uncovered = record.uncovered.clone();
    acceptance.critic_extra = record.extra.clone();
    true
}

#[cfg(test)]
thread_local! {
    static STUB: std::cell::RefCell<
        Option<std::collections::VecDeque<Result<String, String>>>,
    > = const { std::cell::RefCell::new(None) };
}

/// Test-only: answer the critic's model calls, in order, with `replies` on
/// this thread until the guard drops (no model is called).
#[cfg(test)]
pub(crate) struct CriticStub;

#[cfg(test)]
pub(crate) fn stub_critic_replies(replies: Vec<Result<String, String>>) -> CriticStub {
    STUB.with(|stub| *stub.borrow_mut() = Some(replies.into()));
    CriticStub
}

#[cfg(test)]
impl Drop for CriticStub {
    fn drop(&mut self) {
        STUB.with(|stub| *stub.borrow_mut() = None);
    }
}

/// One critic model call, as `(model label, reply text)`.
async fn ask(
    role: Option<&crate::cost_router::role_map::RoleModel>,
    system: &str,
    prompt: &str,
    accounting_parent: Option<&str>,
    goal_id: &str,
    dir: &Path,
) -> Result<(String, String), String> {
    #[cfg(test)]
    {
        let stubbed = STUB.with(|stub| {
            stub.borrow_mut()
                .as_mut()
                .map(|queue| queue.pop_front().unwrap_or_else(|| Err("no reply".into())))
        });
        if let Some(reply) = stubbed {
            return reply.map(|text| ("stub/critic".to_string(), text));
        }
    }
    let role = role.ok_or_else(|| "no review model is configured".to_string())?;
    let generation =
        super::reproduce_step::call_model(role, system, prompt, accounting_parent, goal_id, dir)
            .await?;
    Ok((generation.model, generation.text))
}

/// Run the critic on one candidate: two model calls (blind reconstruction,
/// then the comparison against the real issue). `None` when no review model is
/// configured; a failed call or an unusable reply is a record with an error
/// and no finding, never a verdict.
pub(crate) async fn critique(
    issue: &str,
    diff: &str,
    accounting_parent: Option<&str>,
    goal_id: &str,
    dir: &Path,
) -> Option<IssueCriticRecord> {
    let role = crate::cost_router::role_model(crate::cost_router::WorkflowRole::Review);
    #[cfg(test)]
    let configured = role.is_some() || STUB.with(|stub| stub.borrow().is_some());
    #[cfg(not(test))]
    let configured = role.is_some();
    if !configured {
        return None;
    }
    let label = role
        .as_ref()
        .map(|r| format!("{}/{}", r.provider, r.model))
        .unwrap_or_else(|| "stub/critic".to_string());
    let first = match ask(
        role.as_ref(),
        BLIND_SYSTEM_PROMPT,
        &blind_prompt(diff),
        accounting_parent,
        goal_id,
        dir,
    )
    .await
    {
        Ok((_, text)) => text,
        Err(why) => {
            return Some(IssueCriticRecord::failed(
                &label,
                format!("call 1 failed: {why}"),
            ))
        }
    };
    let Some(reconstruction) = parse_reconstruction(&first) else {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %goal_id,
            "the issue critic's reconstruction reply was unusable; no effect"
        );
        return Some(IssueCriticRecord::assemble(&label, None, None));
    };
    let second = match ask(
        role.as_ref(),
        COMPARE_SYSTEM_PROMPT,
        &compare_prompt(issue, &reconstruction),
        accounting_parent,
        goal_id,
        dir,
    )
    .await
    {
        Ok((_, text)) => text,
        Err(why) => {
            return Some(IssueCriticRecord {
                reconstruction: Some(reconstruction),
                ..IssueCriticRecord::failed(&label, format!("call 2 failed: {why}"))
            })
        }
    };
    let comparison = parse_comparison(&second);
    if comparison.is_none() {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %goal_id,
            "the issue critic's comparison reply was unusable; no effect"
        );
    }
    Some(IssueCriticRecord::assemble(
        &label,
        Some(reconstruction),
        comparison,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::platform_extensions::acceptance_landing as al;

    const RECON: &str =
        r#"{"summary":"s","expected_behaviour":"maxlength 254","inputs":"x","condition":"always"}"#;

    fn run(replies: Vec<Result<String, String>>) -> Option<IssueCriticRecord> {
        let _guard = stub_critic_replies(replies);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(critique(
            "the issue",
            "a diff",
            None,
            "goal",
            Path::new("."),
        ))
    }

    fn unverified(score: Option<f64>) -> CandidateAcceptance {
        CandidateAcceptance {
            outcome: Some(al::LandingTier::Unverified),
            score,
            ..CandidateAcceptance::default()
        }
    }

    #[test]
    fn malformed_replies_are_logged_and_have_no_effect() {
        for replies in [
            vec![Ok("not json".to_string())],
            vec![Ok(RECON.to_string()), Ok("{\"uncovered\": 3}".to_string())],
            vec![Err("timeout".to_string())],
            vec![Ok(RECON.to_string()), Err("timeout".to_string())],
        ] {
            let mut record = run(replies).expect("a record");
            assert!(record.error.is_some());
            let mut acceptance = unverified(Some(1.0));
            assert!(!apply_effect(&mut acceptance, &mut record, true));
            assert_eq!(acceptance.score, Some(1.0));
            assert!(acceptance.critic_uncovered.is_empty());
        }
    }

    #[test]
    fn high_confidence_uncovered_lowers_the_band_and_reaches_the_brief() {
        let mut record = run(vec![
            Ok(RECON.to_string()),
            Ok(r#"{"uncovered":["the value must come from the model field"],"extra":["a new helper"],"confidence":0.8}"#.to_string()),
        ])
        .unwrap();
        assert!(record.flags());
        let mut acceptance = unverified(Some(1.0));
        assert!(apply_effect(&mut acceptance, &mut record, true));
        assert_eq!(acceptance.score, Some(0.5));
        assert_eq!(
            (record.score_before, record.score_after),
            (Some(1.0), Some(0.5))
        );
        assert!(record.applied);
        // It survives the candidate log and reaches the escalation brief.
        let reread = CandidateAcceptance::from_value(&acceptance.to_value()).unwrap();
        let brief = al::escalation_brief(&reread).join("\n");
        assert!(brief.contains("Requirements the current change does not cover"));
        assert!(brief.contains("- the value must come from the model field"));
        assert!(brief.contains("Changes the issue did not ask for"));
        assert!(brief.contains("- a new helper"));
    }

    #[test]
    fn low_confidence_has_no_effect() {
        let mut record = run(vec![
            Ok(RECON.to_string()),
            Ok(r#"{"uncovered":["x"],"confidence":0.4}"#.to_string()),
        ])
        .unwrap();
        let mut acceptance = unverified(Some(1.0));
        assert!(!apply_effect(&mut acceptance, &mut record, true));
        assert_eq!(acceptance.score, Some(1.0));
        assert!(!record.applied);
        assert!(!al::escalation_brief(&acceptance)
            .join("\n")
            .contains("ISSUE_CRITIC"));
    }

    #[test]
    fn no_attempt_left_only_logs_the_finding() {
        let mut record = run(vec![
            Ok(RECON.to_string()),
            Ok(r#"{"uncovered":["x"],"confidence":0.9}"#.to_string()),
        ])
        .unwrap();
        let mut acceptance = unverified(Some(1.0));
        assert!(!apply_effect(&mut acceptance, &mut record, false));
        assert_eq!(acceptance.score, Some(1.0));
        assert_eq!(record.uncovered, vec!["x"]);
    }

    #[test]
    fn an_unscored_candidate_drops_to_the_bottom_band() {
        let mut record = run(vec![
            Ok(RECON.to_string()),
            Ok(r#"{"uncovered":["x"],"confidence":0.9}"#.to_string()),
        ])
        .unwrap();
        let mut acceptance = unverified(None);
        assert!(apply_effect(&mut acceptance, &mut record, true));
        assert_eq!(acceptance.score, Some(0.0));
    }

    #[test]
    fn the_per_goal_cap_counts_logged_records() {
        let entry = |tip: &str, critic: bool| {
            let mut e = serde_json::json!({ "tip": tip });
            if critic {
                e[ISSUE_CRITIC_ENTRY_KEY] = serde_json::json!({ "uncovered": [] });
            }
            e
        };
        let meta = serde_json::json!({
            "candidate_log": [entry("a", true), entry("b", true), entry("c", false)]
        });
        assert_eq!(examined_count(&meta), 2);
        assert!(permagent_eval::critic_replay::within_goal_cap(
            examined_count(&meta)
        ));
        assert!(already_examined(&meta, "a"));
        assert!(!already_examined(&meta, "c"));
        let full = serde_json::json!({
            "candidate_log": [entry("a", true), entry("b", true), entry("c", true)]
        });
        assert!(!permagent_eval::critic_replay::within_goal_cap(
            examined_count(&full)
        ));
    }

    #[test]
    fn enabled_parses() {
        assert!(parse_enabled(Some("1")) && parse_enabled(Some("True")));
        assert!(!parse_enabled(Some("0")) && !parse_enabled(None));
    }
}
