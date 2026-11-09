//! The site's primary conversion goal — inferred by Grow, never asked for.
//!
//! The owner's decision (2026-11-09, investigation §12.1): "Grow needs to make
//! this automated." Without a goal, "why is conversion where it is" cannot be
//! answered at all, and before this there was no goal anywhere — so every
//! recommendation optimised a traffic proxy. A picker the owner had to fill in
//! first would be a blocking step; this infers the goal from the event names
//! the site already sends (and the `permagent.event(...)` calls in its code),
//! stores it, and lets the owner override it without ever being asked.
//!
//! Pure except for [`scan_code_events`], which reads files under the
//! project's root, bounded, and never runs anything.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

/// Where the goal lives: `projects.metadata_json["growth_goal"]`.
pub const METADATA_KEY: &str = "growth_goal";
pub const SOURCE_INFERRED: &str = "inferred";
pub const SOURCE_OWNER: &str = "owner";

pub const CONFIDENCE_HIGH: &str = "high";
pub const CONFIDENCE_MEDIUM: &str = "medium";
pub const CONFIDENCE_LOW: &str = "low";
pub const CONFIDENCE_NONE: &str = "none";

/// Fewest sessions in the window for an inferred goal to be `high`
/// confidence: enough firings that it is evidently wired up, not a test.
/// Heuristic (MEAS-DEFINE-CONVERSION).
pub const GOAL_HIGH_SESSIONS: i64 = 20;
/// Fewest for `medium`. Heuristic (MEAS-DEFINE-CONVERSION).
pub const GOAL_MEDIUM_SESSIONS: i64 = 5;
/// Lowest score an event name needs to be a goal candidate at all: a business
/// object plus a terminal action ("order completed"), or a bare object that
/// names an outcome ("purchase").
pub const GOAL_MIN_SCORE: i32 = 9;
/// How many runner-up candidates are kept beside the goal.
pub const GOAL_ALTERNATIVES: usize = 4;

/// What kind of outcome a goal is. It decides which reference band the
/// conversion rate may be compared with (playbook A.4: "compare a site only
/// with the band whose definition matches its own metric").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalKind {
    Purchase,
    Subscription,
    Signup,
    Lead,
    Booking,
    Newsletter,
    Other,
}

/// A candidate goal event, with what made it one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GoalCandidate {
    pub event: String,
    /// Distinct sessions that fired it in the window.
    pub sessions: i64,
    pub score: i32,
    /// Named in a `permagent.event(...)` / `track(...)` call in the repo.
    #[serde(default)]
    pub in_code: bool,
}

/// The stored goal. Field names are exactly what the metadata bag holds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GrowthGoal {
    /// `None` when nothing plausible exists: the diagnosis then says
    /// conversion cannot be diagnosed yet, rather than inventing one.
    pub event: Option<String>,
    /// [`SOURCE_INFERRED`] | [`SOURCE_OWNER`]. An owner's choice is never
    /// overwritten by a later inference.
    pub source: String,
    /// high | medium | low | none.
    pub confidence: String,
    #[serde(default)]
    pub alternatives: Vec<GoalCandidate>,
    /// When it was inferred — or, for an owner's choice, set.
    pub inferred_at: String,
}

impl GrowthGoal {
    pub fn is_owner(&self) -> bool {
        self.source == SOURCE_OWNER
    }

    /// Read the goal out of a project's metadata bag, if one is stored and
    /// parses.
    pub fn from_metadata(metadata: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(metadata.get(METADATA_KEY)?.clone()).ok()
    }
}

/// An event name's words: lowercased, split on anything not alphanumeric and
/// on camelCase boundaries, with `sign up` / `check out` / `wait list` merged
/// back into the one word people mean.
pub fn tokens(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;
    for ch in name.chars() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        current.push(ch.to_ascii_lowercase());
    }
    if !current.is_empty() {
        words.push(current);
    }
    let mut merged: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let pair = words
            .get(i + 1)
            .map(|next| (words[i].as_str(), next.as_str()));
        let joined = match pair {
            Some(("sign", "up")) => Some("signup"),
            Some(("check", "out")) => Some("checkout"),
            Some(("wait", "list")) => Some("waitlist"),
            _ => None,
        };
        match joined {
            Some(word) => {
                merged.push(word.to_string());
                i += 2;
            }
            None => {
                merged.push(words[i].clone());
                i += 1;
            }
        }
    }
    merged
}

/// Business objects an outcome can be about, by how directly they are the
/// outcome a site exists for. Purchase outranks signup outranks lead: when a
/// site has both, the money is the goal.
const OBJECTS: &[(&str, i32, GoalKind)] = &[
    ("purchase", 10, GoalKind::Purchase),
    ("purchased", 10, GoalKind::Purchase),
    ("order", 9, GoalKind::Purchase),
    ("checkout", 8, GoalKind::Purchase),
    ("payment", 8, GoalKind::Purchase),
    ("transaction", 8, GoalKind::Purchase),
    ("donation", 9, GoalKind::Purchase),
    ("donate", 8, GoalKind::Purchase),
    ("subscription", 9, GoalKind::Subscription),
    ("subscribe", 8, GoalKind::Subscription),
    ("subscribed", 8, GoalKind::Subscription),
    ("upgrade", 8, GoalKind::Subscription),
    ("trial", 7, GoalKind::Signup),
    ("signup", 8, GoalKind::Signup),
    ("register", 7, GoalKind::Signup),
    ("registration", 7, GoalKind::Signup),
    ("registered", 7, GoalKind::Signup),
    ("account", 6, GoalKind::Signup),
    ("lead", 8, GoalKind::Lead),
    ("contact", 6, GoalKind::Lead),
    ("enquiry", 6, GoalKind::Lead),
    ("inquiry", 6, GoalKind::Lead),
    ("quote", 6, GoalKind::Lead),
    ("demo", 6, GoalKind::Lead),
    ("booking", 8, GoalKind::Booking),
    ("reservation", 8, GoalKind::Booking),
    ("appointment", 7, GoalKind::Booking),
    ("newsletter", 6, GoalKind::Newsletter),
    ("waitlist", 6, GoalKind::Newsletter),
];

/// Words that say the outcome HAPPENED.
const TERMINAL: &[&str] = &[
    "completed",
    "complete",
    "succeeded",
    "success",
    "successful",
    "confirmed",
    "confirm",
    "placed",
    "created",
    "submitted",
    "submit",
    "done",
    "finished",
    "paid",
    "purchased",
    "subscribed",
    "registered",
    "received",
    "sent",
    "converted",
];

/// Words that say a step TOWARDS it happened — never a goal by themselves.
const STEP_WORDS: &[&str] = &[
    "started",
    "start",
    "begin",
    "began",
    "view",
    "viewed",
    "views",
    "opened",
    "open",
    "click",
    "clicked",
    "impression",
    "shown",
    "attempt",
    "attempted",
    "initiated",
    "init",
    "step",
    "page",
    "visit",
    "hover",
    "focus",
    "cta",
    "section",
];

/// Words that say it went WRONG — the opposite of a goal.
pub const FAILURE_WORDS: &[&str] = &[
    "fail",
    "failed",
    "failure",
    "error",
    "errored",
    "errors",
    "abandoned",
    "abandon",
    "cancelled",
    "canceled",
    "declined",
    "rejected",
];

/// Machine events the collector or snippet emits on its own. Never a goal,
/// a funnel step or a paired failure. `engagement` and `web_vitals` are what
/// snippet v3 actually sends; the playbook's spellings stay listed.
const MACHINE_EVENTS: &[&str] = &[
    "session_attribution",
    "answer_engine_visit",
    "outbound_click",
    "scroll_depth",
    "page_engagement",
    "engagement",
    "web_vital",
    "web_vitals",
    "js_error",
    "rage_click",
    "dead_click",
    "page_not_found",
];

/// Is this an event the snippet or collector sends on its own?
pub fn is_machine_event(name: &str) -> bool {
    MACHINE_EVENTS.contains(&name)
}

/// How goal-like an event name is, and what kind of outcome it names.
/// `None` when it is not a goal at all.
pub fn goal_score(name: &str) -> Option<(i32, GoalKind)> {
    if MACHINE_EVENTS.contains(&name) {
        return None;
    }
    let words = tokens(name);
    if words.iter().any(|w| FAILURE_WORDS.contains(&w.as_str())) {
        return None;
    }
    if words.iter().any(|w| STEP_WORDS.contains(&w.as_str())) {
        return None;
    }
    let (object, kind) = words
        .iter()
        .filter_map(|w| {
            OBJECTS
                .iter()
                .find(|(o, _, _)| *o == w.as_str())
                .map(|(_, s, k)| (*s, *k))
        })
        .max_by_key(|(s, _)| *s)?;
    let terminal = words.iter().any(|w| TERMINAL.contains(&w.as_str()));
    // A bare object ("purchase", "signup") names the outcome itself; a
    // terminal word makes it explicit. Anything else ("signup_form") is a
    // thing on the way to the outcome, not the outcome.
    let bonus = if terminal {
        5
    } else if words.len() == 1 {
        3
    } else {
        0
    };
    Some((object + bonus, kind))
}

/// The kind of outcome an event names, for an owner-chosen goal that may not
/// score as one.
pub fn kind_of(event: &str) -> GoalKind {
    goal_score(event)
        .map(|(_, kind)| kind)
        .or_else(|| {
            tokens(event).iter().find_map(|w| {
                OBJECTS
                    .iter()
                    .find(|(o, _, _)| *o == w.as_str())
                    .map(|(_, _, k)| *k)
            })
        })
        .unwrap_or(GoalKind::Other)
}

/// Rank every goal-like event this site sends, best first.
///
/// `events` are `(name, distinct sessions in the window)`. An event called in
/// code but never received still qualifies — at zero sessions, so it can only
/// be a low-confidence goal — because "the signup event is in the code but has
/// never fired" is exactly the finding that site needs.
pub fn candidates(events: &[(String, i64)], code_events: &BTreeSet<String>) -> Vec<GoalCandidate> {
    let mut out: Vec<GoalCandidate> = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for (name, sessions) in events {
        if !seen.insert(name.as_str()) {
            continue;
        }
        let Some((score, _)) = goal_score(name) else {
            continue;
        };
        let in_code = code_events.contains(name);
        let score = score + if in_code { 2 } else { 0 };
        if score >= GOAL_MIN_SCORE && *sessions > 0 {
            out.push(GoalCandidate {
                event: name.clone(),
                sessions: *sessions,
                score,
                in_code,
            });
        }
    }
    for name in code_events {
        if seen.contains(name.as_str()) {
            continue;
        }
        if let Some((score, _)) = goal_score(name) {
            if score + 2 >= GOAL_MIN_SCORE {
                out.push(GoalCandidate {
                    event: name.clone(),
                    sessions: 0,
                    score: score + 2,
                    in_code: true,
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(b.sessions.cmp(&a.sessions))
            .then(a.event.cmp(&b.event))
    });
    out
}

/// Infer the goal. Deterministic: the same events and code give the same goal.
pub fn infer(events: &[(String, i64)], code_events: &BTreeSet<String>, now: &str) -> GrowthGoal {
    let ranked = candidates(events, code_events);
    let Some(best) = ranked.first() else {
        return GrowthGoal {
            event: None,
            source: SOURCE_INFERRED.to_string(),
            confidence: CONFIDENCE_NONE.to_string(),
            alternatives: Vec::new(),
            inferred_at: now.to_string(),
        };
    };
    let confidence = if best.sessions >= GOAL_HIGH_SESSIONS && best.score >= 13 {
        CONFIDENCE_HIGH
    } else if best.sessions >= GOAL_MEDIUM_SESSIONS && best.score >= 11 {
        CONFIDENCE_MEDIUM
    } else {
        CONFIDENCE_LOW
    };
    GrowthGoal {
        event: Some(best.event.clone()),
        source: SOURCE_INFERRED.to_string(),
        confidence: confidence.to_string(),
        alternatives: ranked
            .iter()
            .skip(1)
            .take(GOAL_ALTERNATIVES)
            .cloned()
            .collect(),
        inferred_at: now.to_string(),
    }
}

/// Files the code scan reads, by extension: where a site's analytics calls
/// live.
const CODE_EXTENSIONS: &[&str] = &[
    "js", "jsx", "ts", "tsx", "mjs", "cjs", "vue", "svelte", "astro", "html", "php", "rb", "py",
    "erb", "liquid",
];
/// Directories never worth reading, whatever `.gitignore` says.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    "target",
    "vendor",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".git",
    "coverage",
];
/// Bounds on the scan, so a huge repo costs a capped, predictable read.
const MAX_FILES: usize = 3000;
const MAX_FILE_BYTES: u64 = 256 * 1024;

fn event_call_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        // `permagent.event("x")` is the snippet's own API; `track("x")`,
        // `trackEvent("x")` and `capture("x")` are what sites migrating from
        // other tools still call.
        Regex::new(
            r#"(?:permagent\.event|\btrack(?:Event)?|\bcapture)\(\s*['"`]([A-Za-z][A-Za-z0-9_.:-]{1,63})['"`]"#,
        )
        .expect("static regex")
    })
}

/// Event names the project's code sends, read from its source tree.
///
/// Bounded ([`MAX_FILES`], [`MAX_FILE_BYTES`]), respects `.gitignore`, skips
/// build output and dependencies, and only reads — nothing under the root is
/// executed. An unreadable root yields nothing rather than an error: the code
/// is a hint, not a requirement.
pub fn scan_code_events(root: &Path) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    if !root.is_dir() {
        return found;
    }
    let walker = ignore::WalkBuilder::new(root)
        .hidden(true)
        .max_depth(Some(10))
        .filter_entry(|entry| {
            entry
                .file_name()
                .to_str()
                .map(|name| !SKIP_DIRS.contains(&name))
                .unwrap_or(true)
        })
        .build();
    let mut files = 0usize;
    for entry in walker.flatten() {
        if files >= MAX_FILES {
            break;
        }
        let path = entry.path();
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !CODE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        if entry
            .metadata()
            .map(|m| m.len() > MAX_FILE_BYTES)
            .unwrap_or(true)
        {
            continue;
        }
        files += 1;
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for capture in event_call_pattern().captures_iter(&text) {
            if let Some(name) = capture.get(1) {
                found.insert(name.as_str().to_string());
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(rows: &[(&str, i64)]) -> Vec<(String, i64)> {
        rows.iter().map(|(n, s)| (n.to_string(), *s)).collect()
    }

    #[test]
    fn tokens_split_snake_camel_and_merge_compound_words() {
        assert_eq!(tokens("signup_complete"), vec!["signup", "complete"]);
        assert_eq!(tokens("sign_up_completed"), vec!["signup", "completed"]);
        assert_eq!(tokens("checkoutStarted"), vec!["checkout", "started"]);
        assert_eq!(tokens("Order Completed"), vec!["order", "completed"]);
        assert_eq!(tokens("onboarding_step_2"), vec!["onboarding", "step", "2"]);
    }

    #[test]
    fn outcomes_score_and_steps_failures_and_machine_events_do_not() {
        assert!(goal_score("order_completed").is_some());
        assert!(goal_score("purchase").is_some());
        assert!(goal_score("signup_complete").is_some());
        assert!(goal_score("newsletter_subscribed").is_some());
        assert_eq!(goal_score("signup_view"), None, "a step towards it");
        assert_eq!(goal_score("checkout_started"), None);
        assert_eq!(goal_score("event_cta_click"), None);
        assert_eq!(goal_score("receipt_scan_failed"), None);
        assert_eq!(goal_score("payment_failed"), None);
        assert_eq!(goal_score("session_attribution"), None);
        assert_eq!(goal_score("scroll_depth"), None);
        assert_eq!(
            goal_score("list_item_added"),
            None,
            "not a business outcome"
        );
        // Money outranks a signup.
        assert!(
            goal_score("order_completed").unwrap().0 > goal_score("signup_completed").unwrap().0
        );
        assert_eq!(goal_score("order_completed").unwrap().1, GoalKind::Purchase);
        assert_eq!(goal_score("lead_submitted").unwrap().1, GoalKind::Lead);
    }

    /// GetLadle, 2026-11-09: signup steps exist, `signup_complete` ranked 12th
    /// by volume and the old brief never showed it. Volume does not decide the
    /// goal; what the event names does.
    #[test]
    fn infers_the_signup_completion_over_busier_engagement_events() {
        let goal = infer(
            &events(&[
                ("recipe_view", 900),
                ("scroll_depth", 700),
                ("signup_view", 88),
                ("signup_complete", 39),
            ]),
            &BTreeSet::new(),
            "2026-11-09T14:00:00Z",
        );
        assert_eq!(goal.event.as_deref(), Some("signup_complete"));
        assert_eq!(goal.source, SOURCE_INFERRED);
        assert_eq!(goal.confidence, CONFIDENCE_HIGH);
        assert_eq!(goal.inferred_at, "2026-11-09T14:00:00Z");
    }

    #[test]
    fn a_purchase_outranks_a_signup_and_the_runner_up_is_kept() {
        let goal = infer(
            &events(&[("signup_completed", 300), ("order_completed", 12)]),
            &BTreeSet::new(),
            "now",
        );
        assert_eq!(goal.event.as_deref(), Some("order_completed"));
        assert_eq!(goal.confidence, CONFIDENCE_MEDIUM);
        assert_eq!(goal.alternatives.len(), 1);
        assert_eq!(goal.alternatives[0].event, "signup_completed");
    }

    /// Evntally sends 28k CTA impressions and no outcome event at all. The
    /// honest answer is "no goal", which the diagnosis turns into a
    /// measurement finding — never a CTA click promoted to a goal.
    #[test]
    fn no_plausible_goal_is_an_explicit_none() {
        let goal = infer(
            &events(&[
                ("event_cta_impression", 28_074),
                ("event_cta_click", 4_490),
                ("scroll_depth", 20_877),
            ]),
            &BTreeSet::new(),
            "now",
        );
        assert_eq!(goal.event, None);
        assert_eq!(goal.confidence, CONFIDENCE_NONE);
        assert!(goal.alternatives.is_empty());
    }

    /// A goal called in code but never received is still named — at low
    /// confidence — so the diagnosis can say it is not firing.
    #[test]
    fn a_goal_in_code_that_never_fired_is_a_low_confidence_goal() {
        let code: BTreeSet<String> = ["lead_submitted".to_string()].into_iter().collect();
        let goal = infer(&events(&[("cta_clicked", 50)]), &code, "now");
        assert_eq!(goal.event.as_deref(), Some("lead_submitted"));
        assert_eq!(goal.confidence, CONFIDENCE_LOW);
        // And a matching event in code raises an observed one.
        let seen = candidates(&events(&[("lead_submitted", 3)]), &code);
        assert!(seen[0].in_code);
    }

    #[test]
    fn the_stored_shape_round_trips_with_its_exact_field_names() {
        let goal = infer(&events(&[("purchase", 40)]), &BTreeSet::new(), "t");
        let value = serde_json::to_value(&goal).unwrap();
        for field in [
            "event",
            "source",
            "confidence",
            "alternatives",
            "inferred_at",
        ] {
            assert!(value.get(field).is_some(), "{field} missing: {value}");
        }
        let bag = serde_json::json!({ METADATA_KEY: value, "other": 1 });
        assert_eq!(GrowthGoal::from_metadata(&bag), Some(goal));
        assert_eq!(GrowthGoal::from_metadata(&serde_json::json!({})), None);
    }

    #[test]
    fn the_code_scan_reads_event_calls_and_skips_dependencies() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/signup.ts"),
            "window.permagent.event('signup_completed', { plan });\nanalytics.track(\"lead_submitted\")",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/lib")).unwrap();
        std::fs::write(
            dir.path().join("node_modules/lib/index.js"),
            "permagent.event('from_a_dependency')",
        )
        .unwrap();
        std::fs::write(dir.path().join("notes.md"), "permagent.event('in_prose')").unwrap();
        let found = scan_code_events(dir.path());
        assert!(found.contains("signup_completed"), "{found:?}");
        assert!(found.contains("lead_submitted"), "{found:?}");
        assert!(!found.contains("from_a_dependency"), "{found:?}");
        assert!(!found.contains("in_prose"), "{found:?}");
        assert!(scan_code_events(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn kind_of_an_owner_choice_falls_back_to_its_object() {
        assert_eq!(kind_of("order_completed"), GoalKind::Purchase);
        assert_eq!(kind_of("booking_form_view"), GoalKind::Booking);
        assert_eq!(kind_of("list_item_added"), GoalKind::Other);
    }
}
