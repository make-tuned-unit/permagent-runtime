/**
 * Finance hero numbers: a glass tile with one big figure, an optional delta
 * chip, an optional sparkline that draws in ONCE (first reveal), and an
 * optional next-step line. The figures come from the board the caller already
 * holds; nothing here invents data. A series of fewer than two real points
 * draws no sparkline, and no delta chip is shown without a real comparison.
 */
import { useId } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { font, hero, space, type } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { cardAttrs, cardSurface } from '../common/Card';
import { DeltaChip } from '../common/DeltaChip';
import type { DeltaChipProps } from '../common/DeltaChip';
import { drawTransition, sparkPaths, useDrawIn, useDrawSettled, useSparkWidth } from '../common/sparkline';
import { ChangedValue } from '../common/ChangedValue';

/** A sparkline over real values. The line draws in once per id per session
 *  (`useDrawIn`), so a data refresh or a tab switch does not replay it. Reduce
 *  Motion: it is simply there. The `<svg>` lives here; the math is shared. */
export function HeroSparkline({
  values, color, label, height = 44, testId = 'finance-hero-sparkline', id = testId + label,
}: { values: number[]; color: string; label: string; height?: number; testId?: string; id?: string }) {
  const gid = useId();
  const { reduceMotion } = useTheme();
  const ready = values.length >= 2;
  const { ref, width } = useSparkWidth<SVGSVGElement>(240, ready);
  const H = height;
  const paths = sparkPaths(values, width, H, 2);
  const on = useDrawIn(id, paths !== null);
  const settled = useDrawSettled(on, reduceMotion);
  if (!paths) return null;
  return (
    <svg
      ref={ref}
      data-testid={testId}
      viewBox={`0 0 ${width} ${H}`}
      width="100%"
      height={height}
      role="img"
      aria-label={label}
      style={{ display: 'block', overflow: 'visible' }}
    >
      <defs>
        <linearGradient id={gid} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0" stopColor={color} stopOpacity={0.28} />
          <stop offset="1" stopColor={color} stopOpacity={0} />
        </linearGradient>
      </defs>
      <polygon points={paths.area} fill={`url(#${gid})`} opacity={on ? 1 : 0} style={{ transition: drawTransition(reduceMotion, 'opacity') }} />
      <polyline
        pathLength={settled ? undefined : 1}
        strokeDasharray={settled ? undefined : 1}
        strokeDashoffset={settled ? undefined : (on ? 0 : 1)}
        points={paths.line}
        fill="none"
        stroke={color}
        strokeWidth={1.75}
        strokeLinejoin="round"
        strokeLinecap="round"
        style={{ transition: settled ? undefined : drawTransition(reduceMotion) }}
      />
    </svg>
  );
}

export interface HeroStatProps {
  colors: ThemeColors;
  label: string;
  value: string;
  tone?: string;
  delta?: DeltaChipProps | null;
  series?: number[];
  seriesLabel?: string;
  seriesTestId?: string;
  seriesColor?: string;
  /** What the line covers and what each point means, in words (a chart with no stated timeframe says nothing). */
  seriesCaption?: ReactNode;
  caption?: ReactNode;
  /** The next step this tile carries (a link-style action), if any. */
  next?: ReactNode;
  testId?: string;
  style?: CSSProperties;
}

/** The glass hero tile. */
export function HeroStat({
  colors, label, value, tone, delta, series, seriesLabel, seriesTestId, seriesColor, seriesCaption, caption, next, testId, style,
}: HeroStatProps) {
  return (
    <section
      {...cardAttrs}
      data-testid={testId}
      style={{
        ...cardSurface(colors), padding: space.xxl, minWidth: 0, display: 'flex', flexDirection: 'column', gap: space.sm,
        ...style,
      }}
    >
      <div style={{ ...type.label, color: colors.textMuted }}>{label}</div>
      <div style={{ display: 'flex', alignItems: 'baseline', gap: space.lg, flexWrap: 'wrap' }}>
        <ChangedValue
          text={value}
          data-testid={testId ? `${testId}-value` : undefined}
          style={{
            fontFamily: font.display, ...hero, color: tone ?? colors.text,
          }}
        />
        {delta && <DeltaChip testId="finance-delta-chip" {...delta} />}
      </div>
      {caption && <div style={{ ...type.caption, color: colors.textMuted }}>{caption}</div>}
      {series && series.length >= 2 && (
        <div style={{ marginTop: space.sm }}>
          <HeroSparkline values={series} color={seriesColor ?? colors.success} label={seriesLabel ?? `${label} trend`} testId={seriesTestId} />
          {seriesCaption && <div data-testid="finance-series-caption" style={{ ...type.caption, color: colors.textMuted, marginTop: space.xs }}>{seriesCaption}</div>}
        </div>
      )}
      {next && <div style={{ marginTop: 'auto', paddingTop: space.md }}>{next}</div>}
    </section>
  );
}

/** Percent change of `now` against `base`; null when there is no honest base. */
export function pctChange(now: number, base: number): number | null {
  if (!Number.isFinite(now) || !Number.isFinite(base) || Math.abs(base) < 1e-9) return null;
  return ((now - base) / Math.abs(base)) * 100;
}

export function fmtPct(p: number): string {
  const a = Math.abs(p);
  return `${p >= 0 ? '+' : '−'}${a < 10 ? a.toFixed(1) : Math.round(a)}%`;
}
