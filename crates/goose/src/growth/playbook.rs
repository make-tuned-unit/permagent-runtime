//! The research playbook as a citation source (investigation §7.6).
//!
//! `playbook.json` is compiled from Part B and Part E of
//! `docs/research/GROW_EVIDENCE_PLAYBOOK_2026-11-09.md` by
//! `scripts/compile_grow_playbook.py` and embedded with `include_str!`: no
//! network and no per-review research cost, and every citation a review makes
//! is reproducible against a versioned file.
//!
//! Three jobs:
//!
//! * **Lookup** by play ID, so a card can show the play's title, grade and
//!   source links rather than a bare ID.
//! * **Selection**: a review's prompt carries only the 10–20 plays its
//!   diagnosis points at — the findings' routing hints first, then the
//!   bottleneck bucket, then trigger relevance — never all 75.
//! * **Validation**: an ID the playbook does not hold is not a citation.

use super::diagnosis::{Bucket, Diagnosis};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

const PLAYBOOK_JSON: &str = include_str!("playbook.json");

/// How many plays a review's prompt carries by default.
pub const SELECTION: usize = 16;
/// The most a selection may grow to while topping up thin buckets.
pub const SELECTION_MAX: usize = 20;

/// One evidence line behind a play.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayEvidence {
    pub claim: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub grade: Option<String>,
}

/// How the playbook says to measure a play.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayMeasure {
    #[serde(default)]
    pub primary: Option<String>,
    #[serde(default)]
    pub guardrails: Vec<String>,
    /// ab | ba | qual | ops.
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub min_duration: Option<String>,
    #[serde(default)]
    pub min_sample: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Play {
    pub id: String,
    pub area: String,
    #[serde(default)]
    pub stage: Option<String>,
    pub title: String,
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub threshold_basis: Option<String>,
    #[serde(default)]
    pub hypothesis: String,
    #[serde(default)]
    pub intervention: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<PlayEvidence>,
    /// As the playbook states it, e.g. `A-/B` or `B (prevalence/legal) / C`.
    pub grade: String,
    /// A | B | C | D — the leading letter of `grade`.
    pub grade_letter: String,
    #[serde(default)]
    pub expected_impact: String,
    /// As stated, e.g. `S–M`.
    pub effort: String,
    /// S | M | L — the leading letter of `effort`.
    pub effort_class: String,
    #[serde(default)]
    pub measure: PlayMeasure,
    #[serde(default)]
    pub not_when: Vec<String>,
    /// The diagnosis buckets this play serves.
    pub buckets: Vec<Bucket>,
    /// The A.1 signals and A.2/A.3 gate and rule ids its trigger names.
    #[serde(default)]
    pub signals: Vec<String>,
    /// The Part E source keys its evidence cites, in order.
    #[serde(default)]
    pub sources: Vec<String>,
}

impl Play {
    /// The evidence grade as a confidence prior (investigation §7.3:
    /// A/B/C → 1.0/0.7/0.4; D is anecdote, 0.2).
    pub fn grade_factor(&self) -> f64 {
        grade_factor(&self.grade_letter)
    }

    pub fn serves(&self, bucket: Bucket) -> bool {
        self.buckets.contains(&bucket)
    }
}

pub fn grade_factor(letter: &str) -> f64 {
    match letter {
        "A" => 1.0,
        "B" => 0.7,
        "C" => 0.4,
        _ => 0.2,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub title: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub verified: String,
    #[serde(default)]
    pub grade: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Playbook {
    pub version: u32,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub reviewed_at: String,
    pub plays: Vec<Play>,
    #[serde(default)]
    pub sources: BTreeMap<String, Source>,
}

/// The embedded playbook.
///
/// A parse failure is logged and yields an EMPTY playbook rather than a panic
/// (the daemon runs `panic = abort`). An empty playbook validates nothing, so
/// every recommendation is dropped for want of a citation and the review says
/// so — visible, where a crash would not be. The unit tests below are what
/// keep that branch unreachable.
pub fn playbook() -> &'static Playbook {
    static BOOK: OnceLock<Playbook> = OnceLock::new();
    BOOK.get_or_init(|| match parse(PLAYBOOK_JSON) {
        Ok(book) => book,
        Err(e) => {
            tracing::error!(target: "permagent::growth", "playbook.json does not parse: {e}");
            Playbook::default()
        }
    })
}

pub fn parse(raw: &str) -> Result<Playbook, String> {
    let book: Playbook = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    let mut seen = BTreeSet::new();
    for play in &book.plays {
        if !valid_id(&play.id) {
            return Err(format!("malformed play id {:?}", play.id));
        }
        if !seen.insert(play.id.as_str()) {
            return Err(format!("duplicate play id {}", play.id));
        }
    }
    Ok(book)
}

/// `AREA-WORDS`: upper-case letters, digits and dashes, starting with a letter.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_uppercase())
        && id.contains('-')
        && id
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
}

/// A cited source as the card links it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceLink {
    pub key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Playbook {
    pub fn get(&self, id: &str) -> Option<&Play> {
        let id = id.trim();
        self.plays.iter().find(|p| p.id.eq_ignore_ascii_case(id))
    }

    pub fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    /// Split `ids` into the ones the playbook holds (canonical spelling,
    /// deduplicated, in order) and the ones it does not.
    pub fn validate_ids<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> (Vec<String>, Vec<String>) {
        let mut valid: Vec<String> = Vec::new();
        let mut invalid: Vec<String> = Vec::new();
        for raw in ids {
            match self.get(raw) {
                Some(play) => {
                    if !valid.contains(&play.id) {
                        valid.push(play.id.clone());
                    }
                }
                None => {
                    let raw = raw.trim().to_string();
                    if !raw.is_empty() && !invalid.contains(&raw) {
                        invalid.push(raw);
                    }
                }
            }
        }
        (valid, invalid)
    }

    /// Up to `max` source links for a play, those with a URL first.
    pub fn source_links(&self, play: &Play, max: usize) -> Vec<SourceLink> {
        let mut links: Vec<SourceLink> = play
            .sources
            .iter()
            .filter_map(|key| {
                self.sources.get(key).map(|s| SourceLink {
                    key: key.clone(),
                    title: s.title.clone(),
                    url: s.urls.first().cloned(),
                })
            })
            .collect();
        links.sort_by_key(|l| l.url.is_none());
        links.truncate(max);
        links
    }

    /// The plays a diagnosis points at, most relevant first.
    ///
    /// Deterministic. In order of weight:
    ///  1. a finding's routing hint (`findings[].plays`), heavier when the
    ///     finding is evidence for the bottleneck;
    ///  2. the measurement-method plays every recommendation needs
    ///     (small-sample rules, the before/after protocol);
    ///  3. serving the bottleneck bucket, then any bucket with a finding;
    ///  4. trigger relevance: the signals and gate/rule ids the trigger names
    ///     that the diagnosis's findings actually raise.
    ///
    /// Capped at [`SELECTION`]; a bucket with findings that ended up with
    /// fewer than two plays is topped up, to at most [`SELECTION_MAX`].
    pub fn select_for(&self, d: &Diagnosis) -> Vec<&Play> {
        let raised = raised_signals(d);
        let bottleneck = d.bottleneck.bucket;
        let buckets_with_findings: BTreeSet<Bucket> = d.findings.iter().map(|f| f.bucket).collect();
        let mut hint_weight: HashMap<&str, i64> = HashMap::new();
        for f in &d.findings {
            let w = if d.bottleneck.evidence.contains(&f.key) {
                15
            } else {
                10
            };
            for id in &f.plays {
                let entry = hint_weight.entry(id.as_str()).or_insert(0);
                *entry = (*entry).max(w);
            }
        }

        let mut scored: Vec<(i64, usize, &Play)> = Vec::new();
        for (order, play) in self.plays.iter().enumerate() {
            let mut score = hint_weight
                .iter()
                .find(|(id, _)| id.eq_ignore_ascii_case(&play.id))
                .map(|(_, w)| *w)
                .unwrap_or(0);
            if ALWAYS.contains(&play.id.as_str()) {
                score += 4;
            }
            if bottleneck.is_some_and(|b| play.serves(b)) {
                score += 3;
            } else if play
                .buckets
                .iter()
                .any(|b| buckets_with_findings.contains(b))
            {
                score += 1;
            }
            let matched = play
                .signals
                .iter()
                .filter(|s| raised.contains(s.as_str()))
                .count() as i64;
            score += 2 * matched.min(3);
            // Bucket fit alone is not relevance: a play needs a hint, a
            // matched signal, or to be a method play.
            if score > 3 {
                scored.push((score, order, play));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        let mut chosen: Vec<&Play> = scored.iter().take(SELECTION).map(|(_, _, p)| *p).collect();
        let mut need: Vec<Bucket> = buckets_with_findings.iter().copied().collect();
        if let Some(b) = bottleneck {
            if !need.contains(&b) {
                need.push(b);
            }
        }
        for bucket in need {
            let mut have = chosen.iter().filter(|p| p.serves(bucket)).count();
            if have >= 2 {
                continue;
            }
            let candidates: Vec<&Play> = scored
                .iter()
                .map(|(_, _, p)| *p)
                .chain(self.plays.iter())
                .collect();
            for play in candidates {
                if have >= 2 || chosen.len() >= SELECTION_MAX {
                    break;
                }
                if play.serves(bucket) && !chosen.iter().any(|c| c.id == play.id) {
                    chosen.push(play);
                    have += 1;
                }
            }
        }
        chosen
    }

    /// The prompt section for a selection.
    pub fn render(&self, plays: &[&Play]) -> String {
        let mut out = format!(
            "PLAYBOOK — the research plays this diagnosis points at ({}, reviewed {}). Follow \
             these, and cite the play IDs you follow in `playbookRefs`; an ID the playbook does \
             not hold is rejected, and so is an action that cites none. Grades: A = replicated \
             controlled experiments, B = large observational or benchmark data, C = expert \
             guidance or small studies, D = anecdote. Present a C or D play as \"test this\", \
             never as a forecast. Respect each play's \"not when\".\n",
            self.source.rsplit('/').next().unwrap_or("playbook"),
            self.reviewed_at
        );
        for play in plays {
            out.push_str(&format!(
                "\n[{}] {} — {} · grade {} · effort {}\n",
                play.id, play.title, play.area, play.grade, play.effort
            ));
            if !play.trigger.is_empty() {
                out.push_str(&format!("  When: {}\n", clip(&play.trigger, 260)));
            }
            if !play.hypothesis.is_empty() {
                out.push_str(&format!("  Why: {}\n", clip(&play.hypothesis, 220)));
            }
            if !play.intervention.is_empty() {
                let doing: Vec<String> = play
                    .intervention
                    .iter()
                    .take(3)
                    .map(|s| clip(s, 220))
                    .collect();
                out.push_str(&format!("  Do: {}\n", doing.join(" | ")));
            }
            if let Some(ev) = play.evidence.first() {
                out.push_str(&format!(
                    "  Evidence: {} ({})\n",
                    clip(&ev.claim, 240),
                    ev.grade.as_deref().unwrap_or(&play.grade)
                ));
            }
            if !play.expected_impact.is_empty() {
                out.push_str(&format!(
                    "  Expected: {}\n",
                    clip(&play.expected_impact, 200)
                ));
            }
            let m = &play.measure;
            if m.primary.is_some() || m.method.is_some() {
                let mut parts = Vec::new();
                if let Some(p) = &m.primary {
                    parts.push(format!("primary {p}"));
                }
                if !m.guardrails.is_empty() {
                    parts.push(format!("guardrails {}", m.guardrails.join(", ")));
                }
                if let Some(method) = &m.method {
                    parts.push(format!("method {method}"));
                }
                if let Some(d) = &m.min_duration {
                    parts.push(format!("for {d}"));
                }
                out.push_str(&format!("  Measure: {}\n", parts.join("; ")));
            }
            if !play.not_when.is_empty() {
                let not: Vec<String> = play.not_when.iter().take(2).map(|s| clip(s, 160)).collect();
                out.push_str(&format!("  Not when: {}\n", not.join(" | ")));
            }
        }
        out
    }
}

/// The method plays every recommendation leans on for its measurement plan.
const ALWAYS: &[&str] = &["MEAS-SMALL-SAMPLE-RULES", "MEAS-BEFORE-AFTER-PROTOCOL"];

/// The signals (A.1 names, gate and rule ids) a diagnosis raises, read off its
/// finding keys, the failure events they name, and the bottleneck rule.
pub fn raised_signals(d: &Diagnosis) -> BTreeSet<&'static str> {
    let mut out: BTreeSet<&'static str> = BTreeSet::new();
    let rule = d.bottleneck.rule.split('_').next().unwrap_or("");
    for r in ["R0", "R1", "R2", "R3", "R4", "R5", "R6", "R7"] {
        if rule == r {
            out.insert(r);
        }
    }
    for f in &d.findings {
        let key = f.key.as_str();
        let low = format!("{} {}", f.key, f.title).to_ascii_lowercase();
        let mut add = |signals: &[&'static str]| {
            out.extend(signals.iter().copied());
        };
        match key {
            "D-GATE-collection" | "D-CODE-silent" => add(&["G1", "G7"]),
            "D-GATE-bots" => add(&["bot_share", "G2"]),
            "D-GATE-goal" => add(&["conv_events_defined", "G3"]),
            "D-GATE-volume" => add(&["human_sessions_28d", "G4", "R1"]),
            "D-GATE-identity" => add(&["identified_users", "G5"]),
            "D-GATE-direct" => add(&["direct_share", "ai_referral_share", "G6"]),
            "D-GATE-device" => add(&["device"]),
            // Snippet v3 gates: the plays that add the signal, by their hint;
            // the vitals signal only MEAS-RUM-WEB-VITALS carries.
            "D-GATE-v3" | "D-GATE-vitals" => add(&["web_vital"]),
            "D-GATE-frustration" => {}
            "D-DEVICE-mix" => add(&["device"]),
            "D-VITALS-site" => add(&["cwv"]),
            "D-TREND-sessions" => add(&["sessions_trend", "human_sessions_28d"]),
            "D-TREND-conversion" => add(&["conv_rate"]),
            "D-RET-cohorts" => add(&["retention", "cohort", "identified_users"]),
            "D-SOURCE-mix" => add(&["source_mix"]),
            _ if key.starts_with("D-SOURCE-") => add(&["source_mix", "bounce_rate"]),
            _ if key.starts_with("D-ENTRY-") => {
                add(&["landing page", "entry_share", "bounce_rate"])
            }
            _ if key.starts_with("D-FUNNEL-") => add(&["funnel", "top_leak", "abs_loss"]),
            _ if key.starts_with("D-DEVICE-") => add(&["device", "mobile", "conv_rate"]),
            _ if key.starts_with("D-COUNTRY-") => add(&["country"]),
            _ if key.starts_with("D-FAIL-") => add(&["js_error", "form_error"]),
            // The failing metrics are named in the title: "… on /x (LCP, INP)".
            _ if key.starts_with("D-CWV-") => {
                add(&["cwv"]);
                for (word, signal) in [("lcp", "lcp"), ("inp", "inp"), ("cls", "cls")] {
                    if low.contains(word) {
                        add(&[signal]);
                    }
                }
            }
            _ if key.starts_with("D-JSERR-") => add(&["js_error"]),
            _ if key.starts_with("D-ENGAGE-") => add(&["landing page"]),
            _ if key.starts_with("D-FRUST-") => {
                if low.contains("rage") {
                    add(&["rage_click"]);
                }
                if low.contains("dead") {
                    add(&["dead_click"]);
                }
            }
            _ => {}
        }
        // The event names inside funnel and failure findings say which journey
        // is affected — a checkout leak routes to checkout plays.
        for (word, signal) in [
            ("signup", "signup"),
            ("register", "signup"),
            ("checkout", "checkout"),
            ("cart", "checkout"),
            ("payment", "failed_payment"),
            ("search", "search_zero_result_rate"),
            ("price", "pricing"),
            ("pricing", "pricing"),
            ("404", "not_found_rate"),
        ] {
            let journey = ["D-FUNNEL-", "D-FAIL-", "D-JSERR-", "D-FRUST-"]
                .iter()
                .any(|p| key.starts_with(p));
            if journey && low.contains(word) {
                out.insert(signal);
            }
        }
    }
    out
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    let cut = head
        .rfind(' ')
        .filter(|i| *i > max / 2)
        .unwrap_or(head.len());
    format!("{}…", head.get(..cut).unwrap_or(&head).trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::growth::diagnosis::{Bottleneck, Finding, GoalStatus, DIAGNOSIS_VERSION};

    #[test]
    fn the_embedded_playbook_parses_with_every_play() {
        let book = parse(PLAYBOOK_JSON).expect("playbook.json parses");
        assert_eq!(book.plays.len(), 75, "Part B holds 75 plays");
        assert_eq!(book.version, 1);
        assert_eq!(book.reviewed_at, "2026-11-09");
        assert_eq!(
            playbook().plays.len(),
            75,
            "the loader is not the empty fallback"
        );
        for play in &book.plays {
            assert!(!play.title.is_empty(), "{}", play.id);
            assert!(
                ["A", "B", "C", "D"].contains(&play.grade_letter.as_str()),
                "{}",
                play.id
            );
            assert!(
                ["S", "M", "L"].contains(&play.effort_class.as_str()),
                "{}",
                play.id
            );
            assert!(!play.buckets.is_empty(), "{}", play.id);
        }
    }

    #[test]
    fn play_ids_are_unique_and_well_formed() {
        let book = parse(PLAYBOOK_JSON).unwrap();
        let mut seen = BTreeSet::new();
        for play in &book.plays {
            assert!(valid_id(&play.id), "{}", play.id);
            assert!(seen.insert(play.id.clone()), "duplicate {}", play.id);
        }
        let dup = PLAYBOOK_JSON.replacen("\"MEAS-BOT-FILTER\"", "\"MEAS-COLLECTION-HEALTH\"", 1);
        assert!(parse(&dup).unwrap_err().contains("duplicate"));
    }

    /// Every routing hint the diagnosis can emit must name a real play, or a
    /// review would point the model at a citation validation then rejects.
    /// Read from the diagnosis source itself, so a hint added later is
    /// checked without anyone remembering to list it here.
    #[test]
    fn every_play_hint_the_diagnosis_can_emit_exists() {
        let source = include_str!("diagnosis.rs");
        let book = playbook();
        let mut hints = BTreeSet::new();
        for (i, _) in source.match_indices('"') {
            let Some(rest) = source.get(i + 1..) else {
                continue;
            };
            let Some(candidate) = rest.find('"').and_then(|end| rest.get(..end)) else {
                continue;
            };
            let prefix = candidate.split('-').next().unwrap_or("");
            if ["MEAS", "QUAL", "CRO", "UX", "PERF", "RET", "ACQ"].contains(&prefix)
                && valid_id(candidate)
            {
                hints.insert(candidate.to_string());
            }
        }
        assert!(hints.len() >= 10, "found the hints: {hints:?}");
        for id in &hints {
            assert!(
                book.contains(id),
                "the diagnosis routes to {id}, which is not a play"
            );
        }
    }

    #[test]
    fn lookup_is_by_id_and_validation_splits_known_from_invented() {
        let book = playbook();
        let play = book.get("cro-value-prop").expect("case-insensitive lookup");
        assert_eq!(play.id, "CRO-VALUE-PROP");
        assert!(play.serves(Bucket::Conversion));
        let (valid, invalid) =
            book.validate_ids(["CRO-VALUE-PROP", "GEP-UX-04", "cro-value-prop", " "]);
        assert_eq!(valid, vec!["CRO-VALUE-PROP"]);
        assert_eq!(invalid, vec!["GEP-UX-04"]);
        let links = book.source_links(play, 3);
        assert!(!links.is_empty());
        assert!(links[0].url.as_deref().unwrap_or("").starts_with("http"));
        assert!((grade_factor("A") - 1.0).abs() < f64::EPSILON);
        assert!(
            book.get("MEAS-IDENTITY-FOR-RETENTION")
                .unwrap()
                .grade_factor()
                > 0.9
        );
    }

    fn finding(key: &str, bucket: Bucket, plays: &[&str]) -> Finding {
        Finding {
            key: key.into(),
            bucket,
            title: key.into(),
            detail: "detail".into(),
            plays: plays.iter().map(|s| s.to_string()).collect(),
            opportunity: None,
            blocking: false,
            reach: None,
        }
    }

    fn diagnosis(findings: Vec<Finding>, bucket: Option<Bucket>, evidence: &[&str]) -> Diagnosis {
        Diagnosis {
            version: DIAGNOSIS_VERSION,
            window_start: "2026-10-12T00:00:00Z".into(),
            window_end: "2026-11-09T00:00:00Z".into(),
            prior_start: "2026-09-14T00:00:00Z".into(),
            data_through: None,
            sessions: 1200,
            prior_sessions: 1100,
            goal: GoalStatus::default(),
            bottleneck: Bottleneck {
                bucket,
                rule: "R4_conversion_concentrated".into(),
                summary: String::new(),
                evidence: evidence.iter().map(|s| s.to_string()).collect(),
                secondary: Vec::new(),
            },
            findings,
            power: Vec::new(),
            omitted: 0,
        }
    }

    #[test]
    fn selection_follows_the_diagnosis_and_stays_bounded() {
        let d = diagnosis(
            vec![
                finding(
                    "D-GATE-identity",
                    Bucket::Measurement,
                    &["MEAS-IDENTITY-FOR-RETENTION"],
                ),
                finding("D-TREND-sessions", Bucket::Traffic, &[]),
                finding(
                    "D-ENTRY-1",
                    Bucket::Conversion,
                    &["CRO-VALUE-PROP", "UX-FIRST-SCREEN", "CRO-PRIMARY-CTA"],
                ),
                finding(
                    "D-FUNNEL-signup-2",
                    Bucket::Conversion,
                    &[
                        "QUAL-SESSION-REPLAY",
                        "QUAL-EXIT-SURVEY",
                        "CRO-FORM-VALIDATION",
                    ],
                ),
            ],
            Some(Bucket::Conversion),
            &["D-FUNNEL-signup-2"],
        );
        let book = playbook();
        let chosen = book.select_for(&d);
        let ids: Vec<&str> = chosen.iter().map(|p| p.id.as_str()).collect();
        assert!(
            chosen.len() >= 10 && chosen.len() <= SELECTION_MAX,
            "{ids:?}"
        );
        // Every hint is carried, the bottleneck's first.
        for hint in [
            "QUAL-SESSION-REPLAY",
            "QUAL-EXIT-SURVEY",
            "CRO-FORM-VALIDATION",
            "CRO-VALUE-PROP",
            "MEAS-IDENTITY-FOR-RETENTION",
        ] {
            assert!(ids.contains(&hint), "{hint} missing from {ids:?}");
        }
        assert!(ids[..3].iter().all(|id| [
            "QUAL-SESSION-REPLAY",
            "QUAL-EXIT-SURVEY",
            "CRO-FORM-VALIDATION"
        ]
        .contains(id)));
        // The signup leak routes to signup plays by trigger relevance.
        assert!(ids
            .iter()
            .any(|id| id.starts_with("CRO-") && id.contains("SIGNUP")
                || *id == "CRO-CHECKOUT-FIELDS"
                || *id == "CRO-PASSWORD-AND-LOGIN"));
        // Traffic has a finding, so it gets at least two plays.
        assert!(chosen.iter().filter(|p| p.serves(Bucket::Traffic)).count() >= 2);
        // Deterministic.
        let again: Vec<&str> = book.select_for(&d).iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, again);

        let text = book.render(&chosen);
        assert!(text.contains("[CRO-VALUE-PROP]"), "{text}");
        assert!(text.contains("grade"), "{text}");
        assert!(
            text.contains("Not when:") || text.contains("Measure:"),
            "{text}"
        );
        assert!(
            text.len() < 24_000,
            "the excerpt stays bounded: {}",
            text.len()
        );
    }
    /// Snippet v3 findings raise the signals their plays are triggered by,
    /// so selection reaches the PERF and UX plays the data now supports.
    #[test]
    fn v3_findings_raise_their_signals() {
        let mut d = diagnosis(
            vec![
                finding("D-CWV-pricing", Bucket::Conversion, &["PERF-LCP-TRIAGE"]),
                finding("D-JSERR-checkout", Bucket::Conversion, &[]),
                finding("D-FRUST-1", Bucket::Conversion, &[]),
                finding("D-ENGAGE-blog", Bucket::Conversion, &[]),
                finding("D-GATE-v3", Bucket::Measurement, &["MEAS-RUM-WEB-VITALS"]),
                finding("D-DEVICE-mix", Bucket::Conversion, &[]),
            ],
            Some(Bucket::Conversion),
            &[],
        );
        d.findings[0].title = "Core Web Vitals poor on /pricing (LCP, INP)".into();
        d.findings[2].title = "Rage clicks on `button` (/checkout)".into();
        let raised = raised_signals(&d);
        for signal in [
            "cwv",
            "lcp",
            "inp",
            "js_error",
            "rage_click",
            "landing page",
            "web_vital",
            "device",
            "checkout",
        ] {
            assert!(raised.contains(signal), "{signal}: {raised:?}");
        }
        assert!(!raised.contains("cls"));
        assert!(!raised.contains("dead_click"));
        assert!(
            !raised.contains("mobile"),
            "a split alone is not a mobile problem"
        );
        let chosen: Vec<&str> = playbook()
            .select_for(&d)
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert!(chosen.contains(&"PERF-LCP-TRIAGE"), "{chosen:?}");
        assert!(chosen.contains(&"MEAS-RUM-WEB-VITALS"), "{chosen:?}");
    }
}
