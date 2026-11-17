import { memo, useEffect, useState } from 'react';
import { font, shape, space, textSize } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { SectionTitle, EmptyNote, StatCompact, CardScrollBody } from '../atoms';
import { apiFetch } from '../../../lib/api';
import { navigateToTool, useCommandCenter } from '../../../lib/store';
import { GrowthSparkline } from '../../grow/GrowthSparkline';
import type { GrowthResultsData } from '../../grow/growthResults';
import { lastCumulativeNet } from '../../grow/growthTrend';

import { Tooltip } from '../../common/Tooltip';
import { pressable } from '../../common/pressable';
import { ListRow } from '../../common/ListRow';
import { ShapeInsetContext } from '../../common/Glass';
import { cardSurface } from '../../common/Card';
/**
 * Home-dashboard view of growth actions taken — fleet trend, then each project.
 *
 * Grow's Actions lens is for deciding what to do; Tracking is one card's
 * windows. This card answers "is the work paying off?" with a 12-week
 * cumulative helped-minus-hindered line across every active project, and
 * the same line per project underneath.
 */
export const GrowthResultsCard = memo(function GrowthResultsCard() {
  const { colors } = useTheme();
  const setOpenGrowLens = useCommandCenter((s) => s.setOpenGrowLens);
  const growProject = useCommandCenter((s) => s.growProject);
  const [data, setData] = useState<GrowthResultsData | null>(null);
  const [error, setError] = useState(false);

  useEffect(() => {
    let alive = true;
    apiFetch<GrowthResultsData>('/api/growth-results')
      .then((d) => {
        if (!alive) return;
        setData(d);
        setError(false);
      })
      .catch(() => {
        if (!alive) return;
        setError(true);
      });
    return () => { alive = false; };
  }, []);

  const openFleet = () => {
    setOpenGrowLens('results');
    navigateToTool('grow');
  };

  const openProject = (projectId: string) => {
    setOpenGrowLens('results');
    growProject(projectId);
  };

  const fleet = data?.fleet;
  const measured = fleet
    ? fleet.helped + fleet.hindered + fleet.noEffect + fleet.inconclusive
    : 0;
  const trend = fleet?.trend ?? [];
  const byProject = fleet?.byProject ?? [];
  const hasTrend = trend.some((p) => p.helped + p.hindered + p.noEffect > 0);
  const summary = fleet ? growthSummary(fleet) : null;

  return (
    <div
      style={{
        height: '100%', boxSizing: 'border-box',
        ...cardSurface(colors),
        padding: space.xxl,
        display: 'flex', flexDirection: 'column',
        overflow: 'hidden',
      }}
    >
      <Tooltip content="Open growth results">
        <div {...pressable(openFleet, { label: 'Open growth results' })} style={{ cursor: 'pointer' }}>
          <SectionTitle title="Growth" right={summary?.right} />
        </div>
      </Tooltip>

      {error ? (
        <EmptyNote hint="Open Grow → Results to try again">Couldn’t load growth results</EmptyNote>
      ) : !fleet ? (
        <EmptyNote>Loading…</EmptyNote>
      ) : measured === 0 && !hasTrend ? (
        <EmptyNote hint="Send an action to a coding agent, then verify it — 7/14/28-day windows land here">
          No growth actions measured yet
        </EmptyNote>
      ) : (
        <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}>
          <div style={{
            // Capped (R3, coordinator 2560px round 2): an unbounded 4-column
            // `1fr` grid stretched to the card's full width spread Helped /
            // Hindered / No change / Inconclusive ~2,000px apart on a wide
            // card — four numbers that belong to one summary read as four
            // unrelated ones. Same 720px ceiling as the by-project row below
            // (GrowthProjectRow), so every label/value cluster in this card
            // stays a readable width no matter how wide the card is drawn.
            display: 'grid', gridTemplateColumns: 'repeat(4, minmax(0, 1fr))',
            gap: `${space.lg}px ${space.xl}px`, maxWidth: 720,
          }}>
            <StatCompact label="Helped" value={fleet.helped} cyan={fleet.helped > 0} />
            <StatCompact label="Hindered" value={fleet.hindered} />
            <StatCompact label="No change" value={fleet.noEffect} />
            <StatCompact label="Inconclusive" value={fleet.inconclusive} />
          </div>

          {summary?.allInconclusive && (
            // Every measured window came back inconclusive. Without this the
            // card read "13 measured" over Helped 0 / Hindered 0 / No change 0
            // and flat lines — which looks like the numbers failed to load.
            <div data-testid="growth-inconclusive-note" style={{ marginTop: space.lg }}>
              <EmptyNote hint="Inconclusive means the change stayed inside the project's normal week-to-week swing — the common result at low traffic. Later windows may still decide it.">
                No verdict yet: all {measured} measured window{measured === 1 ? ' was' : 's were'} inconclusive
              </EmptyNote>
            </div>
          )}

          {/* A 12-week line with no decisive verdict in it is a flat zero: it
              says nothing the note above does not, and reads as broken. */}
          {hasTrend && trend.length > 0 && (
            <Tooltip content="All projects, last 12 weeks">
              <div {...pressable(openFleet, { label: 'All projects, last 12 weeks — open growth results' })} style={{ cursor: 'pointer', marginTop: space.xl }}>
                <div style={{
                  fontFamily: font.mono, fontSize: 9, letterSpacing: '0.08em',
                  textTransform: 'uppercase', color: colors.textDim, marginBottom: space.xs,
                }}>All projects</div>
                <GrowthSparkline points={trend} colors={colors} height={52} />
              </div>
            </Tooltip>
          )}

          {byProject.length > 0 && (
            <CardScrollBody testId="growth-by-project" style={{ marginTop: space.lg }}>
              <div style={{
                fontFamily: font.mono, fontSize: 9, letterSpacing: '0.08em',
                textTransform: 'uppercase', color: colors.textDim, marginBottom: space.xs,
              }}>By project</div>
              {/* Rows read the card's corner (cardSurface, padding 16):
                  max(12 − 16, 4) = 4, the radius they were drawn with. */}
              <ShapeInsetContext.Provider value={{ radius: shape.card, padding: space.xxl }}>
              {byProject.map((row) => {
                const net = lastCumulativeNet(row.points);
                const decisive = row.helped + row.hindered + row.noEffect > 0;
                return (
                  // The whole row is one control with a three-part body (a
                  // truncating name, a stats line, a fixed-width sparkline):
                  // a ListRow with a custom body (C2).
                  <GrowthProjectRow
                      key={row.projectId}
                      onClick={() => openProject(row.projectId)}
                      title={`Open ${row.projectName} results`}
                    >
                      <span style={{
                        fontFamily: font.body, fontSize: textSize.caption, color: colors.text,
                        overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap',
                        minWidth: 0, flex: 1,
                      }}>{row.projectName}</span>
                      <span style={{
                        fontFamily: font.mono, fontSize: 10, color: colors.textDim, flexShrink: 0,
                      }}>
                        {decisive ? (
                          <>
                            {row.helped} helped
                            {row.hindered > 0 ? ` · ${row.hindered} hindered` : ''}
                            {net !== 0 ? ` · ${net > 0 ? '+' : ''}${net}` : ''}
                          </>
                        ) : 'inconclusive so far'}
                      </span>
                      <div style={{ width: 88, flexShrink: 0, visibility: decisive ? 'visible' : 'hidden' }}>
                        <GrowthSparkline
                          points={row.points}
                          colors={colors}
                          height={22}
                          showAxis={false}
                          stroke={net < 0 ? colors.danger : colors.cyan}
   />
                      </div>
                    </GrowthProjectRow>
                );
              })}
              </ShapeInsetContext.Provider>
            </CardScrollBody>
          )}
        </div>
      )}
    </div>
  );
});

/**
 * The per-project row (C2): a plain ListRow with the row's own three-part
 * body. Hover and press are the row recipe's instant fills over the card's
 * `surface` (it was a raw `<button>` with JS hover/press flags and a 120ms
 * fade — spec §4.2: row hover is instant); focus is the row's inset ring.
 * The hairline above each row stays.
 */
function GrowthProjectRow({
  onClick, title, children,
}: {
  onClick: () => void;
  title: string;
  children: React.ReactNode;
}) {
  const { colors } = useTheme();
  return (
    <Tooltip content={title}>
      <ListRow
        variant="plain"
        data-card-row=""
        onOpen={onClick}
        label={title}
        style={{
          display: 'flex', alignItems: 'center',
          padding: `${space.sm}px 0`,
          borderTop: `1px solid ${colors.border}`,
        }}
      >
        {/* dagK coordinator, 2560px pass: this row used to be the flex
            container itself, so a card stretched to the full 12-column grid
            (fillHoles) put the project name at the left edge and its stats
            ~1,800px away at the right edge — readable as two unrelated lines,
            not one row. Capped at a readable width (R3), the name/stats/
            sparkline cluster together regardless of how wide the card is
            drawn; the row's hit target and hover fill still span the card. */}
        <span style={{ display: 'flex', alignItems: 'center', gap: space.lg, width: '100%', maxWidth: 720, minWidth: 0 }}>
          {children}
        </span>
      </ListRow>
    </Tooltip>
  );
}

/**
 * The card's headline numbers, said without contradiction.
 *
 * "Measured" counts every judged window — helped, hindered, no change AND
 * inconclusive (`tally_verdicts` in growth_actions.rs folds `inconclusive` and
 * `confounded` together). The stat row used to show only the first three, so a
 * fleet whose 13 windows were all inconclusive read "13 measured" beside three
 * zeros. The fourth number is now on the card, and the all-inconclusive case
 * is named.
 */
export function growthSummary(fleet: {
  helped: number; hindered: number; noEffect: number; inconclusive: number; projects: number;
}): { measured: number; decisive: number; allInconclusive: boolean; right: string | undefined } {
  const decisive = fleet.helped + fleet.hindered + fleet.noEffect;
  const measured = decisive + fleet.inconclusive;
  if (measured === 0) return { measured, decisive, allInconclusive: false, right: undefined };
  const projects = fleet.projects > 0 ? ` · ${fleet.projects} project${fleet.projects === 1 ? '' : 's'}` : '';
  return {
    measured,
    decisive,
    allInconclusive: decisive === 0,
    right: `${measured} measured${projects}`,
  };
}
