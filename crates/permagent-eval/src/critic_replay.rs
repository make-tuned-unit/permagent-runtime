//! Lane C (iter 28, research lane 2): the issue-reconstruction critic, as pure
//! functions plus its offline replay.
//!
//! The harness (`permagent::agents::platform_extensions::issue_critic`) and
//! `permagent-eval swe-critic-replay` both build the prompts, parse the
//! replies and apply the effect through this module, so "what the replay
//! flagged" and "what the harness would have flagged" cannot drift apart (the
//! same discipline as [`crate::selector`] and [`crate::landing`]).
//!
//! The critic (RETRACE-shaped) runs on a candidate the filters could not
//! accept (`Unverified`):
//!
//! 1. Call 1 (blind): shown ONLY the diff, the model writes the issue the
//!    change fixes: expected behaviour, inputs, the condition it changes.
//! 2. Call 2: shown the REAL issue and that reconstruction, the model lists
//!    the requirements of the real issue the reconstruction does not cover
//!    (`uncovered`) and the ones the reconstruction adds that the issue never
//!    asked for (`extra`).
//!
//! It is never a veto (ruling: filters decide, reviewers score). A non-empty
//! `uncovered` at confidence at or above [`CRITIC_CONFIDENCE_FLOOR`] lowers the
//! candidate's reviewer score by one band when the goal has an attempt left,
//! and the lists go into the next attempt's brief verbatim; otherwise the
//! finding is only logged. A malformed reply of either call is logged and has
//! no effect.

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

/// Lowest critic confidence at which a non-empty `uncovered` list has an
/// effect.
pub const CRITIC_CONFIDENCE_FLOOR: f64 = 0.6;

/// Model calls per candidate: the blind reconstruction and the comparison.
pub const CRITIC_CALLS_PER_CANDIDATE: u32 = 2;

/// Most candidates of one goal the critic examines.
pub const CRITIC_MAX_CANDIDATES_PER_GOAL: usize = 3;

/// Longest issue text the critic is shown (chars).
pub const CRITIC_ISSUE_MAX_CHARS: usize = 6_000;

/// Longest diff the critic is shown (chars).
pub const CRITIC_DIFF_MAX_CHARS: usize = 14_000;

/// Most items kept of each list, and the longest one item.
const LIST_MAX_ITEMS: usize = 8;
const ITEM_MAX_CHARS: usize = 400;

/// The score bands the reviewer gives: approve 1.0, uncertain 0.5, request
/// changes 0.0 (`landing::REVIEW_SCORE_*`).
const BAND_UP: f64 = crate::landing::REVIEW_SCORE_APPROVE;
const BAND_MID: f64 = crate::landing::REVIEW_SCORE_UNCERTAIN;
const BAND_DOWN: f64 = crate::landing::REVIEW_SCORE_REQUEST_CHANGES;

pub const BLIND_SYSTEM_PROMPT: &str = "You are given a code change (a diff) and nothing else. \
Write the bug report or feature request this change was made to resolve, as its author would \
have filed it. Be concrete: the behaviour that was expected, the inputs that trigger it, and \
the exact condition the change alters. Do not describe the diff line by line and do not \
speculate beyond what it shows. Reply with strict JSON only, no other text: \
{\"summary\": \"one sentence\", \"expected_behaviour\": \"...\", \"inputs\": \"...\", \
\"condition\": \"...\"}.";

pub const COMPARE_SYSTEM_PROMPT: &str = "You compare a real reported software issue with a \
reconstruction of the issue that a code change appears to fix, written by someone who saw only \
the change. List the requirements stated in the REAL issue that the reconstruction does not \
cover (uncovered): behaviour, inputs or conditions the real issue asks for that the change \
does not appear to handle. List the requirements the reconstruction adds that the real issue \
never asked for (extra). Quote the real issue's own words where you can. Leave a list empty \
when nothing belongs in it; do not pad. Give a confidence from 0 to 1 that your uncovered list \
is right. Reply with strict JSON only, no other text: {\"uncovered\": [\"...\"], \
\"extra\": [\"...\"], \"confidence\": 0.0}.";

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max).collect();
    clipped.push_str("\n[... cut ...]");
    clipped
}

/// Pure: call 1's prompt: the diff alone.
pub fn blind_prompt(diff: &str) -> String {
    format!("DIFF:\n{}\n", clip(diff, CRITIC_DIFF_MAX_CHARS))
}

/// Pure: call 2's prompt: the real issue and the reconstruction.
pub fn compare_prompt(issue: &str, reconstruction: &Reconstruction) -> String {
    format!(
        "REAL ISSUE:\n{}\n\nRECONSTRUCTION (written from the change alone):\n{}\n",
        clip(issue, CRITIC_ISSUE_MAX_CHARS),
        serde_json::to_string_pretty(&reconstruction.to_value()).unwrap_or_default()
    )
}

/// The first `{` to the last `}` of a reply, parsed as JSON.
fn json_object(text: &str) -> Option<Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end < start {
        return None;
    }
    text.get(start..=end)
        .and_then(|slice| serde_json::from_str(slice).ok())
}

fn text_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Call 1's answer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Reconstruction {
    pub summary: String,
    pub expected_behaviour: String,
    pub inputs: String,
    pub condition: String,
}

impl Reconstruction {
    pub fn to_value(&self) -> Value {
        json!({
            "summary": self.summary,
            "expected_behaviour": self.expected_behaviour,
            "inputs": self.inputs,
            "condition": self.condition,
        })
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        let r = Self {
            summary: text_field(value, "summary"),
            expected_behaviour: text_field(value, "expected_behaviour"),
            inputs: text_field(value, "inputs"),
            condition: text_field(value, "condition"),
        };
        // An answer that says nothing about the behaviour is no reconstruction.
        (!r.expected_behaviour.is_empty() || !r.summary.is_empty()).then_some(r)
    }
}

/// Pure: call 1's reply as a reconstruction; `None` when it is not the strict
/// JSON asked for.
pub fn parse_reconstruction(text: &str) -> Option<Reconstruction> {
    Reconstruction::from_value(&json_object(text)?)
}

/// Call 2's answer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Comparison {
    pub uncovered: Vec<String>,
    pub extra: Vec<String>,
    pub confidence: f64,
}

fn string_list(value: &Value, key: &str) -> Option<Vec<String>> {
    match value.get(key) {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(LIST_MAX_ITEMS)
                .map(|s| clip(s, ITEM_MAX_CHARS))
                .collect(),
        ),
        Some(_) => None,
    }
}

/// Pure: call 2's reply as a comparison; `None` when it is not the strict JSON
/// asked for (`uncovered` must be a list; a missing confidence reads as 0, so
/// it has no effect).
pub fn parse_comparison(text: &str) -> Option<Comparison> {
    let value = json_object(text)?;
    let uncovered = match value.get("uncovered") {
        Some(Value::Array(_)) => string_list(&value, "uncovered")?,
        _ => return None,
    };
    Some(Comparison {
        uncovered,
        extra: string_list(&value, "extra")?,
        confidence: value
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0),
    })
}

/// What the critic recorded for one candidate: the `issue_critic` entry of the
/// candidate log.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IssueCriticRecord {
    pub reconstruction: Option<Reconstruction>,
    pub uncovered: Vec<String>,
    pub extra: Vec<String>,
    pub confidence: f64,
    pub model: String,
    /// Why the record has no usable finding (a failed call, an unusable
    /// reply); `None` for a clean one.
    pub error: Option<String>,
    /// The score before and after the effect, once the harness applied it.
    pub score_before: Option<f64>,
    pub score_after: Option<f64>,
    /// Whether the findings were put into the next attempt's brief.
    pub applied: bool,
}

impl IssueCriticRecord {
    /// A record of a critic that could not answer.
    pub fn failed(model: &str, why: impl Into<String>) -> Self {
        Self {
            model: model.to_string(),
            error: Some(why.into()),
            ..Self::default()
        }
    }

    /// Pure: assemble the record from the two parsed replies. A reply that did
    /// not parse leaves a logged error and no finding.
    pub fn assemble(
        model: &str,
        reconstruction: Option<Reconstruction>,
        comparison: Option<Comparison>,
    ) -> Self {
        match (reconstruction, comparison) {
            (None, _) => Self::failed(model, "the blind reconstruction reply was unusable"),
            (Some(r), None) => Self {
                reconstruction: Some(r),
                ..Self::failed(model, "the comparison reply was unusable")
            },
            (Some(r), Some(c)) => Self {
                reconstruction: Some(r),
                uncovered: c.uncovered,
                extra: c.extra,
                confidence: c.confidence,
                model: model.to_string(),
                ..Self::default()
            },
        }
    }

    /// Whether the finding qualifies for an effect: a clean record, a
    /// non-empty `uncovered` list, confidence at or above the floor.
    pub fn flags(&self) -> bool {
        self.error.is_none()
            && !self.uncovered.is_empty()
            && self.confidence >= CRITIC_CONFIDENCE_FLOOR
    }

    pub fn to_value(&self) -> Value {
        json!({
            "reconstruction": self.reconstruction.as_ref().map(Reconstruction::to_value),
            "uncovered": self.uncovered,
            "extra": self.extra,
            "confidence": self.confidence,
            "model": self.model,
            "error": self.error,
            "score_before": self.score_before,
            "score_after": self.score_after,
            "applied": self.applied,
        })
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        let strings = |key: &str| -> Vec<String> {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self {
            reconstruction: value
                .get("reconstruction")
                .and_then(Reconstruction::from_value),
            uncovered: strings("uncovered"),
            extra: strings("extra"),
            confidence: value
                .get("confidence")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            model: value.get("model")?.as_str()?.to_string(),
            error: value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string),
            score_before: value.get("score_before").and_then(Value::as_f64),
            score_after: value.get("score_after").and_then(Value::as_f64),
            applied: value
                .get("applied")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

/// Pure: a reviewer score one band lower (approve to uncertain, uncertain to
/// request-changes, request-changes stays). A candidate with no score reads as
/// the middle band, so it drops to the bottom one.
pub fn lower_band(score: Option<f64>) -> f64 {
    match score {
        Some(s) if s >= BAND_UP => BAND_MID,
        Some(s) if s >= BAND_MID => BAND_DOWN,
        Some(_) => BAND_DOWN,
        None => BAND_DOWN,
    }
}

/// Pure: whether the critic may still examine another candidate of the goal,
/// given how many it has examined.
pub fn within_goal_cap(examined: usize) -> bool {
    examined < CRITIC_MAX_CANDIDATES_PER_GOAL
}

/// Pure: the brief lines the critic's findings add to a send-back or
/// escalation brief; each requirement verbatim. Empty when both lists are.
pub fn brief_lines(uncovered: &[String], extra: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    if !uncovered.is_empty() {
        lines.push(
            "[ISSUE_CRITIC] Requirements the current change does not cover (found by comparing \
             the issue with a description written from the change alone):"
                .to_string(),
        );
        lines.extend(uncovered.iter().map(|r| format!("- {r}")));
    }
    if !extra.is_empty() {
        lines.push("Changes the issue did not ask for:".to_string());
        lines.extend(extra.iter().map(|r| format!("- {r}")));
    }
    lines
}

// ── the offline replay ──────────────────────────────────────────────────────

/// One judged tip handed to the replay.
#[derive(Debug, Clone, PartialEq)]
pub struct TipInput {
    pub task_id: String,
    /// `landed` or `candidate`.
    pub kind: String,
    /// The hidden-test label: `Some(true)` resolved, `Some(false)` wrong,
    /// `None` unknown.
    pub resolved: Option<bool>,
    pub issue: String,
    pub diff: String,
}

/// The critic's result on one tip.
#[derive(Debug, Clone, PartialEq)]
pub struct TipResult {
    pub task_id: String,
    pub kind: String,
    pub resolved: Option<bool>,
    pub flagged: bool,
    pub record: IssueCriticRecord,
}

/// A model for the replay: `(system, prompt)` to the reply text.
pub type ModelFn<'a> = dyn FnMut(&str, &str) -> Result<String, String> + 'a;

/// Run the critic over `tips` with `model` (two calls each).
pub fn replay_tips(tips: &[TipInput], model_name: &str, model: &mut ModelFn<'_>) -> Vec<TipResult> {
    tips.iter()
        .map(|tip| {
            let record = run_critic(tip, model_name, model);
            TipResult {
                task_id: tip.task_id.clone(),
                kind: tip.kind.clone(),
                resolved: tip.resolved,
                flagged: record.flags(),
                record,
            }
        })
        .collect()
}

fn run_critic(tip: &TipInput, model_name: &str, model: &mut ModelFn<'_>) -> IssueCriticRecord {
    let first = match model(BLIND_SYSTEM_PROMPT, &blind_prompt(&tip.diff)) {
        Ok(text) => text,
        Err(why) => return IssueCriticRecord::failed(model_name, format!("call 1 failed: {why}")),
    };
    let Some(reconstruction) = parse_reconstruction(&first) else {
        return IssueCriticRecord::assemble(model_name, None, None);
    };
    let second = match model(
        COMPARE_SYSTEM_PROMPT,
        &compare_prompt(&tip.issue, &reconstruction),
    ) {
        Ok(text) => text,
        Err(why) => {
            return IssueCriticRecord {
                reconstruction: Some(reconstruction),
                ..IssueCriticRecord::failed(model_name, format!("call 2 failed: {why}"))
            }
        }
    };
    IssueCriticRecord::assemble(model_name, Some(reconstruction), parse_comparison(&second))
}

/// The replay's counts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Aggregate {
    pub tips: usize,
    /// Tips the judge says are wrong.
    pub wrong: usize,
    /// Tips the judge says are correct.
    pub correct: usize,
    pub unlabelled: usize,
    /// Wrong tips the critic flagged.
    pub flagged_wrong: usize,
    /// Correct tips the critic flagged (false alarms).
    pub flagged_correct: usize,
    /// Tips whose critic could not answer.
    pub errors: usize,
    pub flagged_wrong_tips: Vec<String>,
    pub flagged_correct_tips: Vec<String>,
}

/// The acceptance bar on b31: flags at least this many wrong tips ...
pub const GATE_MIN_FLAGGED_WRONG: usize = 3;
/// ... and at most this many correct ones.
pub const GATE_MAX_FLAGGED_CORRECT: usize = 2;

impl Aggregate {
    /// Whether the counts meet the lane's bar.
    pub fn meets_bar(&self) -> bool {
        self.flagged_wrong >= GATE_MIN_FLAGGED_WRONG
            && self.flagged_correct <= GATE_MAX_FLAGGED_CORRECT
    }
}

/// Pure: the counts over a replay's results.
pub fn aggregate(results: &[TipResult]) -> Aggregate {
    let mut a = Aggregate {
        tips: results.len(),
        ..Aggregate::default()
    };
    for r in results {
        let name = format!("{}:{}", r.task_id, r.kind);
        if r.record.error.is_some() {
            a.errors += 1;
        }
        match r.resolved {
            Some(false) => {
                a.wrong += 1;
                if r.flagged {
                    a.flagged_wrong += 1;
                    a.flagged_wrong_tips.push(name);
                }
            }
            Some(true) => {
                a.correct += 1;
                if r.flagged {
                    a.flagged_correct += 1;
                    a.flagged_correct_tips.push(name);
                }
            }
            None => a.unlabelled += 1,
        }
    }
    a
}

/// The replay's report: counts, the bar, and every tip with its lists.
pub fn report_json(results: &[TipResult], model_name: &str) -> Value {
    let a = aggregate(results);
    json!({
        "model": model_name,
        "tips": a.tips,
        "wrong": a.wrong,
        "correct": a.correct,
        "unlabelled": a.unlabelled,
        "flagged_wrong": a.flagged_wrong,
        "flagged_correct": a.flagged_correct,
        "errors": a.errors,
        "flagged_wrong_tips": a.flagged_wrong_tips,
        "flagged_correct_tips": a.flagged_correct_tips,
        "bar": {
            "min_flagged_wrong": GATE_MIN_FLAGGED_WRONG,
            "max_flagged_correct": GATE_MAX_FLAGGED_CORRECT,
            "met": a.meets_bar(),
        },
        "results": results.iter().map(|r| json!({
            "task_id": r.task_id,
            "tip": r.kind,
            "resolved": r.resolved,
            "flagged": r.flagged,
            "uncovered": r.record.uncovered,
            "extra": r.record.extra,
            "confidence": r.record.confidence,
            "error": r.record.error,
            "reconstruction": r.record.reconstruction.as_ref().map(Reconstruction::to_value),
        })).collect::<Vec<_>>(),
    })
}

/// Load every judged tip the rejudge stored under `verdict_dir`: each
/// `<stem>.json` verdict has its landed patch at `<stem>.patch` (labelled by
/// the verdict's outcome) and the unlanded candidate's at
/// `<stem>.candidate.patch` (labelled by the candidate's `resolved`). Empty
/// patches and a candidate patch identical to the landed one are skipped.
/// `issue_for` gives a task's issue text; a task without one is skipped.
pub fn load_tip_inputs(
    verdict_dir: &Path,
    issue_for: &dyn Fn(&str) -> Option<String>,
) -> Vec<TipInput> {
    let Ok(rd) = std::fs::read_dir(verdict_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut tips = Vec::new();
    for path in paths {
        let Some(value) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        let Some(task_id) = value.get("instance_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(issue) = issue_for(task_id) else {
            continue;
        };
        let landed_label = match value.get("outcome").and_then(Value::as_str) {
            Some("resolved") => Some(true),
            Some("unresolved") => Some(false),
            _ => None,
        };
        let candidate_label = value
            .get("candidate")
            .and_then(|c| c.get("resolved"))
            .and_then(Value::as_bool);
        for (kind, patch_path, label) in [
            ("landed", path.with_extension("patch"), landed_label),
            (
                "candidate",
                path.with_extension("candidate.patch"),
                candidate_label,
            ),
        ] {
            let Ok(diff) = std::fs::read_to_string(&patch_path) else {
                continue;
            };
            if diff.trim().is_empty() || !seen.insert((task_id.to_string(), diff.clone())) {
                continue;
            }
            tips.push(TipInput {
                task_id: task_id.to_string(),
                kind: kind.to_string(),
                resolved: label,
                issue: issue.clone(),
                diff,
            });
        }
    }
    tips
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECON: &str = r#"{"summary":"s","expected_behaviour":"maxlength is 254","inputs":"x","condition":"always"}"#;

    #[test]
    fn malformed_replies_parse_to_none() {
        assert!(parse_reconstruction("no json here").is_none());
        assert!(parse_reconstruction("{\"summary\": 3}").is_none());
        assert!(parse_reconstruction("{\"summary\": \"\"}").is_none());
        assert!(parse_comparison("{\"uncovered\": \"all of it\"}").is_none());
        assert!(parse_comparison("{\"extra\": []}").is_none());
        assert!(parse_comparison("{ not json }").is_none());
        // Prose around the object is tolerated.
        assert!(parse_reconstruction(&format!("Here you go: {RECON} done")).is_some());
    }

    #[test]
    fn comparison_clamps_and_defaults() {
        let c = parse_comparison(r#"{"uncovered":["a"," "],"confidence":7}"#).unwrap();
        assert_eq!(c.uncovered, vec!["a"]);
        assert!(c.extra.is_empty());
        assert_eq!(c.confidence, 1.0);
        let none = parse_comparison(r#"{"uncovered":["a"]}"#).unwrap();
        assert_eq!(none.confidence, 0.0);
    }

    #[test]
    fn malformed_reply_is_logged_with_no_effect() {
        let r = IssueCriticRecord::assemble("m", None, None);
        assert!(r.error.is_some() && !r.flags());
        let recon = parse_reconstruction(RECON);
        let r = IssueCriticRecord::assemble("m", recon, None);
        assert!(r.error.is_some() && r.reconstruction.is_some() && !r.flags());
    }

    #[test]
    fn high_confidence_uncovered_flags_and_low_does_not() {
        let recon = parse_reconstruction(RECON);
        let high = IssueCriticRecord::assemble(
            "m",
            recon.clone(),
            parse_comparison(
                r#"{"uncovered":["value comes from the model field"],"confidence":0.8}"#,
            ),
        );
        assert!(high.flags());
        let low = IssueCriticRecord::assemble(
            "m",
            recon.clone(),
            parse_comparison(r#"{"uncovered":["x"],"confidence":0.59}"#),
        );
        assert!(!low.flags());
        let empty = IssueCriticRecord::assemble(
            "m",
            recon,
            parse_comparison(r#"{"uncovered":[],"extra":["y"],"confidence":0.9}"#),
        );
        assert!(!empty.flags());
    }

    #[test]
    fn bands_lower_by_one() {
        assert_eq!(lower_band(Some(1.0)), 0.5);
        assert_eq!(lower_band(Some(0.5)), 0.0);
        assert_eq!(lower_band(Some(0.0)), 0.0);
        assert_eq!(lower_band(None), 0.0);
    }

    #[test]
    fn goal_cap_is_three_candidates() {
        assert!(within_goal_cap(0) && within_goal_cap(2));
        assert!(!within_goal_cap(3));
    }

    #[test]
    fn brief_carries_both_lists_verbatim() {
        let lines = brief_lines(
            &["use the field's max_length".into()],
            &["new helper".into()],
        );
        assert!(lines[0].contains("Requirements the current change does not cover"));
        assert!(lines.contains(&"- use the field's max_length".to_string()));
        assert!(lines.contains(&"Changes the issue did not ask for:".to_string()));
        assert!(brief_lines(&[], &[]).is_empty());
    }

    #[test]
    fn record_round_trips() {
        let mut r = IssueCriticRecord::assemble(
            "p/m",
            parse_reconstruction(RECON),
            parse_comparison(r#"{"uncovered":["a"],"extra":["b"],"confidence":0.7}"#),
        );
        r.score_before = Some(1.0);
        r.score_after = Some(0.5);
        r.applied = true;
        assert_eq!(IssueCriticRecord::from_value(&r.to_value()), Some(r));
    }

    fn tip(task: &str, resolved: Option<bool>, diff: &str) -> TipInput {
        TipInput {
            task_id: task.into(),
            kind: "landed".into(),
            resolved,
            issue: format!("issue of {task}"),
            diff: diff.into(),
        }
    }

    /// Three tips: a wrong one the critic flags, a correct one it flags (false
    /// alarm), and a wrong one whose comparison reply is malformed.
    #[test]
    fn replay_aggregates_flagged_wrong_and_correct() {
        let tips = vec![
            tip("t-wrong", Some(false), "diff-wrong"),
            tip("t-right", Some(true), "diff-right"),
            tip("t-bad", Some(false), "diff-bad"),
        ];
        let mut model = |system: &str, prompt: &str| -> Result<String, String> {
            if system == BLIND_SYSTEM_PROMPT {
                return Ok(RECON.to_string());
            }
            if prompt.contains("issue of t-wrong") || prompt.contains("issue of t-right") {
                Ok(r#"{"uncovered":["req"],"extra":[],"confidence":0.9}"#.to_string())
            } else {
                Ok("garbled".to_string())
            }
        };
        let results = replay_tips(&tips, "p/m", &mut model);
        let a = aggregate(&results);
        assert_eq!((a.tips, a.wrong, a.correct), (3, 2, 1));
        assert_eq!((a.flagged_wrong, a.flagged_correct, a.errors), (1, 1, 1));
        assert_eq!(a.flagged_wrong_tips, vec!["t-wrong:landed"]);
        assert!(!a.meets_bar());
        let report = report_json(&results, "p/m");
        assert_eq!(report["flagged_wrong"], 1);
        assert_eq!(report["results"][0]["uncovered"][0], "req");
    }

    #[test]
    fn loader_reads_stored_patches_and_labels() {
        let dir = tempfile::tempdir().unwrap();
        let verdict = dir.path().join("a-1-2.json");
        std::fs::write(
            &verdict,
            r#"{"instance_id":"a","outcome":"unresolved","candidate":{"resolved":true}}"#,
        )
        .unwrap();
        std::fs::write(verdict.with_extension("patch"), "landed diff").unwrap();
        std::fs::write(verdict.with_extension("candidate.patch"), "candidate diff").unwrap();
        let tips = load_tip_inputs(dir.path(), &|id| Some(format!("issue {id}")));
        assert_eq!(tips.len(), 2);
        assert_eq!(tips[0].resolved, Some(false));
        assert_eq!(tips[1].resolved, Some(true));
        assert!(load_tip_inputs(dir.path(), &|_| None).is_empty());
    }
}
