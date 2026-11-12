//! AR: escalate the WORKER model for a goal's final attempt.
//!
//! On the benchmark the cheap worker solves most tasks on every build, and the
//! rest fail on every attempt with the same model: the worker's change fails
//! the hidden tests each time. The reviewer already escalates to a stronger
//! model after an uncertain verdict; the worker never did. This module holds
//! the two pure decisions that let a goal's last attempt go to a stronger
//! worker, and nothing else:
//!
//! - which model that is ([`resolve_escalation_worker`]): the `worker_escalation`
//!   role, configured like every other role
//!   (`PERMAGENT_ROLE_WORKER_ESCALATION_PROVIDER` / `_MODEL`, from config or
//!   the environment). Unset means the feature is off. No model is named here
//!   and none is derived: an escalation the user did not configure is never
//!   spent.
//! - whether to use it for this dispatch ([`escalation_decision`]): only on a
//!   re-dispatch, only after one of the failure shapes in
//!   [`EscalationTrigger`], only once per goal, and only when the goal's
//!   attempt/wall allowance has room for the attempt.
//!
//! `orchestrator::dispatch_goal_fn` applies the decision; the brief the
//! escalated attempt gets is `dispatch_brief::escalated_attempt_preamble`.

use super::role_map::{RoleModel, role_model_is_enforceable};

/// The role's name in the `role_models` receipt and in the config keys.
pub const WORKER_ESCALATION_ROLE: &str = "worker_escalation";

/// Config / environment key holding the escalation worker's provider id.
pub const WORKER_ESCALATION_PROVIDER_KEY: &str = "PERMAGENT_ROLE_WORKER_ESCALATION_PROVIDER";

/// Config / environment key holding the escalation worker's model id.
pub const WORKER_ESCALATION_MODEL_KEY: &str = "PERMAGENT_ROLE_WORKER_ESCALATION_MODEL";

/// Card metadata key recording that the goal's escalation was used:
/// `{session, provider, model, reason}`. Its presence is the once-per-goal
/// guard. `session` is the escalated attempt's own worker session, known only
/// after the spawn, so it is stamped by the completion of the claim.
pub const WORKER_ESCALATED_METADATA_KEY: &str = "worker_escalated";

/// What the end-of-run summary's line for the escalated attempt says after
/// its end: `worker escalation: ran on <provider>/<model> (<reason>)`. The
/// eval report reads the attempt back by this marker, so the words are a
/// contract (`permagent-eval`'s `harness_log::WORKER_ESCALATION_ATTEMPT_MARKER`).
pub const WORKER_ESCALATION_ATTEMPT_MARKER: &str = "worker escalation:";

/// Appended to that note when the escalated attempt's tip is the change the
/// goal reports (`reported_candidate`), i.e. the escalated attempt produced
/// the landed or candidate change (`harness_log::WORKER_ESCALATION_REPORTED_PHRASE`).
pub const WORKER_ESCALATION_REPORTED_PHRASE: &str = "its tip is the change the goal reports";

/// Pure: the end-of-run note for an attempt, from the card's
/// `worker_escalated` record when it names `session_id`. `reported`: the goal's
/// reported change came from this attempt. `None` for any other attempt.
pub fn attempt_note(
    record: &serde_json::Value,
    session_id: &str,
    reported_session: Option<&str>,
) -> Option<String> {
    let text = |key: &str| record.get(key).and_then(|v| v.as_str()).unwrap_or("");
    if text("session") != session_id {
        return None;
    }
    let mut note = format!(
        " \u{2014} {WORKER_ESCALATION_ATTEMPT_MARKER} ran on {}/{} ({})",
        text("provider"),
        text("model"),
        text("reason")
    );
    if reported_session == Some(session_id) {
        note.push_str(&format!("; {WORKER_ESCALATION_REPORTED_PHRASE}"));
    }
    Some(note)
}

/// Review rounds that requested changes (a send-back, or the one rejection
/// recovery) after which a re-dispatch is escalated.
pub const ESCALATE_AFTER_REVIEW_REQUESTS: u64 = 2;

/// Why a goal's next attempt goes to the escalation worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationTrigger {
    /// The independent review requested changes twice
    /// ([`ESCALATE_AFTER_REVIEW_REQUESTS`]).
    ReviewRequestedChangesTwice,
    /// The goal was already sent back once because its check passes without
    /// the change, and is coming back again.
    NonDiscriminatingSendBack,
    /// The latest candidate failed the goal's own completion check.
    FailedOwnCheck,
    /// The latest attempt stopped unfinished (`turn_cap` or `stalled`) with no
    /// verified pass, after its one same-model continuation.
    UnfinishedNoVerifiedPass(&'static str),
    /// X4a: the latest candidate passed no failing filter but could not be
    /// verified, and a reviewer scored it below the landing bar; the goal's
    /// one escalated attempt is spent before the best candidate lands.
    LowAcceptanceScore,
    /// X6a: the latest candidate FAILED a deterministic acceptance filter. A
    /// second same-model Fail parked the goal, so the filter Fail never
    /// reached this worker; the goal's one escalated attempt is now its
    /// second try.
    AcceptanceFail,
}

/// X6a: why the acceptance landing rule asked for the escalated attempt (the
/// value of the card's `acceptance_escalation_requested`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptanceEscalation {
    /// The candidate failed a deterministic filter.
    Fail,
    /// The candidate was unverified and scored below the landing bar.
    LowScore,
}

impl EscalationTrigger {
    /// The reason recorded on the card and named in the end-of-run summary.
    pub fn reason(&self) -> String {
        match self {
            Self::ReviewRequestedChangesTwice => "review_requested_changes_twice".to_string(),
            Self::NonDiscriminatingSendBack => "non_discriminating_send_back".to_string(),
            Self::FailedOwnCheck => "failed_own_check".to_string(),
            Self::UnfinishedNoVerifiedPass(kind) => format!("{kind}_no_verified_pass"),
            Self::LowAcceptanceScore => "acceptance_unverified_low_score".to_string(),
            Self::AcceptanceFail => "acceptance_filter_fail".to_string(),
        }
    }
}

/// Everything [`escalation_decision`] reads, taken from the card and the run.
/// Every field is a fact about the goal so far; none is a guess.
#[derive(Debug, Clone, Default)]
pub struct EscalationFacts {
    /// Whether an enforceable escalation worker is configured.
    pub worker_configured: bool,
    /// Attempts already dispatched for the goal (`attempt_count`, before this
    /// dispatch). Zero is the first attempt: never escalated.
    pub prior_attempts: u64,
    /// The goal's `worker_escalated` record exists.
    pub already_escalated: bool,
    /// Review rounds that sent the goal back (`review_send_back_count`).
    pub review_send_backs: u64,
    /// A reviewer's plain rejection already returned the goal once.
    pub review_rejection_recovery_used: bool,
    /// The one send-back for a check that passes without the change was used.
    pub non_discriminating_send_back_used: bool,
    /// The latest dispatch verdict is a failure and the failing completion
    /// check's output is on the card.
    pub failed_own_check: bool,
    /// The latest attempt ended `turn_cap` or `stalled`.
    pub unfinished_kind: Option<&'static str>,
    /// The one same-model continuation of an unfinished attempt was used.
    pub unfinished_continuation_used: bool,
    /// The latest verdict is a pass.
    pub verified_pass: bool,
    /// Whether the goal's attempt budget, the headless dispatch allowance and
    /// the wall budget have room for this attempt.
    pub room: bool,
    /// X4a/X6a: the acceptance landing rule asked for the one escalated
    /// attempt (`acceptance_escalation_requested` on the card), and why.
    pub acceptance_escalation: Option<AcceptanceEscalation>,
}

/// Why no escalation happens, for the log. `Ok` carries the trigger.
pub fn escalation_decision(f: &EscalationFacts) -> Result<EscalationTrigger, &'static str> {
    if !f.worker_configured {
        return Err("no escalation worker is configured");
    }
    if f.prior_attempts == 0 {
        return Err("the first attempt is never escalated");
    }
    if f.already_escalated {
        return Err("the goal was already escalated once");
    }
    if !f.room {
        return Err("the goal has no allowance or wall room for another attempt");
    }
    match f.acceptance_escalation {
        Some(AcceptanceEscalation::Fail) => return Ok(EscalationTrigger::AcceptanceFail),
        Some(AcceptanceEscalation::LowScore) => return Ok(EscalationTrigger::LowAcceptanceScore),
        None => {}
    }
    let review_requests = f.review_send_backs + u64::from(f.review_rejection_recovery_used);
    if review_requests >= ESCALATE_AFTER_REVIEW_REQUESTS {
        return Ok(EscalationTrigger::ReviewRequestedChangesTwice);
    }
    if f.non_discriminating_send_back_used {
        return Ok(EscalationTrigger::NonDiscriminatingSendBack);
    }
    if f.failed_own_check && !f.verified_pass {
        return Ok(EscalationTrigger::FailedOwnCheck);
    }
    if let Some(kind) = f.unfinished_kind {
        if f.unfinished_continuation_used && !f.verified_pass {
            return Ok(EscalationTrigger::UnfinishedNoVerifiedPass(kind));
        }
    }
    Err("the previous attempts did not end in an escalation trigger")
}

/// Pure: the escalation worker from a key reader. `Some` only when BOTH keys
/// are present and non-empty and the pair is one an in-process worker can
/// enforce; a half-configured role is off, like every other role.
pub fn resolve_escalation_worker(read: impl Fn(&str) -> Option<String>) -> Option<RoleModel> {
    let non_empty = |key: &str| {
        read(key)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let mapping = RoleModel {
        provider: non_empty(WORKER_ESCALATION_PROVIDER_KEY)?,
        model: non_empty(WORKER_ESCALATION_MODEL_KEY)?,
    };
    role_model_is_enforceable(&mapping).then_some(mapping)
}

/// The configured escalation worker, from the global config (which reads the
/// environment first). `None` when unset: the feature is off.
pub fn escalation_worker() -> Option<RoleModel> {
    let cfg = crate::config::Config::global();
    resolve_escalation_worker(|k| cfg.get_param::<String>(k).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn reader(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    /// A goal on its second attempt with room, an escalation worker set, and
    /// nothing yet that says the attempt failed in a way that warrants it.
    fn base() -> EscalationFacts {
        EscalationFacts {
            worker_configured: true,
            prior_attempts: 1,
            room: true,
            ..Default::default()
        }
    }

    #[test]
    fn ar_role_resolves_from_config_keys_and_is_off_when_unset_or_half_set() {
        let read = reader(&[
            (WORKER_ESCALATION_PROVIDER_KEY, "fake-prov"),
            (WORKER_ESCALATION_MODEL_KEY, " fake-strong "),
        ]);
        assert_eq!(
            resolve_escalation_worker(&read),
            Some(RoleModel {
                provider: "fake-prov".into(),
                model: "fake-strong".into(),
            })
        );
        assert_eq!(resolve_escalation_worker(reader(&[])), None);
        assert_eq!(
            resolve_escalation_worker(reader(&[(WORKER_ESCALATION_PROVIDER_KEY, "fake-prov")])),
            None,
            "a provider with no model is off"
        );
        assert_eq!(
            resolve_escalation_worker(reader(&[
                (WORKER_ESCALATION_PROVIDER_KEY, "fake-prov"),
                (WORKER_ESCALATION_MODEL_KEY, "  "),
            ])),
            None
        );
        assert_eq!(
            WORKER_ESCALATION_PROVIDER_KEY,
            "PERMAGENT_ROLE_WORKER_ESCALATION_PROVIDER"
        );
    }

    #[test]
    fn ar_role_refuses_a_pair_the_worker_adapter_cannot_enforce() {
        let read = reader(&[
            (WORKER_ESCALATION_PROVIDER_KEY, "cursor-agent"),
            (WORKER_ESCALATION_MODEL_KEY, "any"),
        ]);
        assert_eq!(resolve_escalation_worker(read), None);
    }

    #[test]
    fn ar_escalation_fires_on_each_listed_trigger() {
        let mut f = base();
        f.review_send_backs = 2;
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::ReviewRequestedChangesTwice)
        );

        let mut f = base();
        f.review_send_backs = 1;
        assert!(escalation_decision(&f).is_err(), "one request is not two");
        f.review_rejection_recovery_used = true;
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::ReviewRequestedChangesTwice),
            "a send-back plus the rejection recovery is two requests"
        );

        let mut f = base();
        f.non_discriminating_send_back_used = true;
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::NonDiscriminatingSendBack)
        );

        let mut f = base();
        f.failed_own_check = true;
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::FailedOwnCheck)
        );

        for kind in ["turn_cap", "stalled"] {
            let mut f = base();
            f.unfinished_kind = Some(kind);
            f.unfinished_continuation_used = true;
            assert_eq!(
                escalation_decision(&f),
                Ok(EscalationTrigger::UnfinishedNoVerifiedPass(kind))
            );
        }
    }

    #[test]
    fn ar_unfinished_attempt_keeps_its_one_same_model_continuation_first() {
        let mut f = base();
        f.unfinished_kind = Some("stalled");
        f.unfinished_continuation_used = false;
        assert!(escalation_decision(&f).is_err());
        f.unfinished_continuation_used = true;
        f.verified_pass = true;
        assert!(
            escalation_decision(&f).is_err(),
            "a verified pass is not escalated"
        );
    }

    #[test]
    fn ar_escalation_never_fires_on_the_first_attempt_twice_or_without_room() {
        let mut f = base();
        f.review_send_backs = 3;
        f.prior_attempts = 0;
        assert_eq!(
            escalation_decision(&f),
            Err("the first attempt is never escalated")
        );

        let mut f = base();
        f.review_send_backs = 3;
        f.already_escalated = true;
        assert_eq!(
            escalation_decision(&f),
            Err("the goal was already escalated once")
        );

        let mut f = base();
        f.review_send_backs = 3;
        f.room = false;
        assert!(escalation_decision(&f).is_err());

        let mut f = base();
        f.review_send_backs = 3;
        f.worker_configured = false;
        assert_eq!(
            escalation_decision(&f),
            Err("no escalation worker is configured")
        );

        assert!(
            escalation_decision(&base()).is_err(),
            "no trigger, no escalation"
        );
    }

    #[test]
    fn ar_attempt_note_names_only_the_escalated_session() {
        let record = serde_json::json!({
            "session": "s-3", "provider": "fake-prov", "model": "fake-strong",
            "reason": "failed_own_check"
        });
        assert_eq!(attempt_note(&record, "s-2", None), None);
        let note = attempt_note(&record, "s-3", None).unwrap();
        assert!(note.contains(WORKER_ESCALATION_ATTEMPT_MARKER), "{note}");
        assert!(
            note.contains("fake-prov/fake-strong (failed_own_check)"),
            "{note}"
        );
        assert!(!note.contains(WORKER_ESCALATION_REPORTED_PHRASE), "{note}");
        let reported = attempt_note(&record, "s-3", Some("s-3")).unwrap();
        assert!(
            reported.contains(WORKER_ESCALATION_REPORTED_PHRASE),
            "{reported}"
        );
        let other = attempt_note(&record, "s-3", Some("s-1")).unwrap();
        assert!(
            !other.contains(WORKER_ESCALATION_REPORTED_PHRASE),
            "{other}"
        );
    }

    #[test]
    fn x4_a_low_acceptance_score_asks_for_the_one_escalation() {
        let mut f = base();
        assert!(escalation_decision(&f).is_err());
        f.acceptance_escalation = Some(AcceptanceEscalation::LowScore);
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::LowAcceptanceScore)
        );
        assert_eq!(
            EscalationTrigger::LowAcceptanceScore.reason(),
            "acceptance_unverified_low_score"
        );
        f.already_escalated = true;
        assert!(escalation_decision(&f).is_err(), "only once per goal");
        f.already_escalated = false;
        f.room = false;
        assert!(escalation_decision(&f).is_err(), "never past the allowance");
    }

    /// X6a: a filter Fail asks for the escalated attempt with its own trigger,
    /// a low score keeps its trigger, and no request falls through.
    #[test]
    fn x6a_a_filter_fail_asks_for_the_escalated_attempt_with_its_own_trigger() {
        let mut f = base();
        assert!(escalation_decision(&f).is_err());
        f.acceptance_escalation = Some(AcceptanceEscalation::Fail);
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::AcceptanceFail)
        );
        assert_eq!(
            EscalationTrigger::AcceptanceFail.reason(),
            "acceptance_filter_fail"
        );
        f.acceptance_escalation = Some(AcceptanceEscalation::LowScore);
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::LowAcceptanceScore)
        );
        assert_eq!(
            EscalationTrigger::LowAcceptanceScore.reason(),
            "acceptance_unverified_low_score"
        );
        // None falls through to the other triggers.
        f.acceptance_escalation = None;
        f.failed_own_check = true;
        assert_eq!(
            escalation_decision(&f),
            Ok(EscalationTrigger::FailedOwnCheck)
        );
        // The same gates apply.
        f.acceptance_escalation = Some(AcceptanceEscalation::Fail);
        f.already_escalated = true;
        assert!(escalation_decision(&f).is_err(), "only once per goal");
        f.already_escalated = false;
        f.prior_attempts = 0;
        assert!(escalation_decision(&f).is_err(), "never the first attempt");
        f.prior_attempts = 1;
        f.room = false;
        assert!(escalation_decision(&f).is_err(), "never past the allowance");
        f.room = true;
        f.worker_configured = false;
        assert!(escalation_decision(&f).is_err(), "no worker, no escalation");
    }

    #[test]
    fn ar_trigger_reasons_are_stable_words() {
        assert_eq!(
            EscalationTrigger::UnfinishedNoVerifiedPass("turn_cap").reason(),
            "turn_cap_no_verified_pass"
        );
        assert_eq!(
            EscalationTrigger::FailedOwnCheck.reason(),
            "failed_own_check"
        );
    }
}
