//! Durable identity for growth actions, and their outcomes.
//!
//! The blocker the proposal opens with: both producers recompute their advice on
//! every load, so "an action has no identity, so nothing can be attached to it —
//! not 'I did this', not a baseline, not an outcome." The cache in
//! `projects.metadata_json["growth_actions"]` (growth_actions.rs:44) is
//! rewritten wholesale by `regenerate`'s `store()` call (growth_actions.rs:831),
//! so it can never hold status: one press of "Review again" would erase every
//! pre-registration. These two tables are the identity; the bag stays a render
//! cache for `evidence` and `steps`, which are not worth a column.

use super::metrics::{MetricScope, MetricWindow, TargetDir, TargetMetric};
use super::power::{Confounder, Judgement};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Pool, Sqlite, SqliteConnection};
use std::collections::BTreeSet;

/// Lifecycle. `suggested` on first persist; the rest are user or job driven.
pub const STATUS_SUGGESTED: &str = "suggested";
pub const STATUS_DISMISSED: &str = "dismissed";
pub const STATUS_DONE: &str = "done";
pub const STATUS_VERIFIED: &str = "verified";
pub const STATUS_MEASURING: &str = "measuring";
pub const STATUS_JUDGED: &str = "judged";
/// The user's shelf, not deletion. An archived action leaves the active board,
/// keeps feeding learning (`learnable_outcomes` never filtered on status), and
/// is still measured while it owes a window (`pending_measurement` below) — and
/// it is the ONLY thing that releases an action's text for re-proposal, because
/// [`board`] is both what the generator is shown and what a new suggestion is
/// checked against. That coupling is why archiving is load-bearing rather than
/// cosmetic: without it a project's early advice would block that advice
/// forever.
///
/// No DDL is needed for it: `growth_actions.status` is `TEXT NOT NULL` with no
/// CHECK constraint (spectral_schema.rs), so the allowlist below is the only
/// gate there has ever been.
pub const STATUS_ARCHIVED: &str = "archived";
/// The owner has started this suggestion — sent it to a coding agent, or
/// pressed Start. Copying the prompt does NOT count (owner decision,
/// 2026-11-09): only an explicit act does.
///
/// It exists because before it the server could not tell a card the owner was
/// working on from one they never opened — Copy and Send changed nothing on
/// the row — and a review that replaces untouched advice must never replace
/// work in flight. `started_at` is stamped the first time a row enters this
/// state and is never cleared by a later status move, so a started action
/// stays protected from [`supersede_untouched`] whatever happens to it next.
pub const STATUS_IN_PROGRESS: &str = "in_progress";
/// Replaced by a later review: an untouched suggestion the fresh data no
/// longer had to re-propose. Kept, never deleted — the Grow panel lists it
/// under "Previous reviews" — but off the [`board`], so its text no longer
/// blocks fresh advice on the same problem, and resurrectable by
/// [`upsert_suggested`] when a later review proposes the same thing again.
///
/// Machine-only. The lifecycle route refuses it as a requested status: only a
/// review's [`supersede_untouched`] / [`swap_in_review`] writes it, and only
/// under the guard that keeps it off anything started, measured or refused.
pub const STATUS_SUPERSEDED: &str = "superseded";

pub const STATUSES: &[&str] = &[
    STATUS_SUGGESTED,
    STATUS_IN_PROGRESS,
    STATUS_DISMISSED,
    STATUS_DONE,
    STATUS_VERIFIED,
    STATUS_MEASURING,
    STATUS_JUDGED,
    STATUS_ARCHIVED,
    STATUS_SUPERSEDED,
];

/// Who dismissed an action. The two mean opposite things to the generator:
/// the owner's "no" is advice it must not offer again, while the Steward's
/// "already in the repo" is work that SHIPPED. Before this column both read
/// as "dismissed — already in the repo or refused", so the model could not
/// tell refused advice from finished work.
pub const DISMISSED_BY_USER: &str = "user";
pub const DISMISSED_ALREADY_PRESENT: &str = "already_present";

/// Outcomes of a `growth_reviews` row. Only `ok` superseded anything: a review
/// that failed, found too little data, or produced nothing usable leaves the
/// board exactly as it was.
pub const REVIEW_RUNNING: &str = "running";
pub const REVIEW_OK: &str = "ok";
pub const REVIEW_EMPTY: &str = "empty";
pub const REVIEW_FAILED: &str = "failed";
pub const REVIEW_NOT_READY: &str = "not_ready";
/// Ended before the analyst could run because even its worst case would have
/// crossed the review's spending cap. Replaces nothing, like every other
/// outcome but `ok`.
pub const REVIEW_CAP: &str = "cap";

/// How a change was confirmed to have landed. Shown on the card, because
/// "verified from a commit" and "you told me so" are different claims.
pub const VERIFIED_BY_GIT: &str = "git";
pub const VERIFIED_BY_CONTENT: &str = "content";
pub const VERIFIED_BY_EVENT: &str = "event";
pub const VERIFIED_BY_SELF: &str = "self";

#[derive(Debug, Clone, Default, FromRow, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GrowthActionRow {
    pub id: String,
    pub project_id: String,
    pub fingerprint: String,
    pub title: String,
    pub recommendation: String,
    pub category: Option<String>,
    pub artifact_kind: Option<String>,
    pub artifact: Option<String>,
    pub target_metric: Option<String>,
    pub target_dir: Option<String>,
    pub baseline_json: Option<String>,
    pub status: String,
    pub verified_by: Option<String>,
    pub verified_at: Option<String>,
    /// The full sha of the commit that earned a `git` verification, when one
    /// did. `None` for every other strategy and for every row verified before
    /// the column existed — a completed action with no commit is honest, an
    /// invented one is not.
    pub verified_commit: Option<String>,
    /// The passing check's own sentence, verbatim. Stored rather than
    /// re-derived because re-running the check later searches
    /// `--since=created_at` and can legitimately name a different, later
    /// commit than the one that actually earned the verification.
    pub verified_detail: Option<String>,
    pub created_at: String,
    // The review lifecycle columns. Declared AFTER `created_at` on purpose:
    // `FromRow` reads in field order, and `verified_commit` must stay the first
    // column a pre-v42 table is found missing (see the schema test below).
    /// The `growth_reviews` row that minted (or last re-proposed) this action.
    /// `None` for every action written before reviews were recorded.
    pub review_id: Option<String>,
    /// When the owner first started it. Never cleared by a later status move —
    /// it is what keeps a started action out of [`supersede_untouched`].
    pub started_at: Option<String>,
    pub superseded_at: Option<String>,
    /// The review that replaced it.
    pub superseded_by: Option<String>,
    /// [`DISMISSED_BY_USER`] | [`DISMISSED_ALREADY_PRESENT`]; `None` on a row
    /// that is not dismissed, and on one dismissed before the column existed.
    pub dismissed_reason: Option<String>,
    // Phase 3: the recommendation schema (investigation §7.4), on the row so
    // it survives the 100-entry prose cache and can later be calibrated. All
    // nullable: every row minted before phase 3 has none of them. `score` is
    // a column too (REAL, for ordering and calibration) but is not read into
    // this struct, which stays `Eq`; it is inside `impact_json`.
    /// traffic | conversion | retention | measurement.
    pub bucket: Option<String>,
    /// S | M | L.
    pub effort: Option<String>,
    pub impact_json: Option<String>,
    /// high | medium | low, derived server-side.
    pub confidence: Option<String>,
    pub playbook_refs_json: Option<String>,
    pub measurement_plan_json: Option<String>,
    pub instrumentation_json: Option<String>,
    pub evidence_json: Option<String>,
    pub council_json: Option<String>,
    /// Set on the one batched "quick wins" card: its items.
    pub quick_wins_json: Option<String>,
    // Phase 4: self-measuring actions. Appended for the same field-order
    // reason as the review columns above; all nullable.
    /// The pages (and device) the change reaches, as `metrics::MetricScope`
    /// JSON. NULL is site-wide. Read by the scoped confounding check.
    pub target_scope: Option<String>,
    /// What was frozen when the owner started the action (Send or Start):
    /// the baseline, the guardrails, the events the plan needs. JSON
    /// (`sweep::TrackingRecord`). Never cleared by a reopen: the moment the
    /// owner committed to the change does not move.
    pub tracking_json: Option<String>,
    /// The predicted lift against the measured outcome, once judged. JSON
    /// (`calibration::ActionCalibration`).
    pub calibration_json: Option<String>,
}

/// What the generator supplies. Everything else on the row is lifecycle state
/// the generator has no business setting.
#[derive(Debug, Clone)]
pub struct ActionSeed {
    pub title: String,
    pub recommendation: String,
    pub category: Option<String>,
    pub artifact_kind: Option<String>,
    pub artifact: Option<String>,
    /// What the agent expects this action to move, and which way — its
    /// PREDICTION, recorded when the action is suggested.
    ///
    /// This used to be absent, so the only place a target could be set was the
    /// verify form, which asked the USER "what should move, and which way?".
    /// That inverted the loop. The agent is the one recommending the strategy,
    /// so the agent is the one making a claim about what it will do; a user
    /// filling that in is answering a question they came here to be advised on,
    /// and there is no prediction left to grade the agent against.
    ///
    /// Pre-registration is preserved and still enforced — the target must exist
    /// before any measurement is taken (`growth_actions.rs` refuses a verify
    /// without one) so a metric cannot be chosen once the result is visible.
    /// The change is only WHO writes it, and when: the agent, at suggestion
    /// time, before anything has happened at all.
    ///
    /// `None` stays legal. Actions suggested before this field existed have no
    /// prediction, and an agent that genuinely cannot predict an effect should
    /// say so rather than invent one — both fall back to asking the user.
    pub target_metric: Option<String>,
    pub target_dir: Option<String>,
    /// Phase 3's structured recommendation, when the action came from one.
    pub detail: Option<ActionDetail>,
}

/// The structured half of a phase-3 recommendation, as stored. Built by
/// `growth::recommendation::Recommendation::detail`; JSON columns hold the
/// camelCase serde shapes defined there.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionDetail {
    pub bucket: Option<String>,
    pub effort: Option<String>,
    pub impact_json: Option<String>,
    pub confidence: Option<String>,
    pub score: Option<f64>,
    pub playbook_refs_json: Option<String>,
    pub measurement_plan_json: Option<String>,
    pub instrumentation_json: Option<String>,
    pub evidence_json: Option<String>,
    pub council_json: Option<String>,
    pub quick_wins_json: Option<String>,
    /// The plan's scope as `metrics::MetricScope` JSON (phase 4).
    pub target_scope: Option<String>,
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeRow {
    pub action_id: String,
    pub window_days: i64,
    pub before_json: String,
    pub after_json: String,
    pub delta_pct: Option<f64>,
    pub verdict: String,
    pub rationale: String,
    pub confounders: Option<String>,
    pub judged_at: String,
    /// The interval, the guardrails and the primary verdict before any
    /// guardrail override, JSON (`OutcomeDetail`). NULL on every row judged
    /// before phase 4.
    pub detail_json: Option<String>,
}

/// What a verdict carries beyond its sentence (phase 4).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeDetail {
    /// The relative change ± the band normal variation explains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_pct: Option<[f64; 2]>,
    /// What the primary metric alone said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guardrails: Vec<super::power::GuardrailResult>,
    /// The scope the window was read over, as a label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// Collapse the incidental differences between two renderings of the same
/// advice: surrounding space, capitalisation, and the run-length of internal
/// whitespace.
///
/// This is what makes the fingerprint survive regeneration. The model rewords
/// whitespace and casing freely between calls, and `parse_actions` then truncates
/// at 120/600 chars (growth_actions.rs:408), so hashing the raw strings would
/// mint a new row — and orphan yesterday's outcomes — every time the panel is
/// refreshed. That duplicate-card failure is precisely what
/// `UNIQUE(project_id, fingerprint)` exists to prevent.
fn normalize(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// `sha256(project_id ␟ title ␟ recommendation)`, hex.
///
/// The unit separator (U+001F) is a real separator rather than a cosmetic one:
/// joining with a character that can occur in the text would let
/// `("ab", "c")` and `("a", "bc")` collide.
pub fn fingerprint(project_id: &str, title: &str, recommendation: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(project_id.as_bytes());
    hasher.update([0x1f]);
    hasher.update(normalize(title).as_bytes());
    hasher.update([0x1f]);
    hasher.update(normalize(recommendation).as_bytes());
    hex::encode(hasher.finalize())
}

/// The content words of an action, for the near-duplicate check below.
///
/// Lowercased, split on anything that is not an ASCII alphanumeric (so
/// `/blog/canadian-grocery-stores` contributes `blog`, `canadian`, `grocery`
/// and `stores` rather than one unmatchable token), with tokens under three
/// characters and a short grammatical stopword list removed. The stopwords are
/// function words only — nothing domain-specific — because dropping a domain
/// word would be dropping the thing that distinguishes two actions.
fn content_tokens(title: &str, recommendation: &str) -> BTreeSet<String> {
    const STOPWORDS: &[&str] = &[
        "the", "and", "for", "with", "your", "its", "this", "that", "are", "from",
    ];
    let mut out = BTreeSet::new();
    for word in format!("{title} {recommendation}").split(|c: char| !c.is_ascii_alphanumeric()) {
        let word = word.to_ascii_lowercase();
        if word.len() < 3 || STOPWORDS.contains(&word.as_str()) {
            continue;
        }
        out.insert(word);
    }
    out
}

/// How much of two token sets is the same, symmetrically: the Dice
/// coefficient, `2|a∩b| / (|a|+|b|)`. `0.0` when either side is empty.
///
/// The design called for `|a∩b| / min(|a|,|b|)` — the overlap coefficient — on
/// the reasoning that a long recommendation restated tersely is still a
/// restatement. It cannot be used: with `min` in the denominator, a SHORT new
/// action scores against a long board row on shared vocabulary alone. The
/// design's own counter-example proves it — "Add an FAQ section to the pricing
/// page" / "Add FAQPage schema to the grocery post" shares six tokens with the
/// grocery-post row out of its own nine, which is 0.67 and would have been
/// dropped as a restatement of advice it has nothing to do with. Scoring both
/// sizes puts that pair at 0.55 and the genuine reword at 0.69, which is a gap
/// a threshold can sit in.
fn overlap(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count() as f64;
    2.0 * shared / (a.len() + b.len()) as f64
}

/// How much of two actions' full text must match before one is a restatement of
/// the other.
///
/// Calibrated against real rows, not invented ones. The closest thing to a
/// false positive anywhere in the corpus below is "Add an FAQ section to the
/// pricing page" / "Add FAQPage schema to the grocery post" scored against the
/// grocery-post row, at 0.545. The genuine reword scores 0.692. This sits in
/// that gap, nearer the negative, because a false positive here withholds
/// advice silently and a false negative only lets a duplicate through to a
/// guard the user can see.
pub const RESTATEMENT_OVERLAP: f64 = 0.6;

/// How much of two actions' TITLES must match, when the recommendation was
/// rewritten at length but the headline was not.
///
/// This was 0.8, which caught nothing real. Scored against the seven rows the
/// 2026-08-19 incident actually left in the database, the reworded funnel pair
/// — "Instrument missing conversion funnel events to understand why 95%
/// bounce…" and "…to diagnose the 99% bounce…", the same advice twice — scores
/// 0.449 on full text and 0.600 on titles. Both were under the old floors, so
/// the guard was a no-op on the only duplication it was ever built for.
///
/// 0.55 is where the real corpus separates: every genuine restatement in it
/// scores 0.600 on titles, and the highest-scoring non-restatement is 0.444
/// ("Expand the coupon-codes post" vs "Expand the Canadian grocery stores
/// post"). The next-highest pair of unrelated live rows is 0.261. Moving this
/// floor without re-running it against those rows is how the guard goes quiet
/// again.
pub const RESTATEMENT_TITLE_OVERLAP: f64 = 0.55;

/// The board row this new suggestion merely restates, if any.
///
/// The exact-text [`fingerprint`] above only survives whitespace and casing. On
/// 2026-08-19 the generator produced three actions for one project that were
/// genuine rewords of three it had produced on 2026-08-14 — different wording,
/// different fingerprints, the same advice — so every one of them minted a new
/// row and pushed the in-flight originals down the panel. Nothing in the
/// pipeline noticed, because nothing in the pipeline had ever been shown the
/// open board.
///
/// Token overlap is the mechanism because it is deterministic, needs no
/// provider, runs offline in a unit test, and can be reasoned about from the
/// code. The two floors (four content tokens combined, three in a title) stop a
/// two-word action tripping on a single shared word, where any ratio is
/// meaningless.
///
/// What this catches, measured against those three real pairs and NOT against
/// invented ones: the funnel pair, which is a reword close enough to score
/// 0.600 on titles. What it does not catch: "Rewrite the homepage to drive
/// search and direct traffic into event discovery" against "Rewrite the
/// homepage (/) to reduce 13-pageview entry bounce and funnel users to category
/// or search" — the same advice in almost disjoint words, scoring 0.173 on full
/// text and 0.261 on titles. Nothing lexical can reach that without also
/// dropping the coupon-codes negative at 0.444, so this function is deliberately
/// NOT the mechanism for semantic rewords. The board in the generation prompt
/// is: the model is now shown every open action and told not to restate one.
/// This is the deterministic backstop under it, and calling it the fix would be
/// claiming a guarantee it cannot give.
///
/// A false positive here silently withholds advice, so the caller counts the
/// drops and names both titles in the log rather than dropping them quietly.
pub fn restates<'a>(
    title: &str,
    recommendation: &str,
    board: &'a [GrowthActionRow],
) -> Option<&'a GrowthActionRow> {
    let new_all = content_tokens(title, recommendation);
    let new_title = content_tokens(title, "");
    board.iter().find(|row| {
        let row_all = content_tokens(&row.title, &row.recommendation);
        let row_title = content_tokens(&row.title, "");
        let combined = new_all.len().min(row_all.len()) >= 4
            && overlap(&new_all, &row_all) >= RESTATEMENT_OVERLAP;
        let headline = new_title.len().min(row_title.len()) >= 3
            && overlap(&new_title, &row_title) >= RESTATEMENT_TITLE_OVERLAP;
        combined || headline
    })
}

/// Persist a generated action, or refresh the text of one already there.
///
/// The `WHERE status = 'suggested'` guard on the update is load-bearing: once a
/// user has marked an action done and pre-registered a metric against its text,
/// regeneration must not rewrite the claim the baseline refers to. Without it,
/// "Review again" would silently re-word the hypothesis after the experiment
/// started.
///
/// An archived row that was never measured is the one other case the update may
/// touch, and it is the case that makes the archive mean what this module says
/// it means. `UNIQUE(project_id, fingerprint)` means re-proposed text can never
/// become a second row, so with `suggested` as the only updatable status the
/// insert was absorbed, the update was refused, and `get_by_fingerprint`
/// handed back the still-archived row: the caller recorded a success, the card
/// never reached the panel, and no counter or log mentioned it. Archiving
/// claimed to release the text for re-proposal and instead swallowed it.
///
/// `verified_at IS NULL` is the limit on the resurrection. An archived action
/// that was measured owns outcome rows and a frozen baseline pivot; flipping it
/// back to `suggested` would put a completed experiment back on the board with
/// its verdict still attached. Those stay archived, and [`get_by_fingerprint`]
/// returning an archived row is the caller's signal to say so out loud.
///
/// A SUPERSEDED row is resurrected the same way, and for the same reason: a
/// review released its text by replacing it, so when fresh data proposes the
/// same thing again it must come back — with a fresh `created_at` and the new
/// review's id, because the evidence behind it is new — instead of colliding
/// with `UNIQUE(project_id, fingerprint)` and silently vanishing.
pub async fn upsert_suggested(
    pool: &Pool<Sqlite>,
    project_id: &str,
    seed: &ActionSeed,
) -> anyhow::Result<GrowthActionRow> {
    let now = chrono::Utc::now().to_rfc3339();
    let fp = {
        let mut conn = pool.acquire().await?;
        upsert_in(&mut conn, project_id, seed, None, &now).await?
    };

    let action = get_by_fingerprint(pool, project_id, &fp)
        .await?
        .ok_or_else(|| anyhow::anyhow!("growth action vanished immediately after upsert"))?;
    feed_suggested(pool, project_id, &action).await;
    Ok(action)
}

/// The brain-feed note for a live suggestion, keyed so a later supersede note
/// for the same action REPLACES it rather than sitting beside it.
async fn feed_suggested(pool: &Pool<Sqlite>, project_id: &str, action: &GrowthActionRow) {
    crate::brain_feed::feed_for_project(
        pool,
        crate::brain_feed::FeedSource::Growth,
        crate::brain_feed::feed_key("growth_action", &action.id, "suggested"),
        project_id,
        format!(
            "Growth action suggested: '{}' — {}",
            action.title, action.recommendation
        ),
    )
    .await;
}

/// The single write behind [`upsert_suggested`] and [`swap_in_review`], on a
/// connection the caller owns so a review can run it inside the same
/// transaction as its supersede. Returns the fingerprint it wrote under.
async fn upsert_in(
    conn: &mut SqliteConnection,
    project_id: &str,
    seed: &ActionSeed,
    review_id: Option<&str>,
    now: &str,
) -> anyhow::Result<String> {
    let fp = fingerprint(project_id, &seed.title, &seed.recommendation);
    // uuid v7 is time-ordered, so `ORDER BY id` doubles as creation order
    // (same reason projects.rs:138 uses it).
    let id = uuid::Uuid::now_v7().to_string();

    let detail = seed.detail.clone().unwrap_or_default();
    // With no detail (a pre-phase-3 caller) every detail column is bound NULL
    // and `coalesce` keeps whatever the row already holds.
    sqlx::query(
        "INSERT INTO growth_actions
            (id, project_id, fingerprint, title, recommendation, category,
             artifact_kind, artifact, target_metric, target_dir, status, created_at,
             review_id, bucket, effort, impact_json, confidence, score,
             playbook_refs_json, measurement_plan_json, instrumentation_json,
             evidence_json, council_json, quick_wins_json, target_scope)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'suggested', ?11, ?12,
                 ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)
         ON CONFLICT(project_id, fingerprint) DO UPDATE SET
            title          = excluded.title,
            recommendation = excluded.recommendation,
            category       = excluded.category,
            artifact_kind  = excluded.artifact_kind,
            artifact       = excluded.artifact,
            -- Re-suggesting refreshes the prediction, but only while the action
            -- is still `suggested`: the WHERE below already blocks any update
            -- once it is verified, so a target can never be rewritten after
            -- measurement has begun. `coalesce` keeps an existing prediction
            -- when a later suggestion omits one, rather than silently clearing
            -- the pre-registered target and reopening the verify form.
            target_metric  = coalesce(excluded.target_metric, growth_actions.target_metric),
            target_dir     = coalesce(excluded.target_dir, growth_actions.target_dir),
            -- Re-proposing a never-measured archived action, or a superseded
            -- one, puts it back on the board: archiving promised that, and a
            -- review replacing untouched advice released the text the same
            -- way. created_at moves with it because it is the window the
            -- verify strategies look for work in -- commits since the action
            -- was issued -- and leaving the original date would credit the new
            -- suggestion with old commits. Lifecycle stamps from the previous
            -- life go too: it is a fresh suggestion now.
            status         = CASE WHEN growth_actions.status IN ('archived', 'superseded')
                                  THEN 'suggested' ELSE growth_actions.status END,
            created_at     = CASE WHEN growth_actions.status IN ('archived', 'superseded')
                                  THEN excluded.created_at ELSE growth_actions.created_at END,
            started_at     = CASE WHEN growth_actions.status IN ('archived', 'superseded')
                                  THEN NULL ELSE growth_actions.started_at END,
            dismissed_reason = CASE WHEN growth_actions.status IN ('archived', 'superseded')
                                  THEN NULL ELSE growth_actions.dismissed_reason END,
            superseded_at  = NULL,
            superseded_by  = NULL,
            -- The review that proposed it this time. A plain (non-review)
            -- upsert passes NULL and keeps whatever review minted it.
            review_id      = coalesce(excluded.review_id, growth_actions.review_id),
            -- A re-proposal carries the fresh analysis: its evidence, score,
            -- plan and the Council's verdict are this review's, not the last.
            bucket                = coalesce(excluded.bucket, growth_actions.bucket),
            effort                = coalesce(excluded.effort, growth_actions.effort),
            impact_json           = coalesce(excluded.impact_json, growth_actions.impact_json),
            confidence            = coalesce(excluded.confidence, growth_actions.confidence),
            score                 = coalesce(excluded.score, growth_actions.score),
            playbook_refs_json    = coalesce(excluded.playbook_refs_json, growth_actions.playbook_refs_json),
            measurement_plan_json = coalesce(excluded.measurement_plan_json, growth_actions.measurement_plan_json),
            instrumentation_json  = coalesce(excluded.instrumentation_json, growth_actions.instrumentation_json),
            evidence_json         = coalesce(excluded.evidence_json, growth_actions.evidence_json),
            council_json          = coalesce(excluded.council_json, growth_actions.council_json),
            quick_wins_json       = coalesce(excluded.quick_wins_json, growth_actions.quick_wins_json),
            target_scope          = coalesce(excluded.target_scope, growth_actions.target_scope)
         WHERE growth_actions.status = 'suggested'
            OR (growth_actions.status IN ('archived', 'superseded')
                AND growth_actions.verified_at IS NULL)",
    )
    .bind(&id)
    .bind(project_id)
    .bind(&fp)
    .bind(&seed.title)
    .bind(&seed.recommendation)
    .bind(seed.category.as_deref())
    .bind(seed.artifact_kind.as_deref())
    .bind(seed.artifact.as_deref())
    .bind(seed.target_metric.as_deref())
    .bind(seed.target_dir.as_deref())
    .bind(now)
    .bind(review_id)
    .bind(detail.bucket.as_deref())
    .bind(detail.effort.as_deref())
    .bind(detail.impact_json.as_deref())
    .bind(detail.confidence.as_deref())
    .bind(detail.score)
    .bind(detail.playbook_refs_json.as_deref())
    .bind(detail.measurement_plan_json.as_deref())
    .bind(detail.instrumentation_json.as_deref())
    .bind(detail.evidence_json.as_deref())
    .bind(detail.council_json.as_deref())
    .bind(detail.quick_wins_json.as_deref())
    .bind(detail.target_scope.as_deref())
    .execute(&mut *conn)
    .await?;
    Ok(fp)
}

/// The guard on what a review may replace, in one place: a plain
/// `suggested` row nobody started, verified, froze a baseline for or judged,
/// created before the review began.
///
/// Every condition is a reason the owner or the outcome loop has a stake in
/// the row: `started_at` is the owner acting on it, `verified_at` and
/// `baseline_json` are a frozen pivot, an outcome row is a verdict. The status
/// check alone already excludes in-progress, done, verified, measuring,
/// judged, archived and dismissed work; the rest is belt and braces for a row
/// that was moved BACK to `suggested` (a reopen, a manual status flip) after
/// something happened to it.
///
/// `julianday` rather than a string comparison because `created_at` has been
/// written both as `…Z` and as `…+00:00` over this table's life; an
/// unparseable value compares as NULL and is therefore never superseded.
const UNTOUCHED: &str = "status = 'suggested'
       AND started_at IS NULL
       AND verified_at IS NULL
       AND baseline_json IS NULL
       AND NOT EXISTS (SELECT 1 FROM growth_action_outcomes o
                        WHERE o.action_id = growth_actions.id)
       AND julianday(created_at) < julianday(?2)";

/// The suggestions a review starting at `before` would replace — the same
/// predicate [`supersede_untouched`] writes under, read without writing.
///
/// A review uses it to keep these rows out of the "do NOT restate" board it
/// shows the model and checks restatements against: they are about to be
/// replaced, and treating them as live work is exactly how stale advice
/// blocked fresh advice on the same problem. The panel uses it to say how
/// many suggestions a Review will replace before the owner presses it.
pub async fn untouched(
    pool: &Pool<Sqlite>,
    project_id: &str,
    before: &str,
) -> anyhow::Result<Vec<GrowthActionRow>> {
    Ok(
        sqlx::query_as::<_, GrowthActionRow>(sqlx::AssertSqlSafe(format!(
            // `UNTOUCHED` is a fixed literal in this file; ids and dates are bound.
            "SELECT * FROM growth_actions WHERE project_id = ?1 AND {UNTOUCHED} ORDER BY id DESC"
        )))
        .bind(project_id)
        .bind(before)
        .fetch_all(pool)
        .await?,
    )
}

async fn supersede_in(
    conn: &mut SqliteConnection,
    project_id: &str,
    review_id: &str,
    before: &str,
    now: &str,
) -> anyhow::Result<Vec<GrowthActionRow>> {
    Ok(
        sqlx::query_as::<_, GrowthActionRow>(sqlx::AssertSqlSafe(format!(
            // `UNTOUCHED` is a fixed literal in this file; ids and dates are bound.
            "UPDATE growth_actions
            SET status = 'superseded', superseded_at = ?3, superseded_by = ?4
          WHERE project_id = ?1 AND {UNTOUCHED}
          RETURNING *"
        )))
        .bind(project_id)
        .bind(before)
        .bind(now)
        .bind(review_id)
        .fetch_all(&mut *conn)
        .await?,
    )
}

/// Move every untouched suggestion on this project to `superseded`, stamped
/// with the review that replaced it. Returns the rows it moved.
///
/// Nothing is deleted: a superseded row keeps its text, its category and its
/// prediction, and the panel lists it under "Previous reviews". What changes is
/// that it leaves [`board`], so it stops blocking fresh advice, and that its
/// text is released for re-proposal by [`upsert_suggested`].
///
/// A review should not call this on its own — it would empty the board before
/// knowing it has anything to replace it with. [`swap_in_review`] does the
/// supersede and the new rows in one transaction, and only once generation has
/// produced something. This is the primitive, exposed so the guard can be
/// tested without a generator.
pub async fn supersede_untouched(
    pool: &Pool<Sqlite>,
    project_id: &str,
    review_id: &str,
    before: &str,
) -> anyhow::Result<Vec<GrowthActionRow>> {
    let now = chrono::Utc::now().to_rfc3339();
    let moved = {
        let mut tx = pool.begin().await?;
        let moved = supersede_in(&mut tx, project_id, review_id, before, &now).await?;
        tx.commit().await?;
        moved
    };
    feed_superseded(pool, project_id, review_id, &moved).await;
    Ok(moved)
}

/// Tell agent memory the old advice is no longer current.
///
/// Written under the SAME key as the action's "suggested" note, so it replaces
/// it: an agent that remembers "suggested: rewrite the homepage hero" from
/// August would otherwise go on treating it as the current recommendation.
/// After the commit, never inside it — `brain_feed` is best-effort and must
/// not be able to roll a review back.
async fn feed_superseded(
    pool: &Pool<Sqlite>,
    project_id: &str,
    review_id: &str,
    rows: &[GrowthActionRow],
) {
    let today = crate::brain_feed::today();
    for row in rows {
        crate::brain_feed::feed_for_project(
            pool,
            crate::brain_feed::FeedSource::Growth,
            crate::brain_feed::feed_key("growth_action", &row.id, "suggested"),
            project_id,
            format!(
                "Growth action superseded on {today} by review {review_id} — no longer current \
                 advice: '{}'",
                row.title
            ),
        )
        .await;
    }
}

/// What a review's swap did.
#[derive(Debug, Clone, Default)]
pub struct ReviewSwap {
    /// The untouched suggestions it replaced.
    pub superseded: Vec<GrowthActionRow>,
    /// The rows behind each seed, in seed order, as they stand after the swap.
    /// A seed whose text matched protected work comes back as that row,
    /// unchanged; the caller decides what that means.
    pub rows: Vec<GrowthActionRow>,
}

/// Replace a review's untouched suggestions with its fresh ones, atomically.
///
/// Supersede first, then upsert, in ONE transaction:
///
///  * first, so a fresh seed whose text equals an untouched suggestion finds a
///    `superseded` row and resurrects it with a fresh `created_at` and this
///    review's id, instead of refreshing the old row in place and then being
///    superseded along with it;
///  * one transaction, so a crash or a failed insert can never leave the
///    owner with the old advice gone and nothing in its place — a wipe that
///    leaves an empty board because something failed halfway is worse than
///    the staleness it was fixing.
///
/// The caller must only reach this when generation SUCCEEDED and produced at
/// least one seed. An empty `seeds` is refused rather than treated as "replace
/// everything with nothing".
pub async fn swap_in_review(
    pool: &Pool<Sqlite>,
    project_id: &str,
    review_id: &str,
    before: &str,
    seeds: &[ActionSeed],
) -> anyhow::Result<ReviewSwap> {
    if seeds.is_empty() {
        anyhow::bail!("a review with nothing to propose must not replace anything");
    }
    let now = chrono::Utc::now().to_rfc3339();
    let (superseded, fingerprints) = {
        let mut tx = pool.begin().await?;
        let superseded = supersede_in(&mut tx, project_id, review_id, before, &now).await?;
        let mut fingerprints = Vec::with_capacity(seeds.len());
        for seed in seeds {
            fingerprints.push(upsert_in(&mut tx, project_id, seed, Some(review_id), &now).await?);
        }
        tx.commit().await?;
        (superseded, fingerprints)
    };

    let mut rows = Vec::with_capacity(fingerprints.len());
    for fp in &fingerprints {
        if let Some(row) = get_by_fingerprint(pool, project_id, fp).await? {
            rows.push(row);
        }
    }
    feed_superseded(pool, project_id, review_id, &superseded).await;
    for row in rows
        .iter()
        .filter(|row| row.review_id.as_deref() == Some(review_id))
    {
        feed_suggested(pool, project_id, row).await;
    }
    Ok(ReviewSwap { superseded, rows })
}

pub async fn get_by_fingerprint(
    pool: &Pool<Sqlite>,
    project_id: &str,
    fingerprint: &str,
) -> anyhow::Result<Option<GrowthActionRow>> {
    Ok(sqlx::query_as::<_, GrowthActionRow>(
        "SELECT * FROM growth_actions WHERE project_id = ?1 AND fingerprint = ?2",
    )
    .bind(project_id)
    .bind(fingerprint)
    .fetch_optional(pool)
    .await?)
}

/// Scoped by project on purpose: an action id from one project must not be
/// addressable through another project's route.
pub async fn get(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
) -> anyhow::Result<Option<GrowthActionRow>> {
    Ok(sqlx::query_as::<_, GrowthActionRow>(
        "SELECT * FROM growth_actions WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project_id)
    .bind(action_id)
    .fetch_optional(pool)
    .await?)
}

pub async fn list_for_project(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> anyhow::Result<Vec<GrowthActionRow>> {
    Ok(sqlx::query_as::<_, GrowthActionRow>(
        "SELECT * FROM growth_actions WHERE project_id = ?1 ORDER BY id DESC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?)
}

/// Everything on this project's board — every action that has not been
/// archived or superseded, newest first.
///
/// Superseded rows are off it for the same reason archived ones are: the board
/// is what blocks re-proposal, and a suggestion a review has replaced must not
/// go on blocking the fresh advice that replaced it.
///
/// One function serves two callers on purpose: this is what the generator is
/// SHOWN, and it is the set a freshly proposed action is CHECKED against
/// ([`restates`]). If they came from two queries they could disagree, and the
/// disagreement would look exactly like the bug this exists to fix — a model
/// told about an action it is then allowed to duplicate.
///
/// This returns the WHOLE board, unwindowed. It used to be `LIMIT 20`, which
/// silently broke the guarantee above: the prompt and the check read the same
/// rows, so capping the query capped the CHECK too, and on a project with more
/// than twenty open actions the oldest work became invisible to `restates` —
/// re-opening the exact duplication this exists to close, on precisely the
/// long-lived projects that have accumulated the most to duplicate.
///
/// Windowing belongs on the prompt alone, where it is safe: showing the model
/// fewer rows than the guard checks can only cost a retry, while checking fewer
/// rows than the model was shown mints a duplicate. See [`BOARD_PROMPT_ROWS`].
pub async fn board(pool: &Pool<Sqlite>, project_id: &str) -> anyhow::Result<Vec<GrowthActionRow>> {
    Ok(sqlx::query_as::<_, GrowthActionRow>(
        "SELECT * FROM growth_actions
          WHERE project_id = ?1 AND status NOT IN ('archived', 'superseded')
          ORDER BY id DESC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?)
}

/// How many board rows the generation prompt is shown, newest first.
///
/// A budget on the prompt, not on the guard: [`restates`] is checked against
/// every row [`board`] returns regardless of this number.
pub const BOARD_PROMPT_ROWS: usize = 20;

/// The board as the generation prompt sees it. `None` when the board is empty,
/// so the caller adds no block at all rather than an empty heading.
///
/// Every line carries the action's STATUS, because "suggested, not started" and
/// "verified, being measured" call for different behaviour from the model: the
/// first may genuinely be worth replacing, the second is live work whose
/// measurement a duplicate card would corrupt.
///
/// Only the newest [`BOARD_PROMPT_ROWS`] are rendered, and the count in the
/// heading is the TRUE total so the model is never told the board is smaller
/// than it is. The window lives here rather than in [`board`] because the
/// caller checks restatements against every row, windowed or not.
pub fn render_board(rows: &[GrowthActionRow]) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let shown = rows.len().min(BOARD_PROMPT_ROWS);
    let mut out = format!(
        "Already on this project's board ({}). Do NOT restate any of these:\n",
        rows.len()
    );
    for row in &rows[..shown] {
        let phrase = status_phrase(row);
        out.push_str(&format!(
            "- \"{}\" ({}) — {phrase}{}\n",
            row.title,
            row.category.as_deref().unwrap_or("uncategorised"),
            predicts(row),
        ));
    }
    out.push_str("If the only strong moves left are already here, return fewer actions or none.\n");
    Some(out)
}

/// What a board line tells the model about a row's state.
///
/// The two dismissals are split because they ask opposite things of the model:
/// advice the owner refused must not come back, while a change the Steward
/// found in the repo has SHIPPED and is context, not a refusal. A dismissal
/// recorded before `dismissed_reason` existed cannot be told apart, and says so.
fn status_phrase(row: &GrowthActionRow) -> &str {
    match row.status.as_str() {
        STATUS_SUGGESTED => "suggested, not started",
        STATUS_IN_PROGRESS => "in progress — the owner is acting on it",
        STATUS_DONE => "marked done, awaiting verification",
        STATUS_VERIFIED => "verified, being measured",
        STATUS_MEASURING => "being measured",
        STATUS_JUDGED => "measured, verdict recorded",
        STATUS_DISMISSED => match row.dismissed_reason.as_deref() {
            Some(DISMISSED_BY_USER) => "refused by the owner — do not propose it again",
            Some(DISMISSED_ALREADY_PRESENT) => "already shipped — the Steward found it in the repo",
            _ => "dismissed — already in the repo or refused",
        },
        other => other,
    }
}

fn predicts(row: &GrowthActionRow) -> String {
    match (row.target_metric.as_deref(), row.target_dir.as_deref()) {
        (Some(metric), Some(dir)) => format!(", predicts {metric} {dir}"),
        _ => String::new(),
    }
}

/// The suggestions this review is about to replace, as the prompt sees them.
/// `None` when there are none.
///
/// Deliberately NOT part of [`render_board`]'s "do NOT restate" list. Those
/// rows are what made fresh advice impossible: a stale "rewrite the homepage
/// hero" from August forbade a fresh "rewrite the homepage hero, bounce is now
/// 57%". They are shown so the model knows what came before, with the one
/// condition under which repeating one is right — the fresh figures still
/// support it — and an instruction to cite those figures rather than the old.
pub fn render_previous_suggestions(rows: &[GrowthActionRow]) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let shown = rows.len().min(BOARD_PROMPT_ROWS);
    let mut out = format!(
        "Previously suggested and never started ({}). This review REPLACES them — they are not \
         live work. Re-propose one only if the fresh data above still supports it, and cite the \
         fresh figures, not the old ones:\n",
        rows.len()
    );
    for row in &rows[..shown] {
        out.push_str(&format!(
            "- \"{}\" ({}){}\n",
            row.title,
            row.category.as_deref().unwrap_or("uncategorised"),
            predicts(row),
        ));
    }
    Some(out)
}

/// Move an action's lifecycle state, optionally pre-registering what it claims
/// it will move.
///
/// `target_metric`/`target_dir` are typed rather than strings so an unmeasurable
/// target cannot reach the row: pre-registration that accepts anything is not
/// pre-registration.
///
/// A move to `in_progress` stamps `started_at` (first time only), which is what
/// protects a started action from a later review's supersede. A move to
/// `dismissed` through here is the OWNER's dismissal; the Steward's goes
/// through [`dismiss_as_already_present`] so the two stay distinguishable.
pub async fn set_status(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
    status: &str,
    target: Option<(TargetMetric, TargetDir)>,
) -> anyhow::Result<Option<GrowthActionRow>> {
    set_status_inner(
        pool,
        project_id,
        action_id,
        status,
        target,
        DISMISSED_BY_USER,
    )
    .await
}

/// The Steward's dismissal: the change is already in the project's repo.
///
/// Recorded as [`DISMISSED_ALREADY_PRESENT`] rather than as the owner's "no",
/// because the generator must read it as "this shipped", not "this was
/// refused" — before the reason was recorded both rendered identically.
pub async fn dismiss_as_already_present(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
) -> anyhow::Result<Option<GrowthActionRow>> {
    set_status_inner(
        pool,
        project_id,
        action_id,
        STATUS_DISMISSED,
        None,
        DISMISSED_ALREADY_PRESENT,
    )
    .await
}

async fn set_status_inner(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
    status: &str,
    target: Option<(TargetMetric, TargetDir)>,
    dismissed_reason: &str,
) -> anyhow::Result<Option<GrowthActionRow>> {
    if !STATUSES.contains(&status) {
        anyhow::bail!("unknown growth action status \"{status}\"");
    }
    let now = chrono::Utc::now().to_rfc3339();
    // coalesce, not overwrite: re-marking an action done must not silently drop
    // a pre-registration made earlier.
    //
    // `started_at` is coalesced for the same reason: re-sending an action that
    // is already in progress must not move the moment it was first started.
    // The dismissal reason is written on a dismissal, kept through an archive
    // (filing a dismissed card away does not change who refused it), and
    // cleared by any other move — a row that left `dismissed` is not refused.
    sqlx::query(
        "UPDATE growth_actions
            SET status           = ?3,
                target_metric    = coalesce(?4, target_metric),
                target_dir       = coalesce(?5, target_dir),
                started_at       = CASE WHEN ?3 = 'in_progress'
                                        THEN coalesce(started_at, ?6) ELSE started_at END,
                dismissed_reason = CASE WHEN ?3 = 'dismissed' THEN ?7
                                        WHEN ?3 = 'archived' THEN dismissed_reason
                                        ELSE NULL END
          WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project_id)
    .bind(action_id)
    .bind(status)
    .bind(target.as_ref().map(|(m, _)| m.canonical()))
    .bind(target.as_ref().map(|(_, d)| d.as_str()))
    .bind(&now)
    .bind(dismissed_reason)
    .execute(pool)
    .await?;
    let row = get(pool, project_id, action_id).await?;
    if let Some(ref action) = row {
        crate::brain_feed::feed_for_project(
            pool,
            crate::brain_feed::FeedSource::Growth,
            crate::brain_feed::feed_key("growth_action", action_id, "status"),
            project_id,
            format!("Growth action '{}' status: {}.", action.title, status),
        )
        .await;
    }
    Ok(row)
}

/// Everything a verification knows about itself: which strategy confirmed the
/// change, when, the metric snapshot frozen at that moment, and — when the
/// strategy was `git` — the commit and the sentence the check gave as its
/// evidence.
///
/// A struct rather than five more positional parameters because the last two
/// are both `Option<&str>` and adjacent: transposing them at a call site would
/// compile and silently file a commit sha as prose.
#[derive(Debug, Clone, Copy)]
pub struct VerificationEvidence<'a> {
    pub verified_by: &'a str,
    pub verified_at: &'a str,
    pub baseline_json: Option<&'a str>,
    /// Full sha of the commit that earned a `git` verification.
    pub commit: Option<&'a str>,
    /// The passing check's own sentence, verbatim.
    pub detail: Option<&'a str>,
    /// The scope the baseline was frozen over (`MetricScope` JSON), so the
    /// confounding check can tell this change's pages from another's.
    pub scope_json: Option<&'a str>,
}

impl<'a> VerificationEvidence<'a> {
    /// The minimum a verification can carry: a strategy and a moment.
    pub fn new(verified_by: &'a str, verified_at: &'a str) -> Self {
        Self {
            verified_by,
            verified_at,
            baseline_json: None,
            commit: None,
            detail: None,
            scope_json: None,
        }
    }
}

/// Record that a change was confirmed to have landed, how, and what the metric
/// looked like at that moment.
///
/// `commit`/`detail` COALESCE like `baseline_json`, for the same reason: a
/// re-verification must not overwrite the evidence of the verification that
/// actually froze the baseline. `verify_mode` already refuses to re-stamp a
/// judged row, and this is the second line of that defence.
pub async fn record_verification(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
    evidence: VerificationEvidence<'_>,
) -> anyhow::Result<Option<GrowthActionRow>> {
    sqlx::query(
        "UPDATE growth_actions
            SET status          = 'verified',
                verified_by     = ?3,
                verified_at     = ?4,
                baseline_json   = coalesce(?5, baseline_json),
                verified_commit = coalesce(?6, verified_commit),
                verified_detail = coalesce(?7, verified_detail),
                target_scope    = coalesce(?8, target_scope)
          WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project_id)
    .bind(action_id)
    .bind(evidence.verified_by)
    .bind(evidence.verified_at)
    .bind(evidence.baseline_json)
    .bind(evidence.commit)
    .bind(evidence.detail)
    .bind(evidence.scope_json)
    .execute(pool)
    .await?;
    get(pool, project_id, action_id).await
}

/// Withdraw a verification and put the action back on the board as `suggested`.
///
/// This is the ONLY writer that clears `verified_at`, and it does so
/// deliberately: `verified_at` is the pivot every comparison window is measured
/// from (`metrics::pivot_date`), so an action whose "this shipped" claim has
/// been withdrawn must not keep a pivot the sweep would go on measuring
/// against. The frozen baseline goes with it — a baseline is a snapshot taken
/// AT that pivot, and keeping one whose pivot no longer exists would let a
/// later re-verification compare a fresh window against a stale before.
///
/// The caller is responsible for refusing this on an action that already has
/// judged outcomes; a finished experiment is history, not a draft.
pub async fn reopen(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
) -> anyhow::Result<Option<GrowthActionRow>> {
    sqlx::query(
        "UPDATE growth_actions
            SET status          = 'suggested',
                verified_by     = NULL,
                verified_at     = NULL,
                verified_commit = NULL,
                verified_detail = NULL,
                baseline_json   = NULL
          WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project_id)
    .bind(action_id)
    .execute(pool)
    .await?;
    get(pool, project_id, action_id).await
}

/// Other actions on the same project whose verification lands inside
/// `[start, end)` (dates, `YYYY-MM-DD`).
///
/// This is the confounding check. Two changes shipped into the same window
/// cannot be told apart at this traffic, and the proposal's position is that
/// naming both is the correct answer rather than crediting the one being
/// measured.
pub async fn verified_between(
    pool: &Pool<Sqlite>,
    project_id: &str,
    start: &str,
    end: &str,
    exclude_action_id: &str,
) -> anyhow::Result<Vec<Confounder>> {
    Ok(
        verified_between_scoped(pool, project_id, start, end, exclude_action_id)
            .await?
            .into_iter()
            .map(|(confounder, _)| confounder)
            .collect(),
    )
}

/// [`verified_between`] with each action's scope, for the scoped confounding
/// check (investigation §7.5): two changes confound each other only when the
/// pages they reach can overlap. A row with no scope — every action from
/// before phase 4, and every site-wide one — is site-wide, which overlaps
/// everything, so nothing that confounded before stops confounding unless
/// both sides name disjoint pages.
pub async fn verified_between_scoped(
    pool: &Pool<Sqlite>,
    project_id: &str,
    start: &str,
    end: &str,
    exclude_action_id: &str,
) -> anyhow::Result<Vec<(Confounder, Option<MetricScope>)>> {
    Ok(sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT id, title, target_scope FROM growth_actions
          WHERE project_id = ?1 AND id <> ?2 AND verified_at IS NOT NULL
            AND date(verified_at) >= ?3 AND date(verified_at) < ?4
          ORDER BY verified_at",
    )
    .bind(project_id)
    .bind(exclude_action_id)
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|(id, title, scope)| {
        (
            Confounder { id, title },
            scope.and_then(|raw| serde_json::from_str::<MetricScope>(&raw).ok()),
        )
    })
    .collect())
}

/// Record what was frozen when the owner started an action, and pre-register
/// its target and scope. A second Start (an idempotent re-send) can neither
/// move the freeze nor rewrite the claim.
pub async fn record_tracking(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
    tracking_json: &str,
    target: Option<(&TargetMetric, TargetDir)>,
    scope_json: Option<&str>,
) -> anyhow::Result<Option<GrowthActionRow>> {
    sqlx::query(
        "UPDATE growth_actions
            SET -- Every column is written only while nothing has been frozen
                -- (a Start comes from `suggested`): that is how a phase-3
                -- proxy is upgraded to the plan's real claim, and why a
                -- re-sent Start can neither move the freeze nor the claim.
                target_metric = CASE WHEN baseline_json IS NULL AND tracking_json IS NULL
                                     THEN coalesce(?4, target_metric) ELSE target_metric END,
                target_dir    = CASE WHEN baseline_json IS NULL AND tracking_json IS NULL
                                     THEN coalesce(?5, target_dir) ELSE target_dir END,
                target_scope  = coalesce(target_scope, ?6),
                tracking_json = coalesce(tracking_json, ?3)
          WHERE project_id = ?1 AND id = ?2",
    )
    .bind(project_id)
    .bind(action_id)
    .bind(tracking_json)
    .bind(target.map(|(m, _)| m.canonical()))
    .bind(target.map(|(_, d)| d.as_str()))
    .bind(scope_json)
    .execute(pool)
    .await?;
    get(pool, project_id, action_id).await
}

/// Rewrite `tracking_json` only while it still reads `expected`, and say
/// whether it was written.
///
/// A two-step action's tracking moves after Start — step 1 verified, the
/// before-reading frozen, step 2 started — and both the routes and the sweep
/// write those moves. Compare-and-swap rather than a plain write, so two
/// writers that read the same record cannot silently overwrite each other:
/// the loser sees `false` and re-reads (the sweep on its next pass, a route
/// by refusing with a reason). Everything [`record_tracking`] froze at Start
/// travels inside the record unchanged.
pub async fn swap_tracking(
    pool: &Pool<Sqlite>,
    project_id: &str,
    action_id: &str,
    expected: &str,
    tracking_json: &str,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE growth_actions SET tracking_json = ?4
          WHERE project_id = ?1 AND id = ?2 AND tracking_json = ?3",
    )
    .bind(project_id)
    .bind(action_id)
    .bind(expected)
    .bind(tracking_json)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Started actions whose tracking carries a two-step record — the ones the
/// sweep's two-step pass (`two_step::advance`) may have to move along. Only
/// `in_progress`: once step 2 is verified the row is `verified` and the
/// ordinary measurement pass takes over, and a dismissed or archived one is
/// the owner's decision to stop.
pub async fn two_step_candidates(pool: &Pool<Sqlite>) -> anyhow::Result<Vec<GrowthActionRow>> {
    Ok(sqlx::query_as::<_, GrowthActionRow>(
        "SELECT * FROM growth_actions
          WHERE status = 'in_progress' AND tracking_json IS NOT NULL
            AND instr(tracking_json, '\"twoStep\"') > 0
          ORDER BY started_at",
    )
    .fetch_all(pool)
    .await?)
}

/// Store an action's graded prediction (phase 4 calibration). Rewritten
/// whenever the sweep re-reads the final window, so a late backfill that
/// changes the verdict changes the grade with it.
pub async fn set_calibration(
    pool: &Pool<Sqlite>,
    action_id: &str,
    calibration_json: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE growth_actions SET calibration_json = ?2 WHERE id = ?1")
        .bind(action_id)
        .bind(calibration_json)
        .execute(pool)
        .await?;
    Ok(())
}

/// Write (or re-write) the verdict for one window.
///
/// `INSERT OR REPLACE` against `PRIMARY KEY(action_id, window_days)`: the
/// nightly sweep re-evaluates open windows, and a re-judge must overwrite that
/// window's verdict rather than append a second one.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_outcome(
    pool: &Pool<Sqlite>,
    action_id: &str,
    window_days: u32,
    before: &MetricWindow,
    after: &MetricWindow,
    judgement: &Judgement,
    judged_at: &str,
) -> anyhow::Result<()> {
    let confounders = if judgement.confounders.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&judgement.confounders)?)
    };
    let detail = OutcomeDetail {
        interval_pct: judgement.interval_pct,
        primary_verdict: (judgement.primary_verdict != judgement.verdict)
            .then(|| judgement.primary_verdict.as_str().to_string()),
        guardrails: judgement.guardrails.clone(),
        scope: None,
    };
    let detail_json = (detail != OutcomeDetail::default())
        .then(|| serde_json::to_string(&detail))
        .transpose()?;
    sqlx::query(
        "INSERT OR REPLACE INTO growth_action_outcomes
            (action_id, window_days, before_json, after_json, delta_pct,
             verdict, rationale, confounders, judged_at, detail_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .bind(action_id)
    .bind(i64::from(window_days))
    .bind(serde_json::to_string(before)?)
    .bind(serde_json::to_string(after)?)
    .bind(judgement.delta_pct)
    .bind(judgement.verdict.as_str())
    .bind(&judgement.rationale)
    .bind(confounders)
    .bind(judged_at)
    .bind(detail_json)
    .execute(pool)
    .await?;

    if let Some(action) = get_any(pool, action_id).await? {
        let delta = judgement
            .delta_pct
            .map(|d| format!("{d:+.1}%"))
            .unwrap_or_else(|| "n/a".to_string());
        crate::brain_feed::feed_for_project(
            pool,
            crate::brain_feed::FeedSource::Growth,
            crate::brain_feed::feed_key("growth_action", action_id, "outcome"),
            &action.project_id,
            format!(
                "Growth action '{}' outcome ({}d): {} ({}) — {}",
                action.title,
                window_days,
                judgement.verdict.as_str(),
                delta,
                judgement.rationale
            ),
        )
        .await;
    }

    Ok(())
}

pub async fn outcomes_for(pool: &Pool<Sqlite>, action_id: &str) -> anyhow::Result<Vec<OutcomeRow>> {
    Ok(sqlx::query_as::<_, OutcomeRow>(
        "SELECT * FROM growth_action_outcomes WHERE action_id = ?1 ORDER BY window_days",
    )
    .bind(action_id)
    .fetch_all(pool)
    .await?)
}

/// Every verified action still owed a verdict on at least one window.
///
/// Deliberately excludes unverified actions: the proposal's open decision 3 —
/// "without knowing the change landed, a delta is unattributable to anything".
///
/// Archived actions are included while they still owe a window. Archiving is
/// the user filing a card away, not a stop order: an action archived on day
/// three of its 28-day window would otherwise have its remaining windows
/// silently destroyed, and those windows are the data point the archive exists
/// to keep. The outcome-count clause is what ends it — once all three windows
/// are written there is nothing left to measure, and without the clause every
/// pass would re-read every archived action the project has ever had.
pub async fn pending_measurement(pool: &Pool<Sqlite>) -> anyhow::Result<Vec<GrowthActionRow>> {
    Ok(sqlx::query_as::<_, GrowthActionRow>(
        "SELECT * FROM growth_actions
          WHERE (status IN ('verified', 'measuring')
                 OR (status = 'archived'
                     AND (SELECT count(*) FROM growth_action_outcomes o
                           WHERE o.action_id = growth_actions.id)
                         -- Day-7 retention is read over two windows, not three.
                         < (CASE WHEN target_metric = 'retention_d7' THEN ?1 - 1 ELSE ?1 END)))
            AND verified_at IS NOT NULL
            AND target_metric IS NOT NULL
          ORDER BY verified_at",
    )
    .bind(crate::growth::metrics::WINDOW_DAYS.len() as i64)
    .fetch_all(pool)
    .await?)
}

async fn get_any(pool: &Pool<Sqlite>, action_id: &str) -> anyhow::Result<Option<GrowthActionRow>> {
    Ok(
        sqlx::query_as::<_, GrowthActionRow>("SELECT * FROM growth_actions WHERE id = ?1")
            .bind(action_id)
            .fetch_optional(pool)
            .await?,
    )
}

/// Confirmed outcomes for a project, longest window first, for the generation
/// prompt.
///
/// Filters to what the proposal allows to feed learning: `inconclusive` and
/// `confounded` teach nothing and must not shift future ranking.
///
/// It has never filtered on the action's STATUS and must not start: an archived
/// action is exactly one the user has finished with, which is the point at
/// which its measurement is most settled. That property is what makes archiving
/// safe — it takes a card off the board without taking its result out of the
/// agent's memory.
pub async fn learnable_outcomes(
    pool: &Pool<Sqlite>,
    project_id: &str,
    limit: u32,
) -> anyhow::Result<Vec<(GrowthActionRow, OutcomeRow)>> {
    // Two round trips rather than one join: sqlx derives `FromRow` per struct
    // and cannot split a joined row back into two of them, and `a.*, o.*` would
    // collide on nothing here but silently would on any future shared column.
    let outcomes = sqlx::query_as::<_, OutcomeRow>(
        "SELECT o.* FROM growth_action_outcomes o
           JOIN growth_actions a ON a.id = o.action_id
          WHERE a.project_id = ?1 AND o.verdict IN ('helped', 'hindered', 'no_effect')
          ORDER BY o.window_days DESC, o.judged_at DESC
          LIMIT ?2",
    )
    .bind(project_id)
    .bind(i64::from(limit))
    .fetch_all(pool)
    .await?;

    // ONE row per action, not per window.
    //
    // Each action produces three outcomes (7/14/28 day windows) measuring the
    // SAME change. Passing all three to the learning prompt reported "3
    // measured outcomes" for a single tried strategy — a 3x inflated sample
    // size (adversarial review, 2026-08-14). The whole reason the prompt
    // carries a count is so the model does not turn "worked once" into "works";
    // tripling it defeats that precisely.
    //
    // The longest window wins because it is the most settled: the ORDER BY
    // above is window_days DESC, so the first row seen for an action is its
    // longest, and later (shorter, noisier) windows are dropped.
    let mut out = Vec::with_capacity(outcomes.len());
    let mut seen_actions = std::collections::HashSet::new();
    for outcome in outcomes {
        if !seen_actions.insert(outcome.action_id.clone()) {
            continue;
        }
        if let Some(action) = get_any(pool, &outcome.action_id).await? {
            out.push((action, outcome));
        }
    }
    Ok(out)
}

/// Render the learnable outcomes as the compact record the proposal specifies
/// for injection into the generation prompt.
///
/// Carries the sample size on purpose: "Worked once" is not "works", and a
/// model shown one result without its count will over-generalise from it.
pub fn render_learning(rows: &[(GrowthActionRow, OutcomeRow)]) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    // "actions" not "outcomes": one action measured over three windows is one
    // thing tried, and the wording must not imply three independent results.
    let mut out = format!(
        "Previously tried on this project ({} measured action{}):\n",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    );
    for (action, outcome) in rows {
        let verdict = match outcome.verdict.as_str() {
            "helped" => "helped",
            "hindered" => "hindered",
            _ => "no detectable effect",
        };
        let delta = match outcome.delta_pct {
            Some(d) => format!(
                ", {}{:.0}%",
                if d >= 0.0 { "+" } else { "-" },
                d.abs() * 100.0
            ),
            None => String::new(),
        };
        out.push_str(&format!(
            "- \"{}\" ({}) -> {}{} over {}d, verified by {}\n",
            action.title,
            action.category.as_deref().unwrap_or("uncategorised"),
            verdict,
            delta,
            outcome.window_days,
            action.verified_by.as_deref().unwrap_or("unknown"),
        ));
    }
    out.push_str(
        "Treat these as weak evidence: they are one project's before/after readings, not \
         experiments. Do not suppress a whole category over one result.\n",
    );
    Some(out)
}

// ── Reviews ──────────────────────────────────────────────────────────────────

/// One press of Review, as recorded. See `growth_reviews` in spectral_schema.rs.
#[derive(Debug, Clone, Default, FromRow, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GrowthReviewRow {
    pub id: String,
    pub project_id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    /// The analytics window the review read, RFC3339.
    pub window_start: Option<String>,
    pub window_end: Option<String>,
    /// The newest analytics event the review could see, after its fresh pull.
    /// The honest "as of" for everything it said — the review's own time is
    /// not, when the relay had not been drained for a day.
    pub data_through: Option<String>,
    /// drained | not_configured | failed | timed_out.
    pub drain_status: Option<String>,
    /// What went wrong with the pull, or how much it brought in.
    pub drain_detail: Option<String>,
    pub model: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    /// See [`REVIEW_OK`] and its siblings.
    pub outcome: String,
    pub reason: Option<String>,
    pub superseded_count: i64,
    pub minted_count: i64,
    /// Phase 2's deterministic diagnosis. NULL until that exists.
    pub diagnosis_json: Option<String>,
    // Phase 3: what the review spent, on which model, and whether the Council
    // sat. NULL on every review recorded before them.
    /// Why the configured analyst model was not used, when it was not. Never
    /// NULL on a fallback: a cheaper model standing in silently is the thing
    /// the owner ruled out.
    pub model_fallback: Option<String>,
    /// Settled spend across the analyst and the Council, USD.
    pub spend_usd: Option<f64>,
    /// The cap it was held to, USD.
    pub cap_usd: Option<f64>,
    /// One `growth::spend::CallSpend` per call, JSON.
    pub spend_json: Option<String>,
    /// debated | not_debated | failed.
    pub council_status: Option<String>,
    /// Why the Council did not sit, or what went wrong.
    pub council_reason: Option<String>,
    /// The seats, the chair and the rulings, JSON.
    pub council_json: Option<String>,
    /// The analyst's answers to the owner's four questions, JSON.
    pub analysis_json: Option<String>,
    /// What validation dropped and flagged, JSON.
    pub validation_json: Option<String>,
}

/// What a review knows before it reads the board.
#[derive(Debug, Clone, Copy)]
pub struct ReviewStart<'a> {
    pub project_id: &'a str,
    pub started_at: &'a str,
    pub window_start: &'a str,
    pub window_end: &'a str,
    pub data_through: Option<&'a str>,
    pub drain_status: &'a str,
    pub drain_detail: Option<&'a str>,
}

/// Open a review's record, `running`, and return its id.
///
/// Written at the START rather than the end so every row the review then
/// touches can carry its id — and so a review that dies halfway leaves a
/// `running` row behind as evidence it was attempted, rather than nothing.
pub async fn start_review_record(
    pool: &Pool<Sqlite>,
    start: &ReviewStart<'_>,
) -> anyhow::Result<String> {
    let id = uuid::Uuid::now_v7().to_string();
    sqlx::query(
        "INSERT INTO growth_reviews
            (id, project_id, started_at, window_start, window_end, data_through,
             drain_status, drain_detail, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(&id)
    .bind(start.project_id)
    .bind(start.started_at)
    .bind(start.window_start)
    .bind(start.window_end)
    .bind(start.data_through)
    .bind(start.drain_status)
    .bind(start.drain_detail)
    .bind(REVIEW_RUNNING)
    .execute(pool)
    .await?;
    Ok(id)
}

/// How a review ended.
#[derive(Debug, Clone, Default)]
pub struct ReviewFinish {
    pub outcome: String,
    pub reason: Option<String>,
    pub model: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub superseded_count: usize,
    pub minted_count: usize,
    pub model_fallback: Option<String>,
    pub spend_usd: Option<f64>,
    pub cap_usd: Option<f64>,
    pub spend_json: Option<String>,
    pub council_status: Option<String>,
    pub council_reason: Option<String>,
    pub council_json: Option<String>,
    pub analysis_json: Option<String>,
    pub validation_json: Option<String>,
}

pub async fn finish_review_record(
    pool: &Pool<Sqlite>,
    review_id: &str,
    finish: &ReviewFinish,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE growth_reviews
            SET finished_at      = ?2,
                outcome          = ?3,
                reason           = ?4,
                model            = ?5,
                input_tokens     = ?6,
                output_tokens    = ?7,
                superseded_count = ?8,
                minted_count     = ?9,
                model_fallback   = ?10,
                spend_usd        = ?11,
                cap_usd          = ?12,
                spend_json       = ?13,
                council_status   = ?14,
                council_reason   = ?15,
                council_json     = ?16,
                analysis_json    = ?17,
                validation_json  = ?18
          WHERE id = ?1",
    )
    .bind(review_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(&finish.outcome)
    .bind(finish.reason.as_deref())
    .bind(finish.model.as_deref())
    .bind(finish.input_tokens)
    .bind(finish.output_tokens)
    .bind(finish.superseded_count as i64)
    .bind(finish.minted_count as i64)
    .bind(finish.model_fallback.as_deref())
    .bind(finish.spend_usd)
    .bind(finish.cap_usd)
    .bind(finish.spend_json.as_deref())
    .bind(finish.council_status.as_deref())
    .bind(finish.council_reason.as_deref())
    .bind(finish.council_json.as_deref())
    .bind(finish.analysis_json.as_deref())
    .bind(finish.validation_json.as_deref())
    .execute(pool)
    .await?;
    Ok(())
}

/// Store a review's deterministic diagnosis (phase 2). Written separately from
/// the start and finish records because it is computed between them, after
/// the fresh pull and before the model call.
pub async fn set_review_diagnosis(
    pool: &Pool<Sqlite>,
    review_id: &str,
    diagnosis_json: &str,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE growth_reviews SET diagnosis_json = ?2 WHERE id = ?1")
        .bind(review_id)
        .bind(diagnosis_json)
        .execute(pool)
        .await?;
    Ok(())
}

/// The most recent review that FINISHED. A `running` row is either the review
/// in flight right now — which the panel already reports from memory — or one
/// a crash interrupted, and neither describes the board the owner is reading.
pub async fn last_finished_review(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> anyhow::Result<Option<GrowthReviewRow>> {
    Ok(sqlx::query_as::<_, GrowthReviewRow>(
        "SELECT * FROM growth_reviews
          WHERE project_id = ?1 AND finished_at IS NOT NULL
          ORDER BY started_at DESC, id DESC
          LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await?)
}

/// Every review recorded for a project, newest first — for resolving the data
/// window of each card and naming the review that replaced each superseded one.
pub async fn reviews_for_project(
    pool: &Pool<Sqlite>,
    project_id: &str,
) -> anyhow::Result<Vec<GrowthReviewRow>> {
    Ok(sqlx::query_as::<_, GrowthReviewRow>(
        "SELECT * FROM growth_reviews WHERE project_id = ?1 ORDER BY started_at DESC, id DESC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?)
}

pub async fn get_review(
    pool: &Pool<Sqlite>,
    review_id: &str,
) -> anyhow::Result<Option<GrowthReviewRow>> {
    Ok(
        sqlx::query_as::<_, GrowthReviewRow>("SELECT * FROM growth_reviews WHERE id = ?1")
            .bind(review_id)
            .fetch_optional(pool)
            .await?,
    )
}

// "Grading itself" (the proposal's calibration of the generator's own
// impact / confidence labels) needed the columns phase 3 added; it lives in
// `growth::calibration` and writes `calibration_json` above.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::spectral_schema::apply_growth_actions_schema;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> Pool<Sqlite> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        apply_growth_actions_schema(&pool).await.unwrap();
        pool
    }

    fn seed(title: &str, recommendation: &str) -> ActionSeed {
        ActionSeed {
            title: title.into(),
            recommendation: recommendation.into(),
            category: Some("seo".into()),
            artifact_kind: Some("prompt".into()),
            artifact: Some("do the thing".into()),
            target_metric: None,
            target_dir: None,
            detail: None,
        }
    }

    /// The model rewords whitespace and casing between calls and the parser
    /// truncates, so the same advice must hash the same or every refresh mints
    /// a duplicate card and orphans yesterday's outcomes.
    #[test]
    fn the_fingerprint_survives_rewording_that_is_not_a_reword() {
        let a = fingerprint("p1", "Add FAQ schema", "Add a FAQPage block");
        let b = fingerprint("p1", "  add faq   schema ", "Add  a FAQPage\nblock");
        assert_eq!(a, b);
    }

    #[test]
    fn the_fingerprint_separates_projects_and_distinct_advice() {
        let base = fingerprint("p1", "Add FAQ schema", "Add a FAQPage block");
        assert_ne!(
            base,
            fingerprint("p2", "Add FAQ schema", "Add a FAQPage block")
        );
        assert_ne!(base, fingerprint("p1", "Add FAQ schema", "Something else"));
        // The separator must actually separate: without it these two collide.
        assert_ne!(fingerprint("p", "ab", "c"), fingerprint("p", "a", "bc"));
    }

    /// Live Grow reads `SELECT *` into `GrowthActionRow`. A table created at
    /// v42 — before `verified_commit` existed — is invisible to the version
    /// ladder, so apply must ADD the column or every board load fails with
    /// `no column found for name: verified_commit` (health-watch 2026-08-27).
    #[tokio::test]
    async fn apply_schema_adds_verified_commit_on_an_old_table() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE growth_actions (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                fingerprint TEXT NOT NULL,
                title TEXT NOT NULL,
                recommendation TEXT NOT NULL,
                category TEXT,
                artifact_kind TEXT,
                artifact TEXT,
                target_metric TEXT,
                target_dir TEXT,
                baseline_json TEXT,
                status TEXT NOT NULL,
                verified_by TEXT,
                verified_at TEXT,
                created_at TEXT NOT NULL,
                UNIQUE(project_id, fingerprint)
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO growth_actions
             (id, project_id, fingerprint, title, recommendation, status, created_at)
             VALUES ('act-1','p1','fp-1','Add FAQ','Ship FAQ schema','suggested',
                     '2026-08-11T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let before = sqlx::query_as::<_, GrowthActionRow>("SELECT * FROM growth_actions")
            .fetch_all(&pool)
            .await;
        assert!(
            before.is_err(),
            "old table must fail the current row type before apply"
        );
        let err = before.unwrap_err().to_string();
        assert!(
            err.contains("verified_commit"),
            "expected missing verified_commit, got {err}"
        );

        apply_growth_actions_schema(&pool).await.unwrap();

        let rows = list_for_project(&pool, "p1").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "act-1");
        assert!(rows[0].verified_commit.is_none());
        assert!(rows[0].verified_detail.is_none());
    }

    #[tokio::test]
    async fn regenerating_the_same_advice_resolves_to_one_row() {
        let pool = pool().await;
        let first = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "Add a FAQPage block"))
            .await
            .unwrap();
        let again = upsert_suggested(
            &pool,
            "p1",
            &seed("add faq schema", "Add  a FAQPage   block"),
        )
        .await
        .unwrap();
        assert_eq!(first.id, again.id, "same advice must keep its identity");
        assert_eq!(list_for_project(&pool, "p1").await.unwrap().len(), 1);
        // The refreshed text wins while the action is still merely suggested.
        assert_eq!(again.title, "add faq schema");
    }

    /// Once a metric is pre-registered against an action's text, regeneration
    /// must not rewrite the claim the baseline refers to.
    #[tokio::test]
    async fn regeneration_cannot_reword_an_action_already_underway() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "Add a FAQPage block"))
            .await
            .unwrap();
        set_status(
            &pool,
            "p1",
            &row.id,
            STATUS_DONE,
            Some((TargetMetric::Sessions, TargetDir::Up)),
        )
        .await
        .unwrap();

        // Same fingerprint (whitespace only), different visible text.
        let after = upsert_suggested(
            &pool,
            "p1",
            &ActionSeed {
                title: "ADD FAQ  SCHEMA".into(),
                recommendation: "Add a FAQPage block".into(),
                category: Some("ux".into()),
                artifact_kind: None,
                artifact: None,
                target_metric: None,
                target_dir: None,
                detail: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(after.id, row.id);
        assert_eq!(after.title, "Add FAQ schema", "text was rewritten underway");
        assert_eq!(after.category.as_deref(), Some("seo"));
        assert_eq!(after.status, STATUS_DONE);
        assert_eq!(after.target_metric.as_deref(), Some("sessions"));
    }

    #[tokio::test]
    async fn a_pre_registration_is_not_dropped_by_a_later_status_move() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("t", "r"))
            .await
            .unwrap();
        set_status(
            &pool,
            "p1",
            &row.id,
            STATUS_DONE,
            Some((TargetMetric::BounceRate, TargetDir::Down)),
        )
        .await
        .unwrap();
        let moved = set_status(&pool, "p1", &row.id, STATUS_MEASURING, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(moved.target_metric.as_deref(), Some("bounce_rate"));
        assert_eq!(moved.target_dir.as_deref(), Some("down"));
    }

    #[tokio::test]
    async fn an_action_is_not_addressable_through_another_project() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("t", "r"))
            .await
            .unwrap();
        assert!(get(&pool, "p2", &row.id).await.unwrap().is_none());
        assert!(set_status(&pool, "p2", &row.id, STATUS_DISMISSED, None)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            get(&pool, "p1", &row.id).await.unwrap().unwrap().status,
            STATUS_SUGGESTED
        );
    }

    #[tokio::test]
    async fn an_unknown_status_is_refused_rather_than_stored() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("t", "r"))
            .await
            .unwrap();
        assert!(set_status(&pool, "p1", &row.id, "shipped", None)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn only_other_actions_verified_inside_the_window_confound_it() {
        let pool = pool().await;
        let mine = upsert_suggested(&pool, "p1", &seed("mine", "r1"))
            .await
            .unwrap();
        let inside = upsert_suggested(&pool, "p1", &seed("inside", "r2"))
            .await
            .unwrap();
        let outside = upsert_suggested(&pool, "p1", &seed("outside", "r3"))
            .await
            .unwrap();
        let elsewhere = upsert_suggested(&pool, "p2", &seed("elsewhere", "r4"))
            .await
            .unwrap();

        for (row, project, at) in [
            (&mine, "p1", "2026-08-12T09:00:00Z"),
            (&inside, "p1", "2026-08-15T09:00:00Z"),
            (&outside, "p1", "2026-08-30T09:00:00Z"),
            (&elsewhere, "p2", "2026-08-15T09:00:00Z"),
        ] {
            record_verification(
                &pool,
                project,
                &row.id,
                VerificationEvidence::new(VERIFIED_BY_GIT, at),
            )
            .await
            .unwrap();
        }

        let found = verified_between(&pool, "p1", "2026-08-12", "2026-08-19", &mine.id)
            .await
            .unwrap();
        assert_eq!(
            found.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(),
            vec!["inside"],
            "the window must not pick up itself, later work, or another project"
        );
    }

    #[tokio::test]
    async fn measurement_only_ever_considers_verified_pre_registered_actions() {
        let pool = pool().await;
        let unverified = upsert_suggested(&pool, "p1", &seed("a", "r1"))
            .await
            .unwrap();
        set_status(
            &pool,
            "p1",
            &unverified.id,
            STATUS_DONE,
            Some((TargetMetric::Sessions, TargetDir::Up)),
        )
        .await
        .unwrap();

        let unregistered = upsert_suggested(&pool, "p1", &seed("b", "r2"))
            .await
            .unwrap();
        record_verification(
            &pool,
            "p1",
            &unregistered.id,
            VerificationEvidence::new(VERIFIED_BY_SELF, "2026-08-12T00:00:00Z"),
        )
        .await
        .unwrap();

        let ready = upsert_suggested(&pool, "p1", &seed("c", "r3"))
            .await
            .unwrap();
        set_status(
            &pool,
            "p1",
            &ready.id,
            STATUS_DONE,
            Some((TargetMetric::Pageviews, TargetDir::Up)),
        )
        .await
        .unwrap();
        record_verification(
            &pool,
            "p1",
            &ready.id,
            VerificationEvidence::new(VERIFIED_BY_GIT, "2026-08-12T00:00:00Z"),
        )
        .await
        .unwrap();

        let pending = pending_measurement(&pool).await.unwrap();
        assert_eq!(
            pending.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
            vec!["c"]
        );
    }

    #[tokio::test]
    async fn only_confirmed_outcomes_reach_the_generation_prompt() {
        let pool = pool().await;
        let helped = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "r1"))
            .await
            .unwrap();
        let noisy = upsert_suggested(&pool, "p1", &seed("Rewrite hero copy", "r2"))
            .await
            .unwrap();
        for row in [&helped, &noisy] {
            record_verification(
                &pool,
                "p1",
                &row.id,
                VerificationEvidence::new(VERIFIED_BY_GIT, "2026-08-12T00:00:00Z"),
            )
            .await
            .unwrap();
        }
        write_outcome(&pool, &helped.id, 28, "helped", Some(0.34)).await;
        write_outcome(&pool, &noisy.id, 28, "inconclusive", Some(0.05)).await;

        let rows = learnable_outcomes(&pool, "p1", 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        let rendered = render_learning(&rows).unwrap();
        assert!(rendered.contains("Add FAQ schema"), "{rendered}");
        assert!(!rendered.contains("Rewrite hero copy"), "{rendered}");
        assert!(rendered.contains("+34%"), "{rendered}");
        assert!(rendered.contains("1 measured action"), "{rendered}");
        assert!(rendered.contains("weak evidence"), "{rendered}");
        assert!(render_learning(&[]).is_none());
    }

    /// Adversarial review, 2026-08-14: one action produces three outcome rows
    /// (7/14/28 day windows) measuring the SAME change, and all three reached
    /// the learning prompt — reporting "3 measured outcomes" for one strategy
    /// tried once. The count exists so the model does not turn "worked once"
    /// into "works"; tripling it defeats exactly that.
    #[tokio::test]
    async fn three_windows_of_one_action_count_as_one_tried_strategy() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "r1"))
            .await
            .unwrap();
        record_verification(
            &pool,
            "p1",
            &row.id,
            VerificationEvidence::new(VERIFIED_BY_GIT, "2026-08-12T00:00:00Z"),
        )
        .await
        .unwrap();

        // The real sweep writes all three windows for a single action.
        for days in [7, 14, 28] {
            write_outcome(&pool, &row.id, days, "helped", Some(0.34)).await;
        }

        let rows = learnable_outcomes(&pool, "p1", 10).await.unwrap();
        assert_eq!(rows.len(), 1, "one action is one measured strategy");
        assert_eq!(
            rows[0].1.window_days, 28,
            "the longest window is the settled one and must be the survivor"
        );
        let rendered = render_learning(&rows).unwrap();
        assert!(rendered.contains("1 measured action"), "{rendered}");
        assert!(!rendered.contains("3 measured"), "{rendered}");
    }

    /// The board row the 2026-08-19 duplication was a reword of.
    fn grocery_board_row() -> GrowthActionRow {
        GrowthActionRow {
            id: "a1".into(),
            project_id: "p1".into(),
            fingerprint: "f1".into(),
            title: "Expand the Canadian grocery stores post".into(),
            recommendation: "Expand and interlink the /blog/canadian-grocery-stores post with an \
                             FAQ section and schema.org FAQPage markup"
                .into(),
            category: Some("aeo".into()),
            artifact_kind: Some("prompt".into()),
            artifact: None,
            target_metric: Some("pageviews".into()),
            target_dir: Some("up".into()),
            baseline_json: None,
            status: STATUS_MEASURING.into(),
            verified_by: Some(VERIFIED_BY_GIT.into()),
            verified_at: Some("2026-08-14T00:00:00Z".into()),
            verified_commit: None,
            verified_detail: None,
            created_at: "2026-08-14T00:00:00Z".into(),
            ..Default::default()
        }
    }

    /// REGRESSION. On 2026-08-19 the generator produced three actions that were
    /// rewords of three it had produced on 2026-08-14 for the same project.
    /// Nothing caught them: their normalised text differs, so `fingerprint`
    /// gives three different hashes and `upsert_suggested` mints three new
    /// rows. Before this function existed there was no second check at all, so
    /// this test could not even be written — that is the failure it pins.
    #[test]
    fn a_reworded_restatement_of_an_open_action_is_recognised() {
        let board = vec![grocery_board_row()];
        let title = "Grow the grocery-stores blog post";
        let recommendation = "Add an FAQ section and FAQPage structured data to \
                              /blog/canadian-grocery-stores and interlink it";
        // The fingerprints differ, which is exactly why the old path minted a row.
        assert_ne!(
            fingerprint("p1", title, recommendation),
            fingerprint("p1", &board[0].title, &board[0].recommendation)
        );
        let hit = restates(title, recommendation, &board).expect("a reword is a restatement");
        assert_eq!(hit.id, "a1");
    }

    /// The three actions the 2026-08-19 incident actually produced, and the
    /// three from 2026-08-14 they were rewords of, copied verbatim out of the
    /// database the incident left behind. These are the fixtures that matter:
    /// every other restatement test in this file uses text someone wrote to
    /// make a point.
    fn incident_08_14() -> Vec<GrowthActionRow> {
        [
            (
                "Instrument missing conversion funnel events to understand why 95% bounce without \
                 action",
                "No conversion events are being recorded, so the funnel cannot be diagnosed. Add \
                 events for search, category browse and event detail views.",
            ),
            (
                "Add structured data (schema.org Event + FAQPage) to event detail pages to enable \
                 answer-engine visibility",
                "Event detail pages carry no structured data, so answer engines cannot read them.",
            ),
            (
                "Rewrite the homepage (/) to reduce 13-pageview entry bounce and funnel users to \
                 category or search",
                "The homepage does not send entering users anywhere. Give it category and search \
                 entry points.",
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (title, recommendation))| {
            let mut row = grocery_board_row();
            row.id = format!("i{i}");
            row.title = title.into();
            row.recommendation = recommendation.into();
            row
        })
        .collect()
    }

    /// REGRESSION, and the one that matters most. The guard shipped calibrated
    /// at `RESTATEMENT_TITLE_OVERLAP = 0.8` and `RESTATEMENT_OVERLAP = 0.6`,
    /// which the synthetic grocery fixture above clears at 0.692 — so the suite
    /// was green while the guard caught NOTHING from the incident it cites as
    /// its reason for existing. This pair scores 0.449 on full text and 0.600
    /// on titles: under the old title floor, over the new one. Restore 0.8 and
    /// this test fails, which is the only thing standing between the guard and
    /// being decorative again.
    #[test]
    fn the_reword_that_caused_the_incident_is_caught() {
        let board = incident_08_14();
        let hit = restates(
            "Instrument missing conversion funnel events to diagnose the 99% bounce and sub-1% \
             CTA engagement",
            "Conversion events are still not recorded, so the 99% bounce cannot be explained. \
             Instrument search, category and detail-view events.",
            &board,
        )
        .expect("the funnel reword restates the 2026-08-14 funnel action");
        assert_eq!(hit.id, "i0");
    }

    /// The honest limit, pinned so nobody claims more for this function than it
    /// delivers. The homepage pair IS the same advice, and lexical overlap
    /// cannot see it: 0.173 on full text, 0.261 on titles, against a genuine
    /// non-restatement ("Expand the coupon-codes post") that scores 0.444. Any
    /// threshold low enough to catch this drops that. The board in the
    /// generation prompt is what addresses semantic rewords; this test exists
    /// so that a future reader finds the boundary written down rather than
    /// assuming the guard covers it.
    #[test]
    fn a_semantic_reword_is_beyond_what_token_overlap_can_see() {
        let board = incident_08_14();
        assert!(
            restates(
                "Rewrite the homepage to drive search and direct traffic into event discovery, \
                 not a single event detail page",
                "Entering users land on one event and leave. Route them into search and category \
                 browse instead.",
                &board,
            )
            .is_none(),
            "if this starts passing, re-check the coupon-codes negative below before celebrating"
        );
    }

    /// The guard is the one change that can silently withhold advice, so it
    /// must not swallow advice that merely shares a vocabulary with the board.
    #[test]
    fn genuinely_different_advice_is_not_a_restatement() {
        let board = vec![grocery_board_row()];
        // Same domain words (FAQ, FAQPage, schema, grocery, post), different page
        // and different change.
        assert!(restates(
            "Add an FAQ section to the pricing page",
            "Add FAQPage schema to the grocery post",
            &board
        )
        .is_none());
        // A different post entirely.
        assert!(restates(
            "Expand the coupon-codes post",
            "Expand the grocery-stores post",
            &board
        )
        .is_none());
        // Two words sharing one: any ratio over sets this small is noise, which
        // is what the token floors exist for.
        assert!(restates("Expand pricing", "", &board).is_none());
    }

    /// Pins the coupling between the open-board guard and the archive: the
    /// archive is the ONLY thing that hands an action's text back.
    #[tokio::test]
    async fn the_archive_is_what_releases_an_actions_text() {
        let pool = pool().await;
        let row = upsert_suggested(
            &pool,
            "p1",
            &seed(
                "Expand the Canadian grocery stores post",
                "Expand and interlink the /blog/canadian-grocery-stores post with an FAQ section \
                 and schema.org FAQPage markup",
            ),
        )
        .await
        .unwrap();

        let title = "Grow the grocery-stores blog post";
        let recommendation = "Add an FAQ section and FAQPage structured data to \
                              /blog/canadian-grocery-stores and interlink it";
        let open = board(&pool, "p1").await.unwrap();
        assert!(restates(title, recommendation, &open).is_some());

        set_status(&pool, "p1", &row.id, STATUS_ARCHIVED, None)
            .await
            .unwrap();
        let after = board(&pool, "p1").await.unwrap();
        assert!(after.is_empty(), "an archived action is off the board");
        assert!(restates(title, recommendation, &after).is_none());
    }

    #[tokio::test]
    async fn the_board_is_every_action_that_is_not_archived_or_superseded() {
        let pool = pool().await;
        for &status in STATUSES {
            let row = upsert_suggested(&pool, "p1", &seed(status, "r"))
                .await
                .unwrap();
            set_status(&pool, "p1", &row.id, status, None)
                .await
                .unwrap();
        }
        let titles: Vec<String> = board(&pool, "p1")
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.title)
            .collect();
        assert!(!titles.contains(&STATUS_ARCHIVED.to_string()));
        assert!(!titles.contains(&STATUS_SUPERSEDED.to_string()));
        for status in [
            STATUS_SUGGESTED,
            STATUS_IN_PROGRESS,
            STATUS_DISMISSED,
            STATUS_DONE,
            STATUS_VERIFIED,
            STATUS_MEASURING,
            STATUS_JUDGED,
        ] {
            assert!(titles.contains(&status.to_string()), "{status} missing");
        }
        // Newest first: uuid v7 ids are time-ordered, so the last seeded row
        // that is still on the board leads.
        assert_eq!(titles.first().map(String::as_str), Some(STATUS_JUDGED));
    }

    /// REGRESSION. `board` was `LIMIT 20`, and `board` is BOTH what the prompt
    /// is shown and what `restates` is checked against. On a project with more
    /// than twenty open actions the oldest fell out of the check as well as out
    /// of the prompt, so the duplication guard went blind on exactly the
    /// long-lived projects with the most history to duplicate. The check now
    /// sees everything; only the prompt text is windowed.
    #[tokio::test]
    async fn the_guard_sees_the_whole_board_even_when_the_prompt_cannot() {
        let pool = pool().await;
        for i in 0..(BOARD_PROMPT_ROWS + 5) {
            upsert_suggested(&pool, "p1", &seed(&format!("action number {i}"), "r"))
                .await
                .unwrap();
        }
        let rows = board(&pool, "p1").await.unwrap();
        assert_eq!(
            rows.len(),
            BOARD_PROMPT_ROWS + 5,
            "the restatement check must see every open action"
        );

        let text = render_board(&rows).unwrap();
        assert_eq!(
            text.lines().filter(|l| l.starts_with("- ")).count(),
            BOARD_PROMPT_ROWS,
            "the prompt stays windowed"
        );
        // The heading reports the true total, not the windowed one, so the model
        // is never told the board is smaller than it is.
        assert!(
            text.contains(&format!("({})", BOARD_PROMPT_ROWS + 5)),
            "{text}"
        );
        // Newest first: the oldest action is the one the prompt drops.
        assert!(!text.contains("\"action number 0\""), "{text}");
    }

    /// REGRESSION. `UNIQUE(project_id, fingerprint)` means re-proposed text
    /// cannot become a second row, and the upsert would only update a
    /// `suggested` one — so re-proposing an archived action inserted nothing,
    /// updated nothing, and returned the archived row. The caller counted a
    /// success and the card never appeared. This module's own docs promise
    /// archiving is what releases the text for re-proposal; before this it was
    /// what buried it.
    #[tokio::test]
    async fn re_proposing_an_archived_action_puts_it_back_on_the_board() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "r1"))
            .await
            .unwrap();
        set_status(&pool, "p1", &row.id, STATUS_DISMISSED, None)
            .await
            .unwrap();
        set_status(&pool, "p1", &row.id, STATUS_ARCHIVED, None)
            .await
            .unwrap();
        assert!(board(&pool, "p1").await.unwrap().is_empty());

        let again = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "r1"))
            .await
            .unwrap();
        assert_eq!(
            again.id, row.id,
            "the fingerprint is unique, so it is one row"
        );
        assert_eq!(again.status, STATUS_SUGGESTED);
        assert_eq!(board(&pool, "p1").await.unwrap().len(), 1);
    }

    /// The limit on that resurrection. A measured action owns outcome rows and
    /// a frozen baseline pivot, so putting it back on the board would re-open a
    /// finished experiment with its verdict attached. It stays archived, and
    /// the caller is left able to see that it did.
    #[tokio::test]
    async fn re_proposing_a_measured_archived_action_leaves_it_archived() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "r1"))
            .await
            .unwrap();
        record_verification(
            &pool,
            "p1",
            &row.id,
            VerificationEvidence::new(VERIFIED_BY_GIT, "2026-08-12T00:00:00Z"),
        )
        .await
        .unwrap();
        set_status(&pool, "p1", &row.id, STATUS_ARCHIVED, None)
            .await
            .unwrap();

        let again = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "r1"))
            .await
            .unwrap();
        assert_eq!(again.status, STATUS_ARCHIVED);
        assert!(board(&pool, "p1").await.unwrap().is_empty());
    }

    #[test]
    fn the_board_render_names_status_target_and_forbids_restating() {
        let mut row = grocery_board_row();
        row.target_metric = Some("bounce_rate".into());
        row.target_dir = Some("down".into());
        let text = render_board(std::slice::from_ref(&row)).unwrap();
        assert!(
            text.contains("Expand the Canadian grocery stores post"),
            "{text}"
        );
        assert!(text.contains("being measured"), "{text}");
        assert!(text.contains("bounce_rate"), "{text}");
        assert!(text.contains("down"), "{text}");
        assert!(text.contains("Do NOT restate"), "{text}");
        assert!(render_board(&[]).is_none());
    }

    /// REGRESSION for the archive: filing a card away must not destroy the data
    /// point it exists to keep. `learnable_outcomes` never filtered on status,
    /// and this test is what stops a future "tidy up the learning query" from
    /// adding that filter.
    #[tokio::test]
    async fn archiving_keeps_the_action_as_a_learning_data_point() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("Add FAQ schema", "r1"))
            .await
            .unwrap();
        record_verification(
            &pool,
            "p1",
            &row.id,
            VerificationEvidence::new(VERIFIED_BY_GIT, "2026-08-12T00:00:00Z"),
        )
        .await
        .unwrap();
        write_outcome(&pool, &row.id, 28, "helped", Some(0.34)).await;
        set_status(&pool, "p1", &row.id, STATUS_ARCHIVED, None)
            .await
            .unwrap();

        let rows = learnable_outcomes(&pool, "p1", 10).await.unwrap();
        assert_eq!(rows.len(), 1, "an archived action still teaches");
        assert!(render_learning(&rows).unwrap().contains("Add FAQ schema"));
        assert_eq!(
            list_for_project(&pool, "p1").await.unwrap().len(),
            1,
            "archiving is not deletion"
        );
    }

    /// REGRESSION. `pending_measurement` used to read `status IN
    /// ('verified','measuring')` only, so archiving an action mid-window
    /// dropped it out of the sweep and its remaining windows were never
    /// written — the archive quietly destroying the result it was supposed to
    /// preserve.
    #[tokio::test]
    async fn an_archived_action_still_owed_a_window_is_still_measured() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("a", "r"))
            .await
            .unwrap();
        set_status(
            &pool,
            "p1",
            &row.id,
            STATUS_DONE,
            Some((TargetMetric::Sessions, TargetDir::Up)),
        )
        .await
        .unwrap();
        record_verification(
            &pool,
            "p1",
            &row.id,
            VerificationEvidence::new(VERIFIED_BY_GIT, "2026-08-12T00:00:00Z"),
        )
        .await
        .unwrap();
        set_status(&pool, "p1", &row.id, STATUS_ARCHIVED, None)
            .await
            .unwrap();

        for days in [7, 14] {
            write_outcome(&pool, &row.id, days, "helped", Some(0.1)).await;
        }
        let pending = pending_measurement(&pool).await.unwrap();
        assert_eq!(
            pending.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec![row.id.as_str()],
            "a window is still owed, so it is still measured"
        );

        write_outcome(&pool, &row.id, 28, "helped", Some(0.1)).await;
        assert!(
            pending_measurement(&pool).await.unwrap().is_empty(),
            "nothing is owed once every window is written"
        );
    }

    /// Fails before `archived` joined `STATUSES`: `set_status` bails on an
    /// unknown status, so the archive route had nothing to write.
    #[tokio::test]
    async fn archived_is_a_known_status() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("t", "r"))
            .await
            .unwrap();
        let updated = set_status(&pool, "p1", &row.id, STATUS_ARCHIVED, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.status, STATUS_ARCHIVED);
    }

    // ── Review = fresh reassessment (phase 1) ────────────────────────────────

    /// A moment after every row a test seeds: what a review starting "now"
    /// would use as its boundary.
    fn later() -> String {
        (chrono::Utc::now() + chrono::Duration::seconds(5)).to_rfc3339()
    }

    async fn status_of(pool: &Pool<Sqlite>, id: &str) -> String {
        get(pool, "p1", id).await.unwrap().unwrap().status
    }

    /// The guard, against every state a row can be in. Only a plain
    /// suggestion nobody touched is replaced; everything the owner acted on,
    /// everything the outcome loop has a stake in, and everything refused
    /// survives a review untouched.
    #[tokio::test]
    async fn supersede_untouched_moves_only_plain_suggestions() {
        let pool = pool().await;
        let plain = upsert_suggested(&pool, "p1", &seed("plain", "r0"))
            .await
            .unwrap();

        // Every other status, set the way the app sets it.
        let mut protected = Vec::new();
        for status in [
            STATUS_IN_PROGRESS,
            STATUS_DISMISSED,
            STATUS_DONE,
            STATUS_VERIFIED,
            STATUS_MEASURING,
            STATUS_JUDGED,
            STATUS_ARCHIVED,
        ] {
            let row = upsert_suggested(&pool, "p1", &seed(status, &format!("r-{status}")))
                .await
                .unwrap();
            set_status(&pool, "p1", &row.id, status, None)
                .await
                .unwrap();
            protected.push((row.id, status.to_string()));
        }
        // The Steward's dismissal is a dismissal too.
        let shipped = upsert_suggested(&pool, "p1", &seed("shipped", "r-shipped"))
            .await
            .unwrap();
        dismiss_as_already_present(&pool, "p1", &shipped.id)
            .await
            .unwrap();
        protected.push((shipped.id, STATUS_DISMISSED.to_string()));

        // Started, then moved back to `suggested` by hand: `started_at` is
        // what protects it, not the status.
        let started = upsert_suggested(&pool, "p1", &seed("started", "r-started"))
            .await
            .unwrap();
        set_status(&pool, "p1", &started.id, STATUS_IN_PROGRESS, None)
            .await
            .unwrap();
        set_status(&pool, "p1", &started.id, STATUS_SUGGESTED, None)
            .await
            .unwrap();
        protected.push((started.id, STATUS_SUGGESTED.to_string()));

        // Another project's untouched suggestion is not this review's to replace.
        let elsewhere = upsert_suggested(&pool, "p2", &seed("elsewhere", "r-p2"))
            .await
            .unwrap();

        let before = later();
        let moved = supersede_untouched(&pool, "p1", "review-1", &before)
            .await
            .unwrap();
        assert_eq!(
            moved.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec![plain.id.as_str()],
            "only the plain suggestion is replaced"
        );
        let row = get(&pool, "p1", &plain.id).await.unwrap().unwrap();
        assert_eq!(row.status, STATUS_SUPERSEDED);
        assert_eq!(row.superseded_by.as_deref(), Some("review-1"));
        assert!(row.superseded_at.is_some());
        for (id, status) in &protected {
            assert_eq!(&status_of(&pool, id).await, status, "{status} must survive");
        }
        assert_eq!(
            get(&pool, "p2", &elsewhere.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            STATUS_SUGGESTED
        );
        // Nothing is deleted.
        assert_eq!(list_for_project(&pool, "p1").await.unwrap().len(), 10);
    }

    /// The outcome loop's half of the guard, pinned on rows that are
    /// `suggested` by status but carry a pivot, a baseline or a verdict — the
    /// shapes a reopen or a manual status flip can leave behind.
    #[tokio::test]
    async fn superseding_never_touches_a_row_with_verified_at_or_a_baseline() {
        let pool = pool().await;
        let pivot = upsert_suggested(&pool, "p1", &seed("pivot", "r1"))
            .await
            .unwrap();
        let frozen = upsert_suggested(&pool, "p1", &seed("frozen", "r2"))
            .await
            .unwrap();
        let judged = upsert_suggested(&pool, "p1", &seed("judged", "r3"))
            .await
            .unwrap();
        sqlx::query("UPDATE growth_actions SET verified_at = '2026-08-12T00:00:00Z' WHERE id = ?1")
            .bind(&pivot.id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE growth_actions SET baseline_json = '{}' WHERE id = ?1")
            .bind(&frozen.id)
            .execute(&pool)
            .await
            .unwrap();
        write_outcome(&pool, &judged.id, 7, "inconclusive", None).await;
        for id in [&pivot.id, &frozen.id, &judged.id] {
            assert_eq!(status_of(&pool, id).await, STATUS_SUGGESTED);
        }

        let moved = supersede_untouched(&pool, "p1", "review-1", &later())
            .await
            .unwrap();
        assert!(moved.is_empty(), "{moved:?}");
        for id in [&pivot.id, &frozen.id, &judged.id] {
            assert_eq!(status_of(&pool, id).await, STATUS_SUGGESTED);
        }
    }

    /// A suggestion made after the review began is not one it may replace —
    /// the boundary is the review's own start.
    #[tokio::test]
    async fn a_suggestion_newer_than_the_review_is_not_replaced() {
        let pool = pool().await;
        let before = (chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339();
        let row = upsert_suggested(&pool, "p1", &seed("fresh", "r"))
            .await
            .unwrap();
        assert!(supersede_untouched(&pool, "p1", "review-1", &before)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(status_of(&pool, &row.id).await, STATUS_SUGGESTED);
    }

    /// `untouched` is what the review shows the model as "previously
    /// suggested" and what the panel counts for its confirmation. It has to
    /// name exactly the rows the supersede then moves, or the prompt, the
    /// count and the write would describe three different sets.
    #[tokio::test]
    async fn untouched_names_exactly_what_supersede_moves() {
        let pool = pool().await;
        for title in ["a", "b"] {
            upsert_suggested(&pool, "p1", &seed(title, title))
                .await
                .unwrap();
        }
        let started = upsert_suggested(&pool, "p1", &seed("c", "c"))
            .await
            .unwrap();
        set_status(&pool, "p1", &started.id, STATUS_IN_PROGRESS, None)
            .await
            .unwrap();
        let before = later();
        let mut listed: Vec<String> = untouched(&pool, "p1", &before)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let mut moved: Vec<String> = supersede_untouched(&pool, "p1", "review-1", &before)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        listed.sort();
        moved.sort();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed, moved);
        assert!(untouched(&pool, "p1", &before).await.unwrap().is_empty());
    }

    /// Fresh data can propose the same fix again, and it must come back as a
    /// fresh suggestion: new `created_at` (the window the verify strategies
    /// search for commits in), the new review's id, and no trace of having
    /// been replaced. Without the resurrection `UNIQUE(project_id,
    /// fingerprint)` would absorb it and the card would silently not appear.
    #[tokio::test]
    async fn a_superseded_action_can_be_re_proposed_with_a_fresh_created_at() {
        let pool = pool().await;
        let old = upsert_suggested(&pool, "p1", &seed("Rewrite the hero", "r1"))
            .await
            .unwrap();
        sqlx::query("UPDATE growth_actions SET created_at = '2026-08-21T11:13:00Z' WHERE id = ?1")
            .bind(&old.id)
            .execute(&pool)
            .await
            .unwrap();
        supersede_untouched(&pool, "p1", "review-1", &later())
            .await
            .unwrap();

        let swap = swap_in_review(
            &pool,
            "p1",
            "review-2",
            &later(),
            &[seed("Rewrite the hero", "r1")],
        )
        .await
        .unwrap();
        let again = &swap.rows[0];
        assert_eq!(again.id, old.id, "one piece of advice is one row");
        assert_eq!(again.status, STATUS_SUGGESTED);
        assert_eq!(again.review_id.as_deref(), Some("review-2"));
        assert_ne!(again.created_at, "2026-08-21T11:13:00Z");
        assert!(again.superseded_at.is_none());
        assert!(again.superseded_by.is_none());
    }

    /// The point of superseding, from the guard's side: a replaced suggestion
    /// is off the board, so a fresh reword of it is no longer a "restatement"
    /// of anything live.
    #[tokio::test]
    async fn board_excludes_superseded_rows_so_old_text_cannot_block_fresh_advice() {
        let pool = pool().await;
        upsert_suggested(
            &pool,
            "p1",
            &seed(
                "Expand the Canadian grocery stores post",
                "Expand and interlink the /blog/canadian-grocery-stores post with an FAQ section \
                 and schema.org FAQPage markup",
            ),
        )
        .await
        .unwrap();
        let title = "Grow the grocery-stores blog post";
        let recommendation = "Add an FAQ section and FAQPage structured data to \
                              /blog/canadian-grocery-stores and interlink it";
        assert!(restates(title, recommendation, &board(&pool, "p1").await.unwrap()).is_some());

        supersede_untouched(&pool, "p1", "review-1", &later())
            .await
            .unwrap();
        let open = board(&pool, "p1").await.unwrap();
        assert!(open.is_empty(), "a superseded row is off the board");
        assert!(restates(title, recommendation, &open).is_none());
        assert_eq!(
            list_for_project(&pool, "p1").await.unwrap().len(),
            1,
            "superseding is not deletion"
        );
    }

    /// The swap is all-or-nothing, and it refuses to replace advice with
    /// nothing at all.
    #[tokio::test]
    async fn a_swap_replaces_and_mints_in_one_step_and_never_with_nothing() {
        let pool = pool().await;
        let stale = upsert_suggested(&pool, "p1", &seed("stale", "r-stale"))
            .await
            .unwrap();
        let started = upsert_suggested(&pool, "p1", &seed("started", "r-started"))
            .await
            .unwrap();
        set_status(&pool, "p1", &started.id, STATUS_IN_PROGRESS, None)
            .await
            .unwrap();

        assert!(swap_in_review(&pool, "p1", "review-0", &later(), &[])
            .await
            .is_err());
        assert_eq!(status_of(&pool, &stale.id).await, STATUS_SUGGESTED);

        let swap = swap_in_review(
            &pool,
            "p1",
            "review-1",
            &later(),
            &[seed("fresh", "r-fresh")],
        )
        .await
        .unwrap();
        assert_eq!(swap.superseded.len(), 1);
        assert_eq!(swap.superseded[0].id, stale.id);
        assert_eq!(swap.rows.len(), 1);
        assert_eq!(swap.rows[0].title, "fresh");
        assert_eq!(swap.rows[0].review_id.as_deref(), Some("review-1"));
        assert_eq!(status_of(&pool, &started.id).await, STATUS_IN_PROGRESS);
        let titles: Vec<String> = board(&pool, "p1")
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.title)
            .collect();
        assert_eq!(titles, vec!["fresh", "started"]);
    }

    /// Starting is recorded once, and survives every later move — it is what
    /// keeps a started action out of a review's reach.
    #[tokio::test]
    async fn starting_an_action_records_when_and_keeps_it() {
        let pool = pool().await;
        let row = upsert_suggested(&pool, "p1", &seed("t", "r"))
            .await
            .unwrap();
        assert!(row.started_at.is_none());
        let started = set_status(&pool, "p1", &row.id, STATUS_IN_PROGRESS, None)
            .await
            .unwrap()
            .unwrap();
        let first = started.started_at.clone().expect("started_at is stamped");
        let again = set_status(&pool, "p1", &row.id, STATUS_IN_PROGRESS, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.started_at.as_deref(), Some(first.as_str()));
        let done = set_status(
            &pool,
            "p1",
            &row.id,
            STATUS_DONE,
            Some((TargetMetric::Sessions, TargetDir::Up)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(done.started_at.as_deref(), Some(first.as_str()));
    }

    /// The owner's "no" and the Steward's "already shipped" are recorded
    /// apart, and the generator is told them apart.
    #[tokio::test]
    async fn steward_and_user_dismissals_are_distinguished() {
        let pool = pool().await;
        let refused = upsert_suggested(&pool, "p1", &seed("refused", "r1"))
            .await
            .unwrap();
        let shipped = upsert_suggested(&pool, "p1", &seed("shipped", "r2"))
            .await
            .unwrap();
        let refused = set_status(&pool, "p1", &refused.id, STATUS_DISMISSED, None)
            .await
            .unwrap()
            .unwrap();
        let shipped = dismiss_as_already_present(&pool, "p1", &shipped.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(refused.dismissed_reason.as_deref(), Some(DISMISSED_BY_USER));
        assert_eq!(
            shipped.dismissed_reason.as_deref(),
            Some(DISMISSED_ALREADY_PRESENT)
        );

        let text = render_board(&[refused.clone(), shipped.clone()]).unwrap();
        assert!(
            text.contains("\"refused\" (seo) — refused by the owner"),
            "{text}"
        );
        assert!(
            text.contains("\"shipped\" (seo) — already shipped"),
            "{text}"
        );

        // Filing a dismissed card away keeps who dismissed it; any other move
        // clears it.
        let archived = set_status(&pool, "p1", &refused.id, STATUS_ARCHIVED, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            archived.dismissed_reason.as_deref(),
            Some(DISMISSED_BY_USER)
        );
        let reopened = set_status(&pool, "p1", &shipped.id, STATUS_SUGGESTED, None)
            .await
            .unwrap()
            .unwrap();
        assert!(reopened.dismissed_reason.is_none());
    }

    #[test]
    fn previous_suggestions_render_as_replaceable_not_as_forbidden() {
        assert!(render_previous_suggestions(&[]).is_none());
        let mut row = grocery_board_row();
        row.status = STATUS_SUGGESTED.into();
        row.target_metric = Some("bounce_rate".into());
        row.target_dir = Some("down".into());
        let text = render_previous_suggestions(std::slice::from_ref(&row)).unwrap();
        assert!(
            text.contains("Expand the Canadian grocery stores post"),
            "{text}"
        );
        assert!(text.contains("REPLACES"), "{text}");
        assert!(text.contains("cite the fresh figures"), "{text}");
        assert!(text.contains("bounce_rate down"), "{text}");
        assert!(!text.contains("Do NOT restate"), "{text}");
    }

    /// The review record: written `running` at the start, finished with what
    /// it did, and only a finished one is reported as the last review.
    #[tokio::test]
    async fn a_review_record_is_opened_then_finished() {
        let pool = pool().await;
        assert!(last_finished_review(&pool, "p1").await.unwrap().is_none());
        let id = start_review_record(
            &pool,
            &ReviewStart {
                project_id: "p1",
                started_at: "2026-11-09T14:00:00+00:00",
                window_start: "2026-10-10T14:00:00+00:00",
                window_end: "2026-11-09T14:00:00+00:00",
                data_through: Some("2026-11-09T13:58:00.000Z"),
                drain_status: "drained",
                drain_detail: Some("pulled 12 new event(s)"),
            },
        )
        .await
        .unwrap();
        let running = get_review(&pool, &id).await.unwrap().unwrap();
        assert_eq!(running.outcome, REVIEW_RUNNING);
        assert!(
            last_finished_review(&pool, "p1").await.unwrap().is_none(),
            "a running review does not describe the board"
        );

        finish_review_record(
            &pool,
            &id,
            &ReviewFinish {
                outcome: REVIEW_OK.into(),
                superseded_count: 8,
                minted_count: 3,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let last = last_finished_review(&pool, "p1").await.unwrap().unwrap();
        assert_eq!(last.id, id);
        assert_eq!(last.outcome, REVIEW_OK);
        assert_eq!(last.superseded_count, 8);
        assert_eq!(last.minted_count, 3);
        assert_eq!(
            last.data_through.as_deref(),
            Some("2026-11-09T13:58:00.000Z")
        );
        assert!(last.finished_at.is_some());
        assert!(last.diagnosis_json.is_none(), "nothing stored yet");
        set_review_diagnosis(&pool, &id, r#"{"version":1}"#)
            .await
            .unwrap();
        assert_eq!(
            get_review(&pool, &id)
                .await
                .unwrap()
                .unwrap()
                .diagnosis_json
                .as_deref(),
            Some(r#"{"version":1}"#)
        );
    }

    /// An install whose `growth_actions` predates the review columns gets them
    /// on boot, and the row type reads it.
    #[tokio::test]
    async fn apply_schema_adds_the_review_columns_on_an_old_table() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE growth_actions (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, fingerprint TEXT NOT NULL,
                title TEXT NOT NULL, recommendation TEXT NOT NULL, category TEXT,
                artifact_kind TEXT, artifact TEXT, target_metric TEXT, target_dir TEXT,
                baseline_json TEXT, status TEXT NOT NULL, verified_by TEXT, verified_at TEXT,
                verified_commit TEXT, verified_detail TEXT, created_at TEXT NOT NULL,
                UNIQUE(project_id, fingerprint)
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO growth_actions
             (id, project_id, fingerprint, title, recommendation, status, created_at)
             VALUES ('act-1','p1','fp-1','Add FAQ','Ship FAQ schema','suggested',
                     '2026-08-11T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        apply_growth_actions_schema(&pool).await.unwrap();
        apply_growth_actions_schema(&pool).await.unwrap();

        let rows = list_for_project(&pool, "p1").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].review_id.is_none());
        assert!(rows[0].started_at.is_none());
        assert!(rows[0].dismissed_reason.is_none());
        // A legacy August row is exactly what a first review replaces.
        let moved = supersede_untouched(&pool, "p1", "review-1", &later())
            .await
            .unwrap();
        assert_eq!(moved.len(), 1);
    }

    async fn write_outcome(
        pool: &Pool<Sqlite>,
        action_id: &str,
        window_days: i64,
        verdict: &str,
        delta_pct: Option<f64>,
    ) {
        sqlx::query(
            "INSERT OR REPLACE INTO growth_action_outcomes
                (action_id, window_days, before_json, after_json, delta_pct, verdict,
                 rationale, confounders, judged_at)
             VALUES (?1, ?2, '{}', '{}', ?3, ?4, 'fixture rationale', NULL,
                     '2026-09-10T00:00:00Z')",
        )
        .bind(action_id)
        .bind(window_days)
        .bind(delta_pct)
        .bind(verdict)
        .execute(pool)
        .await
        .unwrap();
    }
}
