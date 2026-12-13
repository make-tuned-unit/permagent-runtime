/**
 * Shared shape for the growth-results dashboard (this project + fleet).
 *
 * Mirrors `GrowthResults` in routes/growth_actions.rs. Derived from
 * `growth_action_outcomes` — never authored by a model — so a card that says
 * "helped" is a measured window, not a suggestion.
 */

/**
 * The daemon used to store action titles through `title.chars().take(120)`,
 * which cut real titles mid-word with no ellipsis ("…single-event funnel and",
 * "…(ChatGPT, Perplexit"). New titles are clipped at a word boundary server
 * side (growth_actions.rs `clip_at_word`); rows written before that fix are
 * exactly 120 characters, so they are trimmed back to the last whole word and
 * marked "…" here. Anything shorter or already punctuated is shown as is.
 */
export const LEGACY_TITLE_CAP = 120;

export function displayActionTitle(title: string): string {
  const chars = Array.from(title);
  if (chars.length !== LEGACY_TITLE_CAP || /[.!?…)\]"']$/.test(title)) return title;
  const cut = title.replace(/\s+\S*$/, '').replace(/[\s,;:(—-]+$/, '');
  return `${cut || title}…`;
}

/** Title style shared by the Results and Actions cards: wraps, and clamps at
 *  three lines with an ellipsis instead of running the card tall. */
export const ACTION_TITLE_CLAMP = {
  display: '-webkit-box',
  WebkitLineClamp: 3,
  WebkitBoxOrient: 'vertical',
  overflow: 'hidden',
  overflowWrap: 'anywhere',
} as const;

export interface GrowthResultRow {
  actionId: string;
  projectId: string;
  projectName: string;
  title: string;
  category: string;
  status: string;
  verdict: string | null;
  deltaPct: number | null;
  windowDays: number | null;
  judgedAt: string | null;
  targetMetric: string | null;
  targetDir: string | null;
  /** A two-step action whose tracking never arrived: its change was never
   *  shipped. Its verdict is `not_measurable`; it is shown apart from a change
   *  that shipped and could not be judged. */
  notShipped?: boolean;
}

/** How a never-shipped two-step action is named wherever it is counted. */
export const NEVER_SHIPPED_LABEL = 'Tracking never arrived; the change was not shipped';

export interface GrowthCategorySummary {
  category: string;
  projects: number;
  helped: number;
  hindered: number;
  noEffect: number;
  medianDeltaPct: number | null;
}

export interface GrowthTrendPoint {
  week: string;
  helped: number;
  hindered: number;
  noEffect: number;
  net: number;
  cumulativeNet: number;
}

export interface GrowthProjectTrend {
  projectId: string;
  projectName: string;
  helped: number;
  hindered: number;
  noEffect: number;
  points: GrowthTrendPoint[];
}

export interface GrowthProjectResults {
  projectId: string;
  name: string;
  segmentLabel: string;
  implemented: number;
  measuring: number;
  judged: number;
  helped: number;
  hindered: number;
  noEffect: number;
  inconclusive: number;
  /** Ended without a reading — a shipped change whose events never arrived,
   *  and every one in `trackingNeverArrived`. */
  notMeasurable?: number;
  /** Of `notMeasurable`: two-step actions whose tracking never arrived, so
   *  the change never shipped. Not in `implemented` or `judged`. */
  trackingNeverArrived?: number;
  /** Started (Send or Start), not shipped yet — tracked from Start. */
  started?: number;
  actions: GrowthResultRow[];
}

/** Grow's predicted lifts against what was measured, for one category or
 *  play. Mirrors `growth::calibration::CalibrationGroup`. */
export interface CalibrationGroup {
  key: string;
  /** category | play | all */
  kind: string;
  n: number;
  meanPredicted: number;
  meanObserved: number;
  /** How many landed inside their predicted range. */
  within: number;
  /** What new scores in this group are multiplied by (0.5–1). */
  factor: number;
}

export interface CalibrationSummary {
  overall?: CalibrationGroup | null;
  categories: CalibrationGroup[];
  plays: CalibrationGroup[];
}

export interface GrowthFleetResults {
  projects: number;
  helped: number;
  hindered: number;
  noEffect: number;
  inconclusive: number;
  /** Every action that ended without a reading, `trackingNeverArrived`
   *  included. */
  notMeasurable?: number;
  /** Of `notMeasurable`: the change never shipped. */
  trackingNeverArrived?: number;
  /** Grow's predicted lifts against measured outcomes, across projects. */
  calibration?: CalibrationSummary | null;
  categories: GrowthCategorySummary[];
  recent: GrowthResultRow[];
  trend: GrowthTrendPoint[];
  byProject: GrowthProjectTrend[];
}

export interface GrowthResultsData {
  project: GrowthProjectResults | null;
  fleet: GrowthFleetResults;
}

/** The `/api/growth-actions/measure` reply — the same nightly sweep, run on
 *  demand instead of waiting for the cron window. */
export interface MeasureNowResult {
  actionsConsidered: number;
  windowsJudged: number;
  actionsCompleted: number;
  errors: string[];
}

export function formatDeltaPct(delta: number | null | undefined): string | null {
  if (delta == null || Number.isNaN(delta)) return null;
  const pct = delta * 100;
  const sign = pct > 0 ? '+' : '';
  return `${sign}${pct.toFixed(0)}%`;
}

/** The judged actions, by what they did — the "did Grow's advice work?"
 *  history. A row with no verdict yet is left out. */
export interface VerdictGroups {
  helped: GrowthResultRow[];
  hindered: GrowthResultRow[];
  noChange: GrowthResultRow[];
  /** The change shipped, but it could not be judged. */
  notMeasurable: GrowthResultRow[];
  /** Two-step actions whose tracking never arrived: nothing shipped. */
  neverShipped: GrowthResultRow[];
  /** Inconclusive or confounded: measured, but nothing sayable. */
  undecided: GrowthResultRow[];
}

export function groupByVerdict(rows: GrowthResultRow[]): VerdictGroups {
  const out: VerdictGroups = {
    helped: [], hindered: [], noChange: [], notMeasurable: [], neverShipped: [], undecided: [],
  };
  for (const row of rows) {
    switch (row.verdict) {
      case null: break;
      case 'helped': out.helped.push(row); break;
      case 'hindered': out.hindered.push(row); break;
      case 'no_effect': out.noChange.push(row); break;
      case 'not_measurable': (row.notShipped ? out.neverShipped : out.notMeasurable).push(row); break;
      default: out.undecided.push(row);
    }
  }
  return out;
}

/** "+15%" for a lift fraction. */
export function formatLift(x: number): string {
  return `${x >= 0 ? '+' : '−'}${Math.abs(x * 100).toFixed(0)}%`;
}
