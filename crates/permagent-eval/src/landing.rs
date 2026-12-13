//! X4c: the landing rule of the execution-filter acceptance design, as one
//! pure function.
//!
//! The harness (`permagent::agents::platform_extensions::acceptance_landing`)
//! and the replay's `filters_plus_review_score` policy
//! ([`crate::replay::replay_task`]) both call [`acceptance_landing_decision`],
//! so "what the replay says would have landed" and "what the harness lands"
//! cannot drift apart. The rule, in words:
//!
//! 1. A candidate whose filters `Fail` never lands.
//! 2. Among the rest, the best lands: `Pass` before `Unverified`, then the
//!    higher reviewer score (no score counts as 0), then the SMALLER
//!    normalised diff (lane R3, `selector=minimal_diff`), then the higher tip
//!    standing, then the later attempt.
//! 3. A `Pass` lands on the filters alone (`filter_pass`); the reviewer is not
//!    asked.
//! 4. An `Unverified` best with a score at or above
//!    [`ACCEPTANCE_UNVERIFIED_LAND_SCORE`] lands (`unverified_reviewed(score)`).
//! 5. An `Unverified` best below it earns ONE escalated attempt when one is
//!    still possible. X2c: a PENALISED candidate (a baseline test newly
//!    fails; django-11815's correct tip always did) is scored 0 whatever the
//!    reviewer said, so it is below the bar (it earns the escalation), and an
//!    un-penalised candidate of the same tier beats it regardless of score.
//! 6. User ruling 2026-10-19: an `Unverified` candidate NEVER lands without a
//!    reviewer score round, EXCEPT in unattended runs (user ruling 2026-10-22,
//!    "benchmark/headless only", [`LandingPolicy::unattended_best_effort`]),
//!    where the best non-`Fail` candidate lands as `unverified_best_effort`
//!    when no escalation is left. In interactive use (the default policy) the
//!    veto stays: with no escalation left, a penalised best lands as
//!    `unverified_penalised(<score>)` only when the reviewer's own score
//!    cleared the bar; any other best below the bar is withheld
//!    ([`WithholdReason::ReviewedBelowBar`]). A best with no score at all (no
//!    reviewer could run, the spend gate refused, every round errored) lets a
//!    candidate a reviewer scored at the bar land instead, else it is withheld
//!    ([`WithholdReason::NotReviewed`]) (unattended: lands best-effort); it
//!    still does not spend an escalation. The harness parks or sends back a
//!    withheld goal with the reason. Why the unattended exception (W2, 2026-10-22):
//!    four correct candidates were withheld on a 0.0 diff-only reviewer score
//!    the execution filters could not confirm or refute, and a withheld
//!    candidate scores zero. A `Fail` never lands in any mode, and an unattended
//!    PENALISED best (a baseline test newly fails: real evidence against it) is
//!    still withheld unless its own reviewer score cleared the bar.

use std::cmp::Ordering;

/// The reviewer score at or above which an `Unverified` candidate lands with
/// its reviewer score as the basis. Replay evidence (b10, 30 SWE-bench tasks):
/// the recorded reviewer-veto policy landed 12 correct / lost 10 / 5 wrong; the
/// same candidates under the filters alone land 20 correct / lost 2 / 7 wrong
/// (the 2 lost are the history-read rejections). The reviewer vetoing on an
/// opinion cost 10 correct landings to prevent 3 wrong ones, so the score is
/// only a gate for the one escalation, never a veto: 0.5 is "uncertain" on
/// the approve=1 / uncertain=0.5 / request_changes=0 scale, i.e. an
/// uncertain reviewer still lets a filter-clean candidate land.
pub const ACCEPTANCE_UNVERIFIED_LAND_SCORE: f64 = 0.5;

/// Env var (read by the harness's headless landing policy only) that moves
/// the `Unverified` landing bar above [`ACCEPTANCE_UNVERIFIED_LAND_SCORE`].
/// A value above 1.0 means an `Unverified` candidate never lands on a
/// reviewer score alone: only a filter `Pass` lands, everything else earns
/// its escalation and is then withheld (or best-effort landed when that
/// policy is on). Harness measurement 2026-10-26: four of five wrong fixes
/// the frozen bench accepted landed as `unverified_reviewed` at or above 0.5.
pub const UNVERIFIED_LAND_SCORE_ENV: &str = "PERMAGENT_ACCEPTANCE_UNVERIFIED_LAND_SCORE";

/// The reviewer score of an approval.
pub const REVIEW_SCORE_APPROVE: f64 = 1.0;
/// The score that counts as a confident sign-off under [`LandingPolicy::confident`]:
/// an explicit APPROVE from the final reviewer.
pub const CONFIDENT_REVIEW_SCORE: f64 = REVIEW_SCORE_APPROVE;
/// The reviewer score of an "uncertain" review.
pub const REVIEW_SCORE_UNCERTAIN: f64 = 0.5;
/// The reviewer score of a request for changes.
pub const REVIEW_SCORE_REQUEST_CHANGES: f64 = 0.0;

/// The score a reviewer verdict label stands for; `None` for a label that is
/// not a verdict (an errored or interrupted round has no score).
pub fn reviewer_score_for_label(label: &str) -> Option<f64> {
    match label.trim() {
        "approved" | "approve" => Some(REVIEW_SCORE_APPROVE),
        "uncertain" => Some(REVIEW_SCORE_UNCERTAIN),
        "request_changes" => Some(REVIEW_SCORE_REQUEST_CHANGES),
        _ => None,
    }
}

/// What the deterministic filters said about a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LandingTier {
    /// Never lands.
    Fail,
    Unverified,
    Pass,
}

impl LandingTier {
    pub fn label(self) -> &'static str {
        match self {
            LandingTier::Fail => "fail",
            LandingTier::Unverified => "unverified",
            LandingTier::Pass => "pass",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pass" => Some(LandingTier::Pass),
            "unverified" => Some(LandingTier::Unverified),
            "fail" => Some(LandingTier::Fail),
            _ => None,
        }
    }
}

/// One candidate as the landing rule sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LandingCandidate {
    pub tier: LandingTier,
    /// The reviewer's soft score, when one was obtained.
    pub score: Option<f64>,
    /// The tip's standing, `nothing 0 .. landed 5`.
    pub standing_rank: u8,
    /// 1-based attempt number; later attempts win ties.
    pub attempt: u32,
    /// X2c: the filters recorded a score penalty (a baseline test newly
    /// fails). Its score then counts as 0.0 and it ranks below every
    /// un-penalised candidate of its tier.
    pub penalised: bool,
    /// X4d: how many filter facts passed outright. More verified facts wins
    /// between two candidates of the same tier and penalty, before the
    /// reviewer's score (b18 psf__requests-2931: two Unverified tips, the
    /// wrong one unverified by `applies_and_builds` + `no_newly_failing_tests`,
    /// the correct one only by `no_newly_failing_tests`; the score tie-break
    /// landed the wrong one).
    pub verified_facts: u8,
    /// Lane R3 (django-11964 b28, django-12273): the changed-line count of
    /// the candidate's normalised diff
    /// ([`crate::selector::diff_changed_lines`]); `None` when not measured.
    /// Between candidates otherwise tied on tier, penalty, verified facts and
    /// score, the smaller diff wins BEFORE tip standing and the later attempt,
    /// so a gold-identical one-line candidate is not outranked by a larger,
    /// wrong one from a later attempt. An unmeasured diff ranks as the
    /// largest.
    pub diff_lines: Option<u32>,
}

/// The `selector=` key of the minimal-diff tie-break (lane R3), as the
/// landing receipt and the candidate log print it.
pub const SELECTOR_MINIMAL_DIFF: &str = "minimal_diff";

/// Why a candidate lands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LandingBasis {
    /// The filters passed; no reviewer was needed.
    FilterPass,
    /// Unverified, and the reviewer's score cleared
    /// [`ACCEPTANCE_UNVERIFIED_LAND_SCORE`].
    UnverifiedReviewed(f64),
    /// Unverified, scored below the bar (or not scored) with no escalation
    /// left: the best candidate there is lands, and the record says so.
    /// Produced only under [`LandingPolicy::unattended_best_effort`] (user ruling
    /// 2026-10-22, benchmark/headless runs); never by the default policy
    /// (user ruling 2026-10-19). Older records carry it too.
    UnverifiedBestEffort,
    /// X2c: the best candidate carries a filter penalty (a baseline test
    /// newly fails) and no escalation is left; lands as a best effort. The
    /// number is the reviewer's own score (0 when none), not the 0.0 the
    /// rule ranked it by.
    UnverifiedPenalised(f64),
}

impl LandingBasis {
    /// The stable machine key.
    pub fn key(self) -> &'static str {
        match self {
            LandingBasis::FilterPass => "filter_pass",
            LandingBasis::UnverifiedReviewed(_) => "unverified_reviewed",
            LandingBasis::UnverifiedBestEffort => "unverified_best_effort",
            LandingBasis::UnverifiedPenalised(_) => "unverified_penalised",
        }
    }

    /// The text the end-of-run summary prints: `filter_pass`,
    /// `unverified_reviewed(0.5)`, `unverified_best_effort`,
    /// `unverified_penalised(0.5)`.
    pub fn label(self) -> String {
        match self {
            LandingBasis::UnverifiedReviewed(score) => {
                format!("unverified_reviewed({})", format_score(score))
            }
            LandingBasis::UnverifiedPenalised(score) => {
                format!("unverified_penalised({})", format_score(score))
            }
            other => other.key().to_string(),
        }
    }
}

/// A score as the records print it: `0`, `0.5`, `1`.
pub fn format_score(score: f64) -> String {
    let text = format!("{score:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() {
        "0".to_string()
    } else {
        text.to_string()
    }
}

/// What the landing rule decided.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LandingDecision {
    /// Land `candidates[index]` on `basis`.
    Land { index: usize, basis: LandingBasis },
    /// The best candidate (`index`) is an `Unverified` one scored below the
    /// bar and an escalated attempt is still possible: spend it first.
    Escalate { index: usize },
    /// User ruling 2026-10-19: the best candidate (`index`) is `Unverified` and may
    /// not land, for `reason`; nothing lands.
    Withhold {
        index: usize,
        reason: WithholdReason,
    },
    /// Nothing may land: no candidate, or every candidate failed its filters.
    Hold,
}

/// Why an `Unverified` best candidate is withheld from landing (user ruling
/// 2026-10-19: an `Unverified` candidate never lands without a reviewer score
/// round).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WithholdReason {
    /// No reviewer round produced a score: none could run, the spend gate
    /// refused, or every round errored.
    NotReviewed,
    /// A reviewer scored it below [`ACCEPTANCE_UNVERIFIED_LAND_SCORE`] and no
    /// escalated attempt is left.
    ReviewedBelowBar,
}

impl WithholdReason {
    /// The stable machine key.
    pub fn key(self) -> &'static str {
        match self {
            WithholdReason::NotReviewed => "not_reviewed",
            WithholdReason::ReviewedBelowBar => "reviewed_below_bar",
        }
    }
}

/// The score the rule ranks and gates a candidate by: a penalised one counts
/// as 0.0 (X2c), whatever the reviewer said; `None` stays "no score".
fn effective_score(c: &LandingCandidate) -> Option<f64> {
    if c.penalised {
        Some(0.0)
    } else {
        c.score
    }
}

/// The order candidates land in: tier, then un-penalised before penalised
/// (X2c), then more verified filter facts (X4d), then score (no score = 0),
/// then the smaller normalised diff (lane R3), then tip standing, then the
/// later attempt.
pub fn landing_order(a: &LandingCandidate, b: &LandingCandidate) -> Ordering {
    let key = |c: &LandingCandidate| {
        (
            c.tier,
            !c.penalised,
            c.verified_facts,
            effective_score(c).map_or(0, |s| (s * 1000.0).round() as i64),
            std::cmp::Reverse(c.diff_lines.unwrap_or(u32::MAX)),
            c.standing_rank,
            c.attempt,
        )
    };
    key(a).cmp(&key(b))
}

/// Lane R3: whether the minimal-diff rule is what put `candidates[index]`
/// ahead: another non-`Fail` candidate ties it on tier, penalty, verified
/// facts and score but has a larger (or unmeasured) diff. The harness names it
/// `selector=minimal_diff` on the landing receipt; the replay reports the same.
pub fn minimal_diff_decided(candidates: &[LandingCandidate], index: usize) -> bool {
    let Some(chosen) = candidates.get(index) else {
        return false;
    };
    let Some(lines) = chosen.diff_lines else {
        return false;
    };
    let prefix = |c: &LandingCandidate| {
        (
            c.tier,
            !c.penalised,
            c.verified_facts,
            effective_score(c).map_or(0, |s| (s * 1000.0).round() as i64),
        )
    };
    candidates.iter().enumerate().any(|(i, other)| {
        i != index
            && other.tier != LandingTier::Fail
            && prefix(other) == prefix(chosen)
            && other.diff_lines.unwrap_or(u32::MAX) > lines
    })
}

/// The best un-penalised `Unverified` candidate a reviewer scored at or above
/// the bar, with its score: what may land when the overall best has no score.
fn best_reviewed_at_bar(candidates: &[LandingCandidate], bar: f64) -> Option<(usize, f64)> {
    candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.tier == LandingTier::Unverified && !c.penalised)
        .filter_map(|(i, c)| {
            c.score
                .filter(|score| *score >= bar)
                .map(|score| (i, c, score))
        })
        .max_by(|(ia, a, _), (ib, b, _)| landing_order(a, b).then(ia.cmp(ib)))
        .map(|(i, _, score)| (i, score))
}

/// Switches on the landing rule that depend on how the run is driven, not on
/// the candidates. The default is the interactive policy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LandingPolicy {
    /// The reviewer score at or above which an `Unverified` candidate lands
    /// (`unverified_reviewed`). [`ACCEPTANCE_UNVERIFIED_LAND_SCORE`] by
    /// default; the headless policy may raise it from
    /// [`UNVERIFIED_LAND_SCORE_ENV`]. Above 1.0 no score can clear it.
    pub unverified_land_score: f64,
    /// User ruling 2026-10-22 ("benchmark/headless only"): in an unattended run,
    /// land the best non-`Fail` `Unverified` candidate as
    /// `unverified_best_effort` instead of withholding it for a low or
    /// missing reviewer score once no escalation is left. OFF by default;
    /// only the headless/eval path turns it on, never the interactive app.
    pub unattended_best_effort: bool,
    /// X2c: with no escalation left, a filter-penalised candidate the reviewer
    /// scored at the bar may still land as `unverified_penalised`. Off under
    /// [`LandingPolicy::confident`].
    pub land_penalised: bool,
}

/// Env var the eval driver sets (to `1`) on every benchmark child process. The
/// harness reads it only inside a headless auto-land run; the interactive
/// daemon/app never installs a headless policy, so it can never act on it.
pub const UNATTENDED_BEST_EFFORT_ENV: &str = "PERMAGENT_UNATTENDED_BEST_EFFORT";

impl Default for LandingPolicy {
    fn default() -> Self {
        Self {
            unverified_land_score: ACCEPTANCE_UNVERIFIED_LAND_SCORE,
            unattended_best_effort: false,
            land_penalised: true,
        }
    }
}

impl LandingPolicy {
    /// The unattended (headless / benchmark) policy. Since 2026-11-08 only the
    /// eval driver's benchmark submission uses it; product runs use
    /// [`LandingPolicy::confident`].
    pub const fn unattended() -> Self {
        Self {
            unverified_land_score: ACCEPTANCE_UNVERIFIED_LAND_SCORE,
            unattended_best_effort: true,
            land_penalised: true,
        }
    }

    /// User ruling 2026-11-08 ("it should never push work that it isn't
    /// confident about"; Astra consult, docs/research/ASTRA_LANDING_POLICY_2026-11-08.md):
    /// the policy of every product landing, interactive or headless. An
    /// `Unverified` candidate lands only on an explicit APPROVE from the final
    /// reviewer (after the review ladder's escalations). UNCERTAIN, a
    /// filter-penalised candidate and best effort never land; withheld work is
    /// kept for review.
    pub const fn confident() -> Self {
        Self {
            unverified_land_score: CONFIDENT_REVIEW_SCORE,
            unattended_best_effort: false,
            land_penalised: false,
        }
    }

    /// Raise (or lower) the `Unverified` landing bar. Non-finite or negative
    /// values are ignored so a bad setting cannot authorise more landings.
    pub fn with_unverified_land_score(mut self, score: f64) -> Self {
        if score.is_finite() && score >= 0.0 {
            self.unverified_land_score = score;
        }
        self
    }
}

/// The pure landing decision over every candidate of one goal, under the
/// default (interactive) policy.
/// `escalation_available`: one more (escalated) attempt can still be made.
pub fn acceptance_landing_decision(
    candidates: &[LandingCandidate],
    escalation_available: bool,
) -> LandingDecision {
    acceptance_landing_decision_with_policy(
        candidates,
        escalation_available,
        LandingPolicy::default(),
    )
}

/// [`acceptance_landing_decision`] under an explicit [`LandingPolicy`].
pub fn acceptance_landing_decision_with_policy(
    candidates: &[LandingCandidate],
    escalation_available: bool,
    policy: LandingPolicy,
) -> LandingDecision {
    let best = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.tier != LandingTier::Fail)
        .max_by(|(ia, a), (ib, b)| landing_order(a, b).then(ia.cmp(ib)));
    let Some((index, best)) = best else {
        return LandingDecision::Hold;
    };
    match (best.tier, effective_score(best)) {
        (LandingTier::Pass, _) => LandingDecision::Land {
            index,
            basis: LandingBasis::FilterPass,
        },
        (_, Some(score)) if score >= policy.unverified_land_score => LandingDecision::Land {
            index,
            basis: LandingBasis::UnverifiedReviewed(score),
        },
        (_, Some(_)) if escalation_available => LandingDecision::Escalate { index },
        // No reviewer score round: never lands. A candidate a reviewer scored
        // at the bar may land instead; otherwise nothing does.
        _ if best.score.is_none() => {
            match best_reviewed_at_bar(candidates, policy.unverified_land_score) {
                Some((reviewed, score)) => LandingDecision::Land {
                    index: reviewed,
                    basis: LandingBasis::UnverifiedReviewed(score),
                },
                None if policy.unattended_best_effort && !best.penalised => LandingDecision::Land {
                    index,
                    basis: LandingBasis::UnverifiedBestEffort,
                },
                None => LandingDecision::Withhold {
                    index,
                    reason: WithholdReason::NotReviewed,
                },
            }
        }
        // X2c: the reviewer approved it; only the filters' penalty keeps it
        // below the bar, and no escalation is left.
        _ if policy.land_penalised
            && best.penalised
            && best
                .score
                .is_some_and(|score| score >= policy.unverified_land_score) =>
        {
            LandingDecision::Land {
                index,
                basis: LandingBasis::UnverifiedPenalised(best.score.unwrap_or(0.0)),
            }
        }
        // User ruling 2026-10-22: unattended, nothing left to try, and the filters
        // neither failed it nor flagged a regression: land it and say so.
        _ if policy.unattended_best_effort && !best.penalised => LandingDecision::Land {
            index,
            basis: LandingBasis::UnverifiedBestEffort,
        },
        _ => LandingDecision::Withhold {
            index,
            reason: WithholdReason::ReviewedBelowBar,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(tier: LandingTier, score: Option<f64>, attempt: u32) -> LandingCandidate {
        LandingCandidate {
            tier,
            score,
            standing_rank: 0,
            attempt,
            penalised: false,
            verified_facts: 0,
            diff_lines: None,
        }
    }

    fn penalised(score: Option<f64>, attempt: u32) -> LandingCandidate {
        LandingCandidate {
            penalised: true,
            ..c(LandingTier::Unverified, score, attempt)
        }
    }

    // ── User ruling 2026-10-22: unattended best-effort landing ─────────────

    /// (a) unattended, Unverified best scored 0.0, no escalation: lands.
    /// (b) the default policy withholds exactly as before.
    #[test]
    fn a_raised_bar_withholds_a_reviewed_unverified_candidate_until_escalation() {
        let reviewed = [c(LandingTier::Unverified, Some(0.9), 1)];
        // Default bar: 0.9 lands as unverified_reviewed.
        assert_eq!(
            acceptance_landing_decision_with_policy(&reviewed, false, LandingPolicy::default()),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedReviewed(0.9)
            }
        );
        let strict = LandingPolicy::default().with_unverified_land_score(1.5);
        // Above the bar nothing lands on a score: escalate while possible...
        assert_eq!(
            acceptance_landing_decision_with_policy(&reviewed, true, strict),
            LandingDecision::Escalate { index: 0 }
        );
        // ...then withhold rather than land.
        assert_eq!(
            acceptance_landing_decision_with_policy(&reviewed, false, strict),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::ReviewedBelowBar
            }
        );
        // A filter Pass still lands under any bar.
        let passed = [c(LandingTier::Pass, None, 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&passed, false, strict),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::FilterPass
            }
        );
        // Bad values never move the bar.
        assert_eq!(
            LandingPolicy::default()
                .with_unverified_land_score(-1.0)
                .unverified_land_score,
            ACCEPTANCE_UNVERIFIED_LAND_SCORE
        );
    }

    #[test]
    fn unattended_unverified_zero_score_lands_best_effort_and_default_withholds() {
        let set = [c(LandingTier::Unverified, Some(0.0), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&set, false, LandingPolicy::unattended()),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedBestEffort
            }
        );
        let expected = LandingDecision::Withhold {
            index: 0,
            reason: WithholdReason::ReviewedBelowBar,
        };
        assert_eq!(acceptance_landing_decision(&set, false), expected);
        assert_eq!(
            acceptance_landing_decision_with_policy(&set, false, LandingPolicy::default()),
            expected
        );
        assert!(!LandingPolicy::default().unattended_best_effort);
    }

    /// (c) a Fail best never lands, even unattended.
    #[test]
    fn unattended_never_lands_a_fail() {
        let set = [c(LandingTier::Fail, Some(1.0), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&set, false, LandingPolicy::unattended()),
            LandingDecision::Hold
        );
        // A Fail does not displace an Unverified one either.
        let set = [
            c(LandingTier::Fail, Some(1.0), 2),
            c(LandingTier::Unverified, Some(0.0), 1),
        ];
        assert_eq!(
            acceptance_landing_decision_with_policy(&set, false, LandingPolicy::unattended()),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::UnverifiedBestEffort
            }
        );
    }

    /// (d) unscored best, unattended: lands best-effort (a reviewed-at-bar
    /// candidate elsewhere still wins first); default stays NotReviewed.
    #[test]
    fn unattended_unscored_best_lands_best_effort() {
        let set = [c(LandingTier::Unverified, None, 1)];
        for escalation_available in [true, false] {
            assert_eq!(
                acceptance_landing_decision_with_policy(
                    &set,
                    escalation_available,
                    LandingPolicy::unattended()
                ),
                LandingDecision::Land {
                    index: 0,
                    basis: LandingBasis::UnverifiedBestEffort
                }
            );
            assert_eq!(
                acceptance_landing_decision(&set, escalation_available),
                LandingDecision::Withhold {
                    index: 0,
                    reason: WithholdReason::NotReviewed
                }
            );
        }
        let unscored_more_facts = LandingCandidate {
            verified_facts: 3,
            ..c(LandingTier::Unverified, None, 2)
        };
        let reviewed = c(LandingTier::Unverified, Some(0.5), 1);
        assert_eq!(
            acceptance_landing_decision_with_policy(
                &[unscored_more_facts, reviewed],
                false,
                LandingPolicy::unattended()
            ),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::UnverifiedReviewed(0.5)
            }
        );
    }

    /// (e) the one escalation is still taken first when available; a Pass and
    /// a reviewed-at-bar candidate land as before; a penalised best stays
    /// withheld unattended.
    #[test]
    fn unattended_still_takes_the_escalation_first_and_keeps_other_rules() {
        let policy = LandingPolicy::unattended();
        let low = [c(LandingTier::Unverified, Some(0.0), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&low, true, policy),
            LandingDecision::Escalate { index: 0 }
        );
        let pass = [c(LandingTier::Pass, None, 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&pass, false, policy),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::FilterPass
            }
        );
        let at_bar = [c(LandingTier::Unverified, Some(0.5), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&at_bar, false, policy),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedReviewed(0.5)
            }
        );
        assert_eq!(
            acceptance_landing_decision_with_policy(&[penalised(Some(0.0), 1)], false, policy),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::ReviewedBelowBar
            }
        );
        assert_eq!(
            acceptance_landing_decision_with_policy(&[penalised(Some(1.0), 1)], false, policy),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedPenalised(1.0)
            }
        );
    }

    /// X4d: b18 psf__requests-2931 shape. The earlier attempt verified one
    /// more fact (its `applies_and_builds` passed) and wins over a later,
    /// higher-scored tip; equal counts fall through to the score.
    #[test]
    fn x4d_more_verified_facts_beats_a_later_higher_scored_tip() {
        let correct = LandingCandidate {
            verified_facts: 2,
            ..c(LandingTier::Unverified, Some(0.25), 1)
        };
        let wrong = LandingCandidate {
            verified_facts: 1,
            ..c(LandingTier::Unverified, Some(0.4), 2)
        };
        // Both are below the bar with no escalation left, so the chosen one
        // is withheld (user ruling 2026-10-19); it is still the one with more
        // verified facts.
        assert_eq!(
            acceptance_landing_decision(&[correct, wrong], false),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::ReviewedBelowBar
            }
        );
        assert_eq!(
            acceptance_landing_decision(&[wrong, correct], false),
            LandingDecision::Withhold {
                index: 1,
                reason: WithholdReason::ReviewedBelowBar
            }
        );
    }

    #[test]
    fn x4d_equal_verified_facts_fall_through_to_the_score() {
        let low = LandingCandidate {
            verified_facts: 1,
            ..c(LandingTier::Unverified, Some(0.5), 2)
        };
        let high = LandingCandidate {
            verified_facts: 1,
            ..c(LandingTier::Unverified, Some(0.9), 1)
        };
        assert_eq!(
            acceptance_landing_decision(&[low, high], false),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::UnverifiedReviewed(0.9)
            }
        );
    }

    #[test]
    fn x4_pass_lands_without_a_score_and_beats_a_scored_unverified() {
        let set = [
            c(LandingTier::Unverified, Some(1.0), 3),
            c(LandingTier::Pass, None, 1),
        ];
        assert_eq!(
            acceptance_landing_decision(&set, true),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::FilterPass
            }
        );
    }

    #[test]
    fn x4_unverified_lands_at_the_bar_escalates_below_it_and_is_otherwise_withheld() {
        let at_bar = [c(LandingTier::Unverified, Some(0.5), 1)];
        assert_eq!(
            acceptance_landing_decision(&at_bar, true),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedReviewed(0.5)
            }
        );
        let low = [c(LandingTier::Unverified, Some(0.0), 1)];
        assert_eq!(
            acceptance_landing_decision(&low, true),
            LandingDecision::Escalate { index: 0 }
        );
        assert_eq!(
            acceptance_landing_decision(&low, false),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::ReviewedBelowBar
            }
        );
        // No score never lands and never spends the escalation.
        let unscored = [c(LandingTier::Unverified, None, 1)];
        for escalation_available in [true, false] {
            assert_eq!(
                acceptance_landing_decision(&unscored, escalation_available),
                LandingDecision::Withhold {
                    index: 0,
                    reason: WithholdReason::NotReviewed
                }
            );
        }
    }

    #[test]
    fn x4_fail_never_lands_and_the_best_of_several_is_chosen() {
        assert_eq!(
            acceptance_landing_decision(&[c(LandingTier::Fail, Some(1.0), 1)], true),
            LandingDecision::Hold
        );
        assert_eq!(
            acceptance_landing_decision(&[], true),
            LandingDecision::Hold
        );
        let set = [
            c(LandingTier::Unverified, Some(0.5), 1),
            c(LandingTier::Fail, Some(1.0), 2),
            c(LandingTier::Unverified, Some(1.0), 3),
            c(LandingTier::Unverified, Some(1.0), 4),
        ];
        // Highest score, then the later attempt; the failing one is out.
        assert_eq!(
            acceptance_landing_decision(&set, false),
            LandingDecision::Land {
                index: 3,
                basis: LandingBasis::UnverifiedReviewed(1.0)
            }
        );
    }

    #[test]
    fn x4_labels_and_scores_print_stably() {
        assert_eq!(LandingBasis::FilterPass.label(), "filter_pass");
        assert_eq!(
            LandingBasis::UnverifiedReviewed(0.5).label(),
            "unverified_reviewed(0.5)"
        );
        assert_eq!(
            LandingBasis::UnverifiedReviewed(1.0).label(),
            "unverified_reviewed(1)"
        );
        assert_eq!(
            LandingBasis::UnverifiedBestEffort.label(),
            "unverified_best_effort"
        );
        assert_eq!(reviewer_score_for_label("approved"), Some(1.0));
        assert_eq!(reviewer_score_for_label("uncertain"), Some(0.5));
        assert_eq!(reviewer_score_for_label("request_changes"), Some(0.0));
        assert_eq!(reviewer_score_for_label("errored"), None);
    }

    /// X2c: a penalised candidate is scored 0 (so it escalates even when the
    /// reviewer approved it), lands as `unverified_penalised` when nothing
    /// is left to try, and loses to any un-penalised candidate.
    #[test]
    fn x2c_a_penalised_candidate_is_scored_zero_and_ranks_last() {
        let approved_but_penalised = [penalised(Some(1.0), 1)];
        assert_eq!(
            acceptance_landing_decision(&approved_but_penalised, true),
            LandingDecision::Escalate { index: 0 }
        );
        assert_eq!(
            acceptance_landing_decision(&approved_but_penalised, false),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedPenalised(1.0)
            }
        );
        // No reviewer reached: a penalty is still a known mark against it.
        assert_eq!(
            acceptance_landing_decision(&[penalised(None, 1)], true),
            LandingDecision::Escalate { index: 0 }
        );
        // ...but with nothing left and no reviewer score it is withheld.
        assert_eq!(
            acceptance_landing_decision(&[penalised(None, 1)], false),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::NotReviewed
            }
        );
        // An un-penalised Unverified beats a penalised one whatever the scores.
        let set = [
            penalised(Some(1.0), 2),
            c(LandingTier::Unverified, Some(0.5), 1),
        ];
        assert_eq!(
            acceptance_landing_decision(&set, true),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::UnverifiedReviewed(0.5)
            }
        );
        // The un-penalised one still ranks first; unscored, it is withheld.
        let unscored = [penalised(Some(1.0), 2), c(LandingTier::Unverified, None, 1)];
        assert_eq!(
            acceptance_landing_decision(&unscored, true),
            LandingDecision::Withhold {
                index: 1,
                reason: WithholdReason::NotReviewed
            }
        );
        // A Pass still beats everything; a Fail still never lands.
        let set = [penalised(Some(1.0), 3), c(LandingTier::Pass, None, 1)];
        assert_eq!(
            acceptance_landing_decision(&set, true),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::FilterPass
            }
        );
        assert_eq!(
            acceptance_landing_decision(
                &[LandingCandidate {
                    penalised: true,
                    ..c(LandingTier::Fail, Some(1.0), 1)
                }],
                true
            ),
            LandingDecision::Hold
        );
    }

    #[test]
    fn x2c_the_penalised_basis_prints_stably() {
        assert_eq!(
            LandingBasis::UnverifiedPenalised(0.5).label(),
            "unverified_penalised(0.5)"
        );
        assert_eq!(
            LandingBasis::UnverifiedPenalised(0.0).label(),
            "unverified_penalised(0)"
        );
        assert_eq!(
            LandingBasis::UnverifiedPenalised(1.0).key(),
            "unverified_penalised"
        );
    }

    /// Lane R3 (django-11964 b28, django-12273): a gold-identical one-line
    /// candidate beats a larger, wrong one from a LATER attempt that ties it
    /// on tier, facts and score; an unmeasured diff ranks as the largest; a
    /// higher score or more verified facts still beats a smaller diff.
    #[test]
    fn r3_the_smaller_diff_wins_before_standing_and_the_later_attempt() {
        let small = LandingCandidate {
            diff_lines: Some(2),
            ..c(LandingTier::Unverified, Some(0.5), 1)
        };
        let big = LandingCandidate {
            diff_lines: Some(40),
            standing_rank: 5,
            ..c(LandingTier::Unverified, Some(0.5), 2)
        };
        for set in [[small, big], [big, small]] {
            let LandingDecision::Land { index, .. } = acceptance_landing_decision(&set, false)
            else {
                panic!("lands");
            };
            assert_eq!(set[index].diff_lines, Some(2));
            assert!(minimal_diff_decided(&set, index));
        }
        // Unmeasured is the largest; both unmeasured falls back to standing/attempt.
        let unknown = c(LandingTier::Unverified, Some(0.5), 2);
        assert_eq!(
            acceptance_landing_decision(&[small, unknown], false),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedReviewed(0.5)
            }
        );
        let later = c(LandingTier::Unverified, Some(0.5), 3);
        let set = [unknown, later];
        assert!(matches!(
            acceptance_landing_decision(&set, false),
            LandingDecision::Land { index: 1, .. }
        ));
        assert!(!minimal_diff_decided(&set, 1));
        // The score and the verified facts still come first.
        let scored = LandingCandidate {
            diff_lines: Some(90),
            ..c(LandingTier::Unverified, Some(1.0), 1)
        };
        assert!(matches!(
            acceptance_landing_decision(&[small, scored], false),
            LandingDecision::Land { index: 1, .. }
        ));
        assert!(!minimal_diff_decided(&[small, scored], 1));
        let verified = LandingCandidate {
            verified_facts: 2,
            diff_lines: Some(90),
            ..c(LandingTier::Unverified, Some(0.5), 1)
        };
        assert!(matches!(
            acceptance_landing_decision(&[small, verified], false),
            LandingDecision::Land { index: 1, .. }
        ));
    }

    /// User ruling 2026-10-19: an unscored best never lands, but a candidate a reviewer
    /// scored at the bar elsewhere in the set does; with none, nothing lands.
    #[test]
    fn an_unscored_best_yields_to_a_reviewed_candidate_at_the_bar() {
        let unscored_more_facts = LandingCandidate {
            verified_facts: 3,
            ..c(LandingTier::Unverified, None, 2)
        };
        let reviewed = c(LandingTier::Unverified, Some(0.5), 1);
        assert_eq!(
            acceptance_landing_decision(&[unscored_more_facts, reviewed], false),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::UnverifiedReviewed(0.5)
            }
        );
        let reviewed_low = c(LandingTier::Unverified, Some(0.0), 1);
        assert_eq!(
            acceptance_landing_decision(&[unscored_more_facts, reviewed_low], false),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::NotReviewed
            }
        );
    }

    #[test]
    fn withhold_reasons_print_stably() {
        assert_eq!(WithholdReason::NotReviewed.key(), "not_reviewed");
        assert_eq!(WithholdReason::ReviewedBelowBar.key(), "reviewed_below_bar");
    }

    // ── User ruling 2026-11-08: never land without confidence ──────────────

    #[test]
    fn confident_policy_lands_only_a_filter_pass_or_an_approval() {
        let policy = LandingPolicy::confident();
        let uncertain = [c(LandingTier::Unverified, Some(REVIEW_SCORE_UNCERTAIN), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&uncertain, false, policy),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::ReviewedBelowBar
            },
            "UNCERTAIN never lands"
        );
        let rejected = [c(
            LandingTier::Unverified,
            Some(REVIEW_SCORE_REQUEST_CHANGES),
            1,
        )];
        assert_eq!(
            acceptance_landing_decision_with_policy(&rejected, false, policy),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::ReviewedBelowBar
            }
        );
        let unreviewed = [c(LandingTier::Unverified, None, 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&unreviewed, false, policy),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::NotReviewed
            },
            "no best effort"
        );
        let approved = [c(LandingTier::Unverified, Some(REVIEW_SCORE_APPROVE), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&approved, false, policy),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedReviewed(REVIEW_SCORE_APPROVE)
            }
        );
        let passed = [c(LandingTier::Pass, None, 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&passed, false, policy),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::FilterPass
            }
        );
    }

    #[test]
    fn confident_policy_never_lands_a_penalised_candidate_even_when_approved() {
        let approved_penalised = [penalised(Some(REVIEW_SCORE_APPROVE), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(
                &approved_penalised,
                false,
                LandingPolicy::confident()
            ),
            LandingDecision::Withhold {
                index: 0,
                reason: WithholdReason::ReviewedBelowBar
            }
        );
        // The legacy benchmark-submission policy still lands it (X2c).
        assert!(matches!(
            acceptance_landing_decision_with_policy(
                &approved_penalised,
                false,
                LandingPolicy::unattended()
            ),
            LandingDecision::Land {
                basis: LandingBasis::UnverifiedPenalised(_),
                ..
            }
        ));
    }

    #[test]
    fn confident_policy_still_asks_for_the_escalated_attempt_first() {
        let uncertain = [c(LandingTier::Unverified, Some(REVIEW_SCORE_UNCERTAIN), 1)];
        assert_eq!(
            acceptance_landing_decision_with_policy(&uncertain, true, LandingPolicy::confident()),
            LandingDecision::Escalate { index: 0 }
        );
    }
}
