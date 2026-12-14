/**
 * What a person's page says about meetings (§4f): when you last met, what is
 * open between you, and what was said with them, with a way into each meeting.
 * Built only from data the contract provides: "You owe" is this person's open
 * follow-up from each meeting; "{Name} owes" needs a to-do owner query that does
 * not exist yet (§2.5), so it is not shown. Meeting notes are untrusted text.
 */
import { useState, type CSSProperties } from 'react';
import { font, space, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { MarkdownContent } from '../chat/MarkdownContent';
import type { PersonMeeting } from '../projects/types';
import { api, type OwedCard } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { dayWord, dueLabel, lastMetLine, parseTime } from './format';
import { TickBox } from './TickBox';

const SHOWN = 3;
const LONG_NOTE = 240;

/** Open a meeting's page. A person panel docked over the app (a person opened from a project) is closed first, so it never sits over the page. */
function goToMeeting(meetingId: string, noteId: string | null | undefined, title: string | null | undefined) {
  const store = useCommandCenter.getState();
  store.closePersonDetail();
  store.openMeeting(meetingId, noteId ?? null, title ?? null);
}
function openMeeting(row: PersonMeeting) {
  if (row.meeting_id) goToMeeting(row.meeting_id, row.note_id, row.title);
}

export function PersonMeetingsList({ rows, firstName, onFollowUpDone, owed = [], now }: {
  rows: PersonMeeting[];
  /** Open to-dos this person owns (`GET /api/people/{id}/owed`). */
  owed?: OwedCard[];
  firstName: string;
  onFollowUpDone: (row: PersonMeeting, done: boolean) => void | Promise<unknown>;
  now?: Date;
}) {
  const { colors } = useTheme();
  const [showAll, setShowAll] = useState(false);
  const [showDone, setShowDone] = useState(false);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  // Rows ticked here stay in place, struck through, until the modal closes.
  const [ticked, setTicked] = useState<Record<string, boolean>>({});
  const [pending, setPending] = useState<Set<string>>(new Set());
  // Why a tick did not go through, shown beside its row.
  const [errors, setErrors] = useState<Record<string, string>>({});
  const fail = (key: string, e: unknown) => setErrors(x => ({ ...x, [key]: (e as { userMessage?: string })?.userMessage ?? 'Could not update that. Try again.' }));
  const clear = (key: string) => setErrors(x => { const { [key]: _gone, ...rest } = x; return rest; });
  const sorted = [...rows].sort((a, b) => (parseTime(b.starts_at)?.getTime() ?? 0) - (parseTime(a.starts_at)?.getTime() ?? 0));
  const withFollowUp = sorted.filter(r => r.follow_up_at || r.follow_up_note);
  const isDone = (r: PersonMeeting) => (r.id in ticked ? ticked[r.id]! : r.follow_up_done);
  const openItems = withFollowUp.filter(r => !r.follow_up_done || r.id in ticked)
    .sort((a, b) => (parseTime(a.follow_up_at)?.getTime() ?? Infinity) - (parseTime(b.follow_up_at)?.getTime() ?? Infinity));
  const doneItems = withFollowUp.filter(r => r.follow_up_done && !(r.id in ticked));
  const visible = showAll ? sorted : sorted.slice(0, SHOWN);
  const clock = now ?? new Date();

  const tick = async (r: PersonMeeting, next: boolean) => {
    setTicked(t => ({ ...t, [r.id]: next }));
    setPending(p => new Set(p).add(r.id));
    clear(r.id);
    try { await onFollowUpDone(r, next); } catch (e) { setTicked(t => ({ ...t, [r.id]: !next })); fail(r.id, e); }
    finally { setPending(p => { const n = new Set(p); n.delete(r.id); return n; }); }
  };

  const [owedTicked, setOwedTicked] = useState<Record<string, boolean>>({});
  const [owedPending, setOwedPending] = useState<Set<string>>(new Set());
  const tickOwed = async (c: OwedCard, next: boolean) => {
    setOwedTicked(t => ({ ...t, [c.id]: next }));
    setOwedPending(p => new Set(p).add(c.id));
    clear(`owed:${c.id}`);
    try { await api.setCardDone(c.projectId, c.id, next); } catch (e) { setOwedTicked(t => ({ ...t, [c.id]: !next })); fail(`owed:${c.id}`, e); }
    finally { setOwedPending(p => { const n = new Set(p); n.delete(c.id); return n; }); }
  };
  const owedRow = (c: OwedCard) => {
    const done = !!owedTicked[c.id];
    return (
      <div key={`owed:${c.id}`} style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, padding: `${space.sm}px 0` }}>
        <span style={{ paddingTop: space.xxs }}><TickBox checked={done} pending={owedPending.has(c.id)} onChange={n => { void tickOwed(c, n); }} label={`Done: ${c.title}`} /></span>
        <span style={{ width: 76, flexShrink: 0, fontSize: textSize.caption, color: colors.textMuted, paddingTop: space.xxs }}>{`${firstName} owes`}</span>
        <div style={{ flex: 1, minWidth: 0 }}>
          <div style={{ fontSize: textSize.body, lineHeight: 1.4, color: done ? colors.textMuted : colors.text, textDecoration: done ? 'line-through' : 'none' }}>{c.title}</div>
          {c.meetingTitle && (
            <div style={{ fontSize: textSize.caption, color: colors.textDim }}>
              {c.meetingId ? (
                <Button colors={colors} variant="bare" size="small" flashSuccess={false} onClick={() => goToMeeting(c.meetingId!, null, c.meetingTitle)}
                  style={{ '--pa-btn-fg': colors.textDim, '--pa-btn-fg-hover': colors.accentText, '--pa-btn-pad': '0', fontSize: textSize.caption, fontWeight: 400 } as CSSProperties}>
                  {`from ${c.meetingTitle}`}
                </Button>
              ) : `from ${c.meetingTitle}`}
            </div>
          )}
        </div>
        {errors[`owed:${c.id}`] && <span role="alert" style={{ fontSize: textSize.caption, color: colors.danger }}>{errors[`owed:${c.id}`]}</span>}
        <span style={{ fontSize: textSize.caption, color: colors.text, flexShrink: 0 }}>{dueLabel(c.due, clock, true)}</span>
      </div>
    );
  };
  const itemRow = (r: PersonMeeting) => {
    const done = isDone(r);
    return (
      <div key={r.id} style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, padding: `${space.sm}px 0` }}>
        <span style={{ paddingTop: space.xxs }}><TickBox checked={done} pending={pending.has(r.id)} onChange={n => { void tick(r, n); }} label={`Done: ${r.follow_up_note || `follow up on ${r.title}`}`} /></span>
        <span style={{ width: 76, flexShrink: 0, fontSize: textSize.caption, color: colors.textMuted, paddingTop: space.xxs }}>You owe</span>
        <div style={{ flex: 1, minWidth: 0 }}>
          <div style={{ fontSize: textSize.body, lineHeight: 1.4, color: done ? colors.textMuted : colors.text, textDecoration: done ? 'line-through' : 'none' }}>{r.follow_up_note || 'Follow up'}</div>
          <div style={{ fontSize: textSize.caption, color: colors.textDim }}>
            {r.meeting_id ? (
              <Button colors={colors} variant="bare" size="small" flashSuccess={false} onClick={() => openMeeting(r)}
                style={{ '--pa-btn-fg': colors.textDim, '--pa-btn-fg-hover': colors.accentText, '--pa-btn-pad': '0', fontSize: textSize.caption, fontWeight: 400 } as CSSProperties}>
                {`from ${r.title}`}
              </Button>
            ) : `from ${r.title}`}
          </div>
        </div>
        {errors[r.id] && <span role="alert" style={{ fontSize: textSize.caption, color: colors.danger }}>{errors[r.id]}</span>}
        <span style={{ fontSize: textSize.caption, color: colors.text, flexShrink: 0 }}>{dueLabel(r.follow_up_at, clock, true)}</span>
      </div>
    );
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
      {rows.length > 0 && <div style={{ fontSize: textSize.body, color: colors.textMuted }}>{lastMetLine(rows.map(r => r.starts_at), clock)}</div>}
      {(openItems.length > 0 || doneItems.length > 0 || owed.length > 0) && (
        <div>
          {(openItems.length > 0 || owed.length > 0) && <div style={{ ...type.label, color: colors.textMuted, marginBottom: space.sm }}>{`Open with ${firstName}`}</div>}
          {openItems.map(itemRow)}
          {owed.map(owedRow)}
          {doneItems.length > 0 && (
            <>
              <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => setShowDone(v => !v)} aria-expanded={showDone}
                style={{ '--pa-btn-fg': colors.textMuted, '--pa-btn-pad': '0', fontSize: textSize.caption } as CSSProperties}>
                {showDone ? 'Hide done' : `Show ${doneItems.length} done`}
              </Button>
              {showDone && doneItems.map(itemRow)}
            </>
          )}
        </div>
      )}
      {visible.map((r, i) => {
        const notes = (r.notes ?? '').trim();
        const long = notes.length > LONG_NOTE || notes.split('\n').length > 4;
        const open = expanded.has(r.id);
        const date = parseTime(r.starts_at);
        return (
          <div key={r.id} style={{ borderTop: i === 0 ? 'none' : `1px solid ${colors.border}`, paddingTop: i === 0 ? 0 : space.xl }}>
            <div style={{ display: 'flex', alignItems: 'baseline', gap: space.xl }}>
              <span style={{ flex: 1, minWidth: 0 }}>
                {r.meeting_id ? (
                  <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => openMeeting(r)}
                    style={{ '--pa-btn-fg': colors.text, '--pa-btn-pad': '0', '--pa-btn-weight': 600, justifyContent: 'flex-start', fontSize: textSize.body } as CSSProperties}>
                    {r.title}
                  </Button>
                ) : <span style={{ fontSize: textSize.body, fontWeight: 600, color: colors.text }}>{r.title}</span>}
              </span>
              <span style={{ fontSize: textSize.caption, color: colors.textMuted }}>{date ? dayWord(r.starts_at, clock) : ''}</span>
            </div>
            {notes ? (
              <>
                <div style={{
                  fontSize: textSize.body, lineHeight: 1.45, color: colors.text, overflowWrap: 'anywhere', fontFamily: font.body,
                  ...(open ? {} : { display: '-webkit-box', WebkitLineClamp: 4, WebkitBoxOrient: 'vertical', overflow: 'hidden' }),
                } as CSSProperties}>
                  <MarkdownContent untrusted content={notes} />
                </div>
                {long && (
                  <Button colors={colors} variant="bare" size="regular" flashSuccess={false} aria-expanded={open}
                    onClick={() => setExpanded(s => { const n = new Set(s); if (n.has(r.id)) n.delete(r.id); else n.add(r.id); return n; })}
                    style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-pad': '0', fontSize: textSize.caption } as CSSProperties}>
                    {open ? 'Less' : 'More'}
                  </Button>
                )}
              </>
            ) : r.meeting_id ? <div style={{ fontSize: textSize.body, color: colors.textMuted }}>Attended.</div> : null}
          </div>
        );
      })}
      {!showAll && sorted.length > SHOWN && (
        <div><Button colors={colors} variant="ghost" size="regular" flashSuccess={false} onClick={() => setShowAll(true)}>{`Show ${sorted.length - SHOWN} earlier ${sorted.length - SHOWN === 1 ? 'meeting' : 'meetings'}`}</Button></div>
      )}
    </div>
  );
}
