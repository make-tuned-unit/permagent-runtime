/**
 * MeetingPage — one meeting as a page (design spec §4d): the write-up is the
 * hero, who was there sits above it, what is owed sits beside it, and the
 * transcript and the owner's own notes are one click away.
 *
 * Safety (reviewed): all meeting text is untrusted and rendered through the
 * untrusted markdown renderer (the transcript as plain text); a person is
 * "linked" only when confirmed AND has an entity; a suggestion is never a link
 * and needs an explicit Yes or a dismissal; a summary PUT always carries
 * `expectedUpdatedAt`; a 409 keeps the draft; nothing here sends meeting text
 * to the agent. "Send to agent" is not rendered (§2.5: no server node yet).
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { FiChevronLeft, FiChevronRight, FiCopy, FiEdit2, FiMoreHorizontal, FiPlus, FiType } from 'react-icons/fi';
import { api, apiFetch, type MeetingAttendee, type MeetingAttendeeWrite, type MeetingCard, type MeetingDetail } from '../../lib/api';
import { font, space, textSize, transition, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { TextField } from '../common/Field';
import { Menu, MenuItem, isPopoverOpen, Popover } from '../common/Popover';
import { SkeletonText, Skeleton } from '../common/Skeleton';
import { StateBlock } from '../common/StateBlock';
import { hardScrollEdgeSurface, VIEW_HEADER_MIN_HEIGHT, VIEW_HEADER_PADDING_Y } from '../common/ViewHeader';
import { MarkdownContent } from '../chat/MarkdownContent';
import type { DirectoryPerson } from '../projects/types';
import { Expand } from './Expand';
import { durationLabel, linesLabel, pageWhen, transcriptMeta, writtenCaption } from './format';
import { openCardOnBoard, openPersonPage } from './navigation';
import { attendeeKind, PersonChip, PersonPicker } from './people';
import { ColumnHeading, FollowUpRow, TodoRow } from './SideColumn';
import { SummaryEditor } from './SummaryEditor';
import { SummaryView } from './SummaryView';
import { TranscriptColumn } from './TranscriptColumn';
import { useMeetingLoad, useSummaryEdit, useWriteAgain } from './useMeeting';
import { motionVars } from './motion';
import { WriteAgainPopover } from './WriteAgainPopover';
import './meetings.css';

// ── people lookup (names for a suggestion the server has not named) ──────────

let peopleIndex: Promise<DirectoryPerson[]> | null = null;
/** Test hook: forget the cached people list. */
export function resetPeopleIndex(): void { peopleIndex = null; }
function loadPeopleIndex(): Promise<DirectoryPerson[]> {
  if (!peopleIndex) {
    peopleIndex = apiFetch<DirectoryPerson[]>('/api/people').then(r => (Array.isArray(r) ? r : [])).catch(() => { peopleIndex = null; return []; });
  }
  return peopleIndex;
}

function SkelBox({ children }: { children: ReactNode }) {
  const { colors } = useTheme();
  return <div style={{ '--pa-skel-base': colors.fillHover, '--pa-skel-shine': colors.fillActive } as CSSProperties}>{children}</div>;
}

/** The write list for a PUT of the attendees: everyone, with one entry changed. */
function writeList(list: MeetingAttendee[], change: (a: MeetingAttendee) => Partial<MeetingAttendeeWrite> | null, extra: MeetingAttendeeWrite[] = []): MeetingAttendeeWrite[] {
  const out: MeetingAttendeeWrite[] = [];
  for (const a of list) {
    const base: MeetingAttendeeWrite = {
      displayName: a.displayName, source: 'manual',
      ...(a.email ? { email: a.email } : {}),
      ...(a.confirmed && a.entityUuid ? { entityUuid: a.entityUuid } : {}),
    };
    const patch = change(a);
    out.push(patch ? { ...base, ...patch } : base);
  }
  return [...out, ...extra];
}

function useWide(ref: React.RefObject<HTMLElement>): boolean {
  const [wide, setWide] = useState(true);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(entries => { setWide((entries[0]?.contentRect.width ?? 1280) >= 1040); });
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
  return wide;
}

export function MeetingPage({ meetingId, onBack }: { meetingId: string; onBack: () => void }) {
  const { colors } = useTheme();
  const { load, m, reload, merge } = useMeetingLoad(meetingId);
  const editor = useSummaryEdit({ meetingId, m, reload, merge });
  const wa = useWriteAgain({ projectId: m?.projectId, meetingId, edited: !!m?.summaryEdited, onDone: () => { void reload(); } });

  const rootRef = useRef<HTMLDivElement>(null);
  const wide = useWide(rootRef);
  const [notesOpen, setNotesOpen] = useState(false);
  const [transcriptOpen, setTranscriptOpen] = useState(false);
  const [line, setLine] = useState<{ text: string; error?: boolean } | null>(null);
  const lineTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const say = useCallback((text: string | null, opts: { error?: boolean; ms?: number } = {}) => {
    if (lineTimer.current) clearTimeout(lineTimer.current);
    setLine(text ? { text, error: opts.error } : null);
    if (text && !opts.error) lineTimer.current = setTimeout(() => setLine(null), opts.ms ?? 6000);
  }, []);
  useEffect(() => () => { if (lineTimer.current) clearTimeout(lineTimer.current); }, []);

  // Messages from "Write again" show in the same line.
  useEffect(() => { if (wa.message) say(wa.message.text, { error: wa.message.error, ms: 8000 }); }, [wa.message, say]);

  // ── menus and popovers ─────────────────────────────────────────────────────
  const moreRef = useRef<HTMLButtonElement>(null);
  const [moreOpen, setMoreOpen] = useState(false);
  const writeRef = useRef<HTMLButtonElement>(null);
  const [writeOpen, setWriteOpen] = useState(false);
  const addRef = useRef<HTMLButtonElement>(null);
  const [addOpen, setAddOpen] = useState(false);
  const [typedFor, setTypedFor] = useState<{ id: string; el: HTMLElement } | null>(null);
  const typedAnchor = useRef<HTMLElement | null>(null);
  typedAnchor.current = typedFor?.el ?? null;
  const [linkFor, setLinkFor] = useState<string | null>(null);

  // ── rename ─────────────────────────────────────────────────────────────────
  const [renaming, setRenaming] = useState<string | null>(null);
  const saveTitle = async () => {
    const next = (renaming ?? '').trim();
    if (!m || !next || next === m.title) { setRenaming(null); return; }
    try {
      await api.renameMeeting(meetingId, next);
      merge({ title: next, titleSource: 'user' });
      setRenaming(null);
    } catch {
      say('Could not rename this meeting. The title is unchanged.', { error: true });
    }
  };

  // ── people ─────────────────────────────────────────────────────────────────
  const attendees = useMemo(() => m?.attendees ?? [], [m?.attendees]);
  const [names, setNames] = useState<Record<string, { name: string; detail?: string }>>({});
  const [confirming, setConfirming] = useState<string | null>(null);
  useEffect(() => {
    const need = attendees.filter(a => attendeeKind(a) === 'suggested' && !a.suggestedName);
    if (need.length === 0) return;
    let live = true;
    void loadPeopleIndex().then(list => {
      if (!live) return;
      const next: Record<string, { name: string; detail?: string }> = {};
      for (const a of need) {
        const p = list.find(x => x.entity_uuid === a.suggestedEntityUuid);
        if (p) next[a.id] = { name: p.display_name, detail: [p.role, p.company].filter(Boolean).join(', ') || undefined };
      }
      setNames(prev => ({ ...prev, ...next }));
    });
    return () => { live = false; };
  }, [attendees]);

  const putAttendees = async (list: MeetingAttendeeWrite[], failure: string): Promise<boolean> => {
    try { await api.setMeetingAttendees(meetingId, list); await reload(); return true; } catch { say(failure, { error: true }); return false; }
  };
  const confirmSuggestion = async (a: MeetingAttendee) => {
    if (!a.suggestedEntityUuid) return;
    setConfirming(a.id);
    try {
      // The server may answer with a DIFFERENT attendee id (the row can merge into an existing one): reload, never patch by id.
      await api.confirmMeetingAttendee(meetingId, a.id, a.suggestedEntityUuid);
      const who = a.suggestedName || names[a.id]?.name || a.displayName;
      await reload();
      say(`Linked. ${who.split(/\s+/)[0]}'s page now has this meeting.`);
    } catch { say('Could not link that person. Nothing was changed.', { error: true }); }
    finally { setConfirming(null); }
  };
  /** Dismiss a suggestion: the name stays, as a typed-in one, and is not offered again. */
  const dismissSuggestion = (a: MeetingAttendee) => {
    void putAttendees(writeList(attendees, x => (x.id === a.id ? { unlink: true } : null)), 'Could not update the people. Nothing was changed.');
  };
  const unlinkPerson = (a: MeetingAttendee) => {
    void putAttendees(writeList(attendees, x => (x.id === a.id ? { unlink: true } : null)), 'Could not unlink that person. Nothing was changed.');
  };
  const removePerson = async (a: MeetingAttendee) => {
    setTypedFor(null);
    try { await api.removeMeetingAttendee(meetingId, a.id); await reload(); } catch { say('Could not remove that person. Nothing was changed.', { error: true }); }
  };
  const linkTo = (attendeeId: string | null, p: { entityUuid: string; displayName: string; email?: string | null }) => {
    if (attendeeId) {
      void putAttendees(writeList(attendees, x => (x.id === attendeeId ? { entityUuid: p.entityUuid } : null)), 'Could not link that person. Nothing was changed.');
    } else {
      void putAttendees(writeList(attendees, () => null, [{ entityUuid: p.entityUuid, displayName: p.displayName, ...(p.email ? { email: p.email } : {}), source: 'manual' }]), 'Could not add that person. Nothing was changed.');
    }
    setLinkFor(null); setAddOpen(false);
  };
  const addName = (name: string, email?: string) => {
    void putAttendees(writeList(attendees, () => null, [{ displayName: name, ...(email ? { email } : {}), source: 'manual' }]), 'Could not add that name. Nothing was changed.');
    setAddOpen(false);
  };

  // ── to-dos and follow-ups ──────────────────────────────────────────────────
  const [ticks, setTicks] = useState<Record<string, boolean>>({});
  const [pendingTick, setPendingTick] = useState<Set<string>>(new Set());
  const tick = async (key: string, next: boolean, write: () => Promise<unknown>, failure: string) => {
    setTicks(t => ({ ...t, [key]: next }));
    setPendingTick(p => new Set(p).add(key));
    try { await write(); } catch {
      setTicks(t => ({ ...t, [key]: !next }));
      say(failure, { error: true });
    } finally { setPendingTick(p => { const n = new Set(p); n.delete(key); return n; }); }
  };
  const cards: MeetingCard[] = useMemo(() => (m?.cards ?? []).filter(c => !c.archived), [m?.cards]);
  const followUps = useMemo(() => (m?.people ?? []).filter(p => p.followUp && p.followUp.text), [m?.people]);

  // ── keyboard: ⌘E edits; Esc closes the transcript, then goes back ──────────
  const editing = editor.edit !== null;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'e' && m?.summaryMarkdown != null && !editing) { e.preventDefault(); editor.start(); return; }
      if (e.key === 'Escape') {
        if (isPopoverOpen() || editing || renaming !== null) return;
        const t = e.target as HTMLElement | null;
        if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA')) return;
        if (transcriptOpen) { setTranscriptOpen(false); return; }
        onBack();
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [editing, editor, m?.summaryMarkdown, onBack, renaming, transcriptOpen]);

  // The arrival of the notes (one orchestrated moment): staggered enter.
  const wasWriting = useRef(false);
  const [arrived, setArrived] = useState(false);

  const triageActive = m?.triage?.status === 'pending' || m?.triage?.status === 'running';
  const summary = m?.summaryMarkdown?.trim() ?? '';
  const writing = !summary && (wa.phase !== 'idle' || triageActive);
  useEffect(() => {
    if (writing) wasWriting.current = true;
    else if (wasWriting.current && summary) { wasWriting.current = false; setArrived(true); }
  }, [writing, summary]);

  const copyNotes = async () => {
    try { await navigator.clipboard.writeText(`${m?.title ?? ''}\n\n${summary}`.trim()); say('Copied.', { ms: 3000 }); } catch { say('Could not copy the notes.', { error: true }); }
  };

  // ── header ─────────────────────────────────────────────────────────────────
  const header = (
    <div style={{
      display: 'flex', alignItems: 'center', gap: space.md, padding: `${VIEW_HEADER_PADDING_Y}px ${space.huge}px`, minHeight: VIEW_HEADER_MIN_HEIGHT,
      boxSizing: 'border-box', flexShrink: 0, borderBottom: `1px solid ${colors.border}`, ...hardScrollEdgeSurface(colors.bg),
    }}>
      <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={onBack}
        style={{ '--pa-btn-fg': colors.textMuted, gap: space.xs, marginLeft: -space.sm } as CSSProperties}>
        <FiChevronLeft size={14} /> Meetings
      </Button>
      <span style={{ flex: 1 }} />
      {load.kind === 'ready' && m && m.summaryMarkdown != null && (
        <>
          <Button ref={writeRef} colors={colors} variant="ghost" size="regular" flashSuccess={false}
            pending={wa.phase !== 'idle'} disabled={editing} aria-haspopup="dialog" aria-expanded={writeOpen}
            onClick={() => setWriteOpen(o => !o)}>
            {wa.phase !== 'idle' ? 'Writing again…' : 'Write again'}
          </Button>
          <IconButton ref={moreRef} colors={colors} size="regular" label="More" disabled={editing} onClick={() => setMoreOpen(o => !o)}><FiMoreHorizontal size={14} /></IconButton>
        </>
      )}
    </div>
  );

  const shell = (body: ReactNode) => (
    <div ref={rootRef} data-testid="meeting-page" style={{ ...motionVars, display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, background: colors.bg, color: colors.text, fontFamily: font.body }}>
      {header}
      {body}
    </div>
  );

  if (load.kind === 'loading') {
    return shell(
      <div style={{ padding: space.huge }}>
        <SkelBox>
          <div style={{ maxWidth: 968, margin: '0 auto', display: 'grid', gridTemplateColumns: wide ? 'minmax(0, 1fr) 300px' : '1fr', columnGap: 2 * space.huge, rowGap: space.huge }} role="status" aria-label="Loading the meeting">
            <div style={{ gridColumn: '1 / -1' }}><Skeleton width={320} height={32} /></div>
            <SkeletonText lines={8} />
            {wide && <SkeletonText lines={5} />}
          </div>
        </SkelBox>
      </div>,
    );
  }
  if (load.kind === 'error') return shell(<StateBlock tone="error" title="Could not load this meeting." onRetry={() => { void reload(); }} />);
  if (load.kind === 'gone') {
    return shell(
      <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', gap: space.xl }}>
        <StateBlock tone="empty" title="This meeting was deleted." />
        <Button colors={colors} variant="ghost" size="regular" onClick={onBack}>Back to meetings</Button>
      </div>,
    );
  }
  if (load.kind === 'unavailable' || !m) {
    return shell(<StateBlock tone="empty" title="Meetings need a newer version of Permagent." detail="Your notes are still in the project's Notes." />);
  }

  // ── ready ──────────────────────────────────────────────────────────────────
  const duration = durationLabel(m.startedAt, m.endedAt);
  const when = pageWhen(m.startedAt ?? undefined);
  const hasTranscript = m.hasTranscript !== false;
  const notes = m.userNotes?.trim() ?? '';
  const dimmed = editing;
  const enter = (i: number): { className?: string; style?: CSSProperties } => (arrived
    ? { className: 'ms-enter', style: { '--ms-enter-delay': `${Math.min(i, 5) * 32}ms` } as CSSProperties }
    : {});

  const metaStyle: CSSProperties = { display: 'flex', flexWrap: 'wrap', gap: space.xxl, fontSize: textSize.body, color: colors.textMuted, marginTop: space.sm };

  const chips = (
    <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md, marginTop: space.xl }}>
      {attendees.map(a => {
        const kind = attendeeKind(a);
        if (kind === 'linked') {
          return (
            <span key={a.id} className="ms-person" style={{ display: 'inline-flex', alignItems: 'center' }}>
              <PersonChip kind="linked" name={a.displayName} onOpen={() => openPersonPage(a.entityUuid!)} onRemove={() => unlinkPerson(a)} removeLabel={`Unlink ${a.displayName} from this meeting`} />
            </span>
          );
        }
        if (kind === 'suggested') {
          const s = a.suggestedName ? { name: a.suggestedName, detail: a.suggestedDetail ?? undefined } : names[a.id] ?? null;
          return (
            <PersonChip key={a.id} kind="suggested" name={a.displayName} suggestion={s} confirming={confirming === a.id}
              onConfirm={() => { void confirmSuggestion(a); }} onDismissSuggestion={() => dismissSuggestion(a)} />
          );
        }
        return (
          <span key={a.id} style={{ display: 'inline-flex' }} onClickCapture={e => { setTypedFor({ id: a.id, el: e.currentTarget as HTMLElement }); }}>
            <PersonChip kind="typed" name={a.displayName} onClick={() => { /* the capture handler above anchors the popover */ }} />
          </span>
        );
      })}
      <IconButton ref={addRef} colors={colors} size="regular" label="Add a person" onClick={() => setAddOpen(o => !o)}><FiPlus size={14} /></IconButton>
    </div>
  );

  const typedAttendee = typedFor ? attendees.find(a => a.id === typedFor.id) ?? null : null;
  const excluded = attendees.filter(a => a.entityUuid).map(a => a.entityUuid as string);

  const disclosure = (label: string, meta: string, open: boolean, controls: string, onToggle: () => void) => (
    <button
      type="button" className="pa-btn pa-btn--row" aria-expanded={open} aria-controls={controls} onClick={onToggle}
      style={{
        appearance: 'none', background: 'transparent', border: 0, borderTop: `1px solid ${colors.border}`, borderRadius: 0,
        width: '100%', padding: `${space.xl}px 0`, display: 'flex', alignItems: 'center', justifyContent: 'flex-start', gap: space.md, cursor: 'pointer',
        font: 'inherit', fontFamily: font.body, fontSize: textSize.body, color: colors.text, textAlign: 'left',
      }}
    >
      <FiChevronRight size={13} style={{ color: colors.textDim, flexShrink: 0, transform: open ? 'rotate(90deg)' : 'none', transition: transition('hover', 'transform') }} />
      <span style={{ fontWeight: 600 }}>{label}</span>
      <span style={{ color: colors.textMuted, fontSize: textSize.caption }}>{meta}</span>
    </button>
  );

  const showTranscriptInColumn = wide && transcriptOpen && hasTranscript;
  const tMeta = transcriptMeta(duration, m.sides);

  // Summary region (D1, D3, D4, D5).
  let summaryRegion: ReactNode;
  if (editor.edit) {
    summaryRegion = (
      <SummaryEditor edit={editor.edit} onDraft={editor.setDraft} onSave={() => { void editor.save(); }} onCancel={editor.cancel}
        onKeepEditing={editor.keepEditing} onShowOther={() => { void editor.showOther(); }} onKeepMine={editor.keepMine} onUseOther={editor.useOther} />
    );
  } else if (summary) {
    summaryRegion = (
      <div {...enter(0)} style={{ ...enter(0).style, opacity: wa.phase !== 'idle' ? 0.6 : undefined }}>
        <SummaryView markdown={summary} />
        <div style={{ fontSize: textSize.caption, color: colors.textMuted, margin: `${space.xl}px 0` }}>
          {writtenCaption(m.provenance?.route, !!m.summaryEdited)}
        </div>
      </div>
    );
  } else if (writing) {
    summaryRegion = (
      <div>
        <div role="status" style={{ fontSize: textSize.body, color: colors.text, marginBottom: space.xl }}>Writing your notes…</div>
        <SkelBox><SkeletonText lines={4} lastLineWidth="45%" gap={space.lg} /><div style={{ height: space.xxl }} /><SkeletonText lines={3} gap={space.lg} /></SkelBox>
      </div>
    );
  } else {
    const t = m.triage ?? {};
    const unreachable = t.privacyRoute === 'local_unreachable';
    const skipped = t.status === 'skipped';
    const first = unreachable ? 'The notes were not written. The model on this Mac did not answer.' : skipped ? 'The notes were not written, because no model is set up for this.' : 'The notes could not be written.';
    const second = unreachable ? 'Nothing was sent anywhere. Your recording and transcript are saved.' : skipped ? 'Your recording and transcript are saved.' : 'Your recording, transcript and typed notes are saved.';
    summaryRegion = (
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <div style={{ fontSize: textSize.heading, lineHeight: 1.45, color: colors.text }}>{first}</div>
        <div style={{ fontSize: textSize.body, lineHeight: 1.4, color: colors.textMuted }}>{second}</div>
        <div><Button colors={colors} variant="primary" size="large" disabled={wa.phase !== 'idle'} flashSuccess={false}
          onClick={() => { void wa.start('', false); }}>Write the notes</Button></div>
      </div>
    );
  }

  const notesOpenNow = notesOpen || (!summary && !writing && !!notes);
  const transcriptInline = (!wide && transcriptOpen) || (!summary && !writing && hasTranscript && !wide);

  return shell(
    <div style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
      {line && (
        <div role={line.error ? 'alert' : 'status'} style={{ maxWidth: 968, margin: '0 auto', padding: `${space.xl}px ${space.huge}px 0`, fontSize: textSize.caption, color: line.error ? colors.danger : colors.textMuted }}>
          {line.text}
        </div>
      )}
      <div style={{ maxWidth: 968 + 2 * space.huge, margin: '0 auto', padding: space.huge }}>
        <div style={{ display: 'grid', gridTemplateColumns: wide ? 'minmax(0, 1fr) 300px' : 'minmax(0, 1fr)', columnGap: 2 * space.huge, alignItems: 'start' }}>
          <div style={{ gridColumn: '1 / -1', marginBottom: space.huge }}>
            {renaming !== null ? (
              <TextField
                aria-label="Meeting title" data-autofocus value={renaming} autoFocus
                onChange={e => setRenaming(e.target.value)}
                onKeyDown={e => {
                  if (e.key === 'Enter') { e.preventDefault(); void saveTitle(); }
                  if (e.key === 'Escape') { e.preventDefault(); setRenaming(null); }
                }}
                onBlur={() => { void saveTitle(); }}
                style={{ ...type.display, fontFamily: font.display, height: 'auto', padding: 0, background: 'transparent' }}
              />
            ) : (
              <h1 style={{ ...type.display, fontFamily: font.display, margin: 0, color: colors.text, overflowWrap: 'anywhere' }}>{m.title}</h1>
            )}
            <div style={metaStyle}>
              {when && <span>{when}</span>}{duration && <span>{duration}</span>}{m.projectName && <span>{m.projectName}</span>}
            </div>
            {chips}
          </div>

          <article style={{ minWidth: 0 }}>
            <div>{summaryRegion}</div>
            <div style={{ marginTop: space.xl }}>
              {notes && (
                <>
                  {disclosure('Your notes', linesLabel(notes), notesOpenNow, 'ms-your-notes', () => setNotesOpen(o => !o))}
                  <Expand id="ms-your-notes" open={notesOpenNow}>
                    <div style={{ padding: `0 0 ${space.xl}px`, fontSize: textSize.body, lineHeight: 1.45, color: colors.text, overflowWrap: 'anywhere' }}>
                      <MarkdownContent untrusted content={notes} />
                    </div>
                  </Expand>
                </>
              )}
              {hasTranscript ? (
                <>
                  {disclosure('Transcript', tMeta, transcriptOpen || transcriptInline, 'ms-transcript', () => setTranscriptOpen(o => !o))}
                  {!wide && (
                    <Expand id="ms-transcript" open={transcriptOpen}>
                      <div style={{ paddingBottom: space.xl }}><TranscriptColumn meetingId={meetingId} version={m.updatedAt} showHeader={false} /></div>
                    </Expand>
                  )}
                </>
              ) : (
                <div style={{ borderTop: `1px solid ${colors.border}`, padding: `${space.xl}px 0`, fontSize: textSize.body, color: colors.textMuted }}>No transcript was kept for this meeting.</div>
              )}
            </div>
          </article>

          {showTranscriptInColumn ? (
            <div id="ms-transcript" className="ms-enter" style={{ minWidth: 0 }}>
              <TranscriptColumn meetingId={meetingId} version={m.updatedAt} onClose={() => setTranscriptOpen(false)} />
            </div>
          ) : (summary || editing) && (
            <aside {...enter(1)} style={{ ...enter(1).style, minWidth: 0, opacity: dimmed ? 0.6 : undefined, transition: transition('hover', 'opacity') }}>
              <ColumnHeading>To-dos</ColumnHeading>
              <div style={{ marginBottom: space.huge, borderBottom: cards.length ? `1px solid ${colors.border}` : undefined }}>
                {cards.length === 0 && <div style={{ fontSize: textSize.body, color: colors.textMuted }}>No to-dos came out of this one.</div>}
                {cards.map(c => {
                  const key = `todo:${c.id}`;
                  const done = key in ticks ? ticks[key]! : c.status === 'done';
                  return (
                    <TodoRow key={c.id} card={c} done={done} pending={pendingTick.has(key)}
                      onToggle={next => { void tick(key, next, () => api.setMeetingTodoDone(meetingId, c.id, next), 'Could not update that to-do. Try again.'); }}
                      onOpen={() => openCardOnBoard(m.projectId, c.id)} />
                  );
                })}
              </div>
              {followUps.length > 0 && (
                <>
                  <ColumnHeading>Follow-ups</ColumnHeading>
                  <div style={{ borderBottom: `1px solid ${colors.border}` }}>
                    {followUps.map(p => {
                      const key = `fu:${p.entityUuid}`;
                      const done = key in ticks ? ticks[key]! : !!p.followUp?.done;
                      return (
                        <FollowUpRow key={p.entityUuid} row={p} done={done} pending={pendingTick.has(key)}
                          onToggle={next => {
                            if (!p.personMeetingId) { say('Could not update that follow-up. Try again.', { error: true }); return; }
                            void tick(key, next, () => api.setFollowUpDone(p.entityUuid, p.personMeetingId!, next), 'Could not update that follow-up. Try again.');
                          }}
                          onOpenPerson={() => openPersonPage(p.entityUuid)} />
                      );
                    })}
                  </div>
                </>
              )}
            </aside>
          )}
        </div>
      </div>

      <Menu open={moreOpen} onClose={() => setMoreOpen(false)} anchorRef={moreRef} placement="bottom-end" label="More">
        <MenuItem icon={<FiEdit2 size={13} />} shortcut="⌘E" disabled={!summary} onSelect={() => editor.start()}>Edit notes</MenuItem>
        <MenuItem icon={<FiCopy size={13} />} disabled={!summary} onSelect={() => { void copyNotes(); }}>Copy notes</MenuItem>
        <MenuItem icon={<FiType size={13} />} onSelect={() => setRenaming(m.title)}>Rename…</MenuItem>
      </Menu>
      <WriteAgainPopover open={writeOpen} onClose={() => setWriteOpen(false)} anchorRef={writeRef} edited={!!m.summaryEdited}
        onSubmit={(instruction, force) => wa.start(instruction, force)} />
      <PersonPicker open={addOpen} onClose={() => setAddOpen(false)} anchorRef={addRef} exclude={excluded}
        onPick={p => linkTo(null, p)} onAddName={addName} />
      <Popover open={Boolean(typedAttendee) && linkFor === null} onClose={() => setTypedFor(null)} anchorRef={typedAnchor as React.RefObject<HTMLElement>} label="Typed-in person" minWidth={280}>
        {typedAttendee && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.md, maxWidth: 280 }}>
            <span style={{ fontSize: textSize.body, color: colors.text, lineHeight: 1.4 }}>
              {`${typedAttendee.displayName} is not in your contacts, so nothing from this meeting is on a person's page.`}
            </span>
            <div style={{ display: 'flex', gap: space.md }}>
              <Button colors={colors} size="regular" variant="ghost" flashSuccess={false} onClick={() => setLinkFor(typedAttendee.id)}>Link to someone…</Button>
              <Button colors={colors} size="regular" variant="ghost" flashSuccess={false} onClick={() => { void removePerson(typedAttendee); }}
                style={{ '--pa-btn-fg': colors.dangerOnGlass } as CSSProperties}>Remove</Button>
            </div>
          </div>
        )}
      </Popover>
      <PersonPicker open={linkFor !== null} onClose={() => { setLinkFor(null); setTypedFor(null); }} anchorRef={typedAnchor as React.RefObject<HTMLElement>}
        exclude={excluded} onPick={p => linkTo(linkFor, p)} title="Link to someone" />
    </div>,
  );
}

export type { MeetingDetail };
