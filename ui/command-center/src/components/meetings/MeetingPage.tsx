/**
 * MeetingPage — one meeting as a page (design spec §4d): the write-up is the
 * hero, who was there sits above it, what is owed sits beside it, and the
 * transcript and the owner's own notes are one click away.
 *
 * Safety (reviewed): all meeting text is untrusted and rendered through the
 * untrusted markdown renderer (the transcript as plain text); a person is
 * "linked" only when confirmed AND has an entity; a suggestion is never a link
 * and needs an explicit Yes or a dismissal; a summary PUT always carries
 * `expectedUpdatedAt`; a 409 keeps the draft and shows the other version;
 * unsaved words are never lost by leaving; nothing here sends meeting text to
 * the agent. "Send to agent" is not rendered (§2.5: no server node yet).
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { FiChevronLeft, FiChevronRight, FiCopy, FiEdit2, FiMoreHorizontal, FiPlus, FiTrash2, FiType } from 'react-icons/fi';
import { api, type MeetingAttendee, type MeetingAttendeeWrite, type MeetingCard, type MeetingDetail } from '../../lib/api';
import { font, pageInset, radius, space, textSize, transition, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { toast } from '../../lib/notifications';
import { Button } from '../common/Button';
import { ConfirmDialog } from '../common/ConfirmDialog';
import { IconButton } from '../common/IconButton';
import { TextField } from '../common/Field';
import { Menu, MenuItem, MenuSeparator, isPopoverOpen, Popover } from '../common/Popover';
import { Skeleton, SkeletonText } from '../common/Skeleton';
import { StateBlock } from '../common/StateBlock';
import { ViewHeader } from '../common/ViewHeader';
import { GlassView } from '../common/GlassView';
import { SolidPlane } from '../common/SolidPlane';
import { MarkdownContent } from '../chat/MarkdownContent';
import { clearDraft, peekDraft } from './drafts';
import { notifyMeetingDeleted, notifyMeetingPatched } from './meetingsBus';
import { Expand } from '../common/Expand';
import { clockTime, durationFromMs, durationLabel, linesLabel, pageWhen, parseTime, statusOf, transcriptMeta, writtenCaption } from './format';
import { motionVars } from './motion';
import { openCardOnBoard, openPersonPage } from './navigation';
import { attendeeKind, PersonChip, PersonPicker } from './people';
import { ColumnHeading, FollowUpRow, TodoRow } from './SideColumn';
import { SummaryEditor } from './SummaryEditor';
import { SummaryView } from './SummaryView';
import { TranscriptColumn } from './TranscriptColumn';
import { useMeetingLoad, useSummaryEdit, useWriteAgain, validMeeting } from './useMeeting';
import { WriteAgainPopover } from './WriteAgainPopover';
import './meetings.css';

function SkelBox({ children }: { children: ReactNode }) {
  const { colors } = useTheme();
  return <div style={{ '--pa-skel-base': colors.fillHover, '--pa-skel-shine': colors.fillActive } as CSSProperties}>{children}</div>;
}

/** The write list for the whole-list PUT (the fallback when the single-row routes are missing): everyone,
 *  with one entry changed. An entry being UNLINKED carries no `entityUuid`: an entry that has both is
 *  an explicit pick of that person and keeps the link. */
export function writeList(list: MeetingAttendee[], change: (a: MeetingAttendee) => Partial<MeetingAttendeeWrite> | null, extra: MeetingAttendeeWrite[] = []): MeetingAttendeeWrite[] {
  const out: MeetingAttendeeWrite[] = [];
  for (const a of list) {
    const base: MeetingAttendeeWrite = {
      displayName: a.displayName, source: a.source || 'manual',
      ...(a.email ? { email: a.email } : {}),
      ...(a.confirmed && a.entityUuid ? { entityUuid: a.entityUuid } : {}),
    };
    const patch = change(a);
    const merged = patch ? { ...base, ...patch } : base;
    if (merged.unlink) delete merged.entityUuid;
    out.push(merged);
  }
  return [...out, ...extra];
}

/** Split a write-up after its first section (the one-column layout puts the to-dos there). */
export function splitSummary(md: string): { first: string; rest: string } {
  const lines = md.split('\n');
  const heads = lines.map((l, i) => (/^#{1,6}\s/.test(l) ? i : -1)).filter(i => i >= 0);
  if (heads.length < 2) return { first: md, rest: '' };
  return { first: lines.slice(0, heads[1]).join('\n').trim(), rest: lines.slice(heads[1]).join('\n').trim() };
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

export function MeetingPage({ meetingId, onBack, initialTitle }: { meetingId: string; onBack: () => void; initialTitle?: string | null }) {
  const { colors } = useTheme();
  const { load, m, reload, merge } = useMeetingLoad(meetingId);
  const editor = useSummaryEdit({ meetingId, m, reload, merge });
  const wa = useWriteAgain({
    projectId: m?.projectId, meetingId, edited: !!m?.summaryEdited,
    onDone: () => { void reload().then(next => { if (next) notifyMeetingPatched(meetingId, { status: next.receipt?.status ?? 'completed', hasSummary: !!next.summaryMarkdown }); }); },
  });

  const rootRef = useRef<HTMLDivElement>(null);
  const wide = useWide(rootRef);
  const [notesOpen, setNotesOpen] = useState<boolean | null>(null);
  const [transcriptOpen, setTranscriptOpen] = useState<boolean | null>(null);
  const [line, setLine] = useState<{ text: string; error?: boolean } | null>(null);
  const lineTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const say = useCallback((text: string | null, opts: { error?: boolean; ms?: number } = {}) => {
    if (lineTimer.current) clearTimeout(lineTimer.current);
    setLine(text ? { text, error: opts.error } : null);
    if (text && !opts.error) lineTimer.current = setTimeout(() => setLine(null), opts.ms ?? 6000);
  }, []);
  useEffect(() => () => { if (lineTimer.current) clearTimeout(lineTimer.current); }, []);

  // Messages from "Write again" show in the same line; a stalled run keeps its line.
  useEffect(() => {
    if (wa.message) say(wa.message.text, { error: wa.message.error, ms: wa.phase === 'stalled' ? 600000 : 8000 });
  }, [wa.message, wa.phase, say]);

  // A finished run never leaves its "Still writing" line behind.
  useEffect(() => {
    if (wa.phase === 'idle') setLine(l => (l && l.text.startsWith('Still writing') ? null : l));
  }, [wa.phase]);

  // An unsaved draft parked by an earlier visit is offered back (read each render: Save and Discard forget it).
  const [, bump] = useState(0);

  // ── menus and popovers ─────────────────────────────────────────────────────
  const moreRef = useRef<HTMLButtonElement>(null);
  const [moreOpen, setMoreOpen] = useState(false);
  const writeRef = useRef<HTMLButtonElement>(null);
  const [writeOpen, setWriteOpen] = useState(false);
  const addRef = useRef<HTMLButtonElement>(null);
  const [addOpen, setAddOpen] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  /** The chip last clicked (the anchor for its popover or the picker) and which popover it opened. */
  const chipAnchor = useRef<HTMLElement | null>(null);
  const [chipPop, setChipPop] = useState<{ id: string; kind: 'linked' | 'typed' } | null>(null);
  const [linkFor, setLinkFor] = useState<string | null>(null);

  // ── leaving: unsaved words are never lost with one click ───────────────────
  const leave = useCallback((go: () => void) => {
    // A dirty draft asks "Discard your changes?" first. While that question is showing, leaving does nothing:
    // only its Discard button discards (a double-click on Back must not).
    if (editor.dirty) { if (!editor.edit?.confirmDiscard) editor.cancel(false); return; }
    go();
  }, [editor]);

  // ── rename ─────────────────────────────────────────────────────────────────
  const [renaming, setRenaming] = useState<string | null>(null);
  const saveTitle = async () => {
    const next = (renaming ?? '').trim().slice(0, 200);
    if (!m || !next || next === m.title) { setRenaming(null); return; }
    try {
      const reply = await api.renameMeeting(meetingId, next);
      // The rename moved the version token: take it (or re-read), or the next summary save would conflict with the owner's own change.
      if (validMeeting(reply)) merge(reply as MeetingDetail); else { merge({ title: next, titleSource: 'user' }); await reload(); }
      notifyMeetingPatched(meetingId, { title: next });
      setRenaming(null);
    } catch {
      say('Could not rename this meeting. The title is unchanged.', { error: true });
    }
  };

  // ── people ─────────────────────────────────────────────────────────────────
  const attendees = useMemo(() => m?.attendees ?? [], [m?.attendees]);
  const [confirming, setConfirming] = useState<string | null>(null);

  /** The reply is the meeting (plus the resulting attendee); anything else is a cue to re-read. */
  const takeReply = async (r: unknown) => {
    if (validMeeting(r)) { merge(r as MeetingDetail); return; }
    await reload();
  };
  /** Try the single-row route. Only a service that does not HAVE the route (405, or a 404 that is not a JSON error)
   *  gets the whole-list write. A 404 with a JSON error means the thing is gone: re-read, never write a stale list. */
  const viaRoute = async (single: () => Promise<unknown>, fallback: () => Promise<unknown>, failure: string, gone: 'person' | 'meeting' = 'person') => {
    try {
      let reply: unknown;
      try { reply = await single(); } catch (e) {
        const st = statusOf(e);
        const body = (e as { body?: unknown }).body;
        if (st === 405 || (st === 404 && body == null)) reply = await fallback();
        else if (st === 404) { await changedElsewhere(gone); return; }
        else throw e;
      }
      await takeReply(reply);
    } catch { say(failure, { error: true }); }
  };
  /** A 404 from a route that exists: the person (or the meeting) is gone. Re-read; a gone meeting becomes the deleted state. */
  const changedElsewhere = async (what: 'person' | 'meeting') => {
    await reload();
    if (what === 'person') say('That person changed elsewhere. The page is up to date.');
  };

  const confirmSuggestion = async (a: MeetingAttendee) => {
    if (!a.suggestedEntityUuid) return;
    setConfirming(a.id);
    try {
      const r = await api.confirmMeetingAttendee(meetingId, a.id, a.suggestedEntityUuid);
      const who = r?.attendee?.displayName || a.suggestedDisplayName || a.displayName;
      await takeReply(r);
      say(`Linked. ${who.split(/\s+/)[0]}'s page now has this meeting.`);
    } catch (e) {
      if (statusOf(e) === 404 && (e as { body?: unknown }).body != null) await changedElsewhere('person');
      else say('Could not link that person. Nothing was changed.', { error: true });
    } finally { setConfirming(null); }
  };
  /** Say no to a suggestion: the name stays, as a typed-in one, and is not offered again. */
  const dismissSuggestion = async (a: MeetingAttendee) => {
    try { await takeReply(await api.declineMeetingAttendee(meetingId, a.id)); }
    catch { say('Could not update the people. Nothing was changed.', { error: true }); }
  };
  const unlinkPerson = (a: MeetingAttendee) => {
    setChipPop(null);
    void viaRoute(
      () => api.unlinkMeetingAttendee(meetingId, a.id),
      () => api.setMeetingAttendees(meetingId, writeList(attendees, x => (x.id === a.id ? { unlink: true } : null))),
      'Could not unlink that person. Nothing was changed.',
    );
  };
  const removePerson = async (a: MeetingAttendee) => {
    setChipPop(null);
    try { await api.removeMeetingAttendee(meetingId, a.id); await reload(); } catch { say('Could not remove that person. Nothing was changed.', { error: true }); }
  };
  /** Link a typed-in row to a contact: confirm on that row, never a whole-list write. Or add the picked person as a new row. */
  const linkTo = (attendeeId: string | null, p: { entityUuid: string; displayName: string; email?: string | null }) => {
    setChipPop(null); setLinkFor(null); setAddOpen(false);
    if (attendeeId) {
      void (async () => {
        try { await takeReply(await api.confirmMeetingAttendee(meetingId, attendeeId, p.entityUuid)); }
        catch (e) {
          if (statusOf(e) === 404 && (e as { body?: unknown }).body != null) await changedElsewhere('person');
          else say('Could not link that person. Nothing was changed.', { error: true });
        }
      })();
      return;
    }
    const person = { displayName: p.displayName, entityUuid: p.entityUuid, ...(p.email ? { email: p.email } : {}) };
    void viaRoute(
      () => api.addMeetingAttendee(meetingId, person),
      () => api.setMeetingAttendees(meetingId, writeList(attendees, () => null, [{ ...person, source: 'manual' }])),
      'Could not add that person. Nothing was changed.',
      'meeting',
    );
  };
  const addName = (name: string, email?: string) => {
    setAddOpen(false);
    const person = { displayName: name, ...(email ? { email } : {}) };
    void viaRoute(
      () => api.addMeetingAttendee(meetingId, person),
      () => api.setMeetingAttendees(meetingId, writeList(attendees, () => null, [{ ...person, source: 'manual' }])),
      'Could not add that name. Nothing was changed.',
      'meeting',
    );
  };

  // ── to-dos and follow-ups ──────────────────────────────────────────────────
  const [ticks, setTicks] = useState<Record<string, boolean>>({});
  const [pendingTick, setPendingTick] = useState<Set<string>>(new Set());
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({});
  const tick = async (key: string, next: boolean, write: () => Promise<unknown>, failure: string) => {
    setTicks(t => ({ ...t, [key]: next }));
    setRowErrors(r => { const { [key]: _gone, ...rest } = r; return rest; });
    setPendingTick(p => new Set(p).add(key));
    try { await write(); } catch (e) {
      setTicks(t => ({ ...t, [key]: !next }));
      setRowErrors(r => ({ ...r, [key]: (e as { userMessage?: string })?.userMessage ?? failure }));
    } finally { setPendingTick(p => { const n = new Set(p); n.delete(key); return n; }); }
  };
  const cards: MeetingCard[] = useMemo(() => (m?.cards ?? []).filter(c => !c.archived), [m?.cards]);
  const followUps = useMemo(() => (m?.people ?? []).filter(p => p.followUpNote), [m?.people]);

  // ── keyboard: ⌘E edits; Esc closes the transcript, then goes back ──────────
  const editing = editor.edit !== null;
  const summary = m?.summaryMarkdown?.trim() ?? '';
  const hasTranscript = m?.hasTranscript !== false;
  const notes = m?.userNotes?.trim() ?? '';
  const receiptActive = m?.receipt?.status === 'pending' || m?.receipt?.status === 'running';
  const writing = !summary && (wa.phase !== 'idle' || receiptActive);
  const unwritten = !summary && !writing;
  const transcriptOpenNow = transcriptOpen ?? (unwritten && hasTranscript);
  const notesOpenNow = notesOpen ?? (unwritten && !!notes);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey && e.key.toLowerCase() === 'e' && m?.summaryMarkdown != null && !editing) { e.preventDefault(); editor.start(); return; }
      if (e.key === 'Escape') {
        if (isPopoverOpen() || editing || renaming !== null || confirmDelete) return;
        const t = e.target as HTMLElement | null;
        if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA')) return;
        if (transcriptOpenNow) { setTranscriptOpen(false); return; }
        onBack();
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [confirmDelete, editing, editor, m?.summaryMarkdown, onBack, renaming, transcriptOpenNow]);

  // The arrival of the notes (one orchestrated moment): staggered enter.
  const wasWriting = useRef(false);
  const [arrived, setArrived] = useState(false);
  useEffect(() => {
    if (writing) wasWriting.current = true;
    else if (wasWriting.current && summary) { wasWriting.current = false; setArrived(true); }
  }, [writing, summary]);

  const copyNotes = async () => {
    try { await navigator.clipboard.writeText(`${m?.title ?? ''}\n\n${summary}`.trim()); say('Copied.', { ms: 3000 }); } catch { say('Could not copy the notes.', { error: true }); }
  };

  // ── header ─────────────────────────────────────────────────────────────────
  const ready = load.kind === 'ready' && !!m;
  const header = (
    <ViewHeader
      title="Meeting notes"
      titleAs={ready || (load.kind === 'loading' && initialTitle) ? 'div' : 'h1'}
      leading={(
        <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => leave(onBack)}
          style={{ '--pa-btn-fg': colors.textMuted, gap: space.xs } as CSSProperties}>
          <FiChevronLeft size={14} /> Meetings
        </Button>
      )}
      actions={(
        <>
          {ready && m!.summaryMarkdown != null && (
            <Button ref={writeRef} colors={colors} variant="ghost" size="regular" flashSuccess={false}
              pending={wa.phase === 'running'} disabled={editing} aria-haspopup="dialog" aria-expanded={writeOpen}
              onClick={() => setWriteOpen(o => !o)}>
              {wa.phase !== 'idle' ? 'Writing again…' : 'Write again'}
            </Button>
          )}
          {ready && <IconButton ref={moreRef} colors={colors} size="regular" label="More" disabled={editing} onClick={() => setMoreOpen(o => !o)}><FiMoreHorizontal size={14} /></IconButton>}
        </>
      )}
    />
  );

  const shell = (body: ReactNode) => (
    <GlassView ref={rootRef} data-testid="meeting-page" style={{ ...motionVars, display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, fontFamily: font.body }}>
      {header}
      {/* The notes and transcript are what people read: a solid plane on the glass view. */}
      <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', padding: `${space.xxl}px ${pageInset.x}px ${space.xxxl}px`, boxSizing: 'border-box' }}>
        <SolidPlane radius={radius.lg} style={{ flex: 1, minHeight: 0 }}>{body}</SolidPlane>
      </div>
    </GlassView>
  );

  if (load.kind === 'loading') {
    return shell(
      <div style={{ padding: space.huge }}>
        <SkelBox>
          <div style={{ maxWidth: 968, margin: '0 auto', display: 'grid', gridTemplateColumns: wide ? 'minmax(0, 1fr) 300px' : '1fr', columnGap: 2 * space.huge, rowGap: space.huge }} role="status" aria-label="Loading the meeting">
            <div style={{ gridColumn: '1 / -1' }}>
              {initialTitle
                ? <h1 style={{ ...type.display, fontFamily: font.display, margin: 0, color: colors.text, overflowWrap: 'anywhere' }}>{initialTitle}</h1>
                : <Skeleton width={320} height={32} />}
            </div>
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
  const duration = durationFromMs(m.durationMs) ?? durationLabel(m.startedAt, m.endedAt);
  const when = pageWhen(m.startedAt ?? undefined);
  const dimmed = editing;
  const enter = (i: number): { className?: string; style?: CSSProperties } => (arrived
    ? { className: 'ms-enter', style: { '--ms-enter-delay': `${Math.min(i, 5) * 32}ms` } as CSSProperties }
    : {});

  const metaStyle: CSSProperties = { display: 'flex', flexWrap: 'wrap', gap: space.xxl, fontSize: textSize.body, color: colors.textMuted, marginTop: space.sm };

  const chips = (
    <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md, marginTop: space.xl }}>
      {attendees.map(a => {
        const kind = attendeeKind(a);
        // The chip last clicked is the anchor for its popover or the picker.
        const track = { onClickCapture: (e: React.MouseEvent<HTMLElement>) => { chipAnchor.current = e.currentTarget; } };
        if (kind === 'linked') {
          return (
            <span key={a.id} style={{ display: 'inline-flex' }} {...track}>
              <PersonChip kind="linked" name={a.displayName} onOpen={() => setChipPop({ id: a.id, kind: 'linked' })} />
            </span>
          );
        }
        if (kind === 'suggested') {
          const s = a.suggestedDisplayName ? { name: a.suggestedDisplayName, detail: a.suggestedCompany ?? undefined } : null;
          return (
            <span key={a.id} style={{ display: 'inline-flex' }} {...track}>
              <PersonChip kind="suggested" name={a.displayName} suggestion={s} confirming={confirming === a.id}
                onConfirm={() => { void confirmSuggestion(a); }} onDismissSuggestion={() => { void dismissSuggestion(a); }}
                onLink={() => setLinkFor(a.id)} />
            </span>
          );
        }
        return (
          <span key={a.id} style={{ display: 'inline-flex' }} {...track}>
            <PersonChip kind="typed" name={a.displayName} onClick={() => setChipPop({ id: a.id, kind: 'typed' })} />
          </span>
        );
      })}
      <IconButton ref={addRef} colors={colors} size="regular" label="Add a person" onClick={() => setAddOpen(o => !o)}><FiPlus size={14} /></IconButton>
    </div>
  );

  const popAttendee = chipPop ? attendees.find(a => a.id === chipPop.id) ?? null : null;
  const excluded = attendees.filter(a => a.entityUuid).map(a => a.entityUuid as string);

  const disclosure = (label: string, meta: string, open: boolean, controls: string, onToggle: () => void) => (
    <button
      type="button" className="pa-btn pa-btn--row" aria-expanded={open} aria-controls={open ? controls : undefined} onClick={onToggle}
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

  const showTranscriptInColumn = wide && transcriptOpenNow && hasTranscript;
  const tMeta = transcriptMeta(duration, m.sides);
  const conflictServer = editor.edit?.conflict?.server ?? null;

  // The other version, read-only and selectable, so the owner can choose knowing what they are choosing.
  const savedDate = parseTime(conflictServer?.at);
  const savedAt = savedDate ? clockTime(savedDate) : null;
  const otherVersion = conflictServer && (
    <section aria-label="The other version" className="ms-enter" style={{ minWidth: 0 }}>
      <div style={{ display: 'flex', alignItems: 'baseline', justifyContent: 'space-between', gap: space.md }}>
        <ColumnHeading>The other version</ColumnHeading>
        {savedAt && <span style={{ fontSize: textSize.caption, color: colors.textMuted, whiteSpace: 'nowrap' }}>{`saved ${savedAt}`}</span>}
      </div>
      <div style={{ fontSize: textSize.body, lineHeight: 1.45, color: colors.textMuted, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', userSelect: 'text' }}>
        {conflictServer.text || '(empty)'}
      </div>
    </section>
  );

  // Summary region (D1, D3, D4, D5).
  const split = !wide && !editing && summary ? splitSummary(summary) : null;
  const caption = (
    <div style={{ fontSize: textSize.caption, color: colors.textMuted, margin: `${space.xl}px 0` }}>
      {writtenCaption(m.provenance?.route, !!m.summaryEdited)}
    </div>
  );
  let summaryRegion: ReactNode;
  let afterSide: ReactNode = null;
  if (editor.edit) {
    summaryRegion = (
      <SummaryEditor edit={editor.edit} onDraft={editor.setDraft} onSave={() => { void editor.save(); }} onCancel={editor.cancel}
        onKeepEditing={editor.keepEditing} onShowOther={() => { void editor.showOther(); }} onKeepMine={editor.keepMine} onUseOther={editor.useOther} />
    );
  } else if (summary) {
    const dim = wa.phase !== 'idle' ? 0.6 : undefined;
    if (split) {
      summaryRegion = <div {...enter(0)} style={{ ...enter(0).style, opacity: dim }}><SummaryView markdown={split.first} /></div>;
      afterSide = <div style={{ opacity: dim }}>{split.rest && <SummaryView markdown={split.rest} />}{caption}</div>;
    } else {
      summaryRegion = <div {...enter(0)} style={{ ...enter(0).style, opacity: dim }}><SummaryView markdown={summary} />{caption}</div>;
    }
  } else if (writing) {
    summaryRegion = (
      <div style={{ maxWidth: '68ch' }}>
        <div role="status" style={{ fontSize: textSize.body, color: colors.text, marginBottom: space.xl }}>Writing your notes…</div>
        <SkelBox><SkeletonText lines={4} lastLineWidth="45%" gap={space.lg} /><div style={{ height: space.xxl }} /><SkeletonText lines={3} gap={space.lg} /></SkelBox>
      </div>
    );
  } else {
    const t = m.receipt ?? {};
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

  const parked = editing ? null : peekDraft(meetingId);
  const parkedOffer = parked && summary && (
    <div role="status" style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap', fontSize: textSize.body, color: colors.text, marginBottom: space.xl }}>
      <span>You have an unsaved draft of these notes.</span>
      <Button colors={colors} variant="ghost" size="regular" flashSuccess={false} onClick={() => { editor.start(parked); }}>Continue editing</Button>
      <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => { clearDraft(meetingId); bump(n => n + 1); }}
        style={{ '--pa-btn-fg': colors.textMuted } as CSSProperties}>Discard it</Button>
    </div>
  );

  const disclosures = (
    <div style={{ marginTop: space.xl }}>
      {notes && (
        <>
          {disclosure('Your notes', linesLabel(notes), notesOpenNow, 'ms-your-notes', () => setNotesOpen(!notesOpenNow))}
          <Expand id="ms-your-notes" open={notesOpenNow} keepMounted="lazy">
            <div style={{ padding: `0 0 ${space.xl}px`, fontSize: textSize.body, lineHeight: 1.45, color: colors.text, overflowWrap: 'anywhere' }}>
              <MarkdownContent untrusted content={notes} />
            </div>
          </Expand>
        </>
      )}
      {hasTranscript ? (
        <>
          {disclosure('Transcript', tMeta, transcriptOpenNow, 'ms-transcript', () => setTranscriptOpen(!transcriptOpenNow))}
          {!wide && (
            <Expand id="ms-transcript" open={transcriptOpenNow} keepMounted="lazy">
              <div style={{ paddingBottom: space.xl }}><TranscriptColumn meetingId={meetingId} version={m.updatedAt} showHeader={false} /></div>
            </Expand>
          )}
        </>
      ) : (
        <div style={{ borderTop: `1px solid ${colors.border}`, padding: `${space.xl}px 0`, fontSize: textSize.body, color: colors.textMuted }}>No transcript was kept for this meeting.</div>
      )}
      <div style={{ borderTop: `1px solid ${colors.border}` }} />
    </div>
  );

  const sideColumn = (
    <aside {...enter(1)} style={{ ...enter(1).style, minWidth: 0, opacity: dimmed ? 0.6 : undefined, transition: transition('hover', 'opacity'), marginBottom: wide ? undefined : space.huge }}>
      <ColumnHeading>To-dos</ColumnHeading>
      <div style={{ marginBottom: space.huge, borderBottom: cards.length ? `1px solid ${colors.border}` : undefined }}>
        {cards.length === 0 && <div style={{ fontSize: textSize.body, color: colors.textMuted }}>No to-dos came out of this one.</div>}
        {cards.map(c => {
          const key = `${meetingId}:todo:${c.id}`;
          const done = key in ticks ? ticks[key]! : c.status === 'done';
          return (
            <TodoRow key={c.id} card={c} done={done} pending={pendingTick.has(key)} error={rowErrors[key]}
              onToggle={next => { void tick(key, next, () => api.setCardDone(m.projectId, c.id, next), 'Could not update that to-do. Try again.'); }}
              onOpen={() => leave(() => openCardOnBoard(m.projectId, c.id))} />
          );
        })}
      </div>
      {followUps.length > 0 && (
        <>
          <ColumnHeading>Follow-ups</ColumnHeading>
          <div style={{ borderBottom: `1px solid ${colors.border}` }}>
            {followUps.map(p => {
              const key = `${meetingId}:fu:${p.entityUuid}`;
              const done = key in ticks ? ticks[key]! : !!p.followUpDone;
              return (
                <FollowUpRow key={p.entityUuid} row={p} done={done} pending={pendingTick.has(key)} error={rowErrors[key]}
                  onToggle={next => {
                    if (!p.personMeetingId) { setRowErrors(r => ({ ...r, [key]: 'Could not update that follow-up. Try again.' })); return; }
                    void tick(key, next, () => api.setFollowUpDone(p.entityUuid, p.personMeetingId!, next), 'Could not update that follow-up. Try again.');
                  }}
                  onOpenPerson={() => leave(() => openPersonPage(p.entityUuid))} />
              );
            })}
          </div>
        </>
      )}
    </aside>
  );

  const showSide = !!summary || editing;
  const rightColumn = showTranscriptInColumn
    ? (
      <div id="ms-transcript" className="ms-enter" style={{ minWidth: 0, position: 'sticky', top: space.huge, maxHeight: 'calc(100vh - 160px)', overflowY: 'auto' }}>
        <TranscriptColumn meetingId={meetingId} version={m.updatedAt} onClose={() => setTranscriptOpen(false)} />
      </div>
    )
    : otherVersion || (showSide ? sideColumn : null);

  return shell(
    <div style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
      {line && (
        <div role={line.error ? 'alert' : 'status'} style={{ position: 'sticky', top: 0, background: colors.bg, display: 'flex', alignItems: 'center', gap: space.md, maxWidth: 968, margin: '0 auto', padding: `${space.xl}px ${space.huge}px ${space.md}px`, fontSize: textSize.caption, color: line.error ? colors.danger : colors.textMuted }}>
          <span>{line.text}</span>
          {wa.phase === 'stalled' && <Button colors={colors} variant="bare" size="small" flashSuccess={false} onClick={wa.checkAgain} style={{ '--pa-btn-fg': colors.accentText } as CSSProperties}>Check again</Button>}
        </div>
      )}
      <div style={{ maxWidth: 968 + 2 * space.huge, margin: '0 auto', padding: space.huge }}>
        <div style={{ display: 'grid', gridTemplateColumns: wide ? 'minmax(0, 1fr) 300px' : 'minmax(0, 1fr)', columnGap: 2 * space.huge, alignItems: 'start' }}>
          <div style={{ gridColumn: '1 / -1', marginBottom: space.huge }}>
            {renaming !== null ? (
              <TextField
                aria-label="Meeting title" data-autofocus value={renaming} autoFocus maxLength={200}
                onChange={e => setRenaming(e.target.value)}
                onKeyDown={e => {
                  if (e.key === 'Enter') { e.preventDefault(); void saveTitle(); }
                  if (e.key === 'Escape') { e.preventDefault(); setRenaming(null); }
                }}
                onBlur={() => { void saveTitle(); }}
                style={{ ...type.display, fontFamily: font.display, height: 'auto', padding: `0 ${space.md}px`, margin: `0 -${space.md}px`, background: 'transparent' }}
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
            {parkedOffer}
            <div>{summaryRegion}</div>
            {!wide && otherVersion && <div style={{ marginTop: space.huge }}>{otherVersion}</div>}
            {!wide && showSide && <div style={{ marginTop: space.huge }}>{sideColumn}</div>}
            {afterSide}
            {disclosures}
          </article>

          {wide && rightColumn}
        </div>
      </div>

      <Menu open={moreOpen} onClose={() => setMoreOpen(false)} anchorRef={moreRef} placement="bottom-end" label="More">
        <MenuItem icon={<FiEdit2 size={13} />} shortcut="⌘E" disabled={!summary} onSelect={() => editor.start()}>Edit notes</MenuItem>
        <MenuItem icon={<FiCopy size={13} />} disabled={!summary} onSelect={() => { void copyNotes(); }}>Copy notes</MenuItem>
        <MenuItem icon={<FiType size={13} />} onSelect={() => setRenaming(m.title)}>Rename…</MenuItem>
        <MenuSeparator />
        <MenuItem icon={<FiTrash2 size={13} />} destructive onSelect={() => setConfirmDelete(true)}>Delete meeting…</MenuItem>
      </Menu>
      {confirmDelete && (
        <ConfirmDialog
          title="Delete this meeting?"
          consequence="The notes and transcript are removed, here and on the pages of the people in it. To-dos already on a board stay there."
          confirmLabel="Delete meeting"
          failureLabel="Could not delete the meeting"
          onConfirm={async () => {
            let reply: Awaited<ReturnType<typeof api.deleteMeeting>>;
            try { reply = await api.deleteMeeting(meetingId); } catch (e) {
              // Only our own sentences reach the screen, never the server's text. A 500 means some stores
              // were removed and some were not (a repeat finishes the job).
              const st = statusOf(e);
              throw new Error(st === 409 ? 'The notes are still being written. Try again when they are done.' : st === 500 ? 'Some parts could not be removed. Try again.' : '');
            }
            // `pending` stores are not handled yet and are not an error; `failed` ones are.
            if (Array.isArray(reply?.failed) && reply!.failed.length > 0) throw new Error('Some parts could not be removed. Try again.');
            clearDraft(meetingId);
            notifyMeetingDeleted(meetingId);
            // Some stores could not be reached yet: do not say they are all gone.
            if (Array.isArray(reply?.pending) && reply!.pending.length > 0) {
              toast('Meeting deleted', 'The notes are removed here. Some copies will be removed when Permagent can reach them.', undefined, { force: true });
            }
            setConfirmDelete(false);
            onBack();
          }}
          onCancel={() => setConfirmDelete(false)}
        />
      )}
      <WriteAgainPopover open={writeOpen} onClose={() => setWriteOpen(false)} anchorRef={writeRef} edited={!!m.summaryEdited}
        onSubmit={(instruction, force) => wa.start(instruction, force)} />
      <PersonPicker open={addOpen} onClose={() => setAddOpen(false)} anchorRef={addRef} exclude={excluded}
        onPick={p => linkTo(null, p)} onAddName={addName} />
      <Popover open={Boolean(popAttendee) && linkFor === null} onClose={() => setChipPop(null)} anchorRef={chipAnchor as React.RefObject<HTMLElement>}
        label={chipPop?.kind === 'linked' ? 'Person in your contacts' : 'Typed-in person'} minWidth={280}>
        {popAttendee && chipPop && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.md, maxWidth: 280 }}>
            <span style={{ fontSize: textSize.body, color: colors.text, lineHeight: 1.4 }}>
              {chipPop.kind === 'linked'
                ? `${popAttendee.displayName} is in your contacts. This meeting is on their page.`
                : `${popAttendee.displayName} is not in your contacts, so nothing from this meeting is on a person's page.`}
            </span>
            <div style={{ display: 'flex', gap: space.md }}>
              {chipPop.kind === 'linked' ? (
                <>
                  <Button colors={colors} size="regular" variant="ghost" flashSuccess={false}
                    onClick={() => { const id = popAttendee.entityUuid!; setChipPop(null); leave(() => openPersonPage(id)); }}>Open page</Button>
                  <Button colors={colors} size="regular" variant="ghost" flashSuccess={false} onClick={() => unlinkPerson(popAttendee)}
                    style={{ '--pa-btn-fg': colors.dangerOnGlass } as CSSProperties}>Unlink</Button>
                </>
              ) : (
                <>
                  <Button colors={colors} size="regular" variant="ghost" flashSuccess={false} onClick={() => setLinkFor(popAttendee.id)}>Link to someone…</Button>
                  <Button colors={colors} size="regular" variant="ghost" flashSuccess={false} onClick={() => { void removePerson(popAttendee); }}
                    style={{ '--pa-btn-fg': colors.dangerOnGlass } as CSSProperties}>Remove</Button>
                </>
              )}
            </div>
          </div>
        )}
      </Popover>
      <PersonPicker open={linkFor !== null} onClose={() => { setLinkFor(null); setChipPop(null); }} anchorRef={chipAnchor as React.RefObject<HTMLElement>}
        exclude={excluded} onPick={p => linkTo(linkFor, p)} title="Link to someone" />
    </div>,
  );
}

export type { MeetingDetail };
