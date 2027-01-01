/**
 * Decision Inbox — shared types (Lane L4).
 *
 * These mirror Lane L1's ACTUAL wire format, field for field. Source of truth:
 *   crates/goose-server/src/routes/decisions.rs  (handlers + envelopes)
 *   crates/goose/src/decisions.rs                (Decision/InboxSummary/HistoryItem)
 *   crates/goose-server/src/verification/digest.rs (L2 evidence digest)
 *
 * Serde reality check (verified against the Rust derives):
 *  - `Decision`, `InboxSummary`, `OpenDecisionItem`, `HistoryItem` derive
 *    Serialize with NO rename_all → snake_case on the wire
 *    (decisions.rs:97-116, 378-392, 451-459).
 *  - The envelopes (`InboxResponse`, `AnswerResponse`, `HistoryResponse`) and
 *    the answer REQUEST are rename_all = "camelCase"
 *    (routes/decisions.rs:46-85) — so the POST body uses choiceId/inputText
 *    and the answer response uses effectError.
 *
 * Plain-language rules (the owner's amendments):
 *  - `headline` comes verbatim from the daemon (A1). `detail` is technical and
 *    renders only under "Technical details" (U1); the body's cause sentence is
 *    `summary`, or a local classifier over kind + payload when that is absent.
 *  - ALL decision text is untrusted (S2): rendered as React text nodes only —
 *    no markdown pipeline, no auto-linking, no dangerouslySetInnerHTML.
 */

/** Decision kinds (decisions.rs kind vocabulary; escalate.rs:109-127).
 *  'session_gate' (S3, #429): a supervised terminal Claude Code session is
 *  blocked on a can_use_tool permission gate; payload carries
 *  {question, target_session_id, pty_session_id, request_id, tool_name,
 *   input, tool_use_id, options}. */
export type DecisionKind =
  | 'approve_review'
  | 'choice'
  | 'unblock'
  | 'risk_gate'
  | 'automation_proposal'
  | 'enrichment_proposal'
  | 'project_intel_proposal'
  | 'file_to_project'
  | 'tool_approval'
  | 'session_gate'
  | 'council_action'
  | 'malformed'
  // Kinds the daemon files that the UI did not know (U4, decisions.rs:1650-1670).
  | 'model_upgrade'
  | 'config_change_proposal'
  | 'person_merge_proposal'
  | 'person_delete_proposal'
  | 'capability_gap'
  | 'regression_proposal';

/** One selectable option (decisions.rs:71-74 — {id, label} only). */
export interface ChoiceOption {
  id: string;
  label: string;
}

/**
 * A decision row exactly as serialized by the daemon (decisions.rs:97-116,
 * snake_case). Open-list items additionally carry `goal_title`
 * (decisions.rs:388-392, flattened join).
 */
export interface Decision {
  id: string;
  /** Real kinds in DecisionKind; tolerate future additions. */
  kind: DecisionKind | (string & {});
  goal_id: string | null;
  project_id: string | null;
  /** 1 = the agent's policy may auto-answer; 2 = requires the user. */
  tier: number;
  /** Plain-language outcome statement (A1). Rendered as the item title. */
  headline: string;
  /** Technical detail: why blocked, attribution, evidence refs (verbatim). */
  detail: string;
  /** Kind-typed payload (decisions.rs:29-93). Untrusted; read via helpers. */
  payload: Record<string, unknown> | null;
  rank: number | null;
  /** 'open' | 'answered' | ... */
  status: string;
  /** List items only: approving this starts an independent review (202)
   *  instead of answering. Absent or false: a plain approval. */
  approveStartsReview?: boolean;
  answer: string | null;
  answer_note: string | null;
  answer_choice_id: string | null;
  answer_input: string | null;
  acted_by: string | null;
  created_at: string;
  resolved_at: string | null;
  /** Joined goal title — present on GET /api/decisions items only. */
  goal_title?: string | null;
  /** A verdict PROPOSED on a channel that cannot authenticate (D29). The
   *  decision is still open; this is the one-tap offer, never a resolution.
   *  Absent when nothing is staged or the staging expired. */
  staged_answer?: StagedAnswer | null;
  /** Plain-language cause, at most two sentences (daemon lane D2). Optional:
   *  daemons older than the inbox redesign never send it, and the UI then
   *  derives the cause locally from kind + payload (`plainCause`). */
  summary?: string | null;
  /** One consequence sentence per answer id (daemon lane D4), e.g.
   *  `{ approve: "Wakes the goal…" }`. Optional; the UI falls back to its own
   *  per-kind table (`decisionPlan`). */
  effects?: Record<string, string> | null;
  /** Whether a reject ends the goal for good: a security fix in review is then
   *  declined, not sent back. The daemon refuses such a reject (422) unless
   *  the answer carries `end_goal`. Optional: older daemons never send it. */
  reject_ends_goal?: boolean | null;
  /** The machine-readable layer shown only under "Technical details"
   *  (daemon lane D2). Optional; the fallback is `detail` plus the row's ids. */
  technical?: DecisionTechnical | null;
}

/** Raw diagnostic layer of a decision — never rendered in the body (R3). */
export interface DecisionTechnical {
  detail?: string | null;
  /** Either a label→id map or a list of labelled ids. */
  ids?: Record<string, string> | Array<{ label: string; value: string }> | null;
  last_error?: string | null;
}

/** A windowed, agent-only handled count (daemon lane D3). */
export interface HandledWindow {
  count: number;
  /** RFC3339 start of the window, e.g. local 9 PM or the last inbox view. */
  since: string;
}

/**
 * A verdict spoken but not committed (decisions.rs StagedAnswer, snake_case).
 *
 * NIST SP 800-63B-4 §3.2.3.2 forbids voice as a biometric comparison, so the
 * microphone can only propose: the daemon stores what was said against the
 * still-open decision and the answer happens when the user taps Commit here.
 * The tap IS the authentication (possession of the unlocked device), which is
 * why committing goes through the ordinary answer route with the ordinary
 * actor and tier gates — nothing about this row is privileged.
 */
export interface StagedAnswer {
  /** 'approve' | 'reject' — the verdict that will be committed verbatim. */
  answer: string;
  /** Anything said alongside it, verbatim (S2). */
  note: string | null;
  /** RFC3339 UTC — drives the "2m ago" label and the 30-minute expiry. */
  staged_at: string;
  /** The channel that proposed it, e.g. 'voice'. Not an authority claim. */
  staged_via: string;
}

/** Summary envelope beside the open list (decisions.rs:378-384). */
export interface InboxSummary {
  total_pending: number;
  handled_count: number;
  goals_in_flight: number;
  /** Goals parked `needs_human_attention` (wave-1 item 1). */
  goals_needing_attention: number;
  oldest_pending_at: string | null;
  /** Absent on daemons older than the inbox redesign. */
  handled?: HandledWindow | null;
}

/** A goal parked for the user (`needs_human_attention`) — its own Inbox
 *  bucket; before wave 1 the flag only hid the goal from every list. */
export interface AttentionGoal {
  id: string;
  title: string;
  project_id: string | null;
  state_binding: string;
  reason: string | null;
  updated_at: string;
}

/** UI-side flattening of GET /api/decisions (routes/decisions.rs:46-51). */
export interface DecisionsResponse {
  /** Ranked, server-ordered (top 10 unless ?all=1). Render as given. */
  decisions: Decision[];
  total_pending: number;
  handled_count: number;
  goals_in_flight: number;
  goals_needing_attention: number;
  attention_goals: AttentionGoal[];
  oldest_pending_at: string | null;
  /** Windowed agent-only handled count; absent on older daemons (then the UI
   *  says "N handled" from `handled_count` and never names a window). */
  handled?: HandledWindow | null;
  /** The latest independent review per open approve_review decision, so a
   *  running review survives a reload. Absent on older daemons. */
  owner_reviews?: OwnerReviewView[];
}

// 'edit' = approve-with-edits: an acceptance that carries the user's revised
// draft in input_text (the original is in payload.draft). The daemon stores it
// as answer='edit' and learns the draft→revision delta (edit-as-training,
// crates/goose/src/decision_inbox/learn.rs).
export type AnswerKind = 'approve' | 'reject' | 'choice' | 'input' | 'edit';

/**
 * UI-side answer body. The client maps to the wire's camelCase
 * (choiceId/inputText/endGoal — `AnswerRequest` in routes/decisions.rs).
 */
export interface AnswerBody {
  answer: AnswerKind;
  note?: string;
  choice_id?: string;
  input_text?: string;
  /** The user was asked and agreed that this reject ends the goal for good
   *  (`Decision.reject_ends_goal`). Never set it without asking first. */
  end_goal?: boolean;
}

/** POST answer result (routes/decisions.rs:62-71; effectError → effect_error). */
/**
 * What answering returned (POST /api/decisions/{id}/answer, by status):
 *   200 `answered` — the answer committed (the decision is resolved);
 *   202 `review`   — approving started (or found running) a paid independent
 *                    review; the decision is STILL OPEN and nothing landed;
 *   422 `refused`  — refused with the daemon's reason; still open.
 * 409 (resolved elsewhere / conflict) throws DecisionConflictError instead.
 */
export type AnswerOutcome =
  | {
    kind: 'answered';
    decision: Decision;
    /** What the gated effect did, e.g. "goal approved: Review → Complete". */
    effect: string | null;
    /** Answer committed but the effect failed (also audit-logged). */
    effect_error: string | null;
  }
  /** `review` is null when the 202 carried no usable review: fetch it. */
  | { kind: 'review'; decision: Decision | null; effect: string | null; effect_error: null; review: OwnerReviewView | null }
  | { kind: 'refused'; decision: Decision | null; reason: string | null };

export type OwnerReviewState =
  | 'pending' | 'running' | 'approved' | 'not_approved' | 'uncertain' | 'failed' | 'cancelled' | 'interrupted';
export type OwnerReviewOutcome =
  | 'approved' | 'request_changes' | 'uncertain' | 'unreachable' | 'budget' | 'diff_too_large' | 'refused'
  | 'timeout' | 'candidate_changed' | 'verification_changed' | 'landing_refused' | 'recovery_required'
  | 'owner_rejected' | 'abandoned' | 'restart';

/**
 * The independent review that approving a goal starts (approve-then-review;
 * the server's OwnerReviewView, camelCase as sent). One per job; the inbox
 * lists the latest job per open approve_review decision (`ownerReviews`).
 */
export interface OwnerReviewView {
  jobId: string;
  decisionId: string;
  goalId: string | null;
  state: OwnerReviewState;
  outcome: OwnerReviewOutcome | null;
  /** The reviewer's (or the system's) reason, <= 600 chars, plain text. */
  reason: string | null;
  /** Up to 10 findings, each <= 400 chars, plain text. */
  findings: string[];
  candidateHead: string | null;
  trunkHead: string | null;
  createdAt: string | null;
  startedAt: string | null;
  finishedAt: string | null;
  elapsedSecs: number | null;
  /** An UPPER BOUND on how long it may run — a limit, not an estimate. */
  timeLimitSecs: number | null;
  currentReviewer: string | null;
  spentUsd: number | null;
  heldUsd: number | null;
  commitSpentUsd: number | null;
  reviewsOfThisCommit: number;
  maxReviewsPerCommit: number;
  canReviewAgain: boolean;
  /** Why another review of this commit is ruled out, when the commit itself
   *  rules it out (the server refuses one): the reviewer asked for changes,
   *  or the commit is at its review cap. */
  reviewAgainBlocked: 'changes_requested' | 'cap_reached' | null;
  /** What stopping it means (e.g. money already spent is not refunded). */
  cancelNote: string | null;
}

/** pending/running: the review is still working. */
/** Whether approving THIS decision starts the paid independent review (the
 *  server says so per list item: an open approval of a native goal). Any
 *  other approval, including a goal the server lands directly, is a plain
 *  answer. */
export function approveStartsReview(d: Pick<Decision, 'kind' | 'approveStartsReview'> | null | undefined): boolean {
  return !!d && d.kind === 'approve_review' && d.approveStartsReview === true;
}

export function reviewIsActive(r: OwnerReviewView | null | undefined): boolean {
  return !!r && (r.state === 'pending' || r.state === 'running');
}
/** A review that ended without approving (including one stopped) — its
 *  reason goes on the card and a new one is gated on `canReviewAgain`. */
export function reviewDidNotApprove(r: OwnerReviewView | null | undefined): boolean {
  return !!r && (r.state === 'not_approved' || r.state === 'uncertain' || r.state === 'failed' || r.state === 'interrupted' || r.state === 'cancelled');
}

/** History row: audit join + flattened decision (decisions.rs:451-459). */
export interface HistoryItem extends Decision {
  seq: number;
  outcome: string;
  audit_acted_by: string;
  audit_created_at: string;
}

/** GET /api/decisions/history (routes/decisions.rs:79-85; nextBefore mapped). */
export interface DecisionHistoryResponse {
  items: HistoryItem[];
  next_before: number | null;
}

// ── L2 evidence digest (verification/digest.rs:24-107, snake_case) ──────────
// Reached via the goal card: GET /api/projects/{pid}/cards/{gid} →
// metadataJson.dispatch_evidence.verdict.evidence_digest — the single
// canonical evidence record (#466/#458); metadataJson.verification remains a
// read-only legacy fallback for goals verified before the consolidation.
// (CardResponse is camelCase, routes/cards.rs:57-73; the record itself is
// snake_case.)

export interface ChecksSummary {
  passed_count: number;
  total_count: number;
  tests_run?: number | null;
  /** Server-built one-liner, e.g. "All 4 automated checks passed (412 tests)". */
  one_line: string;
}

export interface Costs {
  /** Dollars first; null when no token rate is configured (note explains). */
  cost_usd: number | null;
  accumulated_total_tokens?: number | null;
  worker_session_id?: string | null;
  attempt_count: number;
  note?: string | null;
}

export interface DigestCheck {
  type: string;
  summary: string;
  status: 'pass' | 'fail' | 'error';
  output_excerpt: string;
}

export interface PerFileDiff {
  path: string;
  insertions: number;
  deletions: number;
}

export interface DiffSummary {
  files_changed: number;
  insertions: number;
  deletions: number;
  per_file: PerFileDiff[];
}

export interface VerifierDetail {
  status: 'pass' | 'fail' | 'uncertain';
  rationale: string;
  model: string;
  degraded_reason?: string | null;
}

/// The independent cross-family review that runs after the typed checks pass.
/// Server shape: crates/goose-server/src/verification/digest.rs.
export interface IndependentReviewDetail {
  decision: 'passed' | 'rejected' | 'blocked' | 'escalated' | 'unavailable' | 'skipped' | 'disabled';
  mode: 'code' | 'rubric';
  one_line: string;
  reviewer: string;
  reviewer_family: string;
  worker_family: string;
  cross_family: boolean;
  source: string;
  lenses: string[];
  checked: string;
  findings: string[];
  estimated_cost_usd?: number | null;
  reason?: string | null;
}

export interface EvidenceDigestData {
  version: number;
  goal_id: string;
  goal_title: string;
  // Summary layer (rendered first — A3)
  checks_summary: ChecksSummary;
  verifier_summary: string;
  costs: Costs;
  // Detail layer
  checks: DigestCheck[];
  diff: DiffSummary;
  out_of_path_files: string[];
  verifier: VerifierDetail;
  independent_review?: IndependentReviewDetail | null;
  started_at: string;
  finished_at: string;
}

// ── Dispatch evidence (deterministic proof-of-work, goal_engine::GoalEvidence) ─
// Reached via the goal card: GET /api/projects/{pid}/cards/{gid} →
// metadataJson.dispatch_evidence. Captured at completion for external-CLI goals
// (commit SHAs, diffstat, push target, worker summary) — zero LLM, always
// present for a worktree dispatch even when the L2 digest is absent.
// Source of truth: crates/goose/src/agents/platform_extensions/goal_engine.rs.

export interface DispatchEvidenceData {
  worktree_path: string;
  baseline_commit: string;
  head_commit?: string | null;
  /** "<short-sha> <subject>", newest first. */
  commits: string[];
  /** git diff --stat baseline..HEAD (truncated). */
  diffstat: string;
  files_changed: number;
  insertions: number;
  deletions: number;
  /** Remote ref the work was pushed to, or null (not pushed, the default). */
  push_target?: string | null;
  /** Tail of the worker's own stdout — its self-reported summary. */
  worker_summary: string;
}

// ── Payload helpers (typed reads of the untrusted payload) ──────────────────

/** Options for a choice decision (ChoicePayload.options, decisions.rs:77-84). */
export function choiceOptions(d: Decision): ChoiceOption[] {
  if (d.kind !== 'choice' || !d.payload) return [];
  const raw = (d.payload as { options?: unknown }).options;
  if (!Array.isArray(raw)) return [];
  return raw.filter(
    (o): o is ChoiceOption =>
      !!o && typeof (o as ChoiceOption).id === 'string' && typeof (o as ChoiceOption).label === 'string',
  );
}

/** Default option id for a choice decision (ChoicePayload.default). */
export function recommendedChoiceId(d: Decision): string | null {
  if (d.kind !== 'choice' || !d.payload) return null;
  const def = (d.payload as { default?: unknown }).default;
  return typeof def === 'string' ? def : null;
}

/**
 * The `check_approval` object riding a Tier-2 command-approval choice payload
 * (verification approval ladder). Fields are exactly as documented at the
 * call site — snake_case on the wire, `first_token` / `deny` optional.
 */
export interface CheckApprovalPayload {
  command: string;
  cwd: string;
  first_token?: string;
  reason: string;
  deny?: string;
  tier: string;
  project_id: string;
}

/**
 * A choice decision proposing a blocked verification-check command for the
 * user to rule on (`payload.proposal === 'check_approval'`). Returns null for
 * every other decision — ordinary choice cards (and every other kind) are
 * unaffected. Untrusted payload (S2): validated field by field, never trusted
 * wholesale.
 */
export function checkApprovalOf(d: Decision): CheckApprovalPayload | null {
  if (d.kind !== 'choice' || !d.payload) return null;
  const payload = d.payload as { proposal?: unknown; check_approval?: unknown };
  if (payload.proposal !== 'check_approval') return null;
  const ca = payload.check_approval;
  if (!ca || typeof ca !== 'object') return null;
  const c = ca as Record<string, unknown>;
  if (typeof c.command !== 'string') return null;
  return c as unknown as CheckApprovalPayload;
}

/**
 * The agent's original draft for an editable decision (payload.draft). Present
 * on draft-carrying kinds (e.g. automation_proposal); null otherwise. When
 * present, the item offers "approve with edits": the user revises this text and
 * accepts (answer='edit'), and the daemon learns the draft→revision delta
 * (edit-as-training, decision_inbox/learn.rs).
 */
export function draftText(d: Decision): string | null {
  if (!d.payload) return null;
  const raw = (d.payload as { draft?: unknown }).draft;
  return typeof raw === 'string' && raw.trim() ? raw : null;
}

/**
 * Plain-language record of a resolved decision for history rows. Verb mapping
 * from the answer enum only (approve|reject|choice|input — decisions.rs:27);
 * free text (note, option labels, input) is appended verbatim.
 */
export function resolutionText(d: Decision, agentName = 'your agent'): string {
  const verb =
    d.answer === 'approve' ? 'Approved'
    : d.answer === 'reject' ? 'Rejected'
    : d.answer === 'edit' ? 'Accepted with edits'
    : d.answer === 'choice' ? `Chose "${d.answer_choice_id ?? 'an option'}"`
    : d.answer === 'input' ? 'Answered with a written reply'
    : 'Resolved';
  const by =
    d.acted_by === 'henry-policy' ? ` by ${agentName}`
    : d.acted_by === 'system' ? ' automatically'
    : '';
  return d.answer_note ? `${verb}${by} — note: ${d.answer_note}` : `${verb}${by}`;
}

/**
 * Prefix `decisions_effects.rs`'s outbox drain writes on a decision_audit row
 * when its gated effect exhausted every retry (CASE A fix #4) — the marker
 * that makes a dead-lettered decision distinguishable from one whose effect
 * actually applied, since the decisions row itself still reads
 * status=answered/answer=approve either way.
 */
const EFFECT_DEAD_LETTER_PREFIX = 'effect_dead: ';

/**
 * The plain-language line for a history row whose answer was approved (or
 * otherwise resolved) but whose gated effect never took effect after every
 * retry — null for every ordinary row (the common case: the effect either
 * succeeded or there was nothing to apply). Reads a single `HistoryItem`'s
 * own `outcome`; a decision can appear as several history rows (one per
 * decision_audit entry) and this only fires on the dead-letter row itself.
 */
export function deadLetterText(item: HistoryItem): string | null {
  if (!item.outcome.startsWith(EFFECT_DEAD_LETTER_PREFIX)) return null;
  const detail = item.outcome.slice(EFFECT_DEAD_LETTER_PREFIX.length).trim();
  return detail
    ? `Approved, but this never took effect after every retry — ${detail}`
    : 'Approved, but this never took effect after every retry.';
}

/** The most of a 409 body the card will show: one or two sentences. */
export const CONFLICT_REASON_MAX = 280;

/**
 * The server's own reason for a 409, as plain text the card can show — or
 * null when there is nothing worth showing.
 *
 * The daemon answers a refused answer with `(StatusCode::CONFLICT, String)`
 * (routes/decisions.rs `scheduler_answer_error`), which axum sends as a
 * text/plain body: "Decision already resolved (status: answered)", or a gate's
 * refusal such as "This goal needs an independent review before it can land."
 * A JSON body with a `message`/`error`/`reason` string is read too, for any
 * other route that answers 409. Control characters are dropped, whitespace is
 * collapsed and the text is cut to `CONFLICT_REASON_MAX`. An HTML body (a
 * proxy's error page) is not a reason and yields null. The caller renders the
 * result as a React text node, never as markup.
 */
export function conflictReasonFrom(body: string | null | undefined): string | null {
  let text = (body ?? '').trim();
  if (!text) return null;
  if (text.startsWith('{')) {
    try {
      const parsed = JSON.parse(text) as Record<string, unknown>;
      const field = [parsed.message, parsed.error, parsed.reason].find(v => typeof v === 'string');
      text = typeof field === 'string' ? field.trim() : '';
    } catch { /* not JSON: keep the text */ }
  }
  if (/^<(?:!doctype|html|head|body|[a-z][\w-]*[\s>/])/i.test(text)) return null;
  return plainReason(text);
}

/** Bidirectional embedding/override/isolate controls and marks: a server
 *  string must not be able to reorder the text around it (LOW, review). */
// eslint-disable-next-line no-misleading-character-class
const BIDI_CONTROLS = /[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g;

/**
 * A server sentence made safe to show as plain text: control characters and
 * bidi controls dropped, whitespace collapsed, and cut to `max` user-visible
 * characters on a grapheme boundary (Intl.Segmenter where the engine has it,
 * code points otherwise), so an emoji or an accented letter is never split.
 * Null when nothing is left.
 */
export function plainReason(raw: string | null | undefined, max = CONFLICT_REASON_MAX): string | null {
  // eslint-disable-next-line no-control-regex
  const text = (raw ?? '').replace(BIDI_CONTROLS, '').replace(/[\u0000-\u001f\u007f]+/g, ' ').replace(/\s+/g, ' ').trim();
  if (!text) return null;
  const Segmenter = (Intl as unknown as { Segmenter?: new (l?: string, o?: { granularity: 'grapheme' }) => { segment(s: string): Iterable<{ segment: string }> } }).Segmenter;
  const graphemes = Segmenter ? Array.from(new Segmenter(undefined, { granularity: 'grapheme' }).segment(text), g => g.segment) : Array.from(text);
  return graphemes.length > max ? `${graphemes.slice(0, max - 1).join('').trimEnd()}…` : text;
}

/**
 * Thrown when the daemon refuses an answer with HTTP 409 — resolved
 * elsewhere, or not answerable yet (a gate that has not cleared). `reason`
 * is the server's own sentence (`conflictReasonFrom`), null when it sent none.
 */
export class DecisionConflictError extends Error {
  readonly reason: string | null;
  constructor(reason?: string | null) {
    super(reason || 'decision already resolved');
    this.name = 'DecisionConflictError';
    this.reason = reason || null;
  }
}

export interface AnswerOptions {
  /** Send an ordinary held answer on page exit. */
  keepalive?: boolean;
  /** One tap on the full mobile preview. Never queued for Undo or retry. */
  reviewed?: import('./mobileReview').MobileReview;
}

/**
 * The hook seam: useDecisions() talks to this interface only, so the mock
 * server (VITE_DECISIONS_MOCK=1) and the real daemon client are drop-in swaps.
 */
export interface DecisionsClient {
  list(opts?: { all?: boolean }): Promise<DecisionsResponse>;
  /** `keepalive`: the request must outlive the page (a hold flushed on exit). */
  answer(id: string, body: AnswerBody, opts?: AnswerOptions): Promise<AnswerOutcome>;
  history(): Promise<DecisionHistoryResponse>;
  /** L2 digest for a goal-bound decision; null when none recorded yet. */
  evidence(projectId: string, goalId: string): Promise<EvidenceDigestData | null>;
  /** Deterministic dispatch proof-of-work; null when none recorded yet. */
  dispatchEvidence(projectId: string, goalId: string): Promise<DispatchEvidenceData | null>;
  /** Cancel the decision's goal (#490): kills the worker and marks it terminal. */
  cancelGoal(projectId: string, goalId: string): Promise<void>;
  /** Throw away a staged (spoken, uncommitted) verdict — D29's discard. */
  discardStaged(id: string): Promise<void>;
  /** The decision's latest independent review; null when it has none (404). */
  review(id: string): Promise<OwnerReviewView | null>;
}

/**
 * Plain-language label for a staged verdict, e.g.
 * "Voice staged: Approve · 2m ago". Pure; exported for tests.
 */
export function stagedSummary(staged: StagedAnswer): string {
  const verb = staged.answer === 'approve' ? 'Approve'
    : staged.answer === 'reject' ? 'Reject'
    : staged.answer;
  const channel = staged.staged_via === 'voice' ? 'Voice' : staged.staged_via;
  return `${channel} staged: ${verb}`;
}
