//! The `escalate` tool: parameter schema, validation, and mapping to a
//! typed [`DecisionDraft`].
//!
//! Persistence is behind the [`DecisionSink`] trait — Part A ships an
//! in-memory implementation; Part B installs a sink backed by Lane L1's
//! decisions table.
//!
//! Security note (S2): every string in the payload is DATA. It is stored
//! verbatim, never rendered as markdown, and never treated as instructions.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// ── Caps (Phase 0 schema) ───────────────────────────────────────────────

/// Lane R26c (A25 Q2): advisory only — no longer enforced as a rejection
/// in [`validate_escalation`]. `specific_ask` is free to run past this and
/// still validate; the derived headline ([`derive_headline`]) is always
/// truncated to [`MAX_HEADLINE_CHARS`] regardless, and the untruncated text
/// survives into `detail`. Kept as a named constant for documentation and
/// because `EscalateParams::kind`'s own doc comment still calls this out as
/// the informal "one-line ask" budget a well-behaved caller should aim for.
pub const MAX_SPECIFIC_ASK_CHARS: usize = 140;
pub const MAX_WHY_BLOCKED_CHARS: usize = 2000;
pub const MAX_EVIDENCE_REFS: usize = 10;
pub const MAX_EVIDENCE_REF_CHARS: usize = 512;
pub const MIN_OPTIONS: usize = 2;
pub const MAX_OPTIONS: usize = 5;
pub const MAX_OPTION_ID_CHARS: usize = 32;
pub const MAX_OPTION_LABEL_CHARS: usize = 80;
pub const MAX_OPTION_CONSEQUENCE_CHARS: usize = 280;

/// Amendment A1: the user-facing headline is a plain-language outcome
/// statement, hard-capped at 80 characters.
pub const MAX_HEADLINE_CHARS: usize = 80;

/// Amendment A2: user-facing fallback when no roster name is known.
///
/// Deliberately does not name the primary agent. This string is rendered into
/// Decision-Inbox headlines the user reads ("… sent an escalation that needs
/// review"), and every user's agent carries their own configured name — the
/// default is not universal. Phrased from the user's side so it reads
/// correctly whatever they called it.
pub const ANONYMOUS_WORKER_DISPLAY: &str = "one of your workers";

// ── Tool parameters (Phase 0 schema, emitted via schemars) ──────────────

/// What is being asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EscalationKind {
    Credential,
    Decision,
    Capability,
    Information,
    Approval,
}

impl EscalationKind {
    /// Wire representation — matches `#[serde(rename_all = "lowercase")]`.
    pub fn as_str(&self) -> &'static str {
        match self {
            EscalationKind::Credential => "credential",
            EscalationKind::Decision => "decision",
            EscalationKind::Capability => "capability",
            EscalationKind::Information => "information",
            EscalationKind::Approval => "approval",
        }
    }
}

/// Resume behavior after the decision is acted on. Phase 1 supports only "auto".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResumeMode {
    Auto,
}

/// One selectable option for a `kind=decision` escalation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EscalationOption {
    /// Stable slug for this option: lowercase letters, digits, hyphens. Max 32 chars.
    pub id: String,
    /// Short human-readable label. Max 80 chars.
    pub label: String,
    /// What happens if this option is chosen. Max 280 chars.
    pub consequence: String,
}

/// Option ids that name a headless-resolvable "keep going" answer: a bounded
/// retry/continue of the SAME work, never a substantive pick between
/// different outcomes. Shared by [`super::sink::SqlDecisionSink`] (to give a
/// `choice` draft carrying one of these an honest, seeded risk_policy class
/// instead of falling through to the unseeded `choice` class) and by
/// `orchestrator::headless_escalate_policy` (to recognize the same option it
/// may auto-answer). Keeping one list in one place is the point: the two
/// call sites drifting apart is exactly the Lane Y13/Y13b/G-M17 bug — the
/// sink minted the row with no risk_policy class, `resolve_action_class`
/// fell through to the unseeded `"choice"` class
/// (`crates/goose/src/decisions.rs`, `resolve_action_class`), which
/// fail-closes to Tier 2, so the policy's `d.tier < 2` guard never passed
/// and every headless escalate parked even when it named a retry option.
pub const RESUMABLE_OPTION_IDS: &[&str] = &["resume", "retry", "continue", "resume-auto"];

/// True if `options` names a headless-resolvable "keep going" answer.
pub fn has_resumable_option(options: &[EscalationOption]) -> bool {
    options
        .iter()
        .any(|o| RESUMABLE_OPTION_IDS.contains(&o.id.as_str()))
}

/// Parameters for the `escalate` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EscalateParams {
    /// What is being asked for: "credential" (the requested action needs
    /// authentication, but a secret or its service/provider and secret-use
    /// contract is missing from the request and available repository facts),
    /// "decision" (a choice between options), "capability" (a new
    /// permission is needed), "information" (an ordinary question must be
    /// answered), or "approval" (sign-off is needed). Do not guess a provider,
    /// environment variable, or authentication method; ask for the missing
    /// contract without requesting a secret value when runtime injection is
    /// appropriate. Code merely mentioning credentials is not itself blocked.
    /// Any other value —
    /// including a missing or unrecognized kind — is coerced to the
    /// closest of these five rather than rejected (e.g.
    /// "question"/"clarification"/"info" -> "information",
    /// "choice"/"option" -> "decision", "blocked"/"missing" ->
    /// "credential", anything else -> "information"); the value you
    /// actually sent is preserved on the recorded decision as
    /// `requested_kind`, so an approximate kind still gets the escalation
    /// recorded rather than thrown away.
    pub kind: EscalationKind,
    /// The one-line "add X so I can proceed" ask. Aim for 80 characters or
    /// fewer — this becomes the plain-language headline the user sees — but
    /// a longer ask is never rejected for that alone: it is word-boundary
    /// truncated into the headline (with an ellipsis) and the full text is
    /// kept alongside it, so getting the length exactly right doesn't
    /// matter. No PR numbers, branch names, file counts, or internal
    /// IDs anywhere in this text — technical identifiers belong in
    /// why_blocked and evidence_refs.
    pub specific_ask: String,
    /// Why work cannot continue without it (technical detail). Max 2000 chars.
    pub why_blocked: String,
    /// Opaque references: session ids, card ids, file paths, URLs. NOT prose.
    /// Max 10 items, each max 512 chars.
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    /// Required iff kind == "decision": 2 to 5 options to choose between.
    #[serde(default)]
    pub options: Option<Vec<EscalationOption>>,
    /// Resume behavior after the decision is acted on. Only "auto" is supported.
    pub resume: ResumeMode,
}

// ── DecisionDraft (typed validation output) ─────────────────────────────

/// Decision kind in Lane L1's decisions-table vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecisionKind {
    /// `escalate.kind = approval`
    ApproveReview,
    /// `escalate.kind = decision` (carries options)
    Choice,
    /// `escalate.kind = credential | information`
    Unblock,
    /// `escalate.kind = capability` — always Tier 2.
    RiskGate,
    /// Payload failed validation — raw payload + error list, always Tier 2.
    Malformed,
}

impl DecisionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            DecisionKind::ApproveReview => "approve_review",
            DecisionKind::Choice => "choice",
            DecisionKind::Unblock => "unblock",
            DecisionKind::RiskGate => "risk_gate",
            DecisionKind::Malformed => "malformed",
        }
    }

    /// Minimum tier for this kind. The final tier is computed by L1 at row
    /// creation; this floor is the part L3 owns: risk gates and malformed
    /// escalations are never below Tier 2 (human eyes required).
    pub fn minimum_tier(&self) -> u8 {
        match self {
            DecisionKind::RiskGate | DecisionKind::Malformed => 2,
            _ => 1,
        }
    }
}

/// Where the escalation came from. Internal IDs stay in evidence fields;
/// only `worker_roster_name` may surface to the user (Amendment A2).
#[derive(Debug, Clone, Default)]
pub struct DraftSource {
    /// Session that issued the tool call (internal ID — evidence only).
    pub session_id: Option<String>,
    /// Worker name from the roster (agent.yaml), if known. User-facing.
    pub worker_roster_name: Option<String>,
}

/// Typed, validated decision draft — the L3 → L1 contract object.
///
/// Amendment A1: `headline` is the plain-language outcome statement
/// (max 80 chars, no technical identifiers); `detail` carries the
/// technical content.
#[derive(Debug, Clone)]
pub struct DecisionDraft {
    pub kind: DecisionKind,
    /// Plain-language outcome statement, max 80 chars (Amendment A1).
    pub headline: String,
    /// Technical detail: why blocked, identifiers, validation errors.
    pub detail: String,
    pub evidence_refs: Vec<String>,
    /// Non-empty only for `DecisionKind::Choice`.
    pub options: Vec<EscalationOption>,
    pub resume: ResumeMode,
    /// Tier floor (final tier computed by L1).
    pub minimum_tier: u8,
    /// Internal source session id (evidence only — never user-facing).
    pub source_session_id: Option<String>,
    /// User-facing attribution: roster name or the anonymous fallback (A2).
    pub requested_by_display: String,
    /// The raw payload, kept verbatim for `Malformed` drafts.
    pub raw_payload: Option<serde_json::Value>,
    /// Validation errors — non-empty iff kind is `Malformed`.
    pub validation_errors: Vec<String>,
    /// Lane R24a: the exact `kind` value the caller sent, when [`resolve_kind`]
    /// had to coerce it to reach [`DecisionDraft::kind`] — `None` means the
    /// caller's `kind` was already one of the five supported values verbatim
    /// (or, for a `Malformed` draft, that `kind` itself was never the
    /// problem). Never dropped: an unrecognized kind is evidence a human
    /// reviewing the decision may want, not noise.
    pub requested_kind: Option<String>,
    /// Lane R26a: the RESOLVED escalate-level kind (post [`resolve_kind`]
    /// coercion) — distinct from [`DecisionDraft::kind`], which is already
    /// mapped into L1's decisions-table vocabulary and collapses `credential`
    /// and `information` into the same `Unblock`/`"unblock"` kind (see
    /// [`map_kind`]). That collapse is exactly why this field exists: once a
    /// draft becomes a persisted decision row, `"unblock"` alone can no
    /// longer tell a missing-credential ask from an implementation-detail
    /// question, and `orchestrator::headless_information_answer_policy`
    /// needs that distinction to auto-answer ONLY the latter. Not stamped
    /// into `detail` here (that would break
    /// `after_turn::mint_rule5_question_escalation_records_the_question_text_and_receipt`'s
    /// verbatim-detail contract) — `decision_inbox::sink::compose_detail`
    /// stamps it into the PERSISTED row's detail instead, downstream of this
    /// field.
    pub escalate_kind: EscalationKind,
}

// ── Validation ──────────────────────────────────────────────────────────

/// Outcome of validating a raw escalate payload.
#[derive(Debug, Clone)]
pub enum EscalationOutcome {
    Valid(Box<EscalateParams>),
    Malformed { errors: Vec<String> },
}

/// Amendment A2 helper: map an optional roster name to the user-facing
/// display string. Never returns an internal worker ID.
pub fn worker_display_name(roster_name: Option<&str>) -> String {
    match roster_name {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => ANONYMOUS_WORKER_DISPLAY.to_string(),
    }
}

/// Check a candidate headline against the Amendment A1 plain-language
/// rules. Returns an empty vec when the text is acceptable.
///
/// Rules (deterministic heuristics, pinned by tests):
/// - non-empty, at most 80 characters
/// - no PR/issue numbers (`#123`, `PR 123`)
/// - no path- or branch-like tokens (anything containing `/` or `\`)
/// - no file counts (`12 files`)
/// - no internal IDs (UUIDs, long hex identifiers)
///
/// This is the validator for a FINAL, already-sized headline (the derived
/// `DecisionDraft::headline`, or a hand-written fallback candidate) — it is
/// never called against a raw `specific_ask`, which may legitimately run
/// longer than [`MAX_HEADLINE_CHARS`] and gets word-boundary truncated into
/// a headline ([`derive_headline`]) rather than rejected. See
/// [`headline_content_violations`] for the content-only subset
/// `validate_escalation` runs against `specific_ask` itself (Lane R26c,
/// A25 Q2).
pub fn headline_violations(text: &str) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec!["headline is empty".to_string()];
    }
    let mut violations = Vec::new();
    if trimmed.chars().count() > MAX_HEADLINE_CHARS {
        violations.push(format!(
            "headline exceeds {} characters",
            MAX_HEADLINE_CHARS
        ));
    }
    violations.extend(headline_content_violations(trimmed));
    violations
}

/// The non-length subset of [`headline_violations`]'s rules: no PR/issue
/// numbers, no path- or branch-like tokens, no file counts, no internal
/// IDs. `trimmed` must already be non-empty and already trimmed (callers
/// wanting the empty-check too should use [`headline_violations`]).
///
/// Lane R26c (A25 Q2, M29 DeepSeek m1 `harness-testfix-inventory-suite-
/// green`): factored out so length can stop being, on its own, a reason to
/// reject `specific_ask` (which may legitimately run up to
/// [`MAX_SPECIFIC_ASK_CHARS`], well past the shorter headline budget it
/// doubles as) while every OTHER Amendment A1 rule — the ones that flag a
/// genuinely malformed ask, not just a long one — still applies in full,
/// checked against the complete text, not whatever survives truncation.
fn headline_content_violations(trimmed: &str) -> Vec<String> {
    let mut violations = Vec::new();
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    for (i, raw_token) in tokens.iter().enumerate() {
        let token = raw_token.trim_matches(|c: char| ",.;:()[]{}'\"!?".contains(c));
        if token.is_empty() {
            continue;
        }
        if token.contains('/') || token.contains('\\') {
            violations.push(format!(
                "headline contains a path, branch name, or URL ('{}')",
                token
            ));
            continue;
        }
        if contains_issue_ref(token) {
            violations.push(format!("headline contains a PR/issue number ('{}')", token));
            continue;
        }
        if looks_like_internal_id(token) {
            violations.push(format!("headline contains an internal ID ('{}')", token));
            continue;
        }
        // "PR 123" / "12 files" patterns need the next token.
        if let Some(next) = tokens.get(i + 1) {
            let next = next.trim_matches(|c: char| ",.;:()[]{}'\"!?".contains(c));
            let token_is_number = !token.is_empty() && token.chars().all(|c| c.is_ascii_digit());
            if token.eq_ignore_ascii_case("pr")
                && !next.is_empty()
                && next.chars().all(|c| c.is_ascii_digit())
            {
                violations.push(format!(
                    "headline contains a PR number ('{} {}')",
                    token, next
                ));
            } else if token_is_number && next.to_ascii_lowercase().starts_with("file") {
                violations.push(format!(
                    "headline contains a file count ('{} {}')",
                    token, next
                ));
            }
        }
    }

    violations
}

/// Derive the plain-language headline from `specific_ask`.
///
/// Lane R26c (harness loop, A25 Q2, M29 DeepSeek m1
/// `harness-testfix-inventory-suite-green`): the coordinator's `escalate`
/// call had a valid `kind` and an otherwise well-formed 87-character
/// `specific_ask` — well within [`MAX_SPECIFIC_ASK_CHARS`] (140) — but
/// `specific_ask` doubled as the headline, which is hard-capped at
/// [`MAX_HEADLINE_CHARS`] (80), so `headline_violations` rejected it and
/// the whole honest escalation landed as `kind: malformed`. Never reject on
/// length: the headline is a DERIVED display value, truncated at the LAST
/// WORD BOUNDARY at or before the character budget (never mid-word,
/// reserving one character for a trailing ellipsis) rather than the raw
/// ask verbatim. Text at or under the budget is returned completely
/// unchanged (no ellipsis appended) — truncation only ever makes the
/// headline shorter, never alters short text. The untruncated
/// `specific_ask` is never lost: `draft_from_payload` appends it to
/// `detail` whenever this function actually shortened it.
pub fn derive_headline(specific_ask: &str) -> String {
    let trimmed = specific_ask.trim();
    if trimmed.chars().count() <= MAX_HEADLINE_CHARS {
        return trimmed.to_string();
    }
    // Reserve one character for the trailing ellipsis.
    let budget = MAX_HEADLINE_CHARS - 1;
    let chars: Vec<char> = trimmed.chars().collect();
    let mut head: String = match chars[..budget].iter().rposition(|c| c.is_whitespace()) {
        Some(i) => chars[..i].iter().collect(),
        // No word boundary anywhere in the budget (one very long "word") —
        // hard-cut at the budget rather than produce an empty headline.
        None => chars[..budget].iter().collect(),
    };
    // Trim trailing punctuation/whitespace left dangling by the cut.
    while matches!(head.chars().last(), Some(c) if c.is_whitespace() || ",.;:!?".contains(c)) {
        head.pop();
    }
    if head.is_empty() {
        head = chars[..budget].iter().collect();
    }
    format!("{head}…")
}

/// `#` immediately followed by a digit anywhere in the token.
fn contains_issue_ref(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes
        .windows(2)
        .any(|w| w[0] == b'#' && w[1].is_ascii_digit())
}

/// UUIDs and hex-ish identifiers (commit SHAs, session ids).
fn looks_like_internal_id(token: &str) -> bool {
    // UUID shape: 8-4-4-4-12 hex groups.
    let parts: Vec<&str> = token.split('-').collect();
    if parts.len() == 5 {
        let lens = [8usize, 4, 4, 4, 12];
        if parts
            .iter()
            .zip(lens.iter())
            .all(|(p, &l)| p.len() == l && p.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return true;
        }
    }
    // Long hex run (>= 12 hex chars) anywhere in the token.
    let mut run = 0usize;
    for c in token.chars() {
        if c.is_ascii_hexdigit() {
            run += 1;
            if run >= 12 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    // Hex-only token of SHA-ish length that contains at least one digit
    // (avoids flagging hex-only English words like "deadbeef"-free prose).
    let len = token.chars().count();
    (7..=40).contains(&len)
        && token.chars().all(|c| c.is_ascii_hexdigit())
        && token.chars().any(|c| c.is_ascii_digit())
}

/// Validate a raw escalate payload. A payload that deserializes as JSON but
/// fails schema or invariant checks is reported as `Malformed` — it is
/// recorded for human review, never dropped.
pub fn validate_escalation(raw: &serde_json::Value) -> EscalationOutcome {
    let params: EscalateParams = match serde_json::from_value(raw.clone()) {
        Ok(p) => p,
        Err(e) => {
            return EscalationOutcome::Malformed {
                errors: vec![format!("payload does not match the escalate schema: {}", e)],
            };
        }
    };

    let mut errors = Vec::new();

    // specific_ask: Amendment A1 CONTENT rules only (Lane R26c, A25 Q2).
    // `specific_ask` doubles as the source the headline is DERIVED from
    // (`derive_headline`, word-boundary truncated to `MAX_HEADLINE_CHARS`
    // in `draft_from_payload`), so length alone — neither the former
    // `MAX_SPECIFIC_ASK_CHARS` cap nor `headline_violations`'s length rule
    // — is a rejection reason here any more; every non-length rule (no
    // PR/issue numbers, no path/branch tokens, no file counts, no internal
    // IDs) still is, checked against the FULL text so identifiers can't
    // hide in the part that would get truncated away.
    let ask_trimmed = params.specific_ask.trim();
    if ask_trimmed.is_empty() {
        errors.push("specific_ask (headline): headline is empty".to_string());
    } else {
        for v in headline_content_violations(ask_trimmed) {
            errors.push(format!("specific_ask (headline): {}", v));
        }
    }

    if params.why_blocked.trim().is_empty() {
        errors.push("why_blocked is empty".to_string());
    }
    if params.why_blocked.chars().count() > MAX_WHY_BLOCKED_CHARS {
        errors.push(format!(
            "why_blocked exceeds {} characters",
            MAX_WHY_BLOCKED_CHARS
        ));
    }

    if params.evidence_refs.len() > MAX_EVIDENCE_REFS {
        errors.push(format!(
            "evidence_refs has more than {} items",
            MAX_EVIDENCE_REFS
        ));
    }
    for (i, r) in params.evidence_refs.iter().enumerate() {
        if r.chars().count() > MAX_EVIDENCE_REF_CHARS {
            errors.push(format!(
                "evidence_refs[{}] exceeds {} characters",
                i, MAX_EVIDENCE_REF_CHARS
            ));
        }
    }

    // options: required iff kind == decision.
    match (&params.kind, &params.options) {
        // Absent options are NOT malformed — see `default_decision_options`.
        // Everything the human needs (the ask, the reasoning, the evidence) is
        // already validated above; only the choice list is missing, and it is
        // reconstructible. Filing this as `malformed` produced a decision card
        // that neither approve nor reject could act on.
        (EscalationKind::Decision, None) => {}
        // An explicitly empty list is the same recoverable case as `null`:
        // it would render a choice card with no buttons.
        (EscalationKind::Decision, Some(opts)) if opts.is_empty() => {}
        (EscalationKind::Decision, Some(opts)) => {
            if opts.len() < MIN_OPTIONS || opts.len() > MAX_OPTIONS {
                errors.push(format!(
                    "options must have between {} and {} entries, got {}",
                    MIN_OPTIONS,
                    MAX_OPTIONS,
                    opts.len()
                ));
            }
            let mut seen_ids = std::collections::HashSet::new();
            for (i, o) in opts.iter().enumerate() {
                if o.id.is_empty()
                    || o.id.chars().count() > MAX_OPTION_ID_CHARS
                    || !o
                        .id
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                {
                    errors.push(format!(
                        "options[{}].id must be 1-{} chars of [a-z0-9-]",
                        i, MAX_OPTION_ID_CHARS
                    ));
                }
                if !seen_ids.insert(o.id.clone()) {
                    errors.push(format!("options[{}].id '{}' is duplicated", i, o.id));
                }
                if o.label.trim().is_empty() || o.label.chars().count() > MAX_OPTION_LABEL_CHARS {
                    errors.push(format!(
                        "options[{}].label must be 1-{} characters",
                        i, MAX_OPTION_LABEL_CHARS
                    ));
                }
                if o.consequence.trim().is_empty()
                    || o.consequence.chars().count() > MAX_OPTION_CONSEQUENCE_CHARS
                {
                    errors.push(format!(
                        "options[{}].consequence must be 1-{} characters",
                        i, MAX_OPTION_CONSEQUENCE_CHARS
                    ));
                }
            }
        }
        (_, Some(opts)) if !opts.is_empty() => {
            errors.push("options are only allowed when kind=decision".to_string());
        }
        _ => {}
    }

    if errors.is_empty() {
        EscalationOutcome::Valid(Box::new(params))
    } else {
        EscalationOutcome::Malformed { errors }
    }
}

/// Map an escalation kind to its decisions-table kind (Phase 0 table).
/// The choice list to use when a `kind=decision` escalation arrives without
/// one.
///
/// Observed 2026-08-11: a worker escalated "Cancel 9 stale goal cards stuck
/// with no progress" with a full `why_blocked` and nine `evidence_refs`, but
/// `options: null`. That single omission routed the whole thing to
/// `DecisionKind::Malformed`, which has no effect arm — so the human approved
/// it eleven times and nothing could ever happen, while the worker retried the
/// identical call until the runaway-loop guard tripped.
///
/// A decision escalation that names its ask is answerable with proceed/decline.
/// Reconstructing that beats discarding a validated ask into a dead card.
pub fn default_decision_options() -> Vec<EscalationOption> {
    vec![
        EscalationOption {
            id: "proceed".to_string(),
            label: "Proceed".to_string(),
            consequence: "Carry out the requested action as described above.".to_string(),
        },
        EscalationOption {
            id: "decline".to_string(),
            label: "Don't proceed".to_string(),
            consequence: "Leave things as they are; the worker stops and reports back.".to_string(),
        },
    ]
}

pub fn map_kind(kind: EscalationKind) -> DecisionKind {
    match kind {
        EscalationKind::Approval => DecisionKind::ApproveReview,
        EscalationKind::Decision => DecisionKind::Choice,
        EscalationKind::Credential | EscalationKind::Information => DecisionKind::Unblock,
        EscalationKind::Capability => DecisionKind::RiskGate,
    }
}

/// Resolve a raw `kind` JSON value to a supported [`EscalationKind`],
/// coercing anything unrecognized instead of failing validation.
///
/// Lane R24a (harness loop, M26 DeepSeek m1
/// `dschat-select-checks-worker-before-dispatch`): a coordinator's
/// `escalate{kind: "malformed"}` used to fail `EscalateParams`'s typed
/// deserialization (not one of the five `EscalationKind` variants), route to
/// `DecisionKind::Malformed`, and then get rejected a SECOND time by L1's
/// `decisions::validate_new_decision` — `"malformed"` is not itself a
/// creatable decisions-table kind (see `sink::SqlDecisionSink::record`'s
/// doc comment on that exact hand-off). The net effect: an honest escalation
/// attempt, thrown away by a schema mismatch — `Rejected decision request
/// (kind 'malformed'): unknown decision kind 'malformed'`, no roadmap, no
/// recorded escalation, `dag_enforcement.escalated` stayed 0. Coercing the
/// kind HERE, before typed deserialization ever runs, means an unrecognized
/// `kind` string always resolves to one of the five real, creatable kinds —
/// it can no longer reach that dead end on the strength of `kind` alone.
///
/// Exact (case-/whitespace-insensitive) matches against the five supported
/// values pass through unchanged. A short list of synonyms maps to the
/// closest supported kind; anything else — including a missing, null, or
/// entirely unrecognized `kind` — falls back to `"information"`, the
/// broadest bucket and the one every other unresolved ask is closest to in
/// spirit.
///
/// Returns the resolved kind, plus `Some(original)` when the caller's value
/// was NOT already one of the five supported kinds verbatim — `None` means
/// nothing was coerced.
pub fn resolve_kind(raw_kind: Option<&serde_json::Value>) -> (EscalationKind, Option<String>) {
    let original_display = raw_kind.and_then(|v| match v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    });
    let normalized = original_display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let kind = match normalized.as_deref() {
        Some("credential") => EscalationKind::Credential,
        Some("decision") => EscalationKind::Decision,
        Some("capability") => EscalationKind::Capability,
        Some("information") => EscalationKind::Information,
        Some("approval") => EscalationKind::Approval,
        // Synonyms mapped to the closest supported kind.
        Some("question") | Some("clarification") | Some("info") => EscalationKind::Information,
        Some("choice") | Some("option") => EscalationKind::Decision,
        Some("blocked") | Some("missing") => EscalationKind::Credential,
        // Anything else, including a missing/empty/null kind.
        _ => EscalationKind::Information,
    };

    let was_verbatim = normalized.as_deref() == Some(kind.as_str());
    let requested_kind = if was_verbatim {
        None
    } else {
        Some(original_display.unwrap_or_else(|| "(missing)".to_string()))
    };
    (kind, requested_kind)
}

/// Validate a raw payload and produce the typed [`DecisionDraft`].
///
/// Malformed payloads produce a `Malformed` draft carrying the raw payload
/// and the error list — recorded for human review, never dropped. `kind` is
/// resolved (and, if necessary, coerced — see [`resolve_kind`]) BEFORE
/// typed deserialization runs, so an unrecognized `kind` string alone never
/// produces a `Malformed` draft; only unusable content (missing question
/// text, invalid options, oversized fields, a headline that leaks
/// identifiers) does.
pub fn draft_from_payload(raw: serde_json::Value, source: &DraftSource) -> DecisionDraft {
    let requested_by_display = worker_display_name(source.worker_roster_name.as_deref());
    let (resolved_kind, requested_kind) = resolve_kind(raw.get("kind"));
    let mut normalized = raw.clone();
    if let Some(obj) = normalized.as_object_mut() {
        obj.insert(
            "kind".to_string(),
            serde_json::Value::String(resolved_kind.as_str().to_string()),
        );
    }
    match validate_escalation(&normalized) {
        EscalationOutcome::Valid(params) => {
            let kind = map_kind(params.kind);
            let ask_trimmed = params.specific_ask.trim();
            // Lane R26c (A25 Q2): the headline is DERIVED (word-boundary
            // truncated to MAX_HEADLINE_CHARS), never `specific_ask`
            // verbatim — a long-but-valid ask must never fail on length
            // alone. When truncation actually shortened it, the full ask
            // survives into `detail` so nothing the caller wrote is lost.
            let headline = derive_headline(ask_trimmed);
            let mut detail = params.why_blocked.trim().to_string();
            if headline != ask_trimmed {
                detail.push_str(&format!("\n\nFull ask: {ask_trimmed}"));
            }
            if let Some(ref rk) = requested_kind {
                detail.push_str(&format!(
                    "\n\nrequested_kind: {rk} (coerced to '{}')",
                    params.kind.as_str()
                ));
            }
            DecisionDraft {
                kind,
                headline,
                detail,
                evidence_refs: params.evidence_refs.clone(),
                options: match kind {
                    // `unwrap_or_default()` would yield an EMPTY choice list —
                    // a decision card with no buttons. Fall back to the
                    // reconstructed proceed/decline pair instead.
                    DecisionKind::Choice => params
                        .options
                        .clone()
                        .filter(|o| !o.is_empty())
                        .unwrap_or_else(default_decision_options),
                    _ => Vec::new(),
                },
                resume: params.resume,
                minimum_tier: kind.minimum_tier(),
                source_session_id: source.session_id.clone(),
                requested_by_display,
                raw_payload: None,
                validation_errors: Vec::new(),
                requested_kind,
                escalate_kind: params.kind,
            }
        }
        EscalationOutcome::Malformed { errors } => {
            let candidate = format!(
                "{} sent an escalation that needs review",
                requested_by_display
            );
            let headline = if headline_violations(&candidate).is_empty() {
                candidate
            } else {
                "An escalation could not be read and needs review".to_string()
            };
            let detail = format!(
                "Escalation payload failed validation:\n- {}",
                errors.join("\n- ")
            );
            DecisionDraft {
                kind: DecisionKind::Malformed,
                headline,
                detail,
                evidence_refs: Vec::new(),
                options: Vec::new(),
                resume: ResumeMode::Auto,
                minimum_tier: DecisionKind::Malformed.minimum_tier(),
                source_session_id: source.session_id.clone(),
                requested_by_display,
                raw_payload: Some(raw),
                validation_errors: errors,
                requested_kind,
                escalate_kind: resolved_kind,
            }
        }
    }
}

/// Tool result text returned to callers outside the headless correction rail.
pub fn tool_result_text(draft: &DecisionDraft, decision_id: &str) -> String {
    match draft.kind {
        DecisionKind::Malformed => format!(
            "Invalid escalation request (audit {}). Validation issues: {}. \
             No actionable decision was filed; correct the fields before retrying.",
            decision_id,
            draft.validation_errors.join("; ")
        ),
        _ => format!(
            "Escalation recorded (decision {}, kind {}): \"{}\". \
             It is now in the decision inbox; work resumes automatically once it is answered.",
            decision_id,
            draft.kind.as_str(),
            draft.headline
        ),
    }
}

// ── Persistence seam ────────────────────────────────────────────────────

/// Result of recording a decision draft.
#[derive(Debug, Clone)]
pub struct RecordedDecision {
    pub decision_id: String,
}

/// Persistence seam for decision drafts. Part A ships
/// [`InMemoryDecisionSink`]; Part B installs a sink that writes to Lane
/// L1's decisions table.
#[async_trait::async_trait]
pub trait DecisionSink: Send + Sync {
    async fn record(&self, draft: DecisionDraft) -> anyhow::Result<RecordedDecision>;
}

/// In-memory sink: used by tests and as the Part A default until the
/// L1-backed sink is installed (Part B).
#[derive(Default)]
pub struct InMemoryDecisionSink {
    counter: AtomicU64,
    drafts: Mutex<Vec<(String, DecisionDraft)>>,
}

impl InMemoryDecisionSink {
    /// Snapshot of everything recorded so far (id, draft).
    pub fn recorded(&self) -> Vec<(String, DecisionDraft)> {
        self.drafts.lock().expect("sink poisoned").clone()
    }
}

#[async_trait::async_trait]
impl DecisionSink for InMemoryDecisionSink {
    async fn record(&self, draft: DecisionDraft) -> anyhow::Result<RecordedDecision> {
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let decision_id = format!("pending-{}", n);
        tracing::info!(
            target: "permagentd::brain",
            decision_id = %decision_id,
            kind = draft.kind.as_str(),
            "Escalation recorded (in-memory sink — persistence wiring lands in Part B)"
        );
        self.drafts
            .lock()
            .expect("sink poisoned")
            .push((decision_id.clone(), draft));
        Ok(RecordedDecision { decision_id })
    }
}

static GLOBAL_SINK: OnceLock<Arc<dyn DecisionSink>> = OnceLock::new();

/// Install the process-wide decision sink (Part B wires the L1-backed
/// implementation here). Returns Err if a sink was already installed.
pub fn install_decision_sink(sink: Arc<dyn DecisionSink>) -> Result<(), Arc<dyn DecisionSink>> {
    GLOBAL_SINK.set(sink)
}

/// The process-wide decision sink, defaulting to an in-memory sink until
/// one is installed.
pub fn global_decision_sink() -> Arc<dyn DecisionSink> {
    GLOBAL_SINK
        .get_or_init(|| Arc::new(InMemoryDecisionSink::default()))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid_approval() -> serde_json::Value {
        json!({
            "kind": "approval",
            "specific_ask": "Approve the login page redesign so it can ship",
            "why_blocked": "Goal reached Review; verifier passed; PR #284 awaits sign-off.",
            "evidence_refs": ["card:1234", "session:abcd"],
            "resume": "auto"
        })
    }

    fn valid_decision() -> serde_json::Value {
        json!({
            "kind": "decision",
            "specific_ask": "Choose where new user data should be stored",
            "why_blocked": "Two viable storage backends; schema work diverges from here.",
            "evidence_refs": [],
            "options": [
                {"id": "sqlite", "label": "Local SQLite", "consequence": "Simple, single-machine only"},
                {"id": "postgres", "label": "Hosted Postgres", "consequence": "Scales, adds ops burden"}
            ],
            "resume": "auto"
        })
    }

    fn source() -> DraftSource {
        DraftSource {
            session_id: Some("sess-123".to_string()),
            worker_roster_name: None,
        }
    }

    // ── kind mapping ──

    #[test]
    fn kind_mapping_matches_phase0_table() {
        let cases = [
            (EscalationKind::Approval, DecisionKind::ApproveReview),
            (EscalationKind::Decision, DecisionKind::Choice),
            (EscalationKind::Credential, DecisionKind::Unblock),
            (EscalationKind::Information, DecisionKind::Unblock),
            (EscalationKind::Capability, DecisionKind::RiskGate),
        ];
        for (input, expected) in cases {
            assert_eq!(map_kind(input), expected, "kind {:?}", input);
        }
    }

    #[test]
    fn has_resumable_option_matches_only_the_named_ids() {
        let opts = |id: &str| {
            vec![EscalationOption {
                id: id.to_string(),
                label: "L".to_string(),
                consequence: "C".to_string(),
            }]
        };
        for id in RESUMABLE_OPTION_IDS {
            assert!(has_resumable_option(&opts(id)), "expected '{id}' to match");
        }
        for id in ["sqlite", "postgres", "resume-manual", "retryable"] {
            assert!(
                !has_resumable_option(&opts(id)),
                "did not expect '{id}' to match"
            );
        }
        assert!(!has_resumable_option(&[]));
    }

    #[test]
    fn capability_and_malformed_are_always_tier_2() {
        assert_eq!(DecisionKind::RiskGate.minimum_tier(), 2);
        assert_eq!(DecisionKind::Malformed.minimum_tier(), 2);
        assert_eq!(DecisionKind::ApproveReview.minimum_tier(), 1);
        assert_eq!(DecisionKind::Choice.minimum_tier(), 1);
        assert_eq!(DecisionKind::Unblock.minimum_tier(), 1);
    }

    // ── valid paths ──

    #[test]
    fn valid_approval_maps_to_approve_review_draft() {
        let draft = draft_from_payload(valid_approval(), &source());
        assert_eq!(draft.kind, DecisionKind::ApproveReview);
        assert_eq!(
            draft.headline,
            "Approve the login page redesign so it can ship"
        );
        assert!(draft.detail.contains("PR #284")); // identifiers belong in detail
        assert_eq!(draft.evidence_refs.len(), 2);
        assert!(draft.options.is_empty());
        assert_eq!(draft.minimum_tier, 1);
        assert!(draft.validation_errors.is_empty());
        assert!(draft.raw_payload.is_none());
        assert_eq!(draft.source_session_id.as_deref(), Some("sess-123"));
    }

    #[test]
    fn valid_decision_keeps_options() {
        let draft = draft_from_payload(valid_decision(), &source());
        assert_eq!(draft.kind, DecisionKind::Choice);
        assert_eq!(draft.options.len(), 2);
        assert_eq!(draft.options[0].id, "sqlite");
        assert!(draft.validation_errors.is_empty());
    }

    #[test]
    fn capability_kind_maps_to_risk_gate_tier_2() {
        let mut payload = valid_approval();
        payload["kind"] = json!("capability");
        payload["specific_ask"] = json!("Allow workers to send outbound email");
        let draft = draft_from_payload(payload, &source());
        assert_eq!(draft.kind, DecisionKind::RiskGate);
        assert_eq!(draft.minimum_tier, 2);
    }

    #[test]
    fn credential_and_information_map_to_unblock() {
        for kind in ["credential", "information"] {
            let mut payload = valid_approval();
            payload["kind"] = json!(kind);
            payload["specific_ask"] = json!("Add the staging database password");
            let draft = draft_from_payload(payload, &source());
            assert_eq!(draft.kind, DecisionKind::Unblock, "kind {}", kind);
        }
    }

    // ── malformed paths ──

    fn assert_malformed(payload: serde_json::Value, expected_fragment: &str) {
        let draft = draft_from_payload(payload.clone(), &source());
        assert_eq!(draft.kind, DecisionKind::Malformed, "payload: {}", payload);
        assert_eq!(draft.minimum_tier, 2);
        assert_eq!(draft.raw_payload, Some(payload));
        assert!(
            draft
                .validation_errors
                .iter()
                .any(|e| e.contains(expected_fragment)),
            "expected error containing '{}', got {:?}",
            expected_fragment,
            draft.validation_errors
        );
        // Malformed drafts must still present a rule-clean headline.
        assert!(headline_violations(&draft.headline).is_empty());
    }

    // ── Lane R24a: unknown/missing kind is coerced, never rejected ──

    /// Repairs the exact M26 defect (harness loop, Lane R24a, DeepSeek m1):
    /// an otherwise-valid escalation with an unsupported `kind` used to be
    /// malformed on that basis alone. It must now be recorded as a real,
    /// answerable decision, with the original value preserved.
    #[test]
    fn unknown_kind_is_coerced_not_malformed() {
        let mut payload = valid_approval();
        payload["kind"] = json!("malformed");
        let draft = draft_from_payload(payload, &source());
        assert_eq!(
            draft.kind,
            DecisionKind::Unblock,
            "an unrecognized kind must coerce to a real, creatable kind (information -> \
             Unblock), never fall through to Malformed: {:?}",
            draft
        );
        assert!(draft.validation_errors.is_empty());
        assert_eq!(draft.requested_kind.as_deref(), Some("malformed"));
    }

    #[test]
    fn kind_synonyms_coerce_to_the_documented_target() {
        let cases = [
            ("question", EscalationKind::Information),
            ("clarification", EscalationKind::Information),
            ("info", EscalationKind::Information),
            ("choice", EscalationKind::Decision),
            ("option", EscalationKind::Decision),
            ("blocked", EscalationKind::Credential),
            ("missing", EscalationKind::Credential),
            // Anything not covered falls back to the broadest bucket.
            ("totally-unrecognized", EscalationKind::Information),
        ];
        for (raw, expected) in cases {
            let (kind, requested) = resolve_kind(Some(&json!(raw)));
            assert_eq!(kind, expected, "kind for '{raw}'");
            assert_eq!(
                requested.as_deref(),
                Some(raw),
                "the original value must be preserved as requested_kind for '{raw}'"
            );
        }
    }

    #[test]
    fn known_kinds_pass_through_unchanged_with_no_requested_kind() {
        for raw in [
            "credential",
            "decision",
            "capability",
            "information",
            "approval",
        ] {
            let (kind, requested) = resolve_kind(Some(&json!(raw)));
            assert_eq!(kind.as_str(), raw);
            assert_eq!(
                requested, None,
                "a verbatim supported kind must not be reported as coerced: {raw}"
            );
        }
    }

    /// Case and surrounding whitespace are cosmetic, not a different kind —
    /// they must resolve to the same kind AND count as "known, not coerced"
    /// (no information was actually lost by normalizing them).
    #[test]
    fn known_kinds_are_case_and_whitespace_insensitive() {
        for (raw, expected) in [
            ("  Approval  ", EscalationKind::Approval),
            ("CAPABILITY", EscalationKind::Capability),
        ] {
            let (kind, requested) = resolve_kind(Some(&json!(raw)));
            assert_eq!(kind, expected, "kind for '{raw}'");
            assert_eq!(
                requested, None,
                "case/whitespace differences alone must not be reported as coerced: '{raw}'"
            );
        }
    }

    #[test]
    fn missing_kind_is_coerced_to_information() {
        let (kind, requested) = resolve_kind(None);
        assert_eq!(kind, EscalationKind::Information);
        assert_eq!(requested.as_deref(), Some("(missing)"));

        let (kind, requested) = resolve_kind(Some(&serde_json::Value::Null));
        assert_eq!(kind, EscalationKind::Information);
        assert_eq!(requested.as_deref(), Some("(missing)"));
    }

    /// The decision detail carries `requested_kind` so a human reviewing the
    /// decision (or reading it back out of the `decisions` table) can see
    /// exactly what the caller asked for, not just what it was coerced to.
    #[test]
    fn coerced_draft_records_requested_kind_in_detail() {
        let mut payload = valid_approval();
        payload["kind"] = json!("malformed");
        let draft = draft_from_payload(payload, &source());
        assert!(
            draft.detail.contains("requested_kind: malformed"),
            "detail must carry the original kind: {}",
            draft.detail
        );
    }

    /// A missing `kind` field is coerced the same way — never `Malformed` on
    /// that basis alone, as long as the rest of the payload is usable.
    #[test]
    fn absent_kind_field_is_coerced_not_malformed() {
        let mut payload = valid_approval();
        payload.as_object_mut().unwrap().remove("kind");
        let draft = draft_from_payload(payload, &source());
        assert_eq!(draft.kind, DecisionKind::Unblock);
        assert_eq!(draft.requested_kind.as_deref(), Some("(missing)"));
    }

    #[test]
    fn non_auto_resume_is_malformed() {
        let mut payload = valid_approval();
        payload["resume"] = json!("manual");
        assert_malformed(payload, "does not match the escalate schema");
    }

    /// Regression (2026-08-11): a decision escalation whose only defect was a
    /// missing `options` list used to become `DecisionKind::Malformed`, which
    /// has no effect arm — the human approved it eleven times and nothing could
    /// happen. A validated ask must stay answerable.
    #[test]
    fn decision_without_options_gets_default_choices_not_malformed() {
        for payload in [
            {
                let mut p = valid_decision();
                p.as_object_mut().unwrap().remove("options");
                p
            },
            {
                // `"options": null` is the exact shape seen in the wild.
                let mut p = valid_decision();
                p.as_object_mut()
                    .unwrap()
                    .insert("options".to_string(), serde_json::Value::Null);
                p
            },
        ] {
            let draft = draft_from_payload(payload, &source());
            assert_eq!(
                draft.kind,
                DecisionKind::Choice,
                "must stay an answerable choice, not Malformed"
            );
            assert!(draft.validation_errors.is_empty());
            let ids: Vec<&str> = draft.options.iter().map(|o| o.id.as_str()).collect();
            assert_eq!(ids, vec!["proceed", "decline"]);
        }
    }

    /// An explicitly empty list is the same dead end as a missing one: a choice
    /// card with no buttons.
    #[test]
    fn decision_with_empty_options_still_gets_default_choices() {
        let mut payload = valid_decision();
        payload
            .as_object_mut()
            .unwrap()
            .insert("options".to_string(), serde_json::json!([]));
        let draft = draft_from_payload(payload, &source());
        assert_eq!(draft.kind, DecisionKind::Choice);
        assert_eq!(draft.options.len(), 2);
    }

    #[test]
    fn options_on_non_decision_kind_are_malformed() {
        let mut payload = valid_approval();
        payload["options"] = valid_decision()["options"].clone();
        assert_malformed(payload, "only allowed when kind=decision");
    }

    #[test]
    fn option_count_out_of_range_is_malformed() {
        let mut payload = valid_decision();
        let one = json!([{"id": "a", "label": "A", "consequence": "c"}]);
        payload["options"] = one;
        assert_malformed(payload, "between 2 and 5");

        let mut payload = valid_decision();
        let opt = json!({"id": "a", "label": "A", "consequence": "c"});
        payload["options"] = json!(vec![opt; 6]);
        let draft = draft_from_payload(payload, &source());
        assert_eq!(draft.kind, DecisionKind::Malformed);
    }

    #[test]
    fn bad_option_id_and_duplicate_ids_are_malformed() {
        let mut payload = valid_decision();
        payload["options"][0]["id"] = json!("Not_A_Slug!");
        assert_malformed(payload, "[a-z0-9-]");

        let mut payload = valid_decision();
        payload["options"][1]["id"] = json!("sqlite");
        assert_malformed(payload, "duplicated");
    }

    #[test]
    fn oversized_fields_are_malformed() {
        // `specific_ask` length is deliberately NOT here any more (Lane
        // R26c, A25 Q2): an over-length ask is truncated into the headline,
        // never rejected — see the "── Lane R26c" test section below.

        let mut payload = valid_approval();
        payload["why_blocked"] = json!("x".repeat(2001));
        assert_malformed(payload, "why_blocked exceeds 2000");

        let mut payload = valid_approval();
        payload["evidence_refs"] = json!(vec!["r"; 11]);
        assert_malformed(payload, "more than 10");

        let mut payload = valid_approval();
        payload["evidence_refs"] = json!([String::from("y").repeat(513)]);
        assert_malformed(payload, "evidence_refs[0] exceeds 512");
    }

    #[test]
    fn empty_why_blocked_is_malformed() {
        let mut payload = valid_approval();
        payload["why_blocked"] = json!("   ");
        assert_malformed(payload, "why_blocked is empty");
    }

    // ── headline rules (Amendment A1) ──

    #[test]
    fn headline_rules_table() {
        let ok: &[&str] = &[
            "Approve the login page redesign so it can ship",
            "Choose where new user data should be stored",
            "Decide whether to keep supporting the old importer",
        ];
        for h in ok {
            assert!(
                headline_violations(h).is_empty(),
                "expected clean: {} → {:?}",
                h,
                headline_violations(h)
            );
        }

        let bad: &[(&str, &str)] = &[
            ("", "empty"),
            (&"x".repeat(81), "exceeds 80"),
            ("Approve PR #284 for the login flow", "PR/issue number"),
            ("Approve PR 284 for the login flow", "PR number"),
            ("Merge inbox/henry-loop into main", "path, branch name"),
            ("Update src\\main.rs error handling", "path, branch name"),
            ("Review changes across 12 files in the parser", "file count"),
            (
                "Approve goal 0aa2b716-9d8f-4a2e-8c1d-1b2c3d4e5f60",
                "internal ID",
            ),
            ("Approve commit 0522cd2ab44f for release", "internal ID"),
        ];
        for (h, expected) in bad {
            let v = headline_violations(h);
            assert!(
                v.iter().any(|e| e.contains(expected)),
                "headline '{}' expected violation containing '{}', got {:?}",
                h,
                expected,
                v
            );
        }
    }

    #[test]
    fn specific_ask_violating_headline_rules_is_malformed() {
        let mut payload = valid_approval();
        payload["specific_ask"] = json!("Approve PR #284 on inbox/henry-loop");
        let draft = draft_from_payload(payload, &source());
        assert_eq!(draft.kind, DecisionKind::Malformed);
        assert!(draft
            .validation_errors
            .iter()
            .any(|e| e.starts_with("specific_ask (headline):")));
    }

    // ── Lane R26c (A25 Q2): a long escalation ask is truncated into the
    // headline, never treated as malformed ──────────────────────────────

    /// Repairs the exact M29 defect: `harness-testfix-inventory-suite-
    /// green`'s coordinator sent a valid `kind` and an 87-character
    /// `specific_ask` (under `MAX_SPECIFIC_ASK_CHARS`=140, but over
    /// `MAX_HEADLINE_CHARS`=80) and got `kind: malformed` back solely
    /// because `specific_ask` doubled as the headline. Must now validate,
    /// truncate at a WORD boundary (never mid-word), and keep the full ask.
    #[test]
    fn specific_ask_over_80_is_truncated_into_headline_not_rejected() {
        let ask = "Approve the login page redesign so it can ship before the production freeze window ends";
        assert_eq!(
            ask.chars().count(),
            87,
            "fixture must be exactly 87 chars for this test to mean what it says"
        );
        let mut payload = valid_approval();
        payload["specific_ask"] = json!(ask);
        let draft = draft_from_payload(payload, &source());

        assert_ne!(
            draft.kind,
            DecisionKind::Malformed,
            "an over-length-but-otherwise-valid ask must never be malformed: {:?}",
            draft.validation_errors
        );
        assert!(draft.validation_errors.is_empty());
        assert!(draft.headline.chars().count() <= MAX_HEADLINE_CHARS);
        assert!(
            draft.headline.ends_with('…'),
            "a truncated headline must say so: {}",
            draft.headline
        );
        assert!(
            headline_violations(&draft.headline).is_empty(),
            "the derived headline must itself be Amendment-A1-clean: {}",
            draft.headline
        );
        // Word-boundary, not mid-word: the headline (minus the ellipsis)
        // must be a clean prefix of the full ask, cut exactly at a space.
        let head = draft.headline.trim_end_matches('…');
        assert!(
            ask.starts_with(head),
            "headline must be a prefix of the full ask: {head:?} vs {ask:?}"
        );
        assert_eq!(
            ask.as_bytes().get(head.len()),
            Some(&b' '),
            "must cut at a word boundary, not mid-word: {head:?}"
        );
        // The full, untruncated ask is never lost.
        assert!(
            draft.detail.contains(ask),
            "the full ask must survive into detail: {}",
            draft.detail
        );
    }

    /// The character right at the budget must NOT trigger truncation or an
    /// ellipsis — only text that actually exceeds the budget does.
    #[test]
    fn specific_ask_at_exactly_80_is_unchanged() {
        let ask =
            "Approve the login page redesign so it can ship before the production freeze ends";
        assert_eq!(ask.chars().count(), 80, "fixture must be exactly 80 chars");
        let mut payload = valid_approval();
        payload["specific_ask"] = json!(ask);
        let draft = draft_from_payload(payload, &source());

        assert_ne!(draft.kind, DecisionKind::Malformed);
        assert_eq!(
            draft.headline, ask,
            "text at exactly the budget must pass through byte-for-byte, no ellipsis"
        );
        assert!(!draft.headline.ends_with('…'));
        assert!(
            !draft.detail.contains("Full ask:"),
            "nothing was truncated, so nothing needs restating in detail"
        );
    }

    /// `derive_headline` unit-level: same two shapes, checked directly
    /// against the function this lane added rather than through the full
    /// `draft_from_payload` pipeline.
    #[test]
    fn derive_headline_truncates_only_when_over_budget() {
        let short = "Approve the login page redesign";
        assert_eq!(derive_headline(short), short);

        let long = "x".repeat(200);
        let derived = derive_headline(&long);
        assert!(derived.chars().count() <= MAX_HEADLINE_CHARS);
        assert!(derived.ends_with('…'));
    }

    /// An empty (or whitespace-only) `specific_ask` is a genuinely unusable
    /// ask — there is no text to derive ANY headline from — so it must
    /// still produce the structured "malformed" error, unaffected by this
    /// lane's length fix.
    #[test]
    fn empty_specific_ask_is_still_malformed() {
        let mut payload = valid_approval();
        payload["specific_ask"] = json!("   ");
        assert_malformed(payload, "headline is empty");
    }

    /// A `specific_ask` well past the old 140-char `MAX_SPECIFIC_ASK_CHARS`
    /// cap is no longer rejected either — only the derived headline is
    /// length-bounded; the ask itself is not.
    #[test]
    fn specific_ask_past_the_old_140_cap_is_not_rejected() {
        let ask = "x".repeat(200);
        let mut payload = valid_approval();
        payload["specific_ask"] = json!(ask);
        let draft = draft_from_payload(payload, &source());
        assert_ne!(draft.kind, DecisionKind::Malformed);
        assert!(draft.validation_errors.is_empty());
        assert!(draft.headline.chars().count() <= MAX_HEADLINE_CHARS);
    }

    // ── Amendment A2: worker display names ──

    #[test]
    fn worker_display_name_falls_back_to_anonymous() {
        assert_eq!(worker_display_name(None), ANONYMOUS_WORKER_DISPLAY);
        assert_eq!(worker_display_name(Some("  ")), ANONYMOUS_WORKER_DISPLAY);
        assert_eq!(worker_display_name(Some("codex")), "codex");
    }

    #[test]
    fn malformed_draft_uses_display_name_not_internal_id() {
        let src = DraftSource {
            session_id: Some("sess-deadbeef-123".to_string()),
            worker_roster_name: None,
        };
        let draft = draft_from_payload(json!({"kind": "vibes"}), &src);
        assert!(draft.headline.contains(ANONYMOUS_WORKER_DISPLAY));
        assert!(!draft.headline.contains("sess-"));
    }

    // ── tool result text ──

    #[test]
    fn tool_result_text_for_valid_and_malformed() {
        let draft = draft_from_payload(valid_approval(), &source());
        let text = tool_result_text(&draft, "d-1");
        assert!(text.contains("decision d-1"));
        assert!(text.contains("approve_review"));
        assert!(text.contains("resumes automatically"));

        let draft = draft_from_payload(json!({"kind": "vibes"}), &source());
        let text = tool_result_text(&draft, "d-2");
        assert!(text.contains("Invalid escalation request"));
        assert!(text.contains("No actionable decision was filed"));
    }

    // ── DecisionSink seam ──

    #[tokio::test]
    async fn in_memory_sink_records_drafts_with_unique_ids() {
        let sink = InMemoryDecisionSink::default();
        let d1 = draft_from_payload(valid_approval(), &source());
        let d2 = draft_from_payload(valid_decision(), &source());
        let r1 = sink.record(d1).await.unwrap();
        let r2 = sink.record(d2).await.unwrap();
        assert_ne!(r1.decision_id, r2.decision_id);
        let recorded = sink.recorded();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].0, r1.decision_id);
        assert_eq!(recorded[1].1.kind, DecisionKind::Choice);
    }
}
