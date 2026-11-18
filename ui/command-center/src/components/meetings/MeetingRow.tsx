/**
 * One row of the library: title, who and where, what is owed or unsettled,
 * when and how long. The whole row opens the meeting; there are no per-row
 * buttons. A ListRow gives instant hover and the pressed fill.
 */
import { space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import type { MeetingListItem } from '../../lib/api';
import { Chip } from '../common/Chip';
import { ListRow } from '../common/ListRow';
import { durationLabel, openLabel, peopleLine, rowWhen } from './format';

export function MeetingRow({ meeting, first, onOpen, now }: { meeting: MeetingListItem; first: boolean; onOpen: () => void; now?: Date }) {
  const { colors } = useTheme();
  const when = rowWhen(meeting.startedAt ?? meeting.createdAt, now);
  const length = durationLabel(meeting.startedAt, meeting.endedAt);
  const who = peopleLine((meeting.people ?? []).map(p => p.name));
  const open = openLabel(meeting.openCount);
  return (
    <ListRow variant="plain" role="link" onOpen={onOpen} label={`${meeting.title}, ${when}`}
      style={{ borderTop: first ? 'none' : `1px solid ${colors.border}`, borderRadius: 0, padding: `${space.lg}px ${space.xl}px`, margin: `0 -${space.xl}px`, width: `calc(100% + ${2 * space.xl}px)` }}>
      <div data-meeting-row={meeting.id} style={{ display: 'flex', alignItems: 'center', gap: space.xxl }}>
        <div style={{ flex: 1, minWidth: 0 }}>
          <div style={{ fontSize: textSize.body, fontWeight: 600, color: colors.text, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{meeting.title}</div>
          <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.xxs, display: 'flex', gap: space.xl, minWidth: 0 }}>
            {who && <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{who}</span>}
            {meeting.projectName && <span style={{ color: colors.textDim, whiteSpace: 'nowrap' }}>{meeting.projectName}</span>}
          </div>
        </div>
        {meeting.writeup === 'writing' && <Chip kind="state" tone="accent" quiet pulse>Writing notes</Chip>}
        {meeting.writeup === 'not-written' && <Chip kind="state" tone="danger" quiet>Notes not written</Chip>}
        {open && meeting.writeup !== 'writing' && <span style={{ fontSize: textSize.caption, color: colors.text, flexShrink: 0 }}>{open}</span>}
        <div style={{ width: 132, textAlign: 'right', flexShrink: 0, ...tabularNums }}>
          <div style={{ fontSize: textSize.caption, color: colors.text }}>{when}</div>
          {length && <div style={{ fontSize: textSize.caption, color: colors.textDim, marginTop: space.xxs }}>{length}</div>}
        </div>
      </div>
    </ListRow>
  );
}
