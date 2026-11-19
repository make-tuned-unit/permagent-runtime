//! Grow's consultation of the Council (owner decision §12.1): the analyst's
//! candidate actions, with their evidence and playbook citations, go to a
//! debate, and the chair returns the agreed set — keep, modify or drop, with
//! each member's dissent recorded against the ruling it disagrees with.
//!
//! It reuses the debate machinery (`debate::run_round_parallel`,
//! `run_round2_parallel`, `call_member`, `render_rounds`, and the
//! `MemberCaller` seam) with Grow's own prompts. It does NOT write a Council
//! session, file Decision Inbox actions or touch the Dashboard report: those
//! belong to the portfolio Council, whose behaviour is unchanged. Grow's
//! debate is recorded on its own review row.
//!
//! Every seat runs inside the review's spending cap (`growth::spend`). Seats
//! are planned at their worst case BEFORE round 1 — two rounds per seat plus a
//! chair — and the most expensive are left out until the whole debate fits;
//! each call is then held against the cap again as it is made, so a debate
//! can never cross it. When the Council is off, has no seats, or the cap
//! leaves no room for two, the analyst's set stands and every card says
//! "not debated by the Council" and why.

use super::convene_plan::CallKind;
use super::debate::{self, MemberCallResult, MemberCaller, MemberResult};
use super::membership::{self, Member};
use crate::growth::analyst::{self, ModelRoute};
use crate::growth::recommendation::{
    clip_at_word, extract_json, CouncilVerdict, Dissent, Recommendation,
};
use crate::growth::spend::{estimate_tokens, rate_for, worst_case_usd, SpendMeter};
use crate::session::SessionManager;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// The most actions the Council may agree on for one review.
pub const GROW_MAX_ACTIONS: usize = 8;
pub const SEAT_MAX_OUTPUT_TOKENS: u64 = 2_000;
pub const CHAIR_MAX_OUTPUT_TOKENS: u64 = 4_000;

pub const STATUS_DEBATED: &str = "debated";
pub const STATUS_NOT_DEBATED: &str = "not_debated";
pub const STATUS_FAILED: &str = "failed";

fn max_output(kind: CallKind) -> u64 {
    match kind {
        CallKind::Chair => CHAIR_MAX_OUTPUT_TOKENS,
        _ => SEAT_MAX_OUTPUT_TOKENS,
    }
}

fn role(kind: CallKind) -> &'static str {
    match kind {
        CallKind::Round1 => "round1",
        CallKind::Round2 => "round2",
        CallKind::Chair => "chair",
        CallKind::Verdict => "verdict",
    }
}

/// Who could sit, as configured.
#[derive(Debug, Clone, Default)]
pub struct Roster {
    /// `council_enabled`.
    pub enabled: bool,
    pub members: Vec<Member>,
    /// The chair route (`membership::chair_route`), when one is configured.
    pub chair: Option<Member>,
}

/// The live roster: the same members and chair the portfolio Council seats.
pub async fn live_roster() -> Roster {
    let (provider, model) = membership::chair_route();
    Roster {
        enabled: super::is_enabled(),
        members: membership::resolve_members().await,
        chair: (!provider.is_empty() && !model.is_empty()).then(|| Member {
            display_name: provider.clone(),
            provider,
            model,
        }),
    }
}

/// The seats a debate will use and what it can cost at worst.
#[derive(Debug, Clone, PartialEq)]
pub struct SeatPlan {
    pub seats: Vec<Member>,
    pub chair: Member,
    pub worst_case_usd: f64,
    /// Members left out to fit the cap, or because their cost cannot be
    /// bounded.
    pub left_out: Vec<Member>,
}

/// Plan the seats against what is left of the cap. `Err` is the plain reason
/// the Council will not sit.
pub fn plan_seats(
    roster: &Roster,
    brief_chars: usize,
    remaining_usd: f64,
) -> Result<SeatPlan, String> {
    if !roster.enabled {
        return Err(
            "the Council is off (turn on council_enabled under Settings → Features)".to_string(),
        );
    }
    if roster.members.is_empty() {
        return Err("no connected chat provider sits on the Council".to_string());
    }
    let brief_tokens = estimate_tokens(brief_chars + GROW_ROUND1_SYSTEM.len());
    let mut left_out = Vec::new();
    let mut priced: Vec<(Member, crate::growth::spend::Rate)> = Vec::new();
    for m in &roster.members {
        match rate_for(&m.provider, &m.model) {
            Some(rate) => priced.push((m.clone(), rate)),
            None => left_out.push(m.clone()),
        }
    }
    // Most expensive last, so trimming pops them first.
    priced.sort_by(|a, b| {
        let wa = worst_case_usd(&a.1, brief_tokens, SEAT_MAX_OUTPUT_TOKENS);
        let wb = worst_case_usd(&b.1, brief_tokens, SEAT_MAX_OUTPUT_TOKENS);
        wa.partial_cmp(&wb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.provider.cmp(&b.0.provider))
    });
    loop {
        if priced.len() < 2 {
            let reason = if roster.members.len() < 2 {
                "only one chat provider sits on the Council, and a debate needs two".to_string()
            } else {
                format!(
                    "the ${remaining_usd:.2} left of this review's cap cannot seat two members \
                     and a chair"
                )
            };
            return Err(reason);
        }
        let n = priced.len() as u64;
        let seat_cost: f64 = priced
            .iter()
            .map(|(_, rate)| {
                let r1 = worst_case_usd(rate, brief_tokens, SEAT_MAX_OUTPUT_TOKENS);
                // Round 2 reads its own take and every peer's.
                let r2_in = SEAT_MAX_OUTPUT_TOKENS * (n + 1) + 300;
                let r2 = worst_case_usd(rate, r2_in, SEAT_MAX_OUTPUT_TOKENS);
                r1 + r2
            })
            .sum();
        let chair_member = roster
            .chair
            .clone()
            .filter(|c| rate_for(&c.provider, &c.model).is_some())
            .unwrap_or_else(|| priced[0].0.clone());
        let chair_rate = rate_for(&chair_member.provider, &chair_member.model);
        let chair_in = brief_tokens + 2 * n * SEAT_MAX_OUTPUT_TOKENS + 500;
        let chair_cost = chair_rate
            .map(|r| worst_case_usd(&r, chair_in, CHAIR_MAX_OUTPUT_TOKENS))
            .unwrap_or(f64::INFINITY);
        let total = seat_cost + chair_cost;
        if total <= remaining_usd {
            return Ok(SeatPlan {
                seats: priced.into_iter().map(|(m, _)| m).collect(),
                chair: chair_member,
                worst_case_usd: total,
                left_out,
            });
        }
        if let Some((dropped, _)) = priced.pop() {
            left_out.push(dropped);
        }
    }
}

/// Holds every seat call against the review's cap; never starts one that
/// could cross it.
pub struct BudgetedCaller<'a> {
    pub inner: &'a dyn MemberCaller,
    pub meter: &'a SpendMeter,
}

#[async_trait::async_trait]
impl<'a> MemberCaller for BudgetedCaller<'a> {
    async fn complete_slot(
        &self,
        kind: CallKind,
        member: &Member,
        system: &str,
        user: &str,
    ) -> Result<MemberCallResult, String> {
        let hold = self
            .meter
            .hold(
                role(kind),
                &member.provider,
                &member.model,
                system.len() + user.len(),
                max_output(kind),
            )
            .map_err(|e| format!("skipped: {e}"))?;
        match self.inner.complete_slot(kind, member, system, user).await {
            Ok(result) => {
                self.meter.settle(hold, &result.usage.usage);
                Ok(result)
            }
            Err(e) => {
                self.meter.fail(hold);
                Err(e)
            }
        }
    }

    async fn complete(
        &self,
        provider: &str,
        model: &str,
        system: &str,
        user: &str,
    ) -> Result<MemberCallResult, String> {
        let member = Member {
            provider: provider.to_string(),
            display_name: provider.to_string(),
            model: model.to_string(),
        };
        self.complete_slot(CallKind::Round1, &member, system, user)
            .await
    }
}

/// The production seat caller: each seat's call goes through the accounted
/// completion path, so the cost ledger records it like any other.
pub struct AccountedCaller {
    pub manager: Arc<SessionManager>,
}

#[async_trait::async_trait]
impl MemberCaller for AccountedCaller {
    async fn complete_slot(
        &self,
        kind: CallKind,
        member: &Member,
        system: &str,
        user: &str,
    ) -> Result<MemberCallResult, String> {
        let route = ModelRoute {
            provider: member.provider.clone(),
            model: member.model.clone(),
        };
        let (text, usage) = analyst::complete_accounted(
            Arc::clone(&self.manager),
            &route,
            max_output(kind),
            system,
            user,
        )
        .await?;
        Ok(MemberCallResult { text, usage })
    }

    async fn complete(
        &self,
        provider: &str,
        model: &str,
        system: &str,
        user: &str,
    ) -> Result<MemberCallResult, String> {
        let member = Member {
            provider: provider.to_string(),
            display_name: provider.to_string(),
            model: model.to_string(),
        };
        self.complete_slot(CallKind::Round1, &member, system, user)
            .await
    }
}

pub const GROW_ROUND1_SYSTEM: &str = "You sit on a Council of models reviewing a growth \
analyst's candidate actions for one website. You see the deterministic diagnosis of its own \
analytics (every finding behind a [D-*] key), its goal, and each candidate with the evidence it \
cites, the research plays it follows (with their evidence grades) and how it will be measured. \
Judge every candidate: is it grounded in the figures it cites; does it address what really limits \
this site (the bottleneck); is it worth its effort against the others; can its effect be seen at \
this traffic, and if not, is there an honest proxy or qualitative check? Reply ONLY with JSON: \
{\"assessments\":[{\"id\":\"A1\",\"verdict\":\"keep|modify|drop\",\"reason\":\"...\",\
\"modification\":\"...\"}],\"missing\":\"the one important move none of them makes, or null\",\
\"confidence\":0.0}. Do not invent figures. You are one voice; a chair will rule.";

pub fn grow_chair_system() -> String {
    format!(
        "You chair a Council of models reviewing a growth analyst's candidate actions for one \
         website. You have the brief, every member's round-1 assessment, and their round-2 votes \
         and dissent. Decide the agreed set. Reply ONLY with JSON: \
         {{\"headline\":string,\"consensus\":[string],\"rulings\":[{{\"id\":string,\
         \"verdict\":\"keep\"|\"modify\"|\"drop\",\"title\":string or null,\"change\":string or \
         null,\"reason\":string,\"dissent\":[{{\"model\":string,\"claim\":string}}]}}]}}. Rule \
         on every candidate id. keep = agreed as written. modify = agreed with the title and \
         change you give; its evidence, plays and measurement stay as they are. drop = not \
         agreed. At most {GROW_MAX_ACTIONS} keep or modify, best first. Where a member \
         disagreed with a ruling, record it as dissent on that ruling, naming the model. Do not \
         add actions and do not invent figures."
    )
}

/// One line per candidate the Council reads.
pub fn render_candidates(recs: &[Recommendation]) -> String {
    let mut out = String::from(
        "CANDIDATE ACTIONS — ranked by the server's impact score (reach × lift × confidence × \
         measurability ÷ effort):\n",
    );
    for r in recs {
        out.push_str(&format!(
            "\n[{}] {} — bucket {} · effort {} · score {:.1} ({}) · confidence {}\n",
            r.id,
            r.title,
            r.bucket_str(),
            r.effort,
            r.impact.score.unwrap_or(0.0),
            if r.impact.class.is_empty() {
                "unclassed"
            } else {
                r.impact.class.as_str()
            },
            if r.confidence.is_empty() {
                "unrated"
            } else {
                r.confidence.as_str()
            },
        ));
        out.push_str(&format!("  Change: {}\n", clip_at_word(&r.change, 600)));
        if !r.hypothesis.is_empty() {
            out.push_str(&format!(
                "  Hypothesis: {}\n",
                clip_at_word(&r.hypothesis, 300)
            ));
        }
        out.push_str(&format!(
            "  Evidence: {} [{}]\n",
            clip_at_word(&r.evidence, 500),
            r.diagnosis_refs.join(", ")
        ));
        let plays: Vec<String> = r
            .playbook_refs
            .iter()
            .map(|p| {
                if p.claim.is_empty() {
                    format!("{} (grade {})", p.id, p.grade)
                } else {
                    format!(
                        "{} (grade {}): {}",
                        p.id,
                        p.grade,
                        clip_at_word(&p.claim, 160)
                    )
                }
            })
            .collect();
        out.push_str(&format!("  Plays: {}\n", plays.join("; ")));
        let m = &r.measurement;
        let mut plan = format!(
            "{}{} {}",
            m.metric,
            m.event
                .as_deref()
                .map(|e| format!(":{e}"))
                .unwrap_or_default(),
            m.dir.as_deref().unwrap_or("")
        );
        if let (Some(t), Some(b)) = (m.target, m.baseline.as_ref()) {
            plan.push_str(&format!(", target {t} vs baseline {}", b.value));
        }
        match (m.detectable, m.mde_rel) {
            (Some(true), _) => plan.push_str(", detectable"),
            (_, Some(mde)) => plan.push_str(&format!(", below the ±{:.0}% floor", mde * 100.0)),
            (Some(false), None) => plan.push_str(", not detectable at this traffic"),
            _ => {}
        }
        if let Some(p) = &m.proxy {
            plan.push_str(&format!("; proxy {} {}", p.metric, p.dir));
        }
        if let Some(q) = &m.qualitative_check {
            plan.push_str(&format!("; check: {}", clip_at_word(q, 160)));
        }
        if let Some(g) = &m.guardrail {
            plan.push_str(&format!("; guardrail {} must not {}", g.metric, g.must_not));
        }
        out.push_str(&format!("  Measurement: {plan}\n"));
        let missing: Vec<&str> = r
            .instrumentation
            .iter()
            .filter(|i| !i.collected)
            .map(|i| i.event.as_str())
            .collect();
        if !missing.is_empty() {
            out.push_str(&format!("  Events to add: {}\n", missing.join(", ")));
        }
        if !r.quick_wins.is_empty() {
            let items: Vec<&str> = r.quick_wins.iter().map(|q| q.title.as_str()).collect();
            out.push_str(&format!("  Batches: {}\n", items.join("; ")));
        }
    }
    out
}

/// The brief every seat reads.
pub fn render_brief(project_name: &str, diagnosis_text: &str, recs: &[Recommendation]) -> String {
    format!(
        "GROW REVIEW FOR THE COUNCIL — {project_name}\n\n{}\n\n{}",
        diagnosis_text.trim(),
        render_candidates(recs)
    )
}

/// One seat's part in the debate.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeatReport {
    pub provider: String,
    pub model: String,
    pub round1: String,
    #[serde(default)]
    pub round2: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// The chair's ruling on one candidate.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Ruling {
    pub id: String,
    /// keep | modify | drop.
    pub verdict: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub change: Option<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub dissent: Vec<Dissent>,
}

/// What the consultation did, as the review row records it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConsultOutcome {
    /// debated | not_debated | failed.
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub headline: String,
    #[serde(default)]
    pub consensus: Vec<String>,
    #[serde(default)]
    pub seats: Vec<SeatReport>,
    #[serde(default)]
    pub left_out: Vec<String>,
    #[serde(default)]
    pub chair: Option<String>,
    #[serde(default)]
    pub rulings: Vec<Ruling>,
    /// Candidates the Council did not agree on, with why.
    #[serde(default)]
    pub dropped: Vec<Ruling>,
}

impl ConsultOutcome {
    pub fn not_debated(reason: impl Into<String>) -> Self {
        ConsultOutcome {
            status: STATUS_NOT_DEBATED.to_string(),
            reason: Some(reason.into()),
            ..Default::default()
        }
    }

    fn failed(reason: impl Into<String>, seats: Vec<SeatReport>, left_out: Vec<String>) -> Self {
        ConsultOutcome {
            status: STATUS_FAILED.to_string(),
            reason: Some(reason.into()),
            seats,
            left_out,
            ..Default::default()
        }
    }

    /// The sentence a card shows when the Council did not decide it.
    pub fn not_debated_line(&self) -> String {
        format!(
            "Not debated by the Council: {}.",
            self.reason
                .as_deref()
                .unwrap_or("the Council did not sit")
                .trim_end_matches('.')
        )
    }
}

fn verdict_of(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "keep" | "agree" | "agreed" | "accept" => "keep",
        "modify" | "amend" | "change" | "revise" => "modify",
        _ => "drop",
    }
}

/// Read the chair's rulings. `None` when there is no rulings list at all.
pub fn parse_chair(text: &str) -> Option<(String, Vec<String>, Vec<Ruling>)> {
    let v = extract_json(text)?;
    let rulings = v.get("rulings")?.as_array()?;
    let str_of = |v: &Value, k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let parsed = rulings
        .iter()
        .filter_map(|r| {
            Some(Ruling {
                id: str_of(r, "id")?,
                verdict: verdict_of(&str_of(r, "verdict").unwrap_or_default()).to_string(),
                title: str_of(r, "title").map(|t| clip_at_word(&t, 200)),
                change: str_of(r, "change").map(|c| c.chars().take(2000).collect()),
                reason: str_of(r, "reason").unwrap_or_default(),
                dissent: r
                    .get("dissent")
                    .and_then(|d| d.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|d| {
                                Some(Dissent {
                                    model: str_of(d, "model").unwrap_or_else(|| "a member".into()),
                                    claim: str_of(d, "claim")?,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect();
    let headline = str_of(&v, "headline").unwrap_or_default();
    let consensus = v
        .get("consensus")
        .and_then(|c| c.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|c| c.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Some((headline, consensus, parsed))
}

fn seat_reports(round1: &[MemberResult], round2: &[MemberResult]) -> Vec<SeatReport> {
    round1
        .iter()
        .map(|r| SeatReport {
            provider: r.member.provider.clone(),
            model: r.member.model.clone(),
            round1: r.status.clone(),
            round2: round2
                .iter()
                .find(|s| s.member == r.member)
                .map(|s| s.status.clone()),
            error: r.error.clone(),
        })
        .collect()
}

/// Run the consultation. `caller` is the seat transport (stubbed in tests);
/// every call goes through the cap.
pub async fn consult(
    caller: &dyn MemberCaller,
    meter: &SpendMeter,
    roster: &Roster,
    brief: &str,
) -> ConsultOutcome {
    let plan = match plan_seats(roster, brief.len(), meter.remaining_usd()) {
        Ok(plan) => plan,
        Err(reason) => return ConsultOutcome::not_debated(reason),
    };
    let left_out: Vec<String> = plan
        .left_out
        .iter()
        .map(|m| format!("{}/{}", m.provider, m.model))
        .collect();
    let budgeted = BudgetedCaller {
        inner: caller,
        meter,
    };
    let round1 = debate::run_round_parallel(
        &budgeted,
        &plan.seats,
        CallKind::Round1,
        GROW_ROUND1_SYSTEM,
        brief,
    )
    .await;
    if !debate::any_ok(&round1) {
        return ConsultOutcome::failed(
            "every Council seat failed or was skipped in round 1",
            seat_reports(&round1, &[]),
            left_out,
        );
    }
    let round2 = debate::run_round2_parallel(&budgeted, &round1).await;
    let user = debate::render_rounds(brief, &round1, &round2);
    let chair = debate::call_member(
        &budgeted,
        &plan.chair,
        CallKind::Chair,
        &grow_chair_system(),
        &user,
    )
    .await;
    let seats = seat_reports(&round1, &round2);
    let chair_name = format!("{}/{}", plan.chair.provider, plan.chair.model);
    if chair.status != "ok" {
        let mut out = ConsultOutcome::failed(
            format!(
                "the chair ({chair_name}) did not rule: {}",
                chair.error.as_deref().unwrap_or(&chair.status)
            ),
            seats,
            left_out,
        );
        out.chair = Some(chair_name);
        return out;
    }
    let Some((headline, consensus, rulings)) = parse_chair(chair.raw.as_deref().unwrap_or(""))
    else {
        let mut out = ConsultOutcome::failed(
            format!("the chair's ruling ({chair_name}) could not be read"),
            seats,
            left_out,
        );
        out.chair = Some(chair_name);
        return out;
    };
    ConsultOutcome {
        status: STATUS_DEBATED.to_string(),
        reason: None,
        headline,
        consensus,
        seats,
        left_out,
        chair: Some(chair_name),
        rulings,
        dropped: Vec::new(),
    }
}

/// Apply the outcome to the analyst's set.
///
/// Debated: the chair's keeps and modifies are the set, in the chair's
/// order, at most [`GROW_MAX_ACTIONS`]; a candidate it dropped or did not
/// rule on is left out and recorded in `outcome.dropped`. Not debated (or
/// failed): the analyst's set stands, every card saying so and why.
pub fn apply(recs: Vec<Recommendation>, outcome: &mut ConsultOutcome) -> Vec<Recommendation> {
    let seats = outcome.seats.iter().filter(|s| s.round1 == "ok").count();
    if outcome.status != STATUS_DEBATED {
        let line = outcome.not_debated_line();
        return recs
            .into_iter()
            .map(|mut r| {
                r.council = Some(CouncilVerdict {
                    status: "not_debated".to_string(),
                    reason: Some(line.clone()),
                    dissent: Vec::new(),
                    seats: 0,
                    original_title: None,
                });
                r
            })
            .collect();
    }

    let mut pool: Vec<Option<Recommendation>> = recs.into_iter().map(Some).collect();
    let mut agreed = Vec::new();
    let mut dropped = Vec::new();
    for ruling in &outcome.rulings {
        let Some(slot) = pool.iter_mut().find(|r| {
            r.as_ref()
                .is_some_and(|r| r.id.eq_ignore_ascii_case(&ruling.id))
        }) else {
            continue;
        };
        if ruling.verdict == "drop" || agreed.len() >= GROW_MAX_ACTIONS {
            if let Some(r) = slot.take() {
                let mut d = ruling.clone();
                if ruling.verdict != "drop" {
                    d.reason =
                        format!("over the Council's limit of {GROW_MAX_ACTIONS} agreed actions");
                }
                d.title = Some(r.title);
                dropped.push(d);
            }
            continue;
        }
        let Some(mut r) = slot.take() else { continue };
        let mut verdict = CouncilVerdict {
            status: "agreed".to_string(),
            reason: (!ruling.reason.is_empty()).then(|| ruling.reason.clone()),
            dissent: ruling.dissent.clone(),
            seats,
            original_title: None,
        };
        if ruling.verdict == "modify" {
            verdict.status = "modified".to_string();
            if let Some(title) = ruling.title.as_ref().filter(|t| **t != r.title) {
                verdict.original_title = Some(std::mem::replace(&mut r.title, title.clone()));
            }
            if let Some(change) = ruling.change.as_ref().filter(|c| **c != r.change) {
                r.change = change.clone();
                if let Some(artifact) = r.artifact.as_mut() {
                    artifact.push_str(&format!("\n\nAs amended by the Council: {change}"));
                }
            }
        }
        r.council = Some(verdict);
        agreed.push(r);
    }
    // Anything the chair never ruled on was not agreed.
    for r in pool.into_iter().flatten() {
        dropped.push(Ruling {
            id: r.id.clone(),
            verdict: "drop".to_string(),
            title: Some(r.title),
            change: None,
            reason: "the chair did not rule on it".to_string(),
            dissent: Vec::new(),
        });
    }
    outcome.dropped = dropped;
    agreed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::growth::recommendation::{MeasurementPlan, PlaybookRef};
    use crate::providers::base::{ProviderUsage, Usage};
    use std::sync::Mutex;

    fn member(provider: &str, model: &str) -> Member {
        Member {
            provider: provider.into(),
            display_name: provider.into(),
            model: model.into(),
        }
    }

    fn roster() -> Roster {
        Roster {
            enabled: true,
            members: vec![
                member("anthropic", "claude-opus-5-5"),
                member("anthropic", "claude-opus-5"),
                member("anthropic", "claude-sonnet-5"),
            ],
            chair: Some(member("anthropic", "claude-opus-5-5")),
        }
    }

    fn candidate(id: &str, title: &str) -> Recommendation {
        Recommendation {
            id: id.into(),
            title: title.into(),
            bucket: Some(crate::growth::diagnosis::Bucket::Conversion),
            category: "conversion".into(),
            change: format!("change for {id}"),
            evidence: "600 entries at 81% bounce".into(),
            diagnosis_refs: vec!["D-ENTRY-1".into()],
            playbook_refs: vec![PlaybookRef {
                id: "UX-FIRST-SCREEN".into(),
                grade: "B".into(),
                ..Default::default()
            }],
            artifact_kind: "prompt".into(),
            artifact: Some("In this repo…".into()),
            effort: "S".into(),
            measurement: MeasurementPlan {
                metric: "bounce_rate".into(),
                dir: Some("down".into()),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// Answers by call kind, records what it was asked.
    struct Scripted {
        calls: Mutex<Vec<(CallKind, String)>>,
        chair: String,
        fail_round1: bool,
    }

    #[async_trait::async_trait]
    impl MemberCaller for Scripted {
        async fn complete_slot(
            &self,
            kind: CallKind,
            member: &Member,
            _system: &str,
            _user: &str,
        ) -> Result<MemberCallResult, String> {
            self.calls
                .lock()
                .unwrap()
                .push((kind, format!("{}/{}", member.provider, member.model)));
            let text = match kind {
                CallKind::Round1 if self.fail_round1 => return Err("provider down".into()),
                CallKind::Round1 => {
                    r#"{"assessments":[{"id":"A1","verdict":"keep","reason":"grounded"},
                    {"id":"A2","verdict":"drop","reason":"cosmetic"}],"confidence":0.7}"#
                        .to_string()
                }
                CallKind::Round2 => {
                    r#"{"votes":["keep A1"],"dissent":"A3 is premature","revised":"same"}"#
                        .to_string()
                }
                _ => self.chair.clone(),
            };
            Ok(MemberCallResult {
                text,
                usage: ProviderUsage::new(
                    member.model.clone(),
                    Usage::new(Some(3_000), Some(500), None),
                ),
            })
        }

        async fn complete(
            &self,
            _provider: &str,
            _model: &str,
            _system: &str,
            _user: &str,
        ) -> Result<MemberCallResult, String> {
            unreachable!("Grow always calls complete_slot")
        }
    }

    const CHAIR: &str = r#"{"headline":"Fix the first screen first","consensus":["A1 is grounded"],
        "rulings":[
          {"id":"A3","verdict":"modify","title":"Instrument the plan step, then fix it",
           "change":"Add plan_view, then simplify the picker","reason":"measure first",
           "dissent":[{"model":"anthropic/claude-sonnet-5","claim":"A3 is premature"}]},
          {"id":"A1","verdict":"keep","reason":"the biggest leak","dissent":[]},
          {"id":"A2","verdict":"drop","reason":"cosmetic"}
        ]}"#;

    fn scripted(chair: &str, fail_round1: bool) -> Scripted {
        Scripted {
            calls: Mutex::new(Vec::new()),
            chair: chair.to_string(),
            fail_round1,
        }
    }

    #[tokio::test]
    async fn the_council_agrees_a_set_and_its_dissent_is_kept() {
        let meter = SpendMeter::new(1.0);
        let caller = scripted(CHAIR, false);
        let brief = render_brief("Evntally", "DIAGNOSIS …", &[candidate("A1", "a")]);
        let mut outcome = consult(&caller, &meter, &roster(), &brief).await;
        assert_eq!(outcome.status, STATUS_DEBATED, "{outcome:?}");
        assert_eq!(outcome.seats.len(), 3);
        assert!(outcome
            .seats
            .iter()
            .all(|s| s.round2.as_deref() == Some("ok")));
        assert_eq!(outcome.chair.as_deref(), Some("anthropic/claude-opus-5-5"));
        let kinds: Vec<CallKind> = caller.calls.lock().unwrap().iter().map(|c| c.0).collect();
        assert_eq!(kinds.iter().filter(|k| **k == CallKind::Round1).count(), 3);
        assert_eq!(kinds.iter().filter(|k| **k == CallKind::Round2).count(), 3);
        assert_eq!(kinds.iter().filter(|k| **k == CallKind::Chair).count(), 1);
        // Every call was accounted against the cap.
        assert_eq!(meter.calls().len(), 7);
        assert!(meter.spent_usd() > 0.0 && meter.spent_usd() < 1.0);

        let recs = vec![
            candidate("A1", "Fix the first screen"),
            candidate("A2", "Recolour the CTA"),
            candidate("A3", "Simplify the plan picker"),
        ];
        let agreed = apply(recs, &mut outcome);
        let titles: Vec<&str> = agreed.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "Instrument the plan step, then fix it",
                "Fix the first screen"
            ]
        );
        let modified = agreed[0].council.as_ref().unwrap();
        assert_eq!(modified.status, "modified");
        assert_eq!(
            modified.original_title.as_deref(),
            Some("Simplify the plan picker")
        );
        assert_eq!(modified.dissent[0].model, "anthropic/claude-sonnet-5");
        assert_eq!(modified.seats, 3);
        assert_eq!(agreed[0].change, "Add plan_view, then simplify the picker");
        assert!(agreed[0]
            .artifact
            .as_deref()
            .unwrap()
            .contains("As amended by the Council"));
        assert_eq!(agreed[1].council.as_ref().unwrap().status, "agreed");
        assert_eq!(outcome.dropped.len(), 1);
        assert_eq!(outcome.dropped[0].id, "A2");
        assert_eq!(outcome.dropped[0].reason, "cosmetic");
    }

    #[tokio::test]
    async fn an_off_or_empty_council_leaves_the_analysts_set_not_debated() {
        let meter = SpendMeter::new(1.0);
        let caller = scripted(CHAIR, false);
        let off = Roster {
            enabled: false,
            ..roster()
        };
        let mut outcome = consult(&caller, &meter, &off, "brief").await;
        assert_eq!(outcome.status, STATUS_NOT_DEBATED);
        assert!(outcome
            .reason
            .as_deref()
            .unwrap()
            .contains("Council is off"));
        assert!(
            caller.calls.lock().unwrap().is_empty(),
            "no seat was called"
        );
        let kept = apply(
            vec![candidate("A1", "a"), candidate("A2", "b")],
            &mut outcome,
        );
        assert_eq!(kept.len(), 2);
        let verdict = kept[0].council.as_ref().unwrap();
        assert_eq!(verdict.status, "not_debated");
        assert!(verdict
            .reason
            .as_deref()
            .unwrap()
            .starts_with("Not debated by the Council: the Council is off"));

        let empty = Roster {
            members: Vec::new(),
            ..roster()
        };
        let outcome = consult(&caller, &meter, &empty, "brief").await;
        assert!(outcome
            .reason
            .unwrap()
            .contains("no connected chat provider"));
    }

    #[tokio::test]
    async fn a_council_that_cannot_fit_the_cap_is_skipped_for_budget() {
        // About $0.10 left: not enough for two seats' two rounds plus a chair.
        let meter = SpendMeter::new(0.10);
        let caller = scripted(CHAIR, false);
        let outcome = consult(&caller, &meter, &roster(), &"x".repeat(12_000)).await;
        assert_eq!(outcome.status, STATUS_NOT_DEBATED);
        assert!(
            outcome.reason.as_deref().unwrap().contains("cap"),
            "{outcome:?}"
        );
        assert!(caller.calls.lock().unwrap().is_empty());
        assert_eq!(meter.spent_usd(), 0.0);
    }

    #[test]
    fn seats_are_trimmed_most_expensive_first_until_the_debate_fits() {
        let brief = 12_000;
        let full = plan_seats(&roster(), brief, 10.0).unwrap();
        assert_eq!(full.seats.len(), 3);
        // Just under the full price: the dearest seat goes, the debate stays.
        let trimmed = plan_seats(&roster(), brief, full.worst_case_usd - 0.01).unwrap();
        assert_eq!(trimmed.seats.len(), 2);
        assert_eq!(trimmed.left_out.len(), 1);
        assert_eq!(
            trimmed.left_out[0].model, "claude-opus-5",
            "$5/$25 is the dearest"
        );
        assert!(trimmed.worst_case_usd <= full.worst_case_usd - 0.01);
    }

    #[tokio::test]
    async fn a_chair_that_cannot_be_read_fails_the_debate_and_keeps_the_set() {
        let meter = SpendMeter::new(1.0);
        let caller = scripted("I think they are all fine.", false);
        let mut outcome = consult(&caller, &meter, &roster(), "brief").await;
        assert_eq!(outcome.status, STATUS_FAILED);
        assert!(outcome
            .reason
            .as_deref()
            .unwrap()
            .contains("could not be read"));
        let kept = apply(vec![candidate("A1", "a")], &mut outcome);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].council.as_ref().unwrap().status, "not_debated");

        let down = scripted(CHAIR, true);
        let outcome = consult(&down, &SpendMeter::new(1.0), &roster(), "brief").await;
        assert_eq!(outcome.status, STATUS_FAILED);
        assert!(outcome.reason.unwrap().contains("round 1"));
    }

    #[test]
    fn the_brief_carries_evidence_plays_and_measurement() {
        let mut c = candidate("A1", "Fix the first screen");
        c.instrumentation = vec![crate::growth::recommendation::InstrumentationItem {
            event: "plan_view".into(),
            ..Default::default()
        }];
        let brief = render_brief("Evntally", "DIAGNOSIS — BOTTLENECK: CONVERSION", &[c]);
        assert!(brief.contains("[A1] Fix the first screen"), "{brief}");
        assert!(brief.contains("[D-ENTRY-1]"), "{brief}");
        assert!(brief.contains("UX-FIRST-SCREEN (grade B)"), "{brief}");
        assert!(brief.contains("Measurement: bounce_rate down"), "{brief}");
        assert!(brief.contains("Events to add: plan_view"), "{brief}");
        assert!(grow_chair_system().contains(&GROW_MAX_ACTIONS.to_string()));
    }
}
