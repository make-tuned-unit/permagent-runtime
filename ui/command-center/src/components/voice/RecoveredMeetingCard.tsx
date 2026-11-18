/**
 * RecoveredMeetingCard — C10: a meeting that ended before it was saved
 * (crash or quit), offered back before it can be forgotten. One at a time.
 * Props only. The card names the meeting, the day, the length (when known) and
 * the people, and says plainly that the end may be missing.
 */
import { useRef, useState, type CSSProperties } from 'react';
import { space, textSize, type } from '../../styles/tokens';
import { recoveryAttendeeNames, type MeetingDraft } from '../../hooks/useMeetingDictation';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

/** "Monday 16 Nov, 41 min, with Ines Okafor." Pure; tested. */
export function recoveredSummary(d: MeetingDraft): string {
  const day = new Date(d.startedAt).toLocaleDateString('en-GB', { weekday: 'long', day: 'numeric', month: 'short' }).replace(',', '');
  const end = d.meeting?.endedAt ? Date.parse(d.meeting.endedAt) : NaN;
  const mins = Number.isFinite(end) ? Math.round((end - Date.parse(d.startedAt)) / 60000) : NaN;
  const names = recoveryAttendeeNames(d);
  const parts = [day, Number.isFinite(mins) && mins >= 1 ? `${mins} min` : '', names.length ? `with ${names.join(', ')}` : ''].filter(Boolean);
  return parts.join(', ');
}

export function RecoveredMeetingCardBody({ title, summary, index, count, saving, error, onSave, onSaveCopy, onDelete }: {
  title: string; summary: string; index: number; count: number; saving?: boolean; error?: string | null;
  onSave: () => unknown; onSaveCopy: () => void; onDelete: () => void;
}) {
  const { colors } = useTheme();
  const [confirming, setConfirming] = useState(false);
  const keep = useRef<HTMLButtonElement>(null);
  const line: CSSProperties = { fontSize: textSize.body, lineHeight: 1.4, color: colors.text };
  return (
    <>
      <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md }}>
        <span style={{ ...type.headline, flex: 1, minWidth: 0, color: colors.text }}>{title}</span>
        {count > 1 && <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap' }}>{index} of {count}</span>}
      </div>
      <div role="status" style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
        <div style={{ ...line, fontWeight: 600 }}>This meeting ended before it was saved.</div>
        <div style={line}>{summary}. Some of the end may be missing.</div>
        {error && <div role="alert" style={{ ...line, color: colors.danger }}>Could not save it. Your words are still here.</div>}
      </div>
      {confirming ? (
        <div role="group" aria-label="Delete this meeting's words?" style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
          <div style={line}>Delete this meeting's words? This cannot be undone.</div>
          <div style={{ display: 'flex', gap: space.md }}>
            <Button ref={keep} autoFocus colors={colors} variant="ghost" size="large" onClick={() => setConfirming(false)}>Keep</Button>
            <Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={onDelete} style={{ '--pa-btn-fg': colors.danger } as CSSProperties}>Delete</Button>
          </div>
        </div>
      ) : (
        <div style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>
          <Button colors={colors} variant="primary" size="large" flashSuccess={false} disabled={saving} pending={saving} onClick={() => onSave()}>Save it</Button>
          <Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={onSaveCopy}>Save a copy</Button>
          <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => setConfirming(true)} style={{ '--pa-btn-fg': colors.textMutedOnGlass } as CSSProperties}>Delete…</Button>
        </div>
      )}
    </>
  );
}
