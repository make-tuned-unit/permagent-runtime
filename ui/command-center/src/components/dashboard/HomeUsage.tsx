import { memo, useState } from 'react';
import type { SpendSnapshot } from '../../lib/api';
import { useToolOnScreen } from '../../lib/useToolOnScreen';
import { font, radius, space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Segmented } from '../common/SegmentedControl';
import { Slab } from '../common/Slab';
import { formatTokens, formatUsd } from '../settings/format';
import { CodingSubscriptions, describeTool, type WorkerCapacityEntry } from './CodingSubscriptions';
import { useUsageRead } from './HomeUsagePoll';

type Unit = 'costUsd' | 'tokens';
const units = [{ key: 'costUsd', label: 'USD' }, { key: 'tokens', label: 'Tokens' }] as const;
const valid = (n: number) => Number.isFinite(n) && n >= 0;

type Reading = Pick<SpendSnapshot, 'runningTotalUsd' | 'totalTokens' | 'sessionCount' | 'projects'>;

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

function SpendChart({ reading }: { reading: Reading }) {
  const { colors } = useTheme();
  const [unit, setUnit] = useState<Unit>('costUsd');
  const usd = unit === 'costUsd';
  const total = usd ? reading.runningTotalUsd : reading.totalTokens;
  const format = usd ? formatUsd : formatTokens;
  const rows = allocation(reading, unit);
  const palette = [colors.cyan, colors.purpleBright, colors.successText, colors.textDim];
  return (
    <>
      <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md, justifyContent: 'space-between' }}>
        <h2 style={{ margin: 0, fontSize: textSize.body, fontWeight: 600 }}>Agent spend</h2>
        <Segmented<Unit> label="Spend units" kind="value" size="small" items={units} value={unit} onChange={setUnit} />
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
            <circle cx="50" cy="50" r="32" fill="none" stroke={colors.border} />
            {rows.map((row, i) => (
              <circle key={i} cx="50" cy="50" r="42" fill="none" pathLength="1" strokeWidth="10"
                stroke={palette[i]} transform="rotate(-90 50 50)"
                strokeDasharray={`${row.fraction} 1`} strokeDashoffset={-row.start} />
            ))}
          </svg>
          <ul aria-label="By project or working folder" style={{ margin: 0, padding: 0, display: 'grid', gap: space.sm, listStyle: 'none' }}>
            {rows.map((row, i) => (
              <li key={i} style={{ display: 'grid', alignItems: 'center', gridTemplateColumns: 'auto minmax(0, 1fr) auto', gap: space.md }}>
                <span aria-hidden style={{ background: palette[i], width: 7, height: 7, borderRadius: radius.pill }} />
                <span style={{ color: colors.textMuted, overflowWrap: 'anywhere' }}>{row.label}</span>
                <span>{format(row.value)}</span>
              </li>
            ))}
          </ul>
        </div>
      ) : <span style={{ color: colors.textMuted }}>
        {rows === null ? 'Breakdown unavailable.' : usd ? 'No cost recorded.' : 'No tokens recorded.'}
      </span>}
    </>
  );
}

function Spend({ enabled }: { enabled: boolean }) {
  const { colors } = useTheme();
  const [reading, setReading] = useState<Reading | null>(null);
  const { failed } = useUsageRead<SpendSnapshot>('/api/governance/spend?limit=1', 60_000, enabled, s => {
    if (!valid(s.runningTotalUsd) || !valid(s.totalTokens) || !valid(s.sessionCount) ||
        !Array.isArray(s.projects) || s.projects.some(p => typeof p.label !== 'string' || !valid(p.costUsd) || !valid(p.tokens))) {
      throw new Error('Missing spend readings');
    }
    setReading({ runningTotalUsd: s.runningTotalUsd, totalTokens: s.totalTokens, sessionCount: s.sessionCount, projects: s.projects });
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
  const now = Date.now();
  const rows = workers.map(w => {
    const q = w.quota;
    const count = q && valid(q.dispatches_24h) && Number.isInteger(q.dispatches_24h) ? q.dispatches_24h : null;
    const { line, detail, tone } = describeTool(w, now);
    return {
      key: w.key, name: w.display_name, count, tone, detail,
      status: q?.source === 'permagent_dispatches' && tone === 'neutral' && !q.windows?.length && q.read_state !== 'checking'
        && q.read_state !== 'unreadable' && !q.using_credits ? 'No quota reported' : line,
    };
  }).sort((a, b) => (b.count ?? -1) - (a.count ?? -1));
  const max = Math.max(1, rows[0]?.count ?? 0);
  const bars = rows.map(row => (
    <li key={row.key} style={{ display: 'grid', gap: space.xs }}>
      <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md }}>
        <span style={{ fontWeight: 500 }}>{row.name}</span>
        <span style={{ flex: 1, fontSize: textSize.caption, color: row.tone === 'out' ? colors.dangerOnGlass : row.tone === 'low' ? colors.warningText : colors.textMuted }}>
          {row.status}
        </span>
        <span aria-label={row.count === null ? 'Task count unknown' : `${row.count} tasks`}>
          {row.count === null ? 'Unknown' : row.count.toLocaleString()}
        </span>
      </div>
      {row.count !== null && <div aria-hidden style={{ background: colors.border, height: 5, borderRadius: radius.pill }}>
        <div style={{ height: '100%', width: `${100 * row.count / max}%`, borderRadius: radius.pill,
          background: `linear-gradient(90deg, ${colors.purpleBright}, ${colors.cyan})` }} />
      </div>}
      {row.detail && row.status !== 'No quota reported' &&
        <span style={{ fontSize: textSize.caption, color: colors.textMuted }}>{row.detail}</span>}
    </li>
  ));
  const list = { display: 'grid', listStyle: 'none', margin: 0, padding: 0, gap: space.lg };
  return (
    <>
      <span style={{ fontSize: textSize.caption, color: colors.textMuted }}>Tasks dispatched in the last 24 hours</span>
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
