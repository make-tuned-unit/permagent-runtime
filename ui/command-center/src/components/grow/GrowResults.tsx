/**
 * Grow → Results: what the actions you took actually did, here and across
 * every active project.
 *
 * Tracking lives on the Actions lens as a per-card rail. That is the right
 * place to watch one experiment; it is the wrong place to answer "are the
 * growth moves paying off?" — there is no summary, and nothing from other
 * projects. This lens is that summary, from `growth_action_outcomes`.
 */

import { cardAttrs } from '../common/Card';
import { useCallback, useEffect, useRef, useState, type CSSProperties } from 'react';
import { font, radius, space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { growCard, growLabel } from './growChrome';
import { CARD_INNER_R, CARD_PAD, CARD_R, ROW_PAD, ROW_R } from './growGeometry';
import { Button } from '../common/Button';
import { apiFetch } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { usePollWhenVisible } from '../../lib/usePollWhenVisible';
import { useToolOnScreen } from '../../lib/useToolOnScreen';
import { AsOf } from '../common/AsOf';
import type { Project } from '../projects/types';
import { ACTION_CATEGORY_LABELS, normalizeActionCategory } from './growActionTabs';
import { GrowthSparkline } from './GrowthSparkline';
import { Chip } from '../common/Chip';
import { slabAttrs } from '../common/Slab';
import { GrowHero } from './GrowHero';
import { lastCumulativeNet } from './growthTrend';
import { evenTileColumns } from './analyticsFormat';
import {
  ACTION_TITLE_CLAMP,
  displayActionTitle,
  formatDeltaPct,
  formatLift,
  groupByVerdict,
  NEVER_SHIPPED_LABEL,
  type CalibrationSummary,
  type GrowthCategorySummary,
  type GrowthFleetResults,
  type GrowthResultRow,
  type GrowthResultsData,
  type MeasureNowResult,
} from './growthResults';

type LoadState = 'loading' | 'ready' | 'error';

function verdictLabel(verdict: string | null, colors: ThemeColors): { label: string; color: string } {
  switch (verdict) {
    case 'helped': return { label: 'Helped', color: colors.success };
    case 'hindered': return { label: 'Hindered', color: colors.danger };
    case 'no_effect': return { label: 'No detectable change', color: colors.textDim };
    case 'confounded': return { label: 'Overlapped another change', color: colors.textDim };
    case 'not_measurable': return { label: 'Not measurable', color: colors.textDim };
    default: return { label: 'Not enough data yet', color: colors.textMuted };
  }
}

function statusLabel(status: string): string {
  switch (status) {
    case 'in_progress': return 'Started — tracked from Start';
    case 'done': return 'Shipped, awaiting a check';
    case 'verified':
    case 'measuring': return 'Being measured';
    case 'judged': return 'Measured';
    default: return status;
  }
}

/** Matches GrowView's VERDICT_POLL_MS — one cadence for one fact. */
const RESULTS_POLL_MS = 120_000;
/** A read that has not answered by now is reported, not waited on forever
 *  (QA 2026-10-07 Q19: "Loading results…" for 10+ s with no way out). */
const RESULTS_TIMEOUT_MS = 20_000;
const RESULTS_SLOW_MS = 6_000;

export function GrowResults({ project, colors }: { project: Project; colors: ThemeColors }) {
  const [data, setData] = useState<GrowthResultsData | null>(null);
  const [state, setState] = useState<LoadState>('loading');
  /** When these verdicts were last confirmed true. */
  const [asOf, setAsOf] = useState<number | null>(null);
  const projectsRev = useCommandCenter((s) => s.projectsRev);
  const loadGen = useRef(0);
  const [slow, setSlow] = useState(false);
  const [scope, setScope] = useState<'project' | 'all'>('project');

  /** `silent` keeps a background re-read from throwing the lens back to its
   *  loading copy: a refresh must not look like a first load. A failed silent
   *  read also keeps the last good verdicts rather than blanking them — but it
   *  leaves `asOf` where it was, so nothing stale reads as fresh. */
  const load = useCallback((id: string, opts?: { silent?: boolean }) => {
    if (!opts?.silent) { setState('loading'); setSlow(false); }
    const gen = ++loadGen.current;
    const controller = new AbortController();
    const timeout = window.setTimeout(() => controller.abort(), RESULTS_TIMEOUT_MS);
    const slowTimer = opts?.silent ? 0 : window.setTimeout(() => { if (gen === loadGen.current) setSlow(true); }, RESULTS_SLOW_MS);
    apiFetch<GrowthResultsData>(
      `/api/growth-results?projectId=${encodeURIComponent(id)}`,
      { signal: controller.signal },
    )
      .finally(() => { window.clearTimeout(timeout); window.clearTimeout(slowTimer); })
      .then((d) => {
        if (gen !== loadGen.current) return;
        setData(d);
        setState('ready');
        setAsOf(Date.now());
      })
      .catch(() => {
        if (opts?.silent || gen !== loadGen.current) return;
        setData(null);
        setState('error');
      });
  }, []);

  useEffect(() => {
    load(project.id);
  }, [project.id, load, projectsRev]);

  // R1.4: the nightly sweep writes these verdicts and emits nothing, so
  // `projectsRev` above never fires for them. Slow poll while this lens is the
  // surface on screen — see VERDICT_POLL_MS in GrowView for why it is slow.
  const onScreen = useToolOnScreen('grow');
  usePollWhenVisible(() => load(project.id, { silent: true }), RESULTS_POLL_MS, onScreen);

  // G6: "Measure now" runs the same nightly sweep (`sweep::run` behind
  // /api/growth-actions/measure) on demand rather than making the user wait
  // for the cron window to see whether a just-shipped action moved anything.
  // Its own state, not `state`/`data` above — a measure run's outcome ("3
  // windows judged") is not the same fact as "the results read ok", and
  // conflating them would flash the whole lens back to its loading copy for a
  // button the user pressed on purpose.
  const [measuring, setMeasuring] = useState(false);
  const [measureResult, setMeasureResult] = useState<MeasureNowResult | null>(null);
  const [measureError, setMeasureError] = useState<string | null>(null);

  const measureNow = useCallback(() => {
    setMeasuring(true);
    setMeasureError(null);
    setMeasureResult(null);
    return apiFetch<MeasureNowResult>('/api/growth-actions/measure', { method: 'POST' })
      .then((r) => {
        setMeasureResult(r);
        // Judging a window can flip a card's verdict, so the tallies and rows
        // above need the fresh read too — silent, since the user is already
        // looking at a result line that says the run finished.
        load(project.id, { silent: true });
        return r;
      })
      .catch((e) => {
        setMeasureError(e instanceof Error ? e.message : String(e));
        return false;
      })
      .finally(() => setMeasuring(false));
  }, [project.id, load]);

  if (state === 'loading' && !data) {
    return (
      <p style={{ fontSize: textSize.small, color: colors.textDim }} role="status">
        {slow ? 'Still loading results — this is taking longer than usual…' : 'Loading results…'}
      </p>
    );
  }
  if (state === 'error' && !data) {
    return (
      <p style={{ fontSize: textSize.small, color: colors.danger }}>
        Could not load growth results (the request failed or timed out).{' '}
        <Button size="legacy"
          colors={colors}
          variant="bare"
          onClick={() => load(project.id)}
          style={{
            '--pa-btn-fg': colors.accentText,
            '--pa-btn-fg-hover': colors.accentText,
            '--pa-btn-bg-hover': 'transparent',
            '--pa-btn-pad': '0',
            '--pa-btn-weight': 400,
            fontSize: 'inherit',
            lineHeight: 'inherit',
            textDecoration: 'underline',
          } as CSSProperties}
        >Try again</Button>
      </p>
    );
  }

  const projectResults = data?.project ?? null;
  const fleet = data?.fleet;

  return (
    <section>
      <nav aria-label="Results scope" style={{ display: 'flex', gap: space.md, marginBottom: space.xxl }}>
        {(['project', 'all'] as const).map(value => <Button key={value} colors={colors} size="regular"
          variant={scope === value ? 'ghostOn' : 'ghost'} aria-pressed={scope === value}
          aria-controls={`growth-results-${value}`} onClick={() => setScope(value)}>
          {value === 'project' ? 'This project' : 'All projects'}
        </Button>)}
      </nav>
      <div id="growth-results-project" hidden={scope !== 'project'}>
      <div style={{ marginBottom: space.xxxl }}>
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, justifyContent: 'space-between' }}>
          <div style={{ minWidth: 0 }}>
            <h3 style={{
              ...growLabel(colors), margin: `0 0 ${space.xs}px`,
            }}>This project</h3>
            <p style={{ fontSize: textSize.small, color: colors.textMuted, margin: 0, lineHeight: 1.5 }}>
              Actions you marked implemented, and what the 7 / 14 / 28-day windows
              have said so far{projectResults?.segmentLabel ? ` — ${projectResults.segmentLabel}` : ''}.
            </p>
          </div>
          {/* G6: the nightly sweep that judges these windows otherwise runs on
              its own clock — a user who just shipped a fix and wants to know
              whether it moved anything had no way to ask sooner. */}
          <Button
            colors={colors}
            data-testid="measure-now-button"
            onClick={measureNow}
            disabled={measuring}
            pending={measuring}
            flashSuccess={false}
            size="regular"
            style={{ flexShrink: 0 }}
          >Measure now</Button>
        </div>
        {/* The windows are judged by a nightly sweep, so "when did this last
            change" is a real question here in a way it is not on a live board.
            Quiet while fresh; it speaks up once the reading has aged past two
            poll intervals. */}
        <p style={{ fontSize: textSize.micro, color: colors.textDim, margin: `${space.sm}px 0 0` }}>
          <AsOf asOf={asOf} prefix="Verdicts read" staleAfterMs={RESULTS_POLL_MS * 2} dot />
        </p>
        {measuring && (
          <p data-testid="measure-now-status" style={{ fontSize: textSize.micro, color: colors.textDim, margin: `${space.xs}px 0 0` }}>
            Measuring — checking every window that has enough data yet…
          </p>
        )}
        {!measuring && measureResult && (
          <p data-testid="measure-now-status" style={{ fontSize: textSize.micro, color: colors.textDim, margin: `${space.xs}px 0 0` }}>
            Checked {measureResult.actionsConsidered} action{measureResult.actionsConsidered === 1 ? '' : 's'},
            {' '}judged {measureResult.windowsJudged} window{measureResult.windowsJudged === 1 ? '' : 's'}
            {measureResult.actionsCompleted > 0 ? `, completed ${measureResult.actionsCompleted}` : ''}.
            {measureResult.errors.length > 0 ? ` ${measureResult.errors.length} error${measureResult.errors.length === 1 ? '' : 's'}.` : ''}
          </p>
        )}
        {!measuring && measureError && (
          <p data-testid="measure-now-status" style={{ fontSize: textSize.micro, color: colors.danger, margin: `${space.xs}px 0 0` }}>
            Couldn&rsquo;t measure now: {measureError}
          </p>
        )}
      </div>

      {projectResults && (projectResults.implemented > 0 || (projectResults.trackingNeverArrived ?? 0) > 0) ? (
        <>
          <div style={{ marginBottom: space.xl }}>
            <GrowHero
              id={`results-helped:${project.id}`}
              label="Actions that helped"
              value={projectResults.helped}
              caption={`${projectResults.implemented} taken · ${projectResults.measuring} still measuring · ${projectResults.hindered} hindered`}
              colors={colors}
            />
          </div>
          <TallyRow
            colors={colors}
            items={[
              { label: 'Taken', value: projectResults.implemented },
              { label: 'Measuring', value: projectResults.measuring },
              { label: 'Helped', value: projectResults.helped, tint: colors.success },
              { label: 'Hindered', value: projectResults.hindered, tint: colors.danger },
              { label: 'No change', value: projectResults.noEffect },
              { label: 'Too little data', value: projectResults.inconclusive },
            ]}
          />
          <AdviceHistory
            rows={projectResults.actions}
            calibration={fleet?.calibration ?? null}
            colors={colors}
          />
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.md, marginTop: space.xl }}>
            {projectResults.actions.map((row) => (
              <ResultRowCard key={row.actionId} row={row} colors={colors} showProject={false} />
            ))}
          </div>
        </>
      ) : (
        <div {...slabAttrs} style={{ borderRadius: radius.xl, border: `1px solid ${colors.border}`, background: colors.surface, padding: space.huge }}>
          <p style={{ fontSize: textSize.small, color: colors.textMuted, lineHeight: 1.5, margin: 0 }}>
            No growth actions have been marked implemented on this project yet.
            Send one to a coding agent from Actions, or verify it after you ship
            — then the 7, 14 and 28-day windows land here.
          </p>
        </div>
      )}

      </div>
      <div id="growth-results-all" hidden={scope !== 'all'}>
        {fleet ? <FleetSection fleet={fleet} colors={colors} /> : <p>All-project results are unavailable.</p>}
      </div>
    </section>
  );
}

function FleetHero({ fleet, colors }: { fleet: GrowthFleetResults; colors: ThemeColors }) {
  const trend = fleet.trend ?? [];
  const series = trend.map((p) => p.cumulativeNet);
  const net = lastCumulativeNet(trend);
  const prior = trend.length > 4 ? trend[trend.length - 5].cumulativeNet : null;
  const change = prior == null ? null : net - prior;
  return (
    <GrowHero
      id="results-fleet-net"
      label="Net result, helped minus hindered"
      value={trend.length ? net : fleet.helped - fleet.hindered}
      delta={change != null && change !== 0 ? (
        <Chip kind="count" tone={change > 0 ? 'success' : 'danger'} title="Change over the last 4 weeks">
          {change > 0 ? '▲' : '▼'} {Math.abs(change)} in 4 wks
        </Chip>
      ) : undefined}
      series={series.length >= 2 ? series : undefined}
      seriesLabel={`Cumulative helped minus hindered over ${series.length} weeks`}
      caption={`${fleet.helped} helped · ${fleet.hindered} hindered across ${fleet.projects} project${fleet.projects === 1 ? '' : 's'}`}
      colors={colors}
    />
  );
}

function FleetSection({ fleet, colors }: { fleet: GrowthFleetResults; colors: ThemeColors }) {
  const measured = fleet.helped + fleet.hindered + fleet.noEffect + fleet.inconclusive;
  return (
    <div style={{ marginTop: space.huge }}>
      <h3 style={{
        ...growLabel(colors), margin: `0 0 ${space.xs}px`,
      }}>Across all projects</h3>
      <p style={{ fontSize: textSize.small, color: colors.textMuted, margin: `0 0 ${space.xl}px`, lineHeight: 1.5 }}>
        {measured === 0
          ? 'Once any project has a measured window, the same strategies show up here so a result on one site can inform the next.'
          : `Measured on ${fleet.projects} active project${fleet.projects === 1 ? '' : 's'}. Aggregate and per-category, never merged into one score.`}
      </p>
      {measured > 0 && (
        <>
          <div style={{ marginBottom: space.xl }}>
            <FleetHero fleet={fleet} colors={colors} />
          </div>
          <TallyRow
            colors={colors}
            items={[
              { label: 'Projects', value: fleet.projects },
              { label: 'Helped', value: fleet.helped, tint: colors.success },
              { label: 'Hindered', value: fleet.hindered, tint: colors.danger },
              { label: 'No change', value: fleet.noEffect },
              { label: 'Too little data', value: fleet.inconclusive },
            ]}
          />
          {(fleet.notMeasurable ?? 0) > 0 && (
            <p data-testid="fleet-not-measurable" style={{ fontSize: textSize.micro, color: colors.textDim, margin: `${space.md}px 0 0`, lineHeight: 1.5 }}>
              Not measurable: {(fleet.notMeasurable ?? 0) - (fleet.trackingNeverArrived ?? 0)} shipped but could not be judged
              {(fleet.trackingNeverArrived ?? 0) > 0
                ? ` · ${fleet.trackingNeverArrived} ${NEVER_SHIPPED_LABEL.charAt(0).toLowerCase()}${NEVER_SHIPPED_LABEL.slice(1)}`
                : ''}.
            </p>
          )}
          {(fleet.trend?.length ?? 0) > 0 && (
            <div style={{ marginTop: space.xxl }}>
              <h4 style={{
                ...growLabel(colors), margin: `0 0 ${space.sm}px`,
              }}>Last 12 weeks — cumulative helped minus hindered</h4>
              <GrowthSparkline points={fleet.trend} colors={colors} height={72} />
            </div>
          )}
          {(fleet.byProject?.length ?? 0) > 0 && (
            <div style={{ marginTop: space.xxl }}>
              <h4 style={{
                ...growLabel(colors), margin: `0 0 ${space.md}px`,
              }}>By project</h4>
              <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
                {fleet.byProject.map((row) => (
                  <div
                    key={row.projectId}
                    {...cardAttrs} style={{
                      display: 'flex', alignItems: 'center', gap: space.xl,
                      ...growCard(colors, { r: ROW_R, pad: ROW_PAD }),
                    }}
                  >
                    <div style={{ flex: 1, minWidth: 0 }}>
                      <div style={{ fontFamily: font.display, fontSize: textSize.small, fontWeight: 600, color: colors.text }}>
                        {row.projectName}
                      </div>
                      <div style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim, marginTop: space.xs / 2 }}>
                        {row.helped} helped · {row.hindered} hindered
                        {row.noEffect > 0 ? ` · ${row.noEffect} no change` : ''}
                      </div>
                    </div>
                    <div style={{ width: 140, flexShrink: 0 }}>
                      <GrowthSparkline points={row.points} colors={colors} height={28} showAxis={false} />
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}
          {fleet.categories.length > 0 && (
            <div style={{
              display: 'grid',
              gridTemplateColumns: 'repeat(auto-fill, minmax(220px, 1fr))',
              gap: space.lg,
              marginTop: space.xxl,
            }}>
              {fleet.categories.map((cat) => (
                <CategoryChip key={cat.category} cat={cat} colors={colors} />
              ))}
            </div>
          )}
          {fleet.recent.length > 0 && (
            <div style={{ marginTop: space.xxxl }}>
              <h4 style={{
                ...growLabel(colors), margin: `0 0 ${space.md}px`,
              }}>Recent verdicts</h4>
              <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
                {fleet.recent.map((row) => (
                  <ResultRowCard key={`${row.projectId}-${row.actionId}`} row={row} colors={colors} showProject />
                ))}
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
}

/**
 * "Did Grow's advice work?" — the judged actions grouped by what they did,
 * and how Grow's own predictions held up. The owner's question, answered at a
 * glance: helped, hindered, or no detectable change, each with the actions
 * behind it.
 */
export function AdviceHistory({
  rows, calibration, colors,
}: {
  rows: GrowthResultRow[];
  calibration: CalibrationSummary | null;
  colors: ThemeColors;
}) {
  const groups = groupByVerdict(rows);
  const judged = groups.helped.length + groups.hindered.length + groups.noChange.length;
  const overall = calibration?.overall ?? null;
  const list = (title: string, items: GrowthResultRow[], tint: string, testId: string) => items.length > 0 && (
    <div data-testid={testId} style={{ minWidth: 0 }}>
      <div style={{ ...growLabel(colors, tint), marginBottom: space.xs }}>{title} · {items.length}</div>
      {items.map((row) => (
        <div key={row.actionId} style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5 }}>
          {displayActionTitle(row.title)}
          {formatDeltaPct(row.deltaPct) ? ` (${formatDeltaPct(row.deltaPct)}${row.windowDays ? ` at ${row.windowDays}d` : ''})` : ''}
        </div>
      ))}
    </div>
  );
  return (
    <div data-testid="results-history" style={{ marginTop: space.xxl }}>
      <h4 style={{ ...growLabel(colors), margin: `0 0 ${space.sm}px` }}>Did Grow’s advice work?</h4>
      <p style={{ fontSize: textSize.small, color: colors.textMuted, margin: `0 0 ${space.md}px`, lineHeight: 1.5 }}>
        {judged === 0
          ? 'Nothing judged yet. Each action is tracked from the moment you send or start it, and lands here as its 7, 14 and 28-day windows close.'
          : `${groups.helped.length} helped · ${groups.hindered.length} hindered · ${groups.noChange.length} no detectable change`}
        {groups.notMeasurable.length > 0 ? ` · ${groups.notMeasurable.length} not measurable (shipped, but the events they needed never arrived)` : ''}
        {groups.neverShipped.length > 0 ? ` · ${groups.neverShipped.length} ${NEVER_SHIPPED_LABEL.charAt(0).toLowerCase()}${NEVER_SHIPPED_LABEL.slice(1)}` : ''}
        {groups.undecided.length > 0 ? ` · ${groups.undecided.length} with too little data to say` : ''}
      </p>
      {judged > 0 && (
        <div style={{
          display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(200px, 1fr))', gap: space.lg,
        }}>
          {list('Helped', groups.helped, colors.success, 'history-helped')}
          {list('Hindered', groups.hindered, colors.danger, 'history-hindered')}
          {list('No detectable change', groups.noChange, colors.textDim, 'history-no-change')}
        </div>
      )}
      {/* Not measurable, two different ways, never merged: a change that
          shipped and could not be judged, and a two-step action whose
          tracking never arrived — whose change was never shipped at all. */}
      {(groups.notMeasurable.length > 0 || groups.neverShipped.length > 0) && (
        <div style={{
          display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(200px, 1fr))', gap: space.lg,
          marginTop: space.md,
        }}>
          {list('Shipped, not measurable', groups.notMeasurable, colors.textDim, 'history-not-measurable')}
          {list(NEVER_SHIPPED_LABEL, groups.neverShipped, colors.textDim, 'history-never-shipped')}
        </div>
      )}
      {overall && overall.n > 0 && (
        <p data-testid="results-calibration" style={{ fontSize: textSize.micro, color: colors.textDim, margin: `${space.md}px 0 0`, lineHeight: 1.5 }}>
          Grow’s own predictions, across your projects: {formatLift(overall.meanPredicted)} predicted on
          average, {formatLift(overall.meanObserved)} measured; {overall.within} of {overall.n} landed inside
          the predicted range. Categories that over-promised have their new scores damped
          {calibration && calibration.categories.some((g) => g.factor < 1)
            ? ` (${calibration.categories.filter((g) => g.factor < 1).map((g) => `${g.key} ×${g.factor.toFixed(2)}`).join(', ')})`
            : ''}.
        </p>
      )}
    </div>
  );
}

function TallyRow({
  colors, items,
}: {
  colors: ThemeColors;
  items: { label: string; value: number; tint?: string }[];
}) {
  return (
    // A grid, not a wrapping flex row: six tallies wrapped 5 + 1 in the
    // ~520px column beside the docked chat, leaving "Too little data" alone on
    // a second row. Six cap at three per row (3×2); fewer share one row.
    <div
      data-testid="results-tally"
      style={{
        display: 'grid',
        gridTemplateColumns: evenTileColumns(items.length === 6 ? 3 : items.length, 88, space.md),
        gap: space.md,
      }}
    >
      {items.map((item) => (
        <div
          key={item.label}
          style={{
            background: colors.fillSubtle,
            borderRadius: CARD_INNER_R, padding: `${space.md}px ${space.xl}px`, minWidth: 88,
          }}
        >
          <div style={{
            ...growLabel(colors), marginBottom: space.xs / 2,
          }}>{item.label}</div>
          <div style={{
            fontFamily: font.display, fontSize: textSize.title, fontWeight: 600,
            color: item.tint ?? colors.text, fontVariantNumeric: 'tabular-nums',
          }}>{item.value}</div>
        </div>
      ))}
    </div>
  );
}

function CategoryChip({ cat, colors }: { cat: GrowthCategorySummary; colors: ThemeColors }) {
  const key = normalizeActionCategory(cat.category);
  const label = ACTION_CATEGORY_LABELS[key] ?? cat.category;
  const delta = formatDeltaPct(cat.medianDeltaPct);
  return (
    <div {...cardAttrs} style={{
      ...growCard(colors, { r: CARD_R, pad: CARD_PAD }),
    }}>
      <div style={{
        ...growLabel(colors), marginBottom: space.sm,
      }}>{label}</div>
      <div style={{ fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.45 }}>
        Helped {cat.helped} · hindered {cat.hindered} · no change {cat.noEffect}
        {cat.projects > 0 ? ` · ${cat.projects} project${cat.projects === 1 ? '' : 's'}` : ''}
        {delta ? ` · median ${delta}` : ''}
      </div>
    </div>
  );
}

export function ResultRowCard({
  row, colors, showProject,
}: {
  row: GrowthResultRow;
  colors: ThemeColors;
  showProject: boolean;
}) {
  const v = row.notShipped
    ? { label: NEVER_SHIPPED_LABEL, color: colors.textDim }
    : verdictLabel(row.verdict, colors);
  const delta = formatDeltaPct(row.deltaPct);
  const cat = ACTION_CATEGORY_LABELS[normalizeActionCategory(row.category)] ?? row.category;
  return (
    <div {...cardAttrs} style={{
      ...growCard(colors, { r: CARD_R, pad: CARD_PAD }),
    }}>
      {/* Category and verdict share the top line; the title gets the card's
          full width below them. Sharing a row with the verdict squeezed the
          title into a ~230px column at the docked-chat width, where three
          lines held barely a sentence. */}
      <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md, flexWrap: 'wrap' }}>
        <span style={{
          fontFamily: font.mono, fontSize: textSize.micro,
          color: colors.textDim,
        }}>{cat}</span>
        <div style={{ flex: 1 }} />
        <span style={{ fontFamily: font.mono, fontSize: textSize.micro, color: v.color }}>
          {row.verdict ? v.label : statusLabel(row.status)}
          {delta ? ` · ${delta}` : ''}
          {row.windowDays ? ` at ${row.windowDays}d` : ''}
        </span>
      </div>
      <div style={{
        ...ACTION_TITLE_CLAMP,
        marginTop: space.xs,
        fontFamily: font.display, fontSize: textSize.body, fontWeight: 600, color: colors.text,
      }}>
        {displayActionTitle(row.title)}
      </div>
      <div style={{ fontSize: textSize.micro, color: colors.textDim, marginTop: space.xs }}>
        {showProject ? `${row.projectName} · ` : ''}
        {row.targetMetric && row.targetDir
          ? `${row.targetMetric} ${row.targetDir}`
          : statusLabel(row.status)}
      </div>
    </div>
  );
}
