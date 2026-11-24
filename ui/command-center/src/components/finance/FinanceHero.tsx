/**
 * Finance hero numbers: a glass tile with one big figure, an optional delta
 * chip, an optional sparkline that draws in ONCE (first reveal), and an
 * optional next-step line. The figures come from the board the caller already
 * holds; nothing here invents data. A series of fewer than two real points
 * draws no sparkline, and no delta chip is shown without a real comparison.
 */
import { useId } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { FiArrowDownRight, FiArrowUpRight } from 'react-icons/fi';
import { duration, ease, font, radius, space, tabularNums, textSize, type } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { cardAttrs, cardSurface } from '../common/Card';
import { sparklinePolyline } from '../grow/growthTrend';

const DRAW_CSS = `
@keyframes pa-fin-draw { from { stroke-dashoffset: 1; } to { stroke-dashoffset: 0; } }
@keyframes pa-fin-fade { from { opacity: 0; } to { opacity: 1; } }
.pa-fin-draw { stroke-dasharray: 1; stroke-dashoffset: 0; animation: pa-fin-draw ${duration.slow * 2}ms ${ease.out} both; }
.pa-fin-area { animation: pa-fin-fade ${duration.slow * 2}ms ${ease.out} both; }
html[data-reduce-motion='true'] .pa-fin-draw, html[data-reduce-motion='true'] .pa-fin-area { animation: none; }
@media (prefers-reduced-motion: reduce) { .pa-fin-draw, .pa-fin-area { animation: none; } }
`;
function ensureDrawStyles(): void {
  if (typeof document === 'undefined' || document.getElementById('pa-fin-draw')) return;
  const el = document.createElement('style');
  el.id = 'pa-fin-draw';
  el.textContent = DRAW_CSS;
  document.head.appendChild(el);
}
ensureDrawStyles();

export interface DeltaChipProps {
  /** Already formatted, e.g. "+3.8%". */
  text: string;
  /** Whether the change is good, bad, or neutral for the owner. */
  tone: 'good' | 'bad' | 'flat';
  up: boolean;
  label?: string;
}

/** A small delta chip: arrow, figure, and what it is compared to. A fill, not glass. */
export function DeltaChip({ text, tone, up, label }: DeltaChipProps) {
  const { colors } = useTheme();
  const ink = tone === 'good' ? colors.success : tone === 'bad' ? colors.danger : colors.textMuted;
  const Arrow = up ? FiArrowUpRight : FiArrowDownRight;
  return (
    <span
      data-testid="finance-delta-chip"
      style={{
        display: 'inline-flex', alignItems: 'center', gap: space.xxs,
        padding: `${space.xxs}px ${space.md}px`, borderRadius: radius.pill,
        background: colors.fillSubtle, color: ink, fontSize: textSize.micro, fontWeight: 600, ...tabularNums,
      }}
    >
      <Arrow size={12} aria-hidden="true" />
      {text}
      {label && <span style={{ color: colors.textMuted, fontWeight: 500, marginLeft: space.xxs }}>{label}</span>}
    </span>
  );
}

/** A sparkline over real values. The line draws in once, when it first mounts
 *  (the draw is a CSS animation attached at mount, so a data refresh that
 *  re-renders it does not replay). Reduce Motion: it is simply there. */
export function HeroSparkline({
  values, color, label, height = 44, testId = 'finance-hero-sparkline',
}: { values: number[]; color: string; label: string; height?: number; testId?: string }) {
  const gid = useId();
  if (values.length < 2) return null;
  const W = 240;
  const H = 40;
  const poly = sparklinePolyline(values, W, H);
  if (!poly) return null;
  const area = `${poly} ${W},${H} 0,${H}`;
  return (
    <svg
      data-testid={testId}
      viewBox={`0 0 ${W} ${H}`}
      preserveAspectRatio="none"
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
      <polygon className="pa-fin-area" points={area} fill={`url(#${gid})`} />
      <polyline
        className="pa-fin-draw"
        pathLength={1}
        points={poly}
        fill="none"
        stroke={color}
        strokeWidth={1.75}
        strokeLinejoin="round"
        strokeLinecap="round"
        vectorEffect="non-scaling-stroke"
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
  caption?: ReactNode;
  /** The next step this tile carries (a link-style action), if any. */
  next?: ReactNode;
  testId?: string;
  style?: CSSProperties;
}

/** The glass hero tile. */
export function HeroStat({
  colors, label, value, tone, delta, series, seriesLabel, seriesTestId, seriesColor, caption, next, testId, style,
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
        <span
          style={{
            fontFamily: font.display, fontSize: 30, fontWeight: 600, lineHeight: 1.1, letterSpacing: '-0.02em',
            ...tabularNums, color: tone ?? colors.text,
          }}
        >
          {value}
        </span>
        {delta && <DeltaChip {...delta} />}
      </div>
      {caption && <div style={{ ...type.caption, color: colors.textMuted }}>{caption}</div>}
      {series && series.length >= 2 && (
        <div style={{ marginTop: space.sm }}>
          <HeroSparkline values={series} color={seriesColor ?? colors.success} label={seriesLabel ?? `${label} trend`} testId={seriesTestId} />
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
