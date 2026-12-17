/**
 * The Grow lens's wire types — one module, so the panels that share a payload
 * share its shape rather than each re-declaring it.
 *
 * Split out of GrowView.tsx (R9). Every interface here mirrors a Rust response
 * (camelCase); the comments naming the route and the line it mirrors moved with
 * them unchanged, because they are the only thing tying the two sides together.
 */

// The deterministic growth inbox (backend GET /api/projects/:id/growth-inbox).
// Ranked with NO LLM from the project's real signals — matches the Rust
// response (camelCase). See crates/goose-server/src/routes/grow.rs.
export type MovePriority = 'high' | 'medium' | 'low';
export interface GrowthMove {
  title: string;
  why: string;
  priority: MovePriority;
  evidenceCount: number;
}
export interface GrowthWin {
  title: string;
  why: string;
}
export interface GrowthInboxData {
  moves: GrowthMove[];
  wins: GrowthWin[];
  signal: { posts: number; shipped: number; activeGoals: number; daysSinceLastPost: number | null };
}

// ── Analytics connection (backend routes/grow_analytics.rs) ──────────────────
// Ruled decision (2026-07-20): the analytics lens is an API CLIENT to an
// existing web-analytics account (read-only stats fetch), not a self-hosted
// collector. Wire types mirror the Rust responses (camelCase).
export type AnalyticsProviderId = 'plausible' | 'plausible_v2' | 'goatcounter';
export const PROVIDER_LABELS: Record<AnalyticsProviderId, string> = {
  plausible: 'Plausible (v1 · CE)',
  plausible_v2: 'Plausible Cloud (v2)',
  goatcounter: 'GoatCounter',
};
export interface AnalyticsConnectionStatus {
  connected: boolean;
  provider: AnalyticsProviderId | null;
  baseUrl: string | null;
  siteId: string | null;
  /** Whether a key is stored server-side — the key itself is never sent back. */
  hasApiKey: boolean;
}
/** The window `visitors`/`pageviews` cover. `null` only when `connected` is
 *  `false` — there is no window to name. Mirrors `PeriodMeta` in
 *  routes/grow_analytics.rs. */
export interface AnalyticsPeriod {
  /** `YYYY-MM-DD`. */
  start: string;
  end: string;
  days: number;
}

/**
 * The equivalent immediately-preceding window's headline metrics, for the
 * delta chip beside Reach. `null` whenever there is nothing honest to
 * report — not connected, the current fetch itself failed, or the shifted
 * fetch failed — never a fabricated number standing in for a real one.
 * Mirrors `PreviousPeriodStats` in routes/grow_analytics.rs.
 */
export interface AnalyticsPreviousPeriod {
  visitors: number | null;
  pageviews: number | null;
}

export interface AnalyticsStatsData {
  connected: boolean;
  provider: AnalyticsProviderId | null;
  periodDays: number | null;
  visitors: number | null;
  pageviews: number | null;
  /** Fetch failures (provider down, bad key, sovereign mode) arrive here — honest, never faked. */
  error: string | null;
  period?: AnalyticsPeriod | null;
  previousPeriod?: AnalyticsPreviousPeriod | null;
}
export interface AnalyticsTestResult {
  ok: boolean;
  visitors: number | null;
  pageviews: number | null;
  error: string | null;
}

// First-party analytics (#23) — the daemon is the collector; no third party.
// Backend: routes/first_party_analytics.rs.
export interface FirstPartySetup {
  enabled: boolean;
  siteKey: string | null;
  ingestBase: string | null;
  ingestUrl: string | null;
  snippet: string | null;
  agentPrompt: string | null;
  /** Drain mode: the site relays, this daemon pulls. */
  drainUrl: string | null;
  drainSecret: string | null;
  cursor: string | null;
  lastDrainAt: string | null;
  lastError: string | null;
  receiving: boolean;
}
export interface VerifyCheck {
  id: string;
  label: string;
  passed: boolean;
  detail: string;
}

export interface VerifyResponse {
  verified: boolean;
  checks: VerifyCheck[];
  summary: string;
}

export interface FirstPartyStats {
  /** RFC 3339 time the daemon computed these figures; a repeat view inside
   *  its cache window returns the earlier computation. */
  computedAt?: string;
  /** True when an older computation was served while a newer one runs: the
   *  figures will move, so the panel says so and asks again. */
  refreshing?: boolean;
  /** When the last background refresh failed (RFC 3339); set only while an
   *  older computation is being shown because of it. */
  refreshError?: string | null;
  enabled: boolean;
  receiving: boolean;
  periodDays: number;
  pageviews: number;
  /** Distinct device signatures — NOT people. See the label in the UI. */
  deviceSignatures: number;
  /**
   * Distinct PEOPLE, counted from a `user_id` the site attaches to its own
   * events. `null` means the site never sends identity, so there is nothing to
   * count — an honest gap, not a zero; `0` means it does send identity and
   * nobody signed up in this window, which is a real zero and must read as
   * one. Never derived from devices or sessions: those count browsers.
   */
  signedUpUsers?: number | null;
  /** The event the count came from, so the tile can name its own source. */
  signupEventName?: string | null;
  /** Null when the live read failed: unknown, not zero. */
  eventsLast5m: number | null;
  botsExcluded: number;
  includingBots: boolean;
  /** When the drain loop last completed a pass — the staleness signal. */
  lastDrainAt?: string | null;
  /** Events the relay holds beyond our cursor; null for pre-v41 relays. */
  drainLagEvents?: number | null;
  byDay: { day: string; pageviews: number; visitors: number }[];
  topPages: { name: string; count: number }[];
  topReferrers: { name: string; count: number }[];
  topEvents: { name: string; count: number }[];
  topSources: { name: string; count: number }[];
  topCampaigns: { name: string; count: number }[];
  /** Answer-engine visits (medium=aeo / answer_engine_visit). */
  aeoVisits?: number;
  sessions: number;
  bounceRate: number | null;
  pagesPerSession: number | null;
  topEntryPages: { name: string; count: number }[];
  /** The window every figure above covers. Mirrors `PeriodMeta` in
   *  routes/first_party_analytics.rs; RFC-3339 instants (finer than the
   *  connector route's whole-day `AnalyticsPeriod`, since first-party events
   *  carry real timestamps). */
  period: { start: string; end: string; days: number };
  /** The equivalent immediately-preceding window's device signatures and
   *  pageviews, for the delta chip beside Reach/Devices. `null` when this
   *  project's entire recorded history sits inside the CURRENT window — no
   *  prior period exists yet, never a fabricated zero. */
  previousPeriod?: { pageviews: number; deviceSignatures: number } | null;
}

export type GrowLens = 'actions' | 'results' | 'strategy' | 'calendar' | 'analytics';
// Async lifecycle for data-backed sections — loading / ready / error are
// distinct so a fetch failure never masquerades as an empty result.
export type LoadState = 'loading' | 'ready' | 'error';

/** Another action verified inside the same comparison window. */
export interface Confounder {
  id: string;
  title: string;
}

/** One guardrail read beside the primary metric. Mirrors
 *  `growth::power::GuardrailResult`. */
export interface GuardrailResult {
  /** Canonical metric text, e.g. `bounce_rate`, `conversion_rate:js_error`. */
  metric: string;
  label: string;
  /** fall | rise — the move that would mean the change hurt. */
  mustNot: string;
  before: number;
  after: number;
  beforeN?: number;
  afterN?: number;
  deltaPct: number | null;
  /** The relative move it had to clear to count. */
  thresholdPct: number | null;
  /** Moved the forbidden way, past what normal variation explains, on a
   *  window that could have seen it. A breach makes the verdict hindered. */
  breached: boolean;
  informative: boolean;
}

/** One judged window. Mirrors `OutcomeView` in routes/growth_actions.rs:49. */
export interface ActionOutcome {
  windowDays: number;
  /** helped | hindered | no_effect | inconclusive | confounded |
   *  not_measurable (the events it needed never arrived). */
  verdict: string;
  /** One sentence carrying the numbers the verdict rests on. The column is NOT
   *  NULL by design (growth_actions.rs:55), so this always renders. */
  rationale: string;
  deltaPct: number | null;
  confounders: Confounder[];
  judgedAt: string;
  /** The change ± the band normal variation explains, `[low, high]` — the
   *  same threshold the verdict was held to. Absent when no relative change is
   *  defined, and on verdicts from before phase 4. */
  intervalPct?: [number, number] | null;
  /** What the primary metric alone said, present only when a breached
   *  guardrail turned the verdict to hindered. */
  primaryVerdict?: string | null;
  guardrails?: GuardrailResult[];
}

/** One event a measurement reads. Mirrors `EventStatus`. */
export interface TrackingEvent {
  event: string;
  /** It never fired before the change: the change itself adds it. */
  newWithChange: boolean;
  /** Firing since the change shipped. Absent until it has shipped. */
  arriving?: boolean | null;
  count: number;
  firstSeen?: string | null;
}

/** A guardrail as pre-registered. Mirrors `GuardrailView`. */
export interface TrackingGuardrail {
  metric: string;
  label: string;
  /** fall | rise */
  mustNot: string;
  defaulted: boolean;
}

/** Where an action's measurement has got to. Mirrors `TrackingView` in
 *  routes/growth_actions.rs: when it was started, what was frozen then, when
 *  it shipped, whether the events it reads are arriving, and when the last
 *  window closes. */
export interface TrackingView {
  /** Canonical metric text, e.g. `conversion_rate:signup_complete`. */
  metric: string;
  metricLabel: string;
  /** up | down */
  dir: string;
  /** The pages it is read over; absent is site-wide. */
  scope?: string | null;
  startedAt?: string | null;
  baselineFrozenAt?: string | null;
  /** Frozen at Start rather than at verification. */
  frozenAtStart: boolean;
  /** The 28-day before reading. */
  baseline?: BaselineWindow | null;
  shippedAt?: string | null;
  /** First day of the after-windows, `YYYY-MM-DD`. */
  measuringFrom?: string | null;
  startGapDays?: number | null;
  /** `YYYY-MM-DD`. */
  finalWindowCloses?: string | null;
  guardrails?: TrackingGuardrail[];
  events?: TrackingEvent[];
  /** Events still awaited: nothing is judged until they arrive. */
  waitingFor?: string[];
  /** Why it cannot be measured automatically, when it cannot. */
  notMeasurable?: string | null;
  note?: string | null;
  /** Measure first, then change: where a two-step action has got to. Absent
   *  on every one-step action. */
  twoStep?: TwoStepView | null;
  /** The owner chose "Ship together" for an action that qualified for two
   *  steps: these events shipped with the change, so the main metric has no
   *  before-reading and cannot be judged; the guardrails still are. */
  shipTogether?: string[];
}

/** Whether a pre-period holds the sample a plan needs. Mirrors
 *  `growth::two_step::SampleCheck`. */
export interface TwoStepSample {
  /** Whole days read (whole weeks, at most 28). */
  days: number;
  value: number;
  /** What it rests on over those days: sessions for a rate, firings for a
   *  count. */
  denominator: number;
  /** The same volume per 28 days. */
  per28Days: number;
  /** The relative change the before-reading must be able to show. */
  neededRel: number;
  /** The volume per 28 days that would show it. */
  neededPer28Days?: number | null;
  mdeRel?: number | null;
  met: boolean;
}

/** A two-step action's progress. Mirrors `TwoStepView` in
 *  routes/growth_actions.rs. */
export interface TwoStepView {
  /** instrumenting | accruing | baseline_ready | change_started | shipped |
   *  not_measurable */
  phase: string;
  /** The events step 1 adds. */
  events: string[];
  /** Step 1's coding-agent prompt: the tracking, and no product change. */
  step1Prompt: string;
  /** Step 2's: the original prompt minus the tracking step 1 added. */
  changePrompt: string;
  step1ShippedAt?: string | null;
  /** git | self | event */
  step1VerifiedBy?: string | null;
  step1Detail?: string | null;
  /** Human firings of the new events since Start. */
  eventsSoFar?: number;
  /** `YYYY-MM-DD`: the first whole day every new event was arriving. */
  arrivingFrom?: string | null;
  daysArriving?: number;
  /** Whole days still needed before a before-reading may be frozen. */
  daysToGo?: number;
  minDays?: number;
  sample?: TwoStepSample | null;
  /** `YYYY-MM-DD`: it ends "not measurable" then if nothing has arrived. */
  givesUpOn?: string | null;
  /** `YYYY-MM-DD`: the before-reading is frozen by then, sample or not. */
  readyBy?: string | null;
  baselineReadyAt?: string | null;
  belowMinimumSample?: boolean;
  step2StartedAt?: string | null;
  endedReason?: string | null;
}

/** On a suggestion whose main metric reads an event the site has not sent in
 *  the last 28 days: Start makes it two steps unless the owner ships them
 *  together. Mirrors `MeasureFirstView`. */
export interface MeasureFirstView {
  events: string[];
  metricLabel: string;
  step1Prompt: string;
}

/** Grow's predicted lift graded against the measured outcome. Mirrors
 *  `growth::calibration::ActionCalibration`. */
export interface ActionCalibration {
  predictedLow?: number | null;
  predictedHigh?: number | null;
  predictedMid: number;
  confidence?: string | null;
  /** The measured change in the pre-registered direction. */
  observed: number;
  error: number;
  withinRange: boolean;
  verdict: string;
  windowDays: number;
  judgedAt: string;
}

/** Another action already being measured on the pages this one would change.
 *  Mirrors `OverlapWarning`. */
export interface OverlapWarning {
  actionId: string;
  title: string;
  /** `YYYY-MM-DD` — when its last window closes. */
  until: string;
  scope: string;
}

/**
 * The durable half of an action. Absent when the row could not be persisted —
 * `persist` swallows database failures so a hiccup costs a Verify button rather
 * than the advice itself (growth_actions.rs:492-493), which is exactly the case
 * the "cannot be verified" branch below renders.
 */
export interface ActionIdentity {
  id: string;
  /** suggested | in_progress | dismissed | done | verified | measuring | judged
   *  | archived | superseded.
   *  `archived` is the user's shelf: the action leaves the active board but
   *  keeps being measured while it still owes a window, and keeps feeding the
   *  agent's learning (store.rs `board`, `pending_measurement`).
   *  `in_progress` is a suggestion the owner started (Send or Start — never
   *  Copy); it survives a reassessment. `superseded` is an untouched
   *  suggestion a later review replaced; it is listed under Previous reviews,
   *  never deleted. */
  status: string;
  /** pageviews | sessions | aeo_visits | bounce_rate |
   *  conversion_rate:<event> | funnel_step_rate:<from>><to> | retention_d7 |
   *  event_count:<event> */
  targetMetric: string | null;
  /** up | down */
  targetDir: string | null;
  /** git | content | event | self */
  verifiedBy: string | null;
  verifiedAt: string | null;
  /** The receipt for "this shipped" — the full sha of the commit the `git`
   *  check passed against. Present only when `verifiedBy === 'git'`; omitted
   *  from the JSON (not sent as null) for every other strategy, so its mere
   *  presence is itself the claim "a commit did this". */
  verifiedCommit?: string | null;
  /** The passing check's own sentence, verbatim, STORED rather than
   *  recomputed on render — re-running the git check later searches
   *  `--since=created_at` and can honestly name a different, later commit, so
   *  redrawing this from a fresh check would silently rewrite the receipt. */
  verifiedDetail?: string | null;
  outcomes: ActionOutcome[];
  /** The reading frozen at verification — what every window is compared
   *  against. Absent for an action that was never verified, and for one whose
   *  stored baseline no longer parses (the backend sends nothing rather than a
   *  zero, which would read as "there was no traffic before the change"). */
  baseline?: BaselineView | null;
  /** When the action was suggested (or re-suggested after a review replaced
   *  it). Shown because its absence let August advice pass for current. */
  createdAt?: string;
  /** The review that minted it. Absent on actions from before reviews were
   *  recorded. */
  reviewId?: string | null;
  /** The analytics it was drawn from. Absent when there is no review record —
   *  the card then names the day it was suggested instead of a window. */
  dataWindow?: DataWindow | null;
  /** When the owner started it. Present whatever the status is now. */
  startedAt?: string | null;
  supersededAt?: string | null;
  /** The review that replaced it. */
  supersededBy?: string | null;
  /** user | already_present — who dismissed it. */
  dismissedReason?: string | null;
  /** Where its measurement has got to. Absent until it is started or
   *  verified. */
  tracking?: TrackingView | null;
  /** Its predicted lift graded against the outcome, once judged. */
  calibration?: ActionCalibration | null;
}

/** The analytics a review read. Mirrors `DataWindow` in
 *  routes/growth_actions.rs. RFC-3339 instants. `dataThrough` — the newest
 *  event the review could see — can sit well before `end` (a relay that could
 *  not be drained), and is the honest "as of" for the advice. */
export interface DataWindow {
  start: string;
  end: string;
  dataThrough?: string | null;
}

/** The last review that finished. Mirrors `ReviewView` in
 *  routes/growth_actions.rs. */
export interface ReviewSummary {
  id: string;
  startedAt: string;
  finishedAt: string | null;
  windowStart: string | null;
  windowEnd: string | null;
  dataThrough: string | null;
  /** drained | not_configured | failed | timed_out */
  drainStatus: string | null;
  drainDetail: string | null;
  /** ok | empty | failed | not_ready. Only `ok` replaced anything. */
  outcome: string;
  reason: string | null;
  supersededCount: number;
  mintedCount: number;
  /** The bottleneck bucket the review's diagnosis named. Absent when it found
   *  no single constraint, or for a review recorded before diagnoses. */
  bottleneck?: DiagnosisBucket | null;
  /** The deterministic diagnosis the review read. */
  diagnosis?: Diagnosis | null;
  /** `provider/model` the analyst actually ran on. */
  model?: string | null;
  /** Why that is not the configured analyst model, when it is not. Shown,
   *  never silent: a cheaper model standing in is something the owner sees. */
  modelFallback?: string | null;
  /** Spend across the analyst and the Council, USD. */
  spendUsd?: number | null;
  /** The per-review cap it was held to, USD. */
  capUsd?: number | null;
  /** One line per model call. */
  spend?: CallSpend[];
  /** Whether the Council sat, who, and what it ruled. */
  council?: CouncilOutcome | null;
  /** The analyst's answers to the four questions, before any action. */
  analysis?: DiagnosisNote[];
  /** What validation dropped and flagged, and what ranking batched. */
  validation?: ValidationSummary | null;
}

// ── Phase 3: the analyst, its validation, the cap and the Council ──────────
// Mirrors `growth::recommendation`, `growth::spend` and `council::grow`.

/** One model call a review made. */
export interface CallSpend {
  /** analyst | round1 | round2 | chair */
  role: string;
  provider: string;
  model: string;
  inputTokens: number;
  outputTokens: number;
  costUsd: number;
  heldUsd: number;
  /** ok | failed (charged at its worst case) */
  status: string;
  estimatedPrice?: boolean;
}

export interface Dissent {
  model: string;
  claim: string;
}

/** The chair's ruling on one candidate. */
export interface CouncilRuling {
  id: string;
  /** keep | modify | drop */
  verdict: string;
  title?: string | null;
  change?: string | null;
  reason: string;
  dissent: Dissent[];
}

/** What the Council did with a review. */
export interface CouncilOutcome {
  /** debated | not_debated | failed */
  status: string;
  reason?: string | null;
  headline?: string;
  consensus?: string[];
  seats?: { provider: string; model: string; round1: string; round2?: string | null; error?: string | null }[];
  leftOut?: string[];
  chair?: string | null;
  rulings?: CouncilRuling[];
  /** Candidates the Council did not agree on. */
  dropped?: CouncilRuling[];
}

/** The analyst's answer to one of the owner's four questions. */
export interface DiagnosisNote {
  /** drop_off | conversion | user_issues | stickiness */
  question: string;
  answer: string;
  refs: string[];
}

export interface ValidationSummary {
  parsed: boolean;
  proposed: number;
  kept: number;
  droppedMalformed: number;
  droppedBadEvidence: number;
  droppedBadCitation: number;
  droppedNoMeasurement: number;
  refsRemoved: number;
  flaggedInconclusive: number;
  notes: string[];
  batched: number;
  overCap: number;
}

/** A diagnosis finding as a card cites it. */
export interface EvidenceRef {
  key: string;
  title: string;
  detail: string;
}

export interface SourceLink {
  key: string;
  title: string;
  url?: string | null;
}

/** A playbook play an action follows. */
export interface PlaybookRef {
  id: string;
  /** Why the analyst says it applies here. */
  claim: string;
  title: string;
  grade: string;
  sources: SourceLink[];
}

/** The server's score and what went into it. */
export interface ImpactDetail {
  reach?: number | null;
  liftLow?: number | null;
  liftHigh?: number | null;
  score?: number | null;
  leverage: string[];
  leverageScore: number;
  /** needle_moving | worthwhile | minor */
  class: string;
  confidenceFactor?: number | null;
  measurability?: number | null;
}

export interface MeasurementPlanView {
  /** pageviews | sessions | aeo_visits | bounce_rate | conversion_rate |
   *  funnel_step_rate | retention_d7 | event_count | qualitative */
  metric: string;
  event?: string | null;
  fromEvent?: string | null;
  toEvent?: string | null;
  scope?: string | null;
  /** The scope as the sweep reads it. */
  scopeSpec?: { path?: string | null; entry?: boolean; device?: string | null } | null;
  /** up | down */
  dir?: string | null;
  baseline?: { value: number; denominator?: number | null; window?: string | null; source?: string | null } | null;
  target?: number | null;
  windows: number[];
  guardrail?: { metric: string; event?: string | null; mustNot: string; defaulted?: boolean } | null;
  proxy?: { metric: string; dir: string } | null;
  qualitativeCheck?: string | null;
  powerKey?: string | null;
  mdeRel?: number | null;
  detectable?: boolean | null;
  likelyInconclusive?: boolean;
  /** What the outcome sweep pre-registers today. */
  trackedMetric?: string | null;
  trackedDir?: string | null;
  notes: string[];
}

export interface InstrumentationItem {
  event: string;
  properties: string[];
  when?: string | null;
  /** client | server */
  side?: string | null;
  /** Already arriving in this project's analytics. */
  collected: boolean;
}

/** What the Council did with one action. */
export interface CouncilVerdict {
  /** agreed | modified | not_debated */
  status: string;
  reason?: string | null;
  dissent: Dissent[];
  seats: number;
  /** The analyst's title, when the Council changed it. */
  originalTitle?: string | null;
}

/** One minor fix inside the quick-wins card. */
export interface QuickWin {
  title: string;
  change: string;
  bucket: string;
  diagnosisRefs: string[];
  playbookRefs: string[];
  score: number;
}

// ── The deterministic diagnosis (growth::diagnosis, phase 2) ────────────────
// Computed from the site's analytics with no model involved; every finding
// carries a stable `D-*` key that recommendations cite.

/** The playbook's Part A buckets. */
export type DiagnosisBucket = 'traffic' | 'conversion' | 'retention' | 'measurement';

export interface DiagnosisFinding {
  key: string;
  bucket: DiagnosisBucket;
  title: string;
  /** One sentence carrying the figures it rests on. */
  detail: string;
  /** Playbook play IDs the finding routes to. */
  plays: string[];
  /** Absolute size (sessions or conversions per 28 days), when sized. */
  opportunity: number | null;
  /** A failed measurement gate that blocks what comes after it. */
  blocking: boolean;
  /** Sessions (or identified users) per 28 days the finding concerns. */
  reach?: number | null;
}

export interface DiagnosisBottleneck {
  /** `null` only when no single constraint was found. */
  bucket: DiagnosisBucket | null;
  /** The playbook rule that named it, e.g. `R4_conversion_concentrated`. */
  rule: string;
  summary: string;
  evidence: string[];
  secondary: DiagnosisBucket[];
}

/** The smallest change a metric could show at this traffic, 28 vs 28 days. */
export interface DiagnosisPowerFloor {
  key: string;
  metric: string;
  scope: string;
  n: number;
  baseline: number;
  /** Relative MDE; `null` when nothing is detectable at this volume. */
  mdeRel: number | null;
}

export interface Diagnosis {
  version: number;
  windowStart: string;
  windowEnd: string;
  priorStart: string;
  dataThrough: string | null;
  sessions: number;
  priorSessions: number;
  goal: {
    event: string | null;
    source: string | null;
    confidence: string | null;
    conversions: number;
  };
  bottleneck: DiagnosisBottleneck;
  findings: DiagnosisFinding[];
  power: DiagnosisPowerFloor[];
  /** Findings below materiality, counted rather than shown. */
  omitted: number;
}

/** An event the goal could be. */
export interface GoalOption {
  event: string;
  sessions: number;
  /** Named like an outcome (a signup, purchase, lead…). */
  goalLike: boolean;
}

/** The site's primary conversion goal. Mirrors `GoalView`. */
export interface GrowthGoalView {
  /** `null` when nothing plausible exists — conversion is then not diagnosed. */
  event: string | null;
  /** inferred | owner */
  source: string;
  /** high | medium | low | none */
  confidence: string;
  alternatives: GoalOption[];
  inferredAt: string;
}

/** GET/POST /api/projects/:id/growth-goal. */
export interface GoalResponse {
  goal: GrowthGoalView | null;
  candidates: GoalOption[];
}

/** The untouched suggestions one review replaced. Mirrors `SupersededGroup`. */
export interface SupersededGroup {
  /** The review that replaced them. */
  reviewId: string;
  replacedAt: string | null;
  dataThrough?: string | null;
  actions: GrowthAction[];
}

/** One window of the frozen baseline. Mirrors `BaselineWindow` in
 *  routes/growth_actions.rs. */
export interface BaselineWindow {
  windowDays: number;
  /** Inclusive UTC date, `YYYY-MM-DD`. */
  start: string;
  /** Exclusive UTC date, `YYYY-MM-DD`. */
  end: string;
  value: number;
  /** What the value rests on — the count itself, or the session denominator for
   *  a rate. "70% bounce over 8 sessions" and "over 800" are different claims. */
  denominator: number;
}

/** The frozen baseline as the Tracking card renders it. Mirrors `BaselineView`
 *  in routes/growth_actions.rs. */
export interface BaselineView {
  /** pageviews | sessions | aeo_visits | bounce_rate | conversion_rate:<event>
   *  | funnel_step_rate:<from>><to> | retention_d7 | event_count:<event> */
  metric: string;
  /** up | down */
  dir: string;
  /** First fully-post-change UTC day, `YYYY-MM-DD`. */
  pivot: string;
  takenAt: string;
  windows: BaselineWindow[];
}

export interface GrowthVerifyResponse {
  verified: boolean;
  identity: ActionIdentity | null;
  /** Every strategy that was tried, passed or not, so a card can say why it
   *  could not confirm rather than reading as "not done". */
  checks: VerifyCheck[];
  reason: string | null;
}

/** One measured result from another project, named so the claim can be audited. */
export interface TransferExample {
  projectName: string;
  title: string;
  /** helped | hindered | no_effect */
  verdict: string;
  deltaPct: number | null;
}

/**
 * What this action's CATEGORY has actually done on the user's other active
 * projects. Mirrors `TransferNote` in routes/growth_actions.rs:102.
 *
 * Computed server-side from measured outcomes and never authored by the model,
 * which is the whole point: a model writing "this worked on three similar
 * projects" is self-assessed prose, while the same sentence derived from
 * `growth_action_outcomes` is a claim the user can check — hence `examples`,
 * which is why the disclosure below is not optional decoration.
 *
 * The aggregate and the segment halves are separate fields on purpose. Merging
 * them would hide the Simpson's paradox the proposal warns about: an overall
 * "helped" that quietly fails on projects shaped like this one.
 */
export interface TransferNote {
  category: string;
  /** Distinct OTHER active projects that measured this category. */
  projects: number;
  helped: number;
  hindered: number;
  noEffect: number;
  medianDeltaPct: number | null;
  /** e.g. "content site, 300+ views/wk, mostly search" — THIS project's shape. */
  segmentLabel: string;
  segmentProjects: number;
  segmentHelped: number;
  segmentHindered: number;
  segmentNoEffect: number;
  /** At most three, projects like this one first. */
  examples: TransferExample[];
}

export interface GrowthAction {
  /** Only server-authored structured evidence may be sent to a coding harness. */
  evidenceStatus?: 'verified' | 'unverified' | string;
  /** Server-authored `review_only` actions cannot launch implementation prompts. */
  actionMode?: 'implementation' | 'review_only' | string;
  title: string;
  /** MAY be the empty string. The durable `growth_actions` row is the truth and
   *  it has no column for evidence, so this comes from the prose cache — which
   *  a later review can prune. Absent prose renders as nothing rather than as a
   *  guess, for the same reason the backend refuses to default a target. */
  evidence: string;
  recommendation: string;
  /** MAY be empty, for the reason `evidence` may be. */
  steps: string[];
  /** prompt (paste into a coding harness) | post (social copy) | none */
  artifactKind: string;
  artifact: string | null;
  category: string;
  /** MAY be the empty string — see `evidence`. */
  impact: string;
  /** MAY be the empty string — see `evidence`. */
  confidence: string;
  /** Absent entirely when no other active project has ever measured this
   *  category (`skip_serializing_if`), because a badge that says nothing is
   *  worse than no badge. */
  transfer?: TransferNote | null;
  identity?: ActionIdentity | null;
  // Phase 3 — absent on every action minted before it.
  /** traffic | conversion | retention | measurement */
  bucket?: string | null;
  /** S | M | L */
  effort?: string | null;
  hypothesis?: string | null;
  /** Reach × lift in plain numbers. */
  whyItMoves?: string | null;
  impactDetail?: ImpactDetail | null;
  /** The diagnosis findings it rests on. */
  evidenceRefs?: EvidenceRef[];
  /** The research plays it follows. */
  playbookRefs?: PlaybookRef[];
  measurementPlan?: MeasurementPlanView | null;
  /** The events it needs, and which already arrive. */
  instrumentation?: InstrumentationItem[];
  council?: CouncilVerdict | null;
  /** Set on the one quick-wins card: the minor fixes it batches. */
  quickWins?: QuickWin[];
  /** What validation repaired or flagged. */
  flags?: string[];
  /** Actions already being measured on pages this one would also change.
   *  Shipping it now would confound both. */
  overlap?: OverlapWarning[];
  /** On a suggestion whose main metric reads an event the site does not send
   *  yet: Start makes it two steps — the tracking first, the change once there
   *  is a before-reading. */
  measureFirst?: MeasureFirstView | null;
}

export interface GrowthActionsData {
  /** The active board: work still asking the user for a decision. Assembled
   *  from the durable rows, so an action the last review did not re-emit is
   *  still in the payload while the sweep still measures it — in `tracking`. */
  actions: GrowthAction[];
  /** What we changed and are now measuring — verified, measuring and judged.
   *
   *  Its own list because Actions and Tracking answer different questions:
   *  "what should I do" and "did what I did work". #1053 kept these rows on the
   *  active board so in-flight work could not silently vanish while the sweep
   *  still measured it; that guarantee is kept by MOVING them somewhere they
   *  are still visible, never by hiding them. */
  tracking: GrowthAction[];
  /** Filed away by the user, newest first. */
  archived: GrowthAction[];
  /** Advice the user turned down, newest first. Distinct from `archived`
   *  because a dismissed action stays on the agent's board — its text can never
   *  be re-proposed — while an archived one is released. */
  dismissed: GrowthAction[];
  generatedAt: string | null;
  reason: string | null;
  periodDays: number | null;
  /** How many suggestions the last review discarded for naming no measurable
   *  prediction, and how many for restating something already on the board.
   *  Both are surfaced because a drop withholds advice, and a silent drop is
   *  not auditable. */
  droppedForNoTarget: number;
  droppedAsRestatement: number;
  /** Suggested actions the Steward dismissed because the change is already in
   *  this project's repo. Surfaced because a silent dismiss looks like Review
   *  did nothing. */
  droppedAsAlreadyPresent: number;
  /** Recommendations the last review's validation dropped: evidence keys that
   *  do not exist, plays the playbook does not hold, no measurement plan.
   *  The breakdown is `lastReview.validation`. */
  droppedByValidation?: number;
  /** A review is running on the server right now.
   *
   *  Server truth, and that is the whole point. The spinner used to be a
   *  `useState` in the panel component, so leaving the tab unmounted it and the
   *  flag was lost: the user came back to an idle button while the review was
   *  still running, and its result landed in the database unseen. Every read of
   *  this surface reports what is actually in flight, so the UI reconciles with
   *  the server on remount instead of trusting its own memory. */
  generating: boolean;
  /** When the running review started (RFC3339). Absent when none is. */
  generationStartedAt?: string | null;
  /** The last review that finished: when, over what data, whether the fresh
   *  pull worked, and what it did to the board. Absent until one is recorded. */
  lastReview?: ReviewSummary | null;
  /** Suggestions a review replaced, grouped by that review, newest first. */
  superseded?: SupersededGroup[];
  /** Every superseded action, including groups beyond those sent. */
  supersededTotal?: number;
  /** How many suggestions the next review would replace. The Review button's
   *  confirmation names this number. */
  untouchedSuggestions?: number;
  /** The site's goal: inferred by Grow, overridable, never a blocking step. */
  goal?: GrowthGoalView | null;
}

/** Snippet v3 fields on the first-party setup payload: the version served
 *  and the two per-site opt-ins baked into it. Optional so an older daemon's
 *  payload still type-checks. */
export interface SnippetOptionsView {
  snippetVersion?: number;
  frustrationClicks?: boolean;
  identify?: boolean;
}
