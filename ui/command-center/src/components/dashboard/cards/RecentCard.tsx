import { useCallback } from 'react';
import { FiMessageSquare } from 'react-icons/fi';
import { font, shape, space, textSize } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { useCommandCenter } from '../../../lib/store';
import { SectionTitle, StatusIcon, EmptyNote, CardScrollBody } from '../atoms';
import type { RecentSession } from '../useDashboard';
import { Tooltip } from '../../common/Tooltip';
import { classifySession, labelSource, sessionDisplayLabel } from '../../../lib/sessionLabel';

import { cardSurface, cardAttrs } from '../../common/Card';
import { ListRow } from '../../common/ListRow';
import { ShapeInsetContext } from '../../common/Glass';
/** Home shows conversations — the same default History opens on. Probes,
 *  scheduled jobs and coding workers live under History's other filters. */
const RECENT_LIMIT = 4;

/** The daemon's full record when it sent one, else its cut title. */
function recentSource(item: RecentSession) {
  return labelSource({ ...item, name: item.name ?? item.title });
}

function timeAgo(iso: string): string {
  const ms = Date.now() - new Date(iso).getTime();
  const min = Math.floor(ms / 60000);
  if (min < 1) return 'just now';
  if (min < 60) return `${min}m ago`;
  const hrs = Math.floor(min / 60);
  if (hrs < 24) return `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}

interface Props {
  items: RecentSession[];
}

/** A status word in sentence case ("awaiting input" -> "Awaiting input") —
 *  it was shouted in caps by CSS; labels read in their written case (R1-D1). */
function sentenceCase(s: string): string {
  return s.charAt(0).toUpperCase() + s.slice(1);
}

export function RecentCard({ items: all }: Props) {
  const { colors } = useTheme();
  const items = all.filter(item => classifySession(recentSource(item)) === 'conversation').slice(0, RECENT_LIMIT);
  const switchToSession = useCommandCenter(s => s.switchToSession);
  const openChatDock = useCommandCenter(s => s.openChatDock);

  // A recent item's id IS a session id (dashboard.rs builds it from sessions).
  // Open it in the chat dock so the past conversation is immediately visible.
  const openSession = useCallback((id: string) => {
    switchToSession(id).catch(err => console.error('[recent] open session failed:', err));
    openChatDock();
  }, [switchToSession, openChatDock]);

  return (
    <div {...cardAttrs} style={{
      height: '100%', boxSizing: 'border-box',
      ...cardSurface(colors),
      padding: space.xxl,
      display: 'flex', flexDirection: 'column',
      overflow: 'hidden',
    }}>
      <SectionTitle title="Recent conversations" />
      {items.length === 0 ? (
        <EmptyNote hint="Sessions you run will appear here">No recent activity</EmptyNote>
      ) : (
        <CardScrollBody testId="recent-body" style={{ marginRight: -space.md, paddingRight: space.md }}>
          <ShapeInsetContext.Provider value={{ radius: shape.card, padding: space.xxl }}>
            {items.map((item, i) => (
              <ActivityItem key={item.id} item={item} isLast={i === items.length - 1} onOpen={openSession} />
            ))}
          </ShapeInsetContext.Provider>
        </CardScrollBody>
      )}
    </div>
  );
}

function ActivityItem({ item, isLast, onOpen }: { item: RecentSession; isLast: boolean; onOpen: (id: string) => void }) {
  const { colors } = useTheme();
  const statusColor: Record<string, string> = {
    completed: colors.success,
    paused: colors.danger,
    awaiting_input: colors.cyan,
  };
  // C2: a plain ListRow with its own body. Hover/press are the row recipe's
  // neutral fills (D10), instant; keyboard focus is the row's inset ring —
  // it was six `currentTarget.style` handlers, an inline outline:none and a
  // 2px cyanGlow box-shadow standing in for the ring.
  // Never the raw title: a session named after tool-call args arrives as a cut
  // object literal, a placeholder or a quoted fragment (see lib/sessionLabel).
  const label = sessionDisplayLabel(recentSource(item));
  return (
    <ListRow
      variant="plain"
      data-card-row=""
      onOpen={() => onOpen(item.id)}
      label={`Open conversation: ${label}`}
      style={{
        display: 'flex', alignItems: 'center', padding: `${space.md}px`,
        borderBottom: isLast ? 'none' : `1px solid ${colors.border}`,
      }}
    >
      {/* dagK coordinator, 2560px pass: title `flex:1` used to grow across
          the WHOLE row, and on a card stretched to 12 columns (fillHoles)
          that put the status word ~1,800px to the right of its label — two
          things that read as unrelated instead of one row. Capped at a
          readable width (R3; max-width 720 per the coordinator's finding),
          so title and status stay next to each other at any card width; the
          icon/hover/border still span the full row. */}
      <span style={{ display: 'flex', alignItems: 'center', gap: space.lg, width: '100%', maxWidth: 720, minWidth: 0 }}>
        {item.state === 'paused' || item.state === 'awaiting_input'
          ? <StatusIcon state={item.state} />
          : <FiMessageSquare aria-hidden="true" size={18} style={{ color: colors.textMuted, flexShrink: 0 }} />}
        {/* The title owns the row: it grows into every spare pixel and the
            status word is what gives way (below). The full title is one hover
            away — the server no longer cuts it at 40 characters either. */}
        <div style={{ flex: '1 1 auto', minWidth: 0 }}>
          <Tooltip content={label}>
            <div data-testid="recent-title" style={{
              fontFamily: font.body, fontSize: 12.5, fontWeight: 500, color: colors.text,
              overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap',
            }}>{label}</div>
          </Tooltip>
          <div style={{ fontSize: 10.5, color: colors.textDim, marginTop: space.xxs }}>
            {timeAgo(item.ended_at)}
          </div>
        </div>
        <span data-testid="recent-status" style={{
          fontFamily: font.body, fontSize: textSize.micro, fontWeight: 600,
          flex: '0 1 auto', minWidth: 0, maxWidth: '40%',
          overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap',
          color: statusColor[item.state] || colors.textMuted,
        }}>{item.state === 'completed' ? 'Saved' : sentenceCase(item.state.replace('_', ' '))}</span>
      </span>
    </ListRow>
  );
}
