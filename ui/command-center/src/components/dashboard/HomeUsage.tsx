import { memo, useMemo, useState } from 'react';
import type { SpendSnapshot } from '../../lib/api';
import { useToolOnScreen } from '../../lib/useToolOnScreen';
import { font, radius, space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Segmented } from '../common/SegmentedControl';
import { Slab } from '../common/Slab';
import { formatTokens, formatUsd } from '../settings/format';
import { CodingSubscriptions, describeTool, type WorkerCapacityEntry } from './CodingSubscriptions';
import { useUsageRead } from './HomeUsagePoll';
import { HourPlot, recordedStarts, SpendTrend } from './UsageHistory';
import { Tooltip } from '../common/Tooltip';
import { Button } from '../common/Button';

type Unit = 'costUsd' | 'tokens';
const units = [{ key: 'costUsd', label: 'USD' }, { key: 'tokens', label: 'Tokens' }] as const;
const valid = (n: number) => Number.isFinite(n) && n >= 0;

type Reading = Pick<SpendSnapshot, 'runningTotalUsd' | 'totalTokens' | 'sessionCount' | 'projects' | 'history'>;

// The server's limit truncates the sessions array only. Projects are grouped
// by working directory. A directory without a project uses its folder label.
function allocation(s: Reading, unit: Unit) {
  const rows = s.projects
    .map(p => ({ label: p.label.trim() || 'Unassigned', value: p[unit] }))
    .filter(p => p.value > 0)
    .sort((a, b) => b.value - a.value);
  const total = unit === 'tokens' ? s.totalTokens : s.runningTotalUsd;
  const sum = rows.reduce((n, row) => n + row.value, 0);
  if (Math.abs(sum - total) > total * 1e-8) return null;
  if (rows.length > 4) {
    const rest = rows.splice(3);
    rows.push({ label: `Other (${rest.length})`, value: rest.reduce((n, row) => n + row.value, 0) });
  }
  let offset = 0;
  return rows.map(row => {
    const fraction = row.value / total;
    const start = offset;
    offset += fraction;
    return { ...row, fraction, start };
  });
}

function share(fraction: number) {
  if (fraction > 0 && fraction < 0.005) return '<1%';
  if (fraction < 1 && fraction >= 0.995) return '>99%';
  return Math.round(fraction * 100) + '%';
}

function SpendChart({ reading }: { reading: Reading }) {
  const { colors } = useTheme();
  const [unit, setUnit] = useState<Unit>('costUsd');
  // Only persist a selection for the reading and unit the user saw.
  const [pin, setPin] = useState<{ reading: Reading; unit: Unit; index: number }>();
  const [hovered, setHovered] = useState<number>();
  const selected = pin?.reading === reading && pin.unit === unit ? pin.index : undefined;
  const usd = unit === 'costUsd';
  const total = usd ? reading.runningTotalUsd : reading.totalTokens;
  const format = usd ? formatUsd : formatTokens;
  const rows = useMemo(() => allocation(reading, unit), [reading, unit]);
  const activeProjectCount = useMemo(
    () => reading.projects.filter(p => p[unit] > 0).length,
    [reading.projects, unit],
  );
  const palette = [colors.cyan, colors.purpleBright, colors.successText, colors.textDim];
  const highlight = hovered ?? selected;
  const focused = highlight == null ? null : rows?.[highlight];
  return (
    <>
      <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md, justifyContent: 'space-between' }}>
        <h2 style={{ margin: 0, fontSize: textSize.body, fontWeight: 600 }}>Agent spend</h2>
        <Segmented<Unit> label="Spend units" kind="value" size="small" items={units} value={unit} onChange={next => { setPin(undefined); setHovered(undefined); setUnit(next); }} />
      </div>
      <div style={{ display: 'flex', gap: space.lg, alignItems: 'center', flexWrap: 'wrap' }}>
        <strong style={{ fontFamily: font.display, fontSize: textSize.title, fontWeight: 600 }}>{format(total)}</strong>
        <span style={{ color: colors.textMuted, fontSize: textSize.caption }}>
          {usd ? 'Recorded to date' : 'Tokens to date'} · {reading.sessionCount.toLocaleString()} {reading.sessionCount === 1 ? 'session' : 'sessions'}
        </span>
      </div>
      {rows?.length ? (
        <div style={{ display: 'grid', gridTemplateColumns: 'minmax(0, 28%) minmax(0, 1fr)', alignItems: 'center', gap: space.xl }}>
          <svg aria-hidden="true" focusable="false" viewBox="0 0 100 100" width="100%" style={{ maxWidth: 106, justifySelf: 'center' }}>
            <circle cx="50" cy="50" r="31" fill="none" stroke={colors.border} />
            <text x="50" y="50" textAnchor="middle" fontSize="17" fontWeight="600" fill={colors.text}>
              {focused ? share(focused.fraction) : activeProjectCount}
            </text>
            <text x="50" y="64" textAnchor="middle" fontSize="11" fill={colors.textMuted}>
              {focused ? 'share' : rows.length > 1 ? 'groups' : 'group'}
            </text>
            {rows.map((row, i) => (
              <circle key={i} cx="50" cy="50" r="42" fill="none" pathLength="1" strokeWidth={highlight === i ? 13 : 10} opacity={!focused || highlight === i ? 1 : 0.32}
                stroke={palette[i]} transform="rotate(-90 50 50)"
                strokeDasharray={`${row.fraction} 1`} strokeDashoffset={-row.start} />
            ))}
          </svg>
          <ul aria-label="By project or working folder" style={{ margin: 0, padding: 0, display: 'grid', gap: space.sm, listStyle: 'none' }}>
            {rows.map((row, i) => (
              <li key={i}>
                <Button type="button" colors={colors} variant="bare" flashSuccess={false} className="pa-spend-share" aria-pressed={selected === i}
                  aria-label={`${row.label}, ${format(row.value)}, ${share(row.fraction)} of ${usd ? 'spend' : 'tokens'}`}
                  onPointerEnter={e => { if (e.pointerType === 'mouse') setHovered(i); }}
                  onPointerLeave={() => setHovered(undefined)}
                  onClick={() => { setHovered(undefined); setPin(selected === i ? undefined : { reading, unit, index: i }); }}
                  style={{ display: 'grid', gridTemplateColumns: 'auto minmax(0, 1fr) auto', alignItems: 'center', gap: space.md,
                    background: highlight === i ? colors.fillSubtle : 'transparent', color: colors.text, width: '100%',
                    padding: `${space.xs}px ${space.sm}px`, border: 0, borderRadius: radius.sm, font: 'inherit', whiteSpace: 'normal', textAlign: 'start' }}>
                  <span aria-hidden style={{ background: palette[i], width: 7, height: 7, borderRadius: radius.pill }} />
                  <bdi style={{ color: highlight === i ? colors.text : colors.textMuted, overflowWrap: 'anywhere' }}>{row.label}</bdi>
                  <span>{format(row.value)}</span>
                </Button>
              </li>
            ))}
          </ul>
        </div>
      ) : <span style={{ color: colors.textMuted }}>
        {rows === null ? 'Breakdown unavailable.' : usd ? 'No cost recorded.' : 'No tokens recorded.'}
      </span>}
      <SpendTrend history={reading.history} unit={unit} />
    </>
  );
}

function Spend({ enabled }: { enabled: boolean }) {
  const { colors } = useTheme();
  const [reading, setReading] = useState<Reading | null>(null);
  const { failed } = useUsageRead<SpendSnapshot>('/api/governance/spend?limit=1&history=true', 60_000, enabled, s => {
    if (!valid(s.runningTotalUsd) || !valid(s.totalTokens) || !valid(s.sessionCount) ||
        !Array.isArray(s.projects) || s.projects.some(p => typeof p.label !== 'string' || !valid(p.costUsd) || !valid(p.tokens))) {
      throw new Error('Missing spend readings');
    }
    const next: Reading = {
      runningTotalUsd: s.runningTotalUsd,
      totalTokens: s.totalTokens,
      sessionCount: s.sessionCount,
      projects: s.projects,
      history: s.history,
    };
    setReading(prev => (prev && JSON.stringify(prev) === JSON.stringify(next) ? prev : next));
  });
  if (!reading && !failed) return null;
  return (
    <Slab as="section" aria-label="Agent spend" style={{ display: 'flex', flexDirection: 'column', gap: space.lg, minWidth: 0 }}>
      {failed && <span role="status" style={{ color: colors.warningText }}>
        {reading ? 'Couldn’t refresh spend. Showing the last reading.' : 'Agent spend unavailable.'}
      </span>}
      {reading && <SpendChart reading={reading} />}
    </Slab>
  );
}

function DispatchChart({ workers }: { workers: WorkerCapacityEntry[] }) {
  const { colors } = useTheme();
  const { rows, noQuotas, peak } = useMemo(() => {
    const now = Date.now();
    const sorted = workers.map(w => {
      const q = w.quota;
      const starts = recordedStarts(w.starts_by_hour_24h);
      const count = starts?.reduce((sum, n) => sum + n, 0) ?? null;
      const { line, detail, tone } = describeTool(w, now);
      return {
        key: w.key, name: w.display_name, starts, count, tone, detail,
        status: q?.source === 'permagent_dispatches' && tone === 'neutral' && !q.windows?.length && q.read_state !== 'checking'
          && q.read_state !== 'unreadable' && !q.using_credits ? 'No quota reported' : line,
      };
    }).sort((a, b) => (b.count ?? -1) - (a.count ?? -1));
    const none = sorted.length > 1 && sorted.every(row => row.status === 'No quota reported');
    const maxStarts = sorted.reduce((max, row) => Math.max(max, ...(row.starts ?? [])), 1);
    return { rows: sorted, noQuotas: none, peak: maxStarts };
  }, [workers]);
  const [focus, setFocus] = useState<{ key: string; hour: number }>();
  const period = (hour: number) => hour === 23 ? 'Last hour' : `${23 - hour}–${24 - hour}h ago`;
  const bars = rows.map(row => (
    <li key={row.key} style={{ display: 'grid', gap: space.xs }}>
      <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md }}>
        <span style={{ fontWeight: 500 }}>{row.name}</span>
        <span style={{ flex: 1, fontSize: textSize.caption, color: row.tone === 'out' ? colors.dangerOnGlass : row.tone === 'low' ? colors.warningText : colors.textMuted }}>
          {focus?.key === row.key && row.starts
            ? period(focus.hour) + ' · ' + row.starts[focus.hour].toLocaleString() + (row.starts[focus.hour] === 1 ? ' start' : ' starts')
            : !noQuotas && row.status}
        </span>
        <span aria-label={row.count === null ? 'Goal starts unknown' : `${row.count} goal ${row.count === 1 ? 'start' : 'starts'}`}>
          {row.count === null ? 'Unknown' : row.count.toLocaleString()}
        </span>
      </div>
      {row.starts && <HourPlot values={row.starts} label={row.name + ' goal starts by hour'} peak={peak}
        hour={focus?.key === row.key ? focus.hour : undefined}
        select={hour => setFocus(prev => hour == null ? (prev?.key === row.key ? undefined : prev) : { key: row.key, hour })}
        describe={hour => `${period(hour)}, ${row.starts?.[hour]} ${row.starts?.[hour] === 1 ? 'start' : 'starts'}`} />}
      {row.detail && row.status !== 'No quota reported' &&
        <span style={{ fontSize: textSize.caption, color: colors.textMuted }}>{row.detail}</span>}
    </li>
  ));
  const list = { display: 'grid', listStyle: 'none', margin: 0, padding: 0, gap: space.lg };
  return (
    <>
      <Tooltip content="Each bar shows one hour. Counts include recorded starts and retries for goals run by Permagent. Manual terminal use is separate.">
        <span tabIndex={0} style={{ fontSize: textSize.caption, color: colors.textMuted }}>Goal starts · Last 24 hours{noQuotas && ' · No quota reported'}</span>
      </Tooltip>
      <ul style={list}>{bars.slice(0, 3)}</ul>
      {bars.length > 3 && <details>
        <summary style={{ cursor: 'pointer', color: colors.accentText }}>{bars.length - 3} more tools</summary>
        <ul style={{ ...list, marginTop: space.lg }}>{bars.slice(3)}</ul>
      </details>}
    </>
  );
}

export const HomeUsage = memo(function HomeUsage() {
  const { colors } = useTheme();
  const enabled = useToolOnScreen('dashboard');
  return (
    <div style={{ display: 'grid', gap: space.xl, gridTemplateColumns: 'repeat(auto-fit, minmax(min(100%, 320px), 1fr))',
      fontFamily: font.body, fontSize: textSize.small, color: colors.text, ...tabularNums, overflowWrap: 'anywhere' }}>
      <Spend enabled={enabled} />
      <CodingSubscriptions pollEnabled={enabled} usageChart={workers => <DispatchChart workers={workers} />} />
    </div>
  );
});
