import { memo, useMemo, useState } from 'react';
import { radius, space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Tooltip } from '../common/Tooltip';
import { VoiceFunnel } from './VoiceFunnel';

const groups = {
  top_paths: 'Pageviews by path', top_referrers: 'Pageviews by referrer', top_utm_sources: 'Events by source',
  top_utm_mediums: 'Events by medium', top_utm_campaigns: 'Events by campaign or source',
};
type Group = keyof typeof groups;
type Ranking = { items: { name: string; count: number }[]; truncated: boolean };
type Day = { date: string; pageviews: number; visitors: number; events: number };
type Vital = { samples: number; p75?: number };
type FieldVitals = { truncated: boolean; lcp_ms: Vital; inp_ms: Vital; cls: Vital };
const metrics = [
  { key: 'lcp_ms', label: 'Loading', acronym: 'LCP', name: 'Largest Contentful Paint' },
  { key: 'inp_ms', label: 'Response', acronym: 'INP', name: 'Interaction to Next Paint' },
  { key: 'cls', label: 'Layout shift', acronym: 'CLS', name: 'Cumulative Layout Shift' },
] as const;

function measurement(metric: Vital | undefined, shift: boolean) {
  if (!metric) return null;
  const n = metric.samples;
  if (!Number.isSafeInteger(n) || n < 0 || n > 50_000) return null;
  const value = metric.p75;
  if (n < 30) return value == null ? { count: n, text: null } : null;
  if (value == null || !Number.isFinite(value) || value < 0 || value > (shift ? 10 : 60_000)) return null;
  const amount = value > 0 && value < 0.001 ? '<0.001' : value.toLocaleString(undefined, { maximumFractionDigits: 3 });
  return { count: n, text: shift ? amount : amount + ' ms' };
}

function FieldPerformance({ data }: { data: FieldVitals | null }) {
  const { colors } = useTheme();
  const rows = metrics.map(item => ({ ...item, reading: measurement(data?.[item.key], item.key === 'cls') }));
  const available = typeof data?.truncated === 'boolean' && rows.every(row => row.reading != null);
  const empty = rows.every(row => row.reading?.count === 0);
  return (
    <section aria-label="Field performance" style={{ marginBlock: space.xl, overflowWrap: 'anywhere' }}>
      <strong style={{ color: colors.text }}>Field performance</strong>
      {!available ? <span> · Measurements unavailable</span> : <>
        {data?.truncated && <span> · Latest 50,000 events</span>}
        {empty ? <span> · No measurements recorded</span> : <>
          <span> · 75th percentile</span>
          <dl style={{ display: 'grid', margin: `${space.sm}px 0 0`, gap: space.md,
            gridTemplateColumns: 'repeat(auto-fit, minmax(min(100%, 108px), 1fr))' }}>
            {rows.map(({ key, label, name, acronym, reading }) => reading && <div key={key}>
              <dt style={{ fontSize: textSize.caption }}>{label} · <Tooltip content={name}><abbr tabIndex={0} aria-label={name}>{acronym}</abbr></Tooltip></dt>
              <dd style={{ margin: 0 }}>
                {reading.text == null ?
                  <span>{reading.count === 0 ? 'Not measured' : `${reading.count} of 30 needed`}</span> :
                  <><strong style={{ color: colors.text }}>{reading.text}</strong>
                    <div style={{ fontSize: textSize.caption }}>{reading.count.toLocaleString()} samples</div></>}
              </dd>
            </div>)}
          </dl>
        </>}
      </>}
    </section>
  );
}

export type TrafficReport = {
  vitals?: FieldVitals | null;
  days: number;
  including_bots: boolean;
  pageviews: number;
  unique_visitors: number;
  event_count: number;
  daily: Day[];
} & Partial<Record<Group, Ranking>>;

export const VoiceTraffic = memo(function VoiceTraffic({ report, projectId }: { report: TrafficReport; projectId: string | null }) {
  const { colors } = useTheme();
  const [expanded, setExpanded] = useState(false);
  const days = report.daily;
  const { peak, span, offsets, columns } = useMemo(() => {
    const maxViews = Math.max(1, ...days.map(day => day.pageviews));
    // The service omits days without observations. Keep the gaps between
    // measured UTC dates instead of inventing measurements or interpolating.
    const start = days.length ? Date.parse(days[0].date) : 0;
    const dayOffsets = days.map(day => 1 + Math.round((Date.parse(day.date) - start) / 86_400_000));
    const totalSpan = dayOffsets.length ? dayOffsets[dayOffsets.length - 1] : 0;
    const activeColumns = (Object.keys(groups) as Group[]).filter(key => report[key]?.items.length);
    return { peak: maxViews, span: totalSpan, offsets: dayOffsets, columns: activeColumns };
  }, [days, report]);
  return (
    <details style={{ ...tabularNums }} onToggle={event => {
      if (event.target === event.currentTarget) setExpanded(event.currentTarget.open);
    }}>
      <summary style={{ cursor: 'pointer', color: colors.accentText }}>
        {report.days}-day traffic · {report.pageviews.toLocaleString()} pageviews · {report.unique_visitors.toLocaleString()} unique visitors
      </summary>
      <div style={{ marginBlock: space.md }}>
        {report.event_count.toLocaleString()} first-party events · {report.including_bots ? 'Includes bots' : 'Excludes bots'}
      </div>
      {report.days === 30 && !report.including_bots && report.vitals !== undefined && <FieldPerformance data={report.vitals} />}
      {projectId && report.days === 30 && !report.including_bots
        ? <VoiceFunnel key={projectId} projectId={projectId} expanded={expanded} />
        : <span>Conversion and revenue data aren’t included in this report.</span>}
      {span > 0 && span <= 32 && <figure style={{ margin: 0 }}>
        <div aria-hidden style={{
          height: 54, display: 'grid', alignItems: 'end', gap: space.xxs, gridTemplateColumns: `repeat(${span}, minmax(0, 1fr))`,
          borderBottom: `1px solid ${colors.border}`,
        }}>
          {days.map((day, idx) => <Tooltip key={day.date} content={`${day.date} · ${day.pageviews} pageviews`}>
            <span data-traffic-day={day.date} style={{
              gridColumn: offsets[idx], gridRow: 1, justifySelf: 'center', width: '100%', maxWidth: 32, height: `${100 * day.pageviews / peak}%`,
            borderRadius: radius.xxs, background: `linear-gradient(${colors.cyan}, ${colors.purpleBright})`,
          }} /></Tooltip>)}
        </div>
        <figcaption style={{ fontSize: textSize.caption }}>
          Daily pageviews · {days[0].date}{span > 1 && ` to ${days[days.length - 1].date}`} · UTC
        </figcaption>
        <details>
          <summary style={{ cursor: 'pointer' }}>Daily readings</summary>
          {days.map(day => <div key={day.date}>
            {day.date} · {day.pageviews} pageviews · {day.visitors} visitors · {day.events} events
          </div>)}
        </details>
      </figure>}
      {columns.length > 0 && <div style={{
        display: 'grid', gap: space.xl, marginBlock: space.lg,
        gridTemplateColumns: 'repeat(auto-fit, minmax(min(100%, 200px), 1fr))',
      }}>
        {columns.map(key => {
          const list = report[key]!;
          return <div key={key}>
            <strong style={{ color: colors.text }}>{groups[key]}{list.truncated && ` · top ${list.items.length}`}</strong>
            {list.items.map(item => <div key={item.name} style={{ display: 'flex', justifyContent: 'space-between', gap: space.sm }}>
              <bdi>{item.name}</bdi><span>{item.count.toLocaleString()}</span>
            </div>)}
          </div>;
        })}
      </div>}
    </details>
  );
});
