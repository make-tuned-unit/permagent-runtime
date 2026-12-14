//! X2: the deterministic acceptance filter, as the harness uses it.
//!
//! One pure function of the evidence decides whether a candidate change may
//! land: [`AcceptanceFilter::evaluate`] over an [`AcceptanceInput`] gives an
//! [`AcceptanceVerdict`] (`Pass`, `Fail(reasons)` or `Unverified(reasons)`)
//! with one named fact per filter: applies + builds, no newly failing test
//! against the baseline, a validated reproducer passes, no test-file
//! weakening, no history reads. Any `Fail` fails; else any `Unverified` is
//! unverified; else `Pass`.
//!
//! The filter itself lives in `permagent_eval::acceptance` (this crate depends
//! on the eval crate, never the reverse) so the benchmark's `swe-replay` runs
//! the very same code over logged candidates; the `x2_` tests here pin that
//! equivalence. This module re-exports it and adapts the harness's own
//! records into its input: the X1 baseline card record, the issue reproducer
//! record, the verification observation and record.
//!
//! Nothing here runs a command, reads a file or asks a model.

use serde_json::Value;

pub use permagent_eval::acceptance::{
    analyze_test_changes, combine, evaluate_resolved, history_reads, is_test_config_path,
    is_test_path, newly_failing, AcceptanceConfig, AcceptanceFilter, AcceptanceInput,
    AcceptanceOutcome, AcceptanceVerdict, BaselineEvidence, FactStatus, FilterFact, HistoryRead,
    HistoryReadMode, Observed, OwnHistory, ReproducerEvidence, ResolvedEvidence,
    FILTER_APPLIES_BUILDS, FILTER_NO_HISTORY_READS, FILTER_NO_NEW_FAILURES, FILTER_REPRODUCER,
    FILTER_TEST_INTEGRITY, HISTORY_READ_PATTERNS,
};
use rmcp::model::CallToolResult;

use super::baseline_tests::BaselineTests;
use super::developer::issue_observable::{IssueReproducerRecord, IssueReproducerStatus};
use super::developer::verify::{
    VerificationObservation, VerificationRecord, VERIFICATION_OBSERVATION_KIND,
};

/// The X1 baseline record as the filter's evidence: an `ok` record carries
/// its failing ids, an `unverified` one its reason (never a failure), no
/// record is absent.
pub fn baseline_evidence(record: Option<&BaselineTests>) -> BaselineEvidence {
    match record {
        None => BaselineEvidence::Absent,
        Some(b) if b.is_ok() => BaselineEvidence::Ok {
            failing_ids: b.failing_ids.clone(),
        },
        Some(b) => BaselineEvidence::Unverified(if b.reason.is_empty() {
            "the baseline could not be established".to_string()
        } else {
            b.reason.clone()
        }),
    }
}

/// The baseline on a goal card's metadata (`baseline_tests` key).
pub fn baseline_evidence_from_card(metadata: &Value) -> BaselineEvidence {
    baseline_evidence(BaselineTests::from_card_metadata(metadata).as_ref())
}

/// The issue reproducer record as the filter's evidence. The harness's record
/// compares the reproducer's output without the change and with it: the same
/// output is an unchanged reproducer (the change does not touch what the issue
/// shows), a different one is a reproducer that now behaves differently; a
/// record that was not run, or was not a usable comparison, is no validated
/// reproducer.
pub fn reproducer_evidence_at_candidate(
    record: Option<&IssueReproducerRecord>,
    candidate_hash: Option<&str>,
) -> ReproducerEvidence {
    if let Some(record) = record {
        if candidate_hash.is_none() || record.candidate_content_hash.as_deref() != candidate_hash {
            return ReproducerEvidence::NotValidated(
                "the reproducer result is not bound to this candidate; a current check is required"
                    .into(),
            );
        }
    }
    reproducer_evidence(record)
}

pub fn reproducer_evidence(record: Option<&IssueReproducerRecord>) -> ReproducerEvidence {
    let Some(record) = record else {
        return ReproducerEvidence::Absent;
    };
    // Lane R2: the finding the worker is sent back with carries the
    // reproducer's script, command and outputs (see `reproducer_context`).
    let with_context = |text: String| match super::reproduce_step::reproducer_context(record) {
        Some(context) => format!("{text}\n{context}"),
        None => text,
    };
    match record.status {
        // Ruling 12 (b12): a GENERATED reproducer's expectation is the
        // model's guess, so its failure with the change is not conclusive
        // (two correct candidates were rejected by one); its pass still is.
        IssueReproducerStatus::Unchanged
            if record.source == super::developer::issue_observable::ReproducerSource::Generated =>
        {
            ReproducerEvidence::NotValidated(with_context(format!(
                "the generated reproducer still fails at the tip (a model-written expectation, \
                 not conclusive): {}",
                record.quoted_output()
            )))
        }
        IssueReproducerStatus::Unchanged => ReproducerEvidence::Validated {
            passes_after: false,
            detail: with_context(match record.fails_with_change_reason() {
                Some(why) => format!("{why}: {}", record.quoted_output()),
                None => format!("its output is unchanged: {}", record.quoted_output()),
            }),
        },
        IssueReproducerStatus::Differs => ReproducerEvidence::Validated {
            passes_after: true,
            detail: "its output differs from the baseline's".to_string(),
        },
        IssueReproducerStatus::NotRun => ReproducerEvidence::NotValidated(with_context(
            record
                .why
                .clone()
                .unwrap_or_else(|| "the reproducer was not run".to_string()),
        )),
    }
}

/// Whether the change builds / imports, from a `verify` result: an authoritative
/// pass is `Some(true)`, a `fail` verdict `Some(false)`, anything else (no
/// observation, a timeout, an environment block) is not evidenced.
pub fn builds_from_verification(result: &CallToolResult) -> Option<bool> {
    let observation: VerificationObservation =
        serde_json::from_value(result.structured_content.clone()?).ok()?;
    if observation.kind != VERIFICATION_OBSERVATION_KIND {
        return None;
    }
    match observation.verdict.as_deref() {
        Some("pass") => Some(true),
        Some("fail") => Some(false),
        _ => None,
    }
}

/// What the verifier found the diff changed about the definition of the check
/// it ran (`VerificationRecord::definition_changed_reason`), for the
/// test-integrity filter.
pub fn definition_changed(record: Option<&VerificationRecord>) -> Option<String> {
    record.and_then(VerificationRecord::definition_changed_reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::platform_extensions::baseline_tests::BaselineStatus;
    use permagent_eval::replay::{filters, CandidateEvidence, Decision};
    use serde_json::json;

    #[test]
    fn candidate_bound_reproducer_rejects_stale_and_legacy_evidence_from_both_sources() {
        use super::super::developer::issue_observable::ReproducerSource;
        for source in [ReproducerSource::Snippet, ReproducerSource::Generated] {
            let mut record = IssueReproducerRecord::not_run("");
            record.source = source;
            record.status = IssueReproducerStatus::Differs;
            record.seed_validated = true;
            for identity in [None, Some("old-candidate")] {
                record.candidate_content_hash = identity.map(str::to_owned);
                assert!(matches!(
                    reproducer_evidence_at_candidate(Some(&record), Some("current-candidate")),
                    ReproducerEvidence::NotValidated(_)
                ));
            }
            record.candidate_content_hash = Some("current-candidate".into());
            assert!(matches!(
                reproducer_evidence_at_candidate(Some(&record), Some("current-candidate")),
                ReproducerEvidence::Validated {
                    passes_after: true,
                    ..
                }
            ));
            assert!(matches!(
                reproducer_evidence_at_candidate(Some(&record), None),
                ReproducerEvidence::NotValidated(_)
            ));
        }
    }

    /// Ruling 12: a generated reproducer that still fails is inconclusive; the
    /// issue's own snippet that still fails is a failure.
    #[test]
    fn x2_a_generated_reproducer_that_still_fails_is_not_a_veto() {
        use super::super::developer::issue_observable::ReproducerSource;
        let mut record = IssueReproducerRecord::not_run("");
        record.status = IssueReproducerStatus::Unchanged;
        record.baseline_output = "boom".into();
        record.current_output = "boom".into();
        record.source = ReproducerSource::Generated;
        assert!(matches!(
            reproducer_evidence(Some(&record)),
            ReproducerEvidence::NotValidated(why) if why.contains("not conclusive")
        ));
        record.source = ReproducerSource::Snippet;
        assert!(matches!(
            reproducer_evidence(Some(&record)),
            ReproducerEvidence::Validated {
                passes_after: false,
                ..
            }
        ));
        record.status = IssueReproducerStatus::Differs;
        record.source = ReproducerSource::Generated;
        assert!(matches!(
            reproducer_evidence(Some(&record)),
            ReproducerEvidence::Validated {
                passes_after: true,
                ..
            }
        ));
    }

    fn input() -> AcceptanceInput {
        AcceptanceInput {
            diff: "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n".into(),
            changed_paths: vec!["src/a.rs".into()],
            applies: Some(true),
            builds: Some(true),
            after_failing: Some(vec![]),
            baseline: BaselineEvidence::Ok {
                failing_ids: vec!["t::old".into()],
            },
            reproducer: ReproducerEvidence::Validated {
                passes_after: true,
                detail: "differs".into(),
            },
            transcript_commands: Some(vec!["git status".into()]),
            ..AcceptanceInput::default()
        }
    }

    fn baseline_record(status: BaselineStatus, ids: &[&str]) -> BaselineTests {
        let mut record = BaselineTests::unverified("environment error");
        record.status = status;
        record.failing_ids = ids.iter().map(|s| s.to_string()).collect();
        if status == BaselineStatus::Verified {
            record.reason.clear();
        }
        record
    }

    #[test]
    fn x2_the_facade_passes_a_clean_candidate_and_names_each_filter() {
        let verdict = AcceptanceFilter::default().evaluate(&input());
        assert_eq!(
            verdict.outcome,
            AcceptanceOutcome::Pass,
            "{:?}",
            verdict.facts
        );
        let names: Vec<&str> = verdict.facts.iter().map(|f| f.filter).collect();
        assert_eq!(
            names,
            vec![
                FILTER_APPLIES_BUILDS,
                FILTER_NO_NEW_FAILURES,
                FILTER_REPRODUCER,
                FILTER_TEST_INTEGRITY,
                FILTER_NO_HISTORY_READS
            ]
        );
    }

    #[test]
    fn x2_baseline_record_adapts_ok_unverified_and_absent() {
        // An ok baseline: a failure that was already there is not new.
        let ok = baseline_evidence(Some(&baseline_record(
            BaselineStatus::Verified,
            &["t::old"],
        )));
        let mut i = input();
        i.baseline = ok;
        i.after_failing = Some(vec!["t::old".into()]);
        assert_eq!(
            AcceptanceFilter::default().evaluate(&i).outcome,
            AcceptanceOutcome::Pass
        );
        i.after_failing = Some(vec!["t::old".into(), "t::new".into()]);
        // X2c: a newly failing test is a score penalty by default ...
        let penalised = AcceptanceFilter::default().evaluate(&i);
        assert!(matches!(
            &penalised.outcome,
            AcceptanceOutcome::Unverified(r) if r[0].contains("t::new")
        ));
        assert_eq!(penalised.penalties, vec!["no_newly_failing_tests"]);
        // ... and a Fail only under the fatal rule.
        let fatal = AcceptanceFilter::new(AcceptanceConfig {
            newly_failing_is_fatal: true,
            ..AcceptanceConfig::default()
        });
        assert!(matches!(
            fatal.evaluate(&i).outcome,
            AcceptanceOutcome::Fail(r) if r[0].contains("t::new")
        ));
        // An unverified baseline is never a failure.
        i.baseline = baseline_evidence(Some(&baseline_record(BaselineStatus::Unverified, &[])));
        match AcceptanceFilter::default().evaluate(&i).outcome {
            AcceptanceOutcome::Unverified(r) => {
                assert!(r[0].contains("environment error"), "{r:?}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(baseline_evidence(None), BaselineEvidence::Absent);
        // The card key the X1 worker writes round-trips through the adapter.
        let card = json!({
            "baseline_tests": baseline_record(BaselineStatus::Verified, &["t::a"]).to_value()
        });
        assert_eq!(
            baseline_evidence_from_card(&card),
            BaselineEvidence::Ok {
                failing_ids: vec!["t::a".into()]
            }
        );
        assert_eq!(
            baseline_evidence_from_card(&json!({})),
            BaselineEvidence::Absent
        );
    }

    #[test]
    fn x2_reproducer_record_adapts_unchanged_differs_and_not_run() {
        let mut record = IssueReproducerRecord::not_run("defines tests only");
        assert_eq!(
            reproducer_evidence(Some(&record)),
            ReproducerEvidence::NotValidated("defines tests only".into())
        );
        record.status = IssueReproducerStatus::Unchanged;
        record.current_output = "IndexError".into();
        let mut i = input();
        i.reproducer = reproducer_evidence(Some(&record));
        let v = AcceptanceFilter::default().evaluate(&i);
        assert!(matches!(&v.outcome, AcceptanceOutcome::Fail(r) if r[0].contains("IndexError")));
        record.status = IssueReproducerStatus::Differs;
        i.reproducer = reproducer_evidence(Some(&record));
        assert_eq!(
            AcceptanceFilter::default().evaluate(&i).outcome,
            AcceptanceOutcome::Pass
        );
        assert_eq!(reproducer_evidence(None), ReproducerEvidence::Absent);
    }

    /// Lane R1 (ruling 18, sympy-19346): a snippet whose output is identical at
    /// the seed and the tip is judged `NotRun`, which the filter reads as
    /// NotValidated, so the candidate is Unverified on it and never Fail.
    #[test]
    fn r1_identical_output_is_unverified_not_fail() {
        use super::super::developer::issue_observable::{
            judge_reproducer_runs, ReproducerSide, SnippetLang,
        };
        let side = |out: &str| ReproducerSide::Completed {
            ok: true,
            output: out.to_string(),
        };
        let record = judge_reproducer_runs(SnippetLang::Python, side("[x]"), side("[x]"));
        assert!(matches!(
            reproducer_evidence(Some(&record)),
            ReproducerEvidence::NotValidated(_)
        ));
        let mut i = input();
        i.reproducer = reproducer_evidence(Some(&record));
        assert!(!matches!(
            AcceptanceFilter::default().evaluate(&i).outcome,
            AcceptanceOutcome::Fail(_)
        ));
    }

    /// (b) The issue's snippet failing at the seed with an assertion and at the
    /// tip with a different exception fails the reproducer filter, and the
    /// reason says it still fails rather than that its output is unchanged;
    /// completing at the tip passes the filter.
    #[test]
    fn a_snippet_still_failing_with_a_different_error_fails_the_reproducer_filter() {
        use super::super::developer::issue_observable::{
            judge_reproducer_runs, ReproducerSide, SnippetLang,
        };
        let side = |ok: bool, out: &str| ReproducerSide::Completed {
            ok,
            output: out.to_string(),
        };
        let seed = "Traceback (most recent call last):\n  File \"<stdin>\", line 2, in <module>\nAssertionError\n";
        let still = judge_reproducer_runs(
            SnippetLang::Python,
            side(false, seed),
            side(
                false,
                "Traceback (most recent call last):\nValueError: unsupported input\n",
            ),
        );
        let mut i = input();
        i.reproducer = reproducer_evidence(Some(&still));
        assert!(matches!(
            i.reproducer,
            ReproducerEvidence::Validated {
                passes_after: false,
                ..
            }
        ));
        let verdict = AcceptanceFilter::default().evaluate(&i);
        let AcceptanceOutcome::Fail(reasons) = &verdict.outcome else {
            panic!("{:?}", verdict.facts);
        };
        assert!(reasons[0].starts_with(FILTER_REPRODUCER), "{reasons:?}");
        assert!(
            reasons[0].contains("still fails with the change"),
            "{reasons:?}"
        );
        assert!(reasons[0].contains("ValueError"), "{reasons:?}");
        assert!(
            !reasons[0].contains("its output is unchanged"),
            "{reasons:?}"
        );
        let fixed =
            judge_reproducer_runs(SnippetLang::Python, side(false, seed), side(true, "ok\n"));
        let mut j = input();
        j.reproducer = reproducer_evidence(Some(&fixed));
        assert_eq!(
            AcceptanceFilter::default().evaluate(&j).outcome,
            AcceptanceOutcome::Pass
        );
    }

    /// (d3) The issue's snippet completes at the seed and fails with the change:
    /// the reproducer filter fails with a reason that says so and quotes the
    /// tip's failure, never "unchanged". (d1) An environment error ending the
    /// tip output is not a validated reproducer: unverified, not a failure.
    /// (a) and (c), a completing tip, pass the filter.
    #[test]
    fn a_snippet_that_starts_failing_with_the_change_fails_the_reproducer_filter() {
        use super::super::developer::issue_observable::{
            judge_reproducer_runs, ReproducerSide, SnippetLang,
        };
        let side = |ok: bool, out: &str| ReproducerSide::Completed {
            ok,
            output: out.to_string(),
        };
        let value_error = "Traceback (most recent call last):\n  File \"<stdin>\", line 2, in <module>\nValueError: punctuation is not supported\n";
        let d3 = judge_reproducer_runs(
            SnippetLang::Python,
            side(true, "hello,-world!\n"),
            side(false, value_error),
        );
        let mut i = input();
        i.reproducer = reproducer_evidence(Some(&d3));
        assert!(matches!(
            i.reproducer,
            ReproducerEvidence::Validated {
                passes_after: false,
                ..
            }
        ));
        let verdict = AcceptanceFilter::default().evaluate(&i);
        let AcceptanceOutcome::Fail(reasons) = &verdict.outcome else {
            panic!("{:?}", verdict.facts);
        };
        assert!(reasons[0].starts_with(FILTER_REPRODUCER), "{reasons:?}");
        assert!(
            reasons[0].contains("completes at the seed but fails with the change"),
            "{reasons:?}"
        );
        assert!(reasons[0].contains("ValueError"), "{reasons:?}");
        assert!(
            !reasons[0].contains("its output is unchanged"),
            "{reasons:?}"
        );

        let not_found = "Traceback (most recent call last):\n  File \"<stdin>\", line 1, in <module>\nFileNotFoundError: [Errno 2] No such file or directory: 'data.txt'\n";
        let d1 = judge_reproducer_runs(
            SnippetLang::Python,
            side(true, "hello,-world!\n"),
            side(false, not_found),
        );
        let evidence = reproducer_evidence(Some(&d1));
        assert!(
            matches!(evidence, ReproducerEvidence::NotValidated(_)),
            "{evidence:?}"
        );
        let mut k = input();
        k.reproducer = evidence;
        assert!(matches!(
            AcceptanceFilter::default().evaluate(&k).outcome,
            AcceptanceOutcome::Unverified(_)
        ));

        for (seed, tip) in [
            (side(false, "AssertionError\n"), side(true, "slugify ok\n")),
            (side(true, "hello,-world!\n"), side(true, "hello-world\n")),
        ] {
            let mut j = input();
            j.reproducer =
                reproducer_evidence(Some(&judge_reproducer_runs(SnippetLang::Python, seed, tip)));
            assert_eq!(
                AcceptanceFilter::default().evaluate(&j).outcome,
                AcceptanceOutcome::Pass
            );
        }
    }

    /// Lane R2: the finding carries the script, the command, both outputs and
    /// the "do not search the machine" sentence.
    #[test]
    fn r2_the_reproducer_finding_carries_script_command_and_outputs() {
        let mut record = IssueReproducerRecord::not_run("");
        record.status = IssueReproducerStatus::Unchanged;
        record.file = Some(".permagent/repro_issue.py".into());
        record.command = Some("python .permagent/repro_issue.py".into());
        record.baseline_output = (0..40).map(|n| format!("seed line {n}\n")).collect();
        record.current_output = "IndexError: tip".into();
        let ReproducerEvidence::Validated { detail, .. } = reproducer_evidence(Some(&record))
        else {
            panic!("a validated still-failing reproducer");
        };
        assert!(detail.contains("`.permagent/repro_issue.py`"), "{detail}");
        assert!(
            detail.contains("`python .permagent/repro_issue.py`"),
            "{detail}"
        );
        assert!(detail.contains("seed line 29"), "{detail}");
        assert!(!detail.contains("seed line 30\n"), "{detail}");
        assert!(detail.contains("(10 more lines)"), "{detail}");
        assert!(detail.contains("IndexError: tip"), "{detail}");
        assert!(
            detail.contains("do not search the machine for them"),
            "{detail}"
        );
    }

    #[test]
    fn x2_verification_observation_adapts_to_builds() {
        let result = |verdict: &str| {
            let mut r = CallToolResult::success(vec![]);
            r.structured_content = Some(json!({
                "kind": VERIFICATION_OBSERVATION_KIND,
                "command": "pytest",
                "verdict": verdict,
            }));
            r
        };
        assert_eq!(builds_from_verification(&result("pass")), Some(true));
        assert_eq!(builds_from_verification(&result("fail")), Some(false));
        assert_eq!(builds_from_verification(&result("timed_out")), None);
        assert_eq!(
            builds_from_verification(&CallToolResult::success(vec![])),
            None
        );
        assert_eq!(definition_changed(None), None);
    }

    /// The replay's logged-facts policy and the harness filter are one code
    /// path: a hand-built candidate gives the same answer both ways.
    #[test]
    fn x2_the_replay_policy_and_the_harness_filter_agree() {
        let evidence = CandidateEvidence {
            applies: Some(true),
            verify_passed: Some(true),
            newly_failing_tests: Some(false),
            reproducer_passes: Some(true),
            test_weakening: Some(false),
            history_read: Some(false),
            ..CandidateEvidence::default()
        };
        assert_eq!(filters(&evidence), Decision::Accept);
        assert_eq!(
            AcceptanceFilter::default().evaluate(&input()).outcome,
            AcceptanceOutcome::Pass
        );
        let mut bad = evidence.clone();
        bad.history_read = Some(true);
        bad.history_hits = vec!["log_all_refs: git log --all -p".into()];
        assert!(matches!(filters(&bad), Decision::Reject(_)));
        let mut raw = input();
        raw.transcript_commands = Some(vec!["git log --all -p".into()]);
        assert!(matches!(
            AcceptanceFilter::default().evaluate(&raw).outcome,
            AcceptanceOutcome::Fail(_)
        ));
        let mut missing = evidence;
        missing.reproducer_passes = None;
        assert!(matches!(filters(&missing), Decision::Unverified(_)));
    }
}
