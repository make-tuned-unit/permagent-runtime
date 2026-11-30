/**
 * GrowHero: the one big number on a Grow lens. A glass card holding the
 * figure, a delta chip, a sparkline of the REAL series behind it, and (when
 * there is one) the next step. Direction thread 1/2/6/7 of
 * UI_DIRECTION_FROM_REELS_2026-11-24: number first, trend beside it, the card
 * says what to do next.
 *
 * The sparkline draws in once, the first time this hero id is ever revealed in
 * the session (stroke-dashoffset, transform-free), and never again on a tab
 * switch or a refetch. Reduced motion paints it finished.
 */
import type { ReactNode } from 'react';
import { cardAttrs } from '../common/Card';
import { font, hero, radius, shape, space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { AnimatedNumber } from '../common/AnimatedNumber';
import { drawTransition, sparkPaths, sparkPoints, useDrawIn, useDrawSettled, useSparkWidth } from '../common/sparkline';

const W = 240;
const H = 64;

/** Points of a series inside the sparkline box. Exported for the tests. */
export function heroSparkPoints(series: readonly number[], width = W): { x: number; y: number }[] {
  return sparkPoints(series, width, H);
}

function Spark({ id, series, colors, label }: { id: string; series: readonly number[]; colors: ThemeColors; label: string }) {
  const { reduceMotion } = useTheme();
  const ready = series.length >= 2;
  const { ref, width } = useSparkWidth<SVGSVGElement>(W, ready);
  const paths = sparkPaths(series, width, H);
  const on = useDrawIn(id, paths !== null);
  const settled = useDrawSettled(on, reduceMotion);
  if (!paths) return null;
  const { line, area, end } = paths;
  return (
    <svg
      ref={ref}
      data-testid="grow-hero-spark"
      viewBox={`0 0 ${width} ${H}`} width="100%" height={H}
      role="img" aria-label={label} style={{ display: 'block', overflow: 'visible' }}
    >
      <polygon points={area} fill={colors.text} opacity={on ? 0.07 : 0} style={{ transition: drawTransition(reduceMotion, 'opacity') }} />
      <polyline
        points={line} fill="none" stroke={colors.text} strokeOpacity={0.9} strokeWidth={2}
        strokeLinejoin="round" strokeLinecap="round"
        pathLength={settled ? undefined : 1}
        strokeDasharray={settled ? undefined : 1}
        strokeDashoffset={settled ? undefined : (on ? 0 : 1)}
        style={{ transition: settled ? undefined : drawTransition(reduceMotion) }}
      />
      <circle cx={end.x} cy={end.y} r={3} fill={colors.text} opacity={on ? 1 : 0} />
    </svg>
  );
}

export interface GrowHeroProps {
  /** Stable id: the draw-in plays once per id. */
  id: string;
  label: string;
  value: number | null;
  /** Shown instead of the number when `value` is null. */
  emptyValue?: string;
  suffix?: string;
  delta?: ReactNode;
  /** The real series behind the number, oldest first. Omit when there is none. */
  series?: readonly number[];
  seriesLabel?: string;
  caption?: ReactNode;
  /** The next step (one Button, usually). */
  action?: ReactNode;
  colors: ThemeColors;
  'data-testid'?: string;
}

export function GrowHero({
  id, label, value, emptyValue = '—', suffix, delta, series, seriesLabel, caption, action, colors, ...rest
}: GrowHeroProps) {
  const hasSpark = !!series && series.length >= 2;
  return (
    <div
      {...cardAttrs}
      data-testid={rest['data-testid'] ?? 'grow-hero'}
      style={{
        borderRadius: shape.card, padding: space.xxxl, background: colors.surface, border: `1px solid ${colors.border}`,
        display: 'grid', gridTemplateColumns: hasSpark ? 'minmax(0, 1fr) minmax(160px, 0.9fr)' : 'minmax(0, 1fr)',
        gap: space.xxxl, alignItems: 'end',
      }}
    >
      <div style={{ minWidth: 0 }}>
        <div style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim }}>{label}</div>
        <div style={{ display: 'flex', alignItems: 'baseline', gap: space.lg, flexWrap: 'wrap', marginTop: space.sm }}>
          <div style={{ fontFamily: font.display, ...hero, color: colors.text }}>
            {value != null ? <AnimatedNumber value={value} suffix={suffix} /> : emptyValue}
          </div>
          {delta}
        </div>
        {caption && <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.sm, lineHeight: 1.45 }}>{caption}</div>}
        {action && <div style={{ marginTop: space.xl, display: 'flex', gap: space.md, alignItems: 'center', flexWrap: 'wrap', borderRadius: radius.md }}>{action}</div>}
      </div>
      {hasSpark && <Spark id={id} series={series!} colors={colors} label={seriesLabel ?? `${label} trend`} />}
    </div>
  );
}
