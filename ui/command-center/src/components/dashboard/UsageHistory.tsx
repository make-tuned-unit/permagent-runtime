import { memo, useId, useMemo, useState, type MouseEvent } from 'react';
import type { SpendHistory } from '../../lib/api';
import { radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { formatTokens, formatUsd } from '../settings/format';

const hourFormatter = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });

const count = (n: number) => Number.isSafeInteger(n) && n >= 0;

export function recordedStarts(values?: number[] | null): number[] | null {
  return Array.isArray(values) && values.length === 24 && values.every(count) &&
    count(values.reduce((sum, n) => sum + n, 0)) ? values : null;
}

function validHistory(value?: SpendHistory | null): value is SpendHistory {
  if (!value || !count(value.throughUnixSeconds) || value.throughUnixSeconds < 86400 ||
      !Number.isFinite(new Date(value.throughUnixSeconds * 1000).getTime()) ||
      !Array.isArray(value.hours) || value.hours.length !== 24) return false;
  let dollars = 0, tokens = 0, calls = 0;
  for (const row of value.hours) {
    if (!row || !count(row.calls) || !count(row.estimatedCalls) || row.estimatedCalls > row.calls ||
        !count(row.tokens) || !(row.costUsd === null || (Number.isFinite(row.costUsd) && row.costUsd >= 0)) ||
        (row.calls === 0 && (row.tokens !== 0 || row.costUsd !== 0))) return false;
    dollars += row.costUsd ?? 0;
    tokens += row.tokens;
    calls += row.calls;
  }
  return Number.isFinite(dollars) && count(tokens) && count(calls);
}

type PlotProps = {
  values: (number | null)[];
  label: string;
  describe: (hour: number) => string;
  select: (hour?: number) => void;
  hour?: number;
  peak?: number;
};

// A single keyboard stop per chart. Keep the pointer and keyboard on the
// same 24 real intervals, including quiet ones and unpriced calls.
export const HourPlot = memo(function HourPlot({ values, label, describe, select, hour, peak }: PlotProps) {
  const { colors } = useTheme();
  const id = useId().replace(/:/g, '');
  const [focused, setFocused] = useState(false);
  const current = hour ?? 23;
  const point = (e: MouseEvent<HTMLDivElement>) => {
    const box = e.currentTarget.getBoundingClientRect();
    if (box.width <= 0) return;
    const next = Math.min(23, Math.max(0, Math.floor(24 * (e.clientX - box.left) / box.width)));
    if (next !== hour) select(next);
  };
  const spend = peak == null;
  const height = spend ? 38 : 22;
  const { points, runs } = useMemo(() => {
    const limit = peak ?? Math.max(0, ...values.map(n => n ?? 0));
    const pts = values.map((v, i) => ({
      x: i * 10 + 5, y: height - 2 - (limit && v != null ? v / limit * (height - 5) : 0),
      known: v != null,
    }));
    // Draw each uninterrupted run separately. A missing price is neither
    // zero nor a line connecting the two known neighbors.
    const nextRuns: (typeof pts)[] = [];
    if (spend) pts.forEach((p, i) => {
      if (!p.known) return;
      if (!pts[i - 1]?.known) nextRuns.push([]);
      nextRuns[nextRuns.length - 1].push(p);
    });
    return { points: pts, runs: nextRuns };
  }, [values, peak, spend, height]);
  return <div role="slider" aria-label={label} tabIndex={0} aria-valuemin={0} aria-valuemax={23}
    aria-valuenow={current} aria-valuetext={describe(current)}
    onFocus={() => { setFocused(true); select(hour ?? 23); }}
    onBlur={() => { setFocused(false); select(); }}
    onClick={point} onPointerMove={point}
    onPointerLeave={() => { if (!focused) select(); }}
    onKeyDown={event => {
      const next = ({ ArrowLeft: current - 1, ArrowDown: current - 1, ArrowUp: current + 1,
        ArrowRight: current + 1, Home: 0, End: 23, PageDown: current - 6, PageUp: current + 6 } as Record<string, number>)[event.key];
      if (event.key === 'Escape') { select(); event.currentTarget.blur(); }
      if (Number.isFinite(next)) { event.preventDefault(); select(Math.min(23, Math.max(0, next))); }
    }}
    style={{ height, minWidth: 0, cursor: 'crosshair', borderRadius: radius.sm,
      outline: focused ? '2px solid ' + colors.accentText : undefined, outlineOffset: 2 }}>
    <svg aria-hidden="true" width="100%" height={height} viewBox={`0 0 240 ${height}`} preserveAspectRatio="none" style={{ display: 'block' }}>
      <defs>
        <linearGradient id={id}>
          <stop stopColor={colors.purpleBright} /><stop offset="1" stopColor={colors.cyan} />
        </linearGradient>
        <linearGradient id={id + 'fill'} x2="0" y2="1">
          <stop stopColor={colors.cyan} stopOpacity=".28" /><stop offset="1" stopColor={colors.cyan} stopOpacity=".02" />
        </linearGradient>
      </defs>
      {spend && <path d={`M0,${height - 2}H240`} stroke={colors.border} strokeDasharray="2 3" />}
      {runs.map(run => {
        const first = run[0], last = run[run.length - 1];
        if (run.length === 1) return <circle key={first.x} cx={first.x} cy={first.y} r={2} fill={colors.cyan} />;
        const d = 'M' + run.map(p => p.x + ',' + p.y).join(' L');
        return <g key={first.x}>
          <path d={d + ` V${height} H${first.x}Z`} fill={`url(#${id}fill)`} />
          <path d={d} stroke={`url(#${id})`} fill="none" strokeWidth={2} vectorEffect="non-scaling-stroke" strokeLinejoin="round" />
          <circle cx={last.x} cy={last.y} r="1.8" fill={colors.cyan} />
        </g>;
      })}
      {points.map(({ x, y, known }, i) => {
        if (!known) return <path key={x} d={`M${x - 2} ${height - 2}l4 -5`} stroke={colors.warningText} vectorEffect="non-scaling-stroke" strokeWidth={2} />;
        if (!spend) return <rect key={x} x={x - 3.7} y={y} width="7.4" height={height - y} rx="1.4"
          fill={hour === i ? colors.text : values[i] ? colors.cyan : colors.border}
          opacity={hour == null || i === hour ? 1 : .55} />;
        return null;
      })}
      {spend && hour != null && <g>
        <path d={`M${points[hour].x} 0V${height}`} stroke={colors.textDim} strokeWidth={1} vectorEffect="non-scaling-stroke" />
        {points[hour].known && <circle cx={points[hour].x} cy={points[hour].y} fill={colors.text} r={2.8} />}
      </g>}
    </svg>
  </div>;
});

export const SpendTrend = memo(function SpendTrend({ history, unit }: { history?: SpendHistory | null; unit: 'costUsd' | 'tokens' }) {
  const { colors } = useTheme();
  const [hour, select] = useState<number>();
  const isValid = useMemo(() => validHistory(history), [history]);
  if (history === undefined) return null;
  if (!isValid || !history) return <span style={{ color: colors.textMuted, fontSize: textSize.caption }}>24-hour history unavailable</span>;
  const rows = history.hours;
  const hours = rows.map(h => h[unit]);
  const shown = hour == null ? rows : [rows[hour]];
  const calls = shown.reduce((sum, h) => sum + h.calls, 0);
  const estimated = shown.some(h => h.estimatedCalls > 0);
  const format = unit === 'costUsd' ? formatUsd : formatTokens;
  const pretty = (n: number | null) => n === null ? 'Price missing' : format(n);
  const total = shown.some(h => h[unit] == null) ? null : shown.reduce((sum, h) => sum + (h[unit] ?? 0), 0);
  const time = (i: number) => hourFormatter.format(new Date(1000 * (history.throughUnixSeconds - (24 - i) * 3600)));
  const period = (i: number) => time(i) + '–' + time(i + 1);
  const nCalls = (n: number) => n.toLocaleString() + (n === 1 ? ' call' : ' calls');
  const label = unit === 'costUsd' ? 'Hourly call spend' : 'Hourly call tokens';
  const describe = (i: number) => [period(i), pretty(hours[i]), nCalls(rows[i].calls),
    rows[i].estimatedCalls ? 'includes estimates' : ''].filter(Boolean).join(', ');
  const amount = total === null ? pretty(null) : (estimated ? '≈' : '') + format(total);
  return <div style={{ display: 'grid', gridTemplateColumns: 'minmax(0, 42%) minmax(0, 1fr)', alignItems: 'center',
    gap: space.lg, paddingTop: space.md, borderTop: '1px solid ' + colors.border }}>
    <div style={{ minWidth: 0, display: 'grid', gap: space.xs, fontSize: textSize.caption }}>
      <span style={{ color: colors.textMuted }}>{hour == null ? 'Last 24 hours' : period(hour)}</span>
      <span><strong>{amount}</strong> · {nCalls(calls)}</span>
    </div>
    <HourPlot values={hours} label={label} describe={describe} select={select} hour={hour} />
  </div>;
});
