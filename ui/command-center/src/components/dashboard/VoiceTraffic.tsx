import { useState } from 'react';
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
export type TrafficReport = {
  days: number;
  including_bots: boolean;
  pageviews: number;
  unique_visitors: number;
  event_count: number;
  daily: Day[];
} & Partial<Record<Group, Ranking>>;

export function VoiceTraffic({ report, projectId }: { report: TrafficReport; projectId: string | null }) {
  const { colors } = useTheme();
  const [expanded, setExpanded] = useState(false);
  const days = report.daily;
  const peak = Math.max(1, ...days.map(day => day.pageviews));
  // The service omits days without observations. Keep the gaps between
  // measured UTC dates instead of inventing measurements or interpolating.
  const start = days.length ? Date.parse(days[0].date) : 0;
  const offset = (day: Day) => 1 + Math.round((Date.parse(day.date) - start) / 86_400_000);
  const span = days.length ? offset(days[days.length - 1]) : 0;
  const columns = (Object.keys(groups) as Group[]).filter(key => report[key]?.items.length);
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
      {projectId && report.days === 30 && !report.including_bots
        ? <VoiceFunnel key={projectId} projectId={projectId} expanded={expanded} />
        : <span>Conversion and revenue data aren’t included in this report.</span>}
      {span > 0 && span <= 32 && <figure style={{ margin: 0 }}>
        <div aria-hidden style={{
          height: 54, display: 'grid', alignItems: 'end', gap: space.xxs, gridTemplateColumns: `repeat(${span}, minmax(0, 1fr))`,
          borderBottom: `1px solid ${colors.border}`,
        }}>
          {days.map(day => <Tooltip key={day.date} content={`${day.date} · ${day.pageviews} pageviews`}>
            <span data-traffic-day={day.date} style={{
              gridColumn: offset(day), gridRow: 1, justifySelf: 'center', width: '100%', maxWidth: 32, height: `${100 * day.pageviews / peak}%`,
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
}
