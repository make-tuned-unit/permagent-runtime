/**
 * LivePanel — the body of the in-call panel (spec §4b). Props only: the
 * container (MeetingRecorder) owns the recorder hook and the surface
 * (PanelFrame) decides floating or docked.
 *
 * Control budget at rest: title, notepad, End meeting, More (4). Everything
 * else is behind More: pause, people, transcript, sound, larger notepad,
 * discard (two steps, the confirm replaces the bottom row).
 */
import { useEffect, useMemo, useRef, useState, type CSSProperties, type Ref } from 'react';
import { FiAlertCircle, FiMoreHorizontal, FiX } from 'react-icons/fi';
import { font, radius, space, tabularNums, textSize, type, z } from '../../styles/tokens';
import { MEETING_TITLE_MAX, type MeetingAttendeeInput } from '../../hooks/useMeetingDictation';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Chip } from '../common/Chip';
import { IconButton } from '../common/IconButton';
import { TextArea, TextField } from '../common/Field';
import { Tooltip } from '../common/Tooltip';
import { Menu, MenuItem, MenuSeparator } from '../common/Popover';
import { LiveHint, type LiveHintValue } from './LiveHint';
import { MeetingAttendeesField } from './MeetingAttendeesField';
import { Expand } from './meetingMotion';
import { SidesIndicator, type Sides } from './SidesIndicator';

export type LiveState = 'recording' | 'pausing' | 'paused' | 'stop-unconfirmed' | 'resuming';
export type LiveSection = 'people' | 'transcript' | 'sound';

export interface TranscriptLine { who: 'You' | 'Them'; text: string; /** "12:04" on the meeting clock, when the recorder knows it. */ at?: string }

/** Split the recorder's preview text into lines by who said them. Pure; tested.
 *  No times: the recorder does not know a moment per line yet. */
export function transcriptLines(raw: string): TranscriptLine[] {
  return raw.split(/\n{2,}/).map(p => p.trim()).filter(Boolean).map(p => {
    const m = p.match(/^\*\*(Others \(system audio\)|You \(microphone\)):\*\*\s*/);
    const who: 'You' | 'Them' = m && m[1].startsWith('Others') ? 'Them' : 'You';
    return { who, text: m ? p.slice(m[0].length) : p };
  });
}

export interface LivePanelProps {
  state: LiveState;
  /** The title the owner typed ('' = automatic). */
  title: string;
  autoTitle: string;
  onTitle: (v: string) => void;
  /** "12:04". */
  elapsed: string;
  notes: string;
  onNotes: (v: string) => void;
  notepadRef?: Ref<HTMLTextAreaElement>;
  sides: Sides;
  youHeard: boolean;
  themHeard: boolean;
  /** Level bars (recorder pipeline, later node). Omit for the interim dots. */
  levels?: { you: number[]; them: number[] };
  hint: LiveHintValue | null;
  /** The recorder's preview text (see transcriptLines). */
  transcript: string;
  /** Lines with their times, from the native recorder; used instead of `transcript` when given. */
  lines?: TranscriptLine[];
  attendees: MeetingAttendeeInput[];
  onAddAttendee: (a: { entityUuid?: string; displayName: string; email?: string | null }) => boolean;
  onRemoveAttendee: (key: string) => void;
  /** The app being listened to instead of everything this Mac plays. */
  appName?: string | null;
  /** The host of the tab the notes are bound to (a quiet label); null when not bound to a tab. */
  callLabel?: string | null;
  /** Resume is withheld while the safety copy is failing or a stop is pending. */
  canResume: boolean;
  onEnd: () => unknown;
  onPause: () => unknown;
  onResume: () => unknown;
  onDiscard: () => unknown;
  /** Opens the meetings library (an item in More). */
  onOpenLibrary?: () => void;
  /** For tests and the harness: start with something open. */
  initial?: { menuOpen?: boolean; section?: LiveSection | null; discardConfirm?: boolean; largerNotepad?: boolean };
}

const NOTEPAD = { small: 112, large: 260 } as const;

export function LivePanel(p: LivePanelProps) {
  const { colors } = useTheme();
  const paused = p.state === 'paused' || p.state === 'stop-unconfirmed';
  const busy = p.state === 'pausing' || p.state === 'resuming';
  const [renaming, setRenaming] = useState(false);
  const [menuOpen, setMenuOpen] = useState(p.initial?.menuOpen ?? false);
  const [section, setSection] = useState<LiveSection | null>(p.initial?.section ?? null);
  const [large, setLarge] = useState(p.initial?.largerNotepad ?? false);
  const [confirming, setConfirming] = useState(p.initial?.discardConfirm ?? false);
  const moreRef = useRef<HTMLButtonElement>(null);
  const keepRef = useRef<HTMLButtonElement>(null);
  const ownNotepad = useRef<HTMLTextAreaElement | null>(null);
  const sectionRef = useRef<HTMLDivElement>(null);
  const titleRowRef = useRef<HTMLDivElement>(null);

  // A paused/live meeting that left recording takes the confirm with it.
  useEffect(() => { if (p.state !== 'recording' && p.state !== 'paused' && p.state !== 'stop-unconfirmed') setConfirming(false); }, [p.state]);
  useEffect(() => { if (confirming) keepRef.current?.focus(); }, [confirming]);
  useEffect(() => {
    if (!section) return;
    const t = setTimeout(() => sectionRef.current?.querySelector<HTMLElement>('input, button')?.focus(), 0);
    return () => clearTimeout(t);
  }, [section]);

  const title = p.title || p.autoTitle;
  const parsed = useMemo(() => transcriptLines(p.transcript), [p.transcript]);
  const lines = p.lines ?? parsed;
  const setNotepad = (el: HTMLTextAreaElement | null) => {
    ownNotepad.current = el;
    if (typeof p.notepadRef === 'function') p.notepadRef(el);
    else if (p.notepadRef) (p.notepadRef as { current: HTMLTextAreaElement | null }).current = el;
  };
  const closeSection = () => { setSection(null); requestAnimationFrame(() => ownNotepad.current?.focus()); };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key !== 'Escape' || e.defaultPrevented) return;
    if (confirming) { e.stopPropagation(); setConfirming(false); requestAnimationFrame(() => ownNotepad.current?.focus()); }
    else if (section) { e.stopPropagation(); closeSection(); }
  };

  const hintShown = Boolean(p.hint);
  const toggle = (s: LiveSection) => { setSection(cur => (cur === s ? null : s)); };

  return (
    <div onKeyDown={onKeyDown} style={{ display: 'flex', flexDirection: 'column', gap: space.xl, fontFamily: font.body }}>
      {/* Title row: static dot (it does not pulse), the title (click to rename), the time. */}
      <div ref={titleRowRef} style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
        <span aria-hidden data-live-dot style={{ width: 8, height: 8, borderRadius: radius.pill, flexShrink: 0, background: paused ? colors.textMutedOnGlass : colors.dangerStrong }} />
        {renaming ? (
          <TextField
            value={p.title}
            onChange={e => p.onTitle(e.target.value)}
            maxLength={MEETING_TITLE_MAX}
            aria-label="Meeting title"
            placeholder={p.autoTitle}
            autoComplete="off"
            autoFocus
            onBlur={() => setRenaming(false)}
            onKeyDown={e => { if (e.key === 'Enter' || e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); setRenaming(false); requestAnimationFrame(() => ownNotepad.current?.focus()); } }}
            style={{ flex: 1, minWidth: 0 }}
          />
        ) : (
          <Button colors={colors} variant="bare" size="regular" onClick={() => setRenaming(true)} aria-label={`Rename meeting: ${title}`}
            style={{ '--pa-btn-weight': 700, '--pa-btn-fg': colors.text, marginLeft: -space.sm, minWidth: 0, flexShrink: 1 } as CSSProperties}>
            <span style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{title}</span>
          </Button>
        )}
        <span style={{ flex: 1 }} />
        {p.callLabel && (
          <Tooltip content={p.callLabel} placement="bottom">
            <span data-call-label="" style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0, flexShrink: 2 }}>{p.callLabel}</span>
          </Tooltip>
        )}
        <span style={{ ...tabularNums, fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap' }}>
          {paused || busy && p.state === 'pausing' ? (p.elapsed ? `Paused at ${p.elapsed}` : 'Paused') : p.elapsed}
        </span>
      </div>

      <SidesIndicator
        sides={p.sides} youHeard={p.youHeard} themHeard={p.themHeard}
        you={p.levels?.you} them={p.levels?.them}
        paused={paused} transitioning={busy ? p.state as 'pausing' | 'resuming' : undefined}
        labelHidden={hintShown}
      />
      <LiveHint hint={p.hint} onOpen={s => setSection(s)} />

      {/* Sections the owner asked for, one at a time, directly above the notepad. */}
      <Expand open={section === 'people'}>
        <div ref={section === 'people' ? sectionRef : undefined} style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
          <SectionHead label="People" close="Close people" onClose={closeSection} />
          <MeetingAttendeesField attendees={p.attendees} onAdd={p.onAddAttendee} onRemove={p.onRemoveAttendee} />
        </div>
      </Expand>
      <Expand open={section === 'transcript'}>
        <div ref={section === 'transcript' ? sectionRef : undefined} style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
          <SectionHead label="Transcript" close="Close transcript" onClose={closeSection} />
          <TranscriptPeek lines={lines} />
        </div>
      </Expand>
      <Expand open={section === 'sound'}>
        <div ref={section === 'sound' ? sectionRef : undefined} style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
          <SectionHead label="Sound" close="Close sound" onClose={closeSection} />
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.sm, alignItems: 'center' }}>
            {p.sides !== 'system' && <Chip kind="static">You</Chip>}
            {p.sides !== 'mic' && <Chip kind="static">{p.appName ? `The other side, from ${p.appName}` : 'The other side'}</Chip>}
          </div>
        </div>
      </Expand>

      <TextArea
        ref={setNotepad}
        value={p.notes}
        onChange={e => p.onNotes(e.target.value)}
        aria-label="Your notes"
        placeholder="Jot what matters. Your notes shape the write-up."
        style={{ width: '100%', height: large ? NOTEPAD.large : NOTEPAD.small, resize: 'none', lineHeight: 1.6, fontFamily: font.body }}
      />

      {confirming ? (
        <div role="group" aria-label="Discard this meeting?" style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
          <div style={{ ...type.body, color: colors.text }}>Discard this meeting? Nothing will be kept.</div>
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
            <Button ref={keepRef} colors={colors} variant="ghost" size="large" onClick={() => { setConfirming(false); requestAnimationFrame(() => ownNotepad.current?.focus()); }}>{p.state === 'recording' ? 'Keep recording' : 'Keep meeting'}</Button>
            <span style={{ flex: 1 }} />
            <Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={() => p.onDiscard()}
              style={{ '--pa-btn-fg': colors.danger } as CSSProperties}>Discard</Button>
          </div>
        </div>
      ) : (
        <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
          {paused && p.canResume && (
            <Button colors={colors} variant="primary" size="large" flashSuccess={false} onClick={() => p.onResume()}>
              {p.state === 'stop-unconfirmed' ? 'Check again' : 'Resume'}
            </Button>
          )}
          {p.state === 'resuming' && <Button colors={colors} variant="primary" size="large" pending disabled>Resume</Button>}
          <Button colors={colors} variant={paused && p.canResume || p.state === 'resuming' ? 'ghost' : 'primary'} size="large" flashSuccess={false}
            disabled={busy} onClick={() => p.onEnd()}>End meeting</Button>
          <span style={{ flex: 1 }} />
          <IconButton ref={moreRef} colors={colors} size="large" label="More: pause, people, transcript, sound" disabled={busy}
            aria-haspopup="menu" aria-expanded={menuOpen} onClick={() => setMenuOpen(o => !o)}>
            <FiMoreHorizontal size={16} />
          </IconButton>
        </div>
      )}

      <Menu open={menuOpen} onClose={() => setMenuOpen(false)} anchorRef={moreRef} stopBelowRef={titleRowRef} placement="top-end" minWidth={220} label="More" zIndex={z.recorder + 1}>
        {p.state === 'recording' && <MenuItem onSelect={() => { void p.onPause(); }}>Pause</MenuItem>}
        <MenuItem onSelect={() => toggle('people')}>
          <span style={{ display: 'flex', justifyContent: 'space-between', gap: space.xl }}>
            <span>People…</span>{p.attendees.length > 0 && <span style={{ ...tabularNums, color: colors.textMutedOnGlass }}>{p.attendees.length}</span>}
          </span>
        </MenuItem>
        <MenuItem onSelect={() => toggle('transcript')}>{section === 'transcript' ? 'Hide transcript' : 'Show transcript'}</MenuItem>
        <MenuItem onSelect={() => toggle('sound')}>Sound…</MenuItem>
        <MenuItem onSelect={() => setLarge(v => !v)}>{large ? 'Smaller notepad' : 'Larger notepad'}</MenuItem>
        {p.onOpenLibrary && <MenuItem onSelect={() => p.onOpenLibrary?.()}>All meetings</MenuItem>}
        <MenuSeparator />
        <MenuItem destructive onSelect={() => setConfirming(true)}>Discard meeting…</MenuItem>
      </Menu>
    </div>
  );
}

function SectionHead({ label, close, onClose }: { label: string; close: string; onClose: () => void }) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', alignItems: 'center' }}>
      <span style={{ ...type.label, color: colors.textMutedOnGlass, flex: 1 }}>{label}</span>
      <IconButton colors={colors} size="small" label={close} onClick={onClose}><FiX size={12} /></IconButton>
    </div>
  );
}

function TranscriptPeek({ lines }: { lines: TranscriptLine[] }) {
  const { colors } = useTheme();
  const ref = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  useEffect(() => { const el = ref.current; if (el && pinned.current) el.scrollTop = el.scrollHeight; }, [lines]);
  return (
    <div ref={ref} tabIndex={0} aria-label="Transcript so far" role="region"
      onScroll={e => { const el = e.currentTarget; pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 8; }}
      style={{ maxHeight: 200, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: space.sm }}>
      {lines.length === 0 ? (
        <div style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass }}>Words appear here a few seconds after they are said.</div>
      ) : lines.map((l, i) => (
        <div key={i} style={{ fontSize: textSize.body, lineHeight: 1.4, color: colors.text }}>
          {l.at && <span style={{ ...tabularNums, fontSize: textSize.caption, color: colors.textMutedOnGlass, marginRight: space.sm }}>{l.at}</span>}
          <span style={{ fontWeight: 600 }}>{l.who}</span>{' '}{l.text}
        </div>
      ))}
    </div>
  );
}

/** Failure events whose shake has already played, so a card that merely
 *  remounts (the chat dock opening or closing) does not shake again. */
const shaken = new Set<string>();

/** "Starting…": the panel while the recorder starts (up to 5 s), so it is never blank. Props only. */
export function StartingBody({ meetingTitle }: { meetingTitle: string }) {
  const { colors } = useTheme();
  return (
    <>
      <div style={{ ...type.headline, color: colors.text }}>{meetingTitle}</div>
      <div role="status" style={{ fontSize: textSize.body, color: colors.text }}>Starting…</div>
    </>
  );
}

/** B12: could not start, or stopped by itself. Props only. The cause is in
 *  `body` (one sentence per failure code, written by the container). */
export function CouldNotStartBody({ title = 'Could not start the meeting', body, shakeKey, onTryAgain, onDismiss, primary, secondary }: {
  title?: string; body: string; shakeKey?: string; onTryAgain?: () => unknown; onDismiss: () => unknown;
  /** B12 (a recorder that stopped by itself): `[[ Write notes ]] [ Start again ]` replace Try again and Dismiss. */
  primary?: { label: string; onClick: () => unknown }; secondary?: { label: string; onClick: () => unknown };
}) {
  const { colors } = useTheme();
  const [shake] = useState(() => (shakeKey === undefined || shaken.has(shakeKey) ? false : (shaken.add(shakeKey), true)));
  return (
    <>
      <div role="alert" style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
        <div style={{ ...type.headline, color: colors.text, display: 'flex', alignItems: 'center', gap: space.sm }}>
          <FiAlertCircle aria-hidden="true" size={14} style={{ color: colors.warning, flexShrink: 0 }} />{title}
        </div>
        <div style={{ ...type.body, lineHeight: 1.4, color: colors.text }}>{body}</div>
      </div>
      {/* Shakes once when the failure happens, with the text above (never the shake alone). */}
      <div className={shake ? 'pa-mtg-shake' : undefined} style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>
        {primary && <Button colors={colors} variant="primary" size="large" flashSuccess={false} onClick={() => primary.onClick()}>{primary.label}</Button>}
        {secondary && <Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={() => secondary.onClick()}>{secondary.label}</Button>}
        {!primary && onTryAgain && <Button colors={colors} variant="primary" size="large" flashSuccess={false} onClick={() => onTryAgain()}>Try again</Button>}
        <span style={{ flex: 1 }} />
        {!primary && <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => onDismiss()} style={{ '--pa-btn-fg': colors.textMutedOnGlass } as CSSProperties}>Dismiss</Button>}
      </div>
    </>
  );
}
