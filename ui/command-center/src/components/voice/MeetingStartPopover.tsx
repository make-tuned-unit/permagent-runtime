/**
 * MeetingStartPopover — "Start" (spec §4a): a small popover beside the rail's
 * Meetings row. Not a modal: no scrim, the page stays visible, a click anywhere
 * else closes it. Resting it holds the project (pre-filled), one primary Start
 * and an Options disclosure; the privacy caption sits under Start every time.
 * Options holds title, people, which sides, and the app to listen to. Nothing
 * in Options blocks Start. Props only; MeetingRecorder owns the hook.
 */
import { useCallback, useEffect, useId, useRef, useState, type CSSProperties, type KeyboardEvent } from 'react';
import { FiAlertCircle, FiChevronDown, FiChevronRight } from 'react-icons/fi';
import { font, space, textSize, type } from '../../styles/tokens';
import { MEETING_TITLE_MAX, type MeetingAttendeeInput } from '../../hooks/useMeetingDictation';
import { useTheme } from '../../styles/useTheme';
import type { SystemAudioApp } from '../../lib/systemAudio';
import { Button } from '../common/Button';
import { Chip } from '../common/Chip';
import { Select, TextField } from '../common/Field';
import { Toggle } from '../common/Toggle';
import { Popover } from '../common/Popover';
import { MeetingAttendeesField } from './MeetingAttendeesField';
import { Expand, MeetingMotionStyles } from './meetingMotion';

export interface StartProject { id: string; name: string }

export interface MeetingStartPopoverProps {
  anchorRef: React.RefObject<HTMLElement>;
  open: boolean;
  onClose: () => void;
  projects: StartProject[] | null;
  projectsState: 'loading' | 'error' | 'ready';
  onRetryProjects: () => void;
  onNewProject: () => void;
  projectId: string | null;
  onProjectId: (id: string) => void;
  readiness: 'ready' | 'checking' | 'unavailable';
  onSetUp: () => void;
  /** macOS 14.4 or later with the capture helper in this build. */
  canHearOtherSide: boolean;
  listenYou: boolean;
  listenThem: boolean;
  onListen: (you: boolean, them: boolean) => void;
  /** Apps this Mac can listen to alone: undefined while asking, null when it cannot isolate one. */
  apps: SystemAudioApp[] | null | undefined;
  app: SystemAudioApp | null;
  /** Set when the chosen app is not open ("Zoom is not open. Open it, or choose Everything this Mac plays."). */
  appProblem: string | null;
  onApp: (app: SystemAudioApp | null) => void;
  title: string;
  onTitle: (v: string) => void;
  autoTitle: string;
  /** "Write notes on this Mac only": absent (null) when the service has no such route. */
  localOnly?: { value: boolean; forced: boolean } | null;
  localOnlyError?: string | null;
  /** The switch's write is in flight: Start waits, so a failure is never lost behind a closed popover. */
  localOnlySaving?: boolean;
  onLocalOnly?: (next: boolean) => boolean | Promise<boolean>;
  /** `right-end` beside the rail's Record row; `bottom-end` under any other anchor. */
  placement?: 'right-end' | 'bottom-end';
  attendees: MeetingAttendeeInput[];
  onAddAttendee: (a: { entityUuid?: string; displayName: string; email?: string | null }) => boolean;
  onRemoveAttendee: (key: string) => void;
  onStart: () => unknown;
  /** From a call offer or a calendar event: the heading and the one line under it (design 3.8). */
  heading?: { title: string; sub: string } | null;
  /** Only when Start is opened from the COLLAPSED rail, which has no list button: a quiet link on the title row. */
  onOpenLibrary?: () => void;
  /** For tests and the harness. */
  initialOptionsOpen?: boolean;
}

/** Why Start is off, if it is (spec A3 to A10). Pure; tested. */
export function startBlocker(p: Pick<MeetingStartPopoverProps, 'projectId' | 'projects' | 'readiness' | 'listenYou' | 'listenThem' | 'appProblem' | 'canHearOtherSide'>):
  null | 'no-project' | 'no-projects' | 'not-ready' | 'checking' | 'no-side' | 'app-missing' {
  if (!p.projects || p.projects.length === 0) return 'no-projects';
  if (!p.projectId || !p.projects.some(x => x.id === p.projectId)) return 'no-project';
  if (p.readiness === 'checking') return 'checking';
  if (p.readiness === 'unavailable') return 'not-ready';
  if (!p.listenYou && !(p.listenThem && p.canHearOtherSide)) return 'no-side';
  if (p.listenThem && p.canHearOtherSide && p.appProblem) return 'app-missing';
  return null;
}

/** The caption under Start. Always shown; it carries what the owner is told
 *  before recording: the sound stays here, the text may go to a cloud model
 *  (and how to keep it here), and tell people. Pure; tested. */
export function startCaptionParagraphs(o: { you: boolean; them: boolean; canHearOtherSide: boolean; checking: boolean; localOnly?: boolean | null }): [string, string] {
  const first = o.checking ? 'Getting ready…'
    : !o.canHearOtherSide ? 'Listens to your side on this Mac, and the sound stays here. Hearing the other side needs macOS 14.4 or later.'
    : o.you && o.them ? 'Listens to both sides on this Mac, and the sound stays here.'
    : o.them ? 'Listens to the other side on this Mac, and the sound stays here.'
    : 'Listens to your side on this Mac, and the sound stays here.';
  // With the switch on, sentences three and four become one; with it off the fourth
  // points at the switch. With no switch (older service) it points at Settings.
  const rest = o.localOnly === true
    ? 'The notes are written on this Mac too. Nothing leaves this device. Let people know you are recording.'
    : `Afterwards the transcript text is sent to your model to write the notes, and that model may be in the cloud. ${o.localOnly === false ? 'To keep the text here too, turn on Write notes on this Mac only in Options.' : 'To keep the text here too, choose a model on this Mac in Settings.'} Let people know you are recording.`;
  return [`${first} No bot joins the call.`, rest];
}

/** The whole caption as one string (tests, accessible name). */
export function startCaption(o: { you: boolean; them: boolean; canHearOtherSide: boolean; checking: boolean; localOnly?: boolean | null }): string {
  return startCaptionParagraphs(o).join(' ');
}

const FOCUSABLE = 'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

export function MeetingStartPopover(p: MeetingStartPopoverProps) {
  const { colors } = useTheme();
  const [options, setOptions] = useState(p.initialOptionsOpen ?? false);
  const panelRef = useRef<HTMLDivElement>(null);
  const startRef = useRef<HTMLButtonElement>(null);
  // Projects load after the popover opens, so Start may not be ready on the
  // first frame: once it is, and the owner has not moved focus on, put focus
  // on Start (Enter starts).
  const autoFocused = useRef(false);
  useEffect(() => { if (!p.open) autoFocused.current = false; }, [p.open]);
  const optionsId = useId();
  const blocker = startBlocker(p);
  const canStart = blocker === null;
  useEffect(() => {
    if (!p.open || !canStart || autoFocused.current) return;
    autoFocused.current = true;
    const active = document.activeElement;
    if (!panelRef.current?.contains(active) || active === panelRef.current || active?.tagName === 'SELECT') startRef.current?.focus();
  });
  const caption: CSSProperties = { fontSize: textSize.micro, lineHeight: 1.45, color: colors.textMutedOnGlass };
  const fieldLabel: CSSProperties = { display: 'flex', flexDirection: 'column', gap: space.xs, fontSize: textSize.micro, color: colors.textMutedOnGlass };
  const showApps = p.listenThem && p.canHearOtherSide && ((p.apps && p.apps.length > 0) || p.app);

  // Focus stays inside while open (spec): Tab wraps instead of closing.
  const onKeyDown = useCallback((e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'Tab') return;
    const panel = panelRef.current; if (!panel) return;
    const stops = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(el => el.tabIndex >= 0 && !el.closest('[inert]'));
    if (stops.length === 0) return;
    const active = document.activeElement;
    if (e.shiftKey && (active === stops[0] || active === panel)) { e.preventDefault(); stops[stops.length - 1].focus(); }
    else if (!e.shiftKey && active === stops[stops.length - 1]) { e.preventDefault(); stops[0].focus(); }
  }, []);

  const project = (
    p.projectsState === 'error' ? (
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm, alignItems: 'flex-start' }}>
        <div style={{ fontSize: textSize.body, color: colors.text }}>Could not load your projects.</div>
        <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={p.onRetryProjects} style={{ '--pa-btn-fg': colors.accentText, marginLeft: -space.sm } as CSSProperties}>Try again</Button>
      </div>
    ) : p.projectsState === 'ready' && p.projects && p.projects.length === 0 ? (
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm, alignItems: 'flex-start' }}>
        <div style={{ fontSize: textSize.body, color: colors.text }}>Meetings are filed in a project, and you do not have one yet.</div>
        <Button colors={colors} variant="ghost" size="regular" flashSuccess={false} onClick={p.onNewProject}>New project</Button>
      </div>
    ) : (
      <>
        <Select
          aria-label="Notes go to"
          value={p.projectId ?? ''}
          onChange={e => p.onProjectId(e.target.value)}
          wrapperStyle={{ display: 'flex', width: '100%' }}
          disabled={p.projectsState === 'loading'}
        >
          {!p.projectId && <option value="" disabled>{p.projectsState === 'loading' ? 'Loading…' : 'Choose a project'}</option>}
          {(p.projects ?? []).map(x => <option key={x.id} value={x.id}>{x.name}</option>)}
        </Select>
        {blocker === 'no-project' && p.projectsState === 'ready' && <div style={{ ...caption, marginTop: space.xs }}>Choose where the notes go.</div>}
      </>
    )
  );

  return (
    <Popover open={p.open} onClose={p.onClose} anchorRef={p.anchorRef} placement={p.placement ?? 'right-end'} label="New meeting" minWidth={320} panelRef={panelRef} onKeyDown={onKeyDown}>
      <MeetingMotionStyles />
      <div style={{ width: 304, boxSizing: 'border-box', padding: space.md, display: 'flex', flexDirection: 'column', gap: space.xl, fontFamily: font.body }}>
        <div style={{ display: 'flex', alignItems: 'baseline', justifyContent: 'space-between', gap: space.md, minWidth: 0 }}>
          {p.heading ? (
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.xxs, minWidth: 0 }}>
            <div style={{ ...type.heading, color: colors.text, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{p.heading.title}</div>
            <div style={caption}>{p.heading.sub}</div>
          </div>
        ) : <div style={{ ...type.heading, color: colors.text }}>New meeting</div>}
          {p.onOpenLibrary && (
            <Button colors={colors} variant="bare" size="small" flashSuccess={false} data-testid="meeting-open-library" onClick={p.onOpenLibrary}
              style={{ '--pa-btn-fg': colors.textMutedOnGlass, '--pa-btn-fg-hover': colors.accentText, flexShrink: 0, marginRight: -space.sm } as CSSProperties}>
              All meetings
            </Button>
          )}
        </div>
        <div style={fieldLabel}>
          <span>Notes go to</span>
          {project}
        </div>

        <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
           <Button
            ref={startRef} colors={colors} variant="primary" size="extraLarge" flashSuccess={false} data-testid="meeting-start" data-autofocus=""
            disabled={!canStart || Boolean(p.localOnlySaving)} pending={blocker === 'checking'} aria-disabled={!canStart || Boolean(p.localOnlySaving)}
            onClick={() => p.onStart()} style={{ width: '100%', justifyContent: 'center' }}
          >Start</Button>
          {p.readiness === 'unavailable' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs, alignItems: 'flex-start' }}>
              <div style={{ ...caption, color: colors.text }}>Transcription is not set up on this Mac yet.</div>
              <Button colors={colors} variant="ghost" size="regular" flashSuccess={false} onClick={p.onSetUp}>Set it up</Button>
            </div>
          )}
          {blocker === 'no-side' && <div role="status" style={caption}>Choose at least one side to listen to.</div>}
          {blocker === 'app-missing' && <div role="status" style={caption}>{p.appProblem}</div>}
        </div>

        {/* Two paragraphs: the consent sentence stands apart. */}
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
          {startCaptionParagraphs({ you: p.listenYou, them: p.listenThem, canHearOtherSide: p.canHearOtherSide, checking: blocker === 'checking', localOnly: p.localOnly && !(p.localOnly.forced && !p.localOnly.value) ? p.localOnly.value : null })
            .map((t, i) => <div key={i} style={caption}>{t}</div>)}
        </div>

        <div style={{ display: 'flex', alignItems: 'center' }}>
          <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => setOptions(o => !o)}
            aria-expanded={options} aria-controls={optionsId}
            style={{ '--pa-btn-fg': colors.textMutedOnGlass, gap: space.xs, marginLeft: -space.sm } as CSSProperties}>
            {options ? <FiChevronDown size={13} /> : <FiChevronRight size={13} />} Options
          </Button>
        </div>

        <Expand open={options}>
          <div id={optionsId} style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
            <label style={fieldLabel}>
              Title
              <TextField value={p.title} onChange={e => p.onTitle(e.target.value)} maxLength={MEETING_TITLE_MAX}
                placeholder={p.autoTitle} autoComplete="off"
                onKeyDown={e => { if (e.key === 'Enter' && canStart) { e.preventDefault(); void p.onStart(); } }} />
            </label>
            <div style={fieldLabel}>
              <span>Who is in it</span>
              <MeetingAttendeesField attendees={p.attendees} onAdd={p.onAddAttendee} onRemove={p.onRemoveAttendee} />
            </div>
            <div role="group" aria-label="Listen to" style={fieldLabel}>
              <span>Listen to</span>
              <div style={{ display: 'flex', gap: space.sm }}>
                <Chip kind="filter" pressed={p.listenYou} onClick={() => p.onListen(!p.listenYou, p.listenThem)}>You</Chip>
                {p.canHearOtherSide && <Chip kind="filter" pressed={p.listenThem} onClick={() => p.onListen(p.listenYou, !p.listenThem)}>The other side</Chip>}
              </div>
            </div>
            {showApps && (
              <label style={fieldLabel}>
                From
                <Select
                  value={p.app?.bundleId ?? ''}
                  invalid={Boolean(p.appProblem)}
                  onChange={e => {
                    const v = e.target.value;
                    if (p.app && v === p.app.bundleId) return;
                    p.onApp((p.apps ?? []).find(a => a.bundleId === v) ?? null);
                  }}
                  wrapperStyle={{ display: 'flex', width: '100%' }}
                >
                  <option value="">Everything this Mac plays</option>
                  {(p.apps ?? []).map(a => <option key={a.bundleId} value={a.bundleId}>{a.name}</option>)}
                  {p.app && !(p.apps ?? []).some(a => a.bundleId === p.app!.bundleId) && <option value={p.app.bundleId}>{p.app.name} (not open)</option>}
                </Select>
              </label>
            )}
            {p.localOnly && p.onLocalOnly && (
              <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
                <span style={{ flex: 1, minWidth: 0, fontSize: textSize.micro, color: colors.textMutedOnGlass }}>Write notes on this Mac only</span>
                <Toggle on={p.localOnly.value} onChange={p.onLocalOnly} label="Write notes on this Mac only"
                  disabled={p.localOnly.forced} disabledReason="This is set by how this Mac is configured." />
              </div>
            )}
            {p.localOnly && p.localOnlyError && (
              <div role="alert" style={{ display: 'flex', alignItems: 'center', gap: space.xs, fontSize: textSize.caption, color: colors.textMutedOnGlass, marginTop: -space.md }}>
                <FiAlertCircle aria-hidden="true" size={12} style={{ color: colors.warning, flexShrink: 0 }} />{p.localOnlyError}
              </div>
            )}
          </div>
        </Expand>
      </div>
    </Popover>
  );
}
