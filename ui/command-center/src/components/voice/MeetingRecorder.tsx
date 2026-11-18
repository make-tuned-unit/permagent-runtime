import { useAppNavigationRequests, consumeNavigationRequest } from '../../lib/appNavigationRequests';
/**
 * MeetingRecorder — the sidebar "Record" button + confirm-first project picker
 * + always-visible recording panel (call-notes MVP 1A).
 *
 * Flow (ratified rulings baked into the UI):
 *  1. Toolbar button (NOT push-to-talk — spacebar PTT dies when the embedded
 *     webview holds focus; a click-to-toggle toolbar button does not).
 *  2. Confirm-first: clicking Record opens a project picker; nothing records
 *     until the user picks a project and explicitly starts. The modal states
 *     plainly what will happen: which sides are captured, that transcription is
 *     LOCAL, and that the result lands as a note on the chosen project.
 *  3. While recording, a fixed panel stays visible — elapsed time, live proof
 *     that each side is actually being heard, the notepad, and Stop & save with
 *     a two-step Discard.
 *  4. Stop → useMeetingDictation flushes, transcribes the tail, and saves the
 *     note via the existing notes path; success lands as a toast. A failed
 *     save keeps the transcript and offers Retry — words are never dropped.
 *
 * The notepad is the surface the user actually looks at during a call, so it
 * gets room to write in: the panel expands to a real editor and remembers that
 * choice for the session. Granola's insight is that what the user types STEERS
 * the summary — a three-line box in the corner quietly says "don't bother".
 *
 * Lives inside the Sidebar (which never unmounts in the main window), so a
 * recording survives workspace/overlay switches. Modal + panel render through
 * portals so the collapsed sidebar never clips them.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { createPortal } from 'react-dom';
import { useCommandCenter } from '../../lib/store';
import { apiFetch } from '../../lib/api';
import { toast } from '../../lib/notifications';
import { duration, ease, font, radius, space, textSize, alpha, shape, z } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import {
  useMeetingDictation, MEETING_TITLE_MAX, recoveryAttendeeNames, formatElapsed, describeSources, appAvailability, unavailableAppMessage, meetingNoteTitle,
  type MeetingDictationState, type MeetingDraft, type MeetingTriageView, type RecordingSources,
} from '../../hooks/useMeetingDictation';
import type { SystemAudioApp } from '../../lib/systemAudio';
import { FiChevronDown, FiMic } from 'react-icons/fi';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { Select, TextArea, TextField } from '../common/Field';
import { Tooltip } from '../common/Tooltip';
import { useGlass } from '../common/Glass';
import type { Project } from '../projects/types';
import { MeetingAttendeesField } from './MeetingAttendeesField';

/** The one line under the people field. Exported for tests. */
export const ATTENDEES_HELPER = "People picked from your contacts get this meeting's notes on their page. A typed-in name is linked only if their email matches exactly one contact. Nothing is sent to anyone.";

import { isPopoverOpen } from '../common/Popover';
import { listenOutsideClick } from '../../lib/outsideClick';
/** Above this many projects the picker gets a filter field — scrolling a long
 *  list to start a recording is friction at exactly the wrong moment. */
const FILTER_THRESHOLD = 6;

const FOCUSABLE = 'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [href], [tabindex]:not([tabindex="-1"])';

/** Tabbable elements inside `root`, in DOM order. Exported for tests. */
export function focusables(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE));
}

/** Stable JSON payload for taking a recovery copy off this device. */
export function meetingDraftExportJson(draft: MeetingDraft): string {
  return JSON.stringify(draft, null, 2);
}

/** Exact frozen content retained in memory after a failed live save. */
export function unsavedMeetingExportJson(draft: { title: string; body: string; recordingId: string; meeting?: unknown }): string {
  return JSON.stringify(draft, null, 2);
}

function firstFocusable(root: HTMLElement): HTMLElement | null {
  return focusables(root)[0] ?? null;
}

/** The picker's plain statement of what Start will record. Pure; tested. */
export function pickerDescription(s: RecordingSources): string {
  const local = 'The audio is transcribed on this device and never uploaded, and the transcript is saved as a note on the project you pick.';
  const far = s.app
    ? `${s.app.name}'s audio only`
    : "all of this Mac's audio output (the other participants, plus anything else it plays)";
  if (s.mic && s.system) return `Records your microphone and ${far}. ${local}`;
  if (s.system) return `Records ${far} — not your microphone. ${local}`;
  if (s.mic) return `Records your microphone only — not the other side of a call. ${local}`;
  return 'Nothing is selected to record.';
}

/** No words is a useful warning, not proof of silence: ASR may still be pending. */
export function noSpeechFeedback(sources: RecordingSources | null, seconds: number, near: number, far: number): string | null {
  if (!sources || seconds < 60) return null;
  const missing = [sources.mic && near === 0 ? 'your microphone' : null,
    sources.system && far === 0 ? (sources.app?.name ?? 'system audio') : null].filter(Boolean);
  if (!missing.length) return null;
  return `No speech has been transcribed from ${missing.join(' or ')} yet. Transcription may still be processing. If people are speaking, check the selected microphone and that the call app is playing audio. Stop and resolve this before continuing; typed notes are kept.`;
}

/** What the panel can honestly claim about capture right now, naming the
 *  sources actually recording — a system-only recording never says "you".
 *  Pure; tested. */
export function captureLine(sources: RecordingSources, nearHeard: number, farHeard: number): string {
  const near = nearHeard > 0 ? 'hearing you ✓' : 'listening…';
  const farName = sources.app?.name ?? 'system audio';
  const far = farHeard > 0 ? `hearing ${farName} ✓` : `waiting for ${farName}…`;
  const label = describeSources(sources);
  if (sources.mic && sources.system) return `${label} — mic: ${near} · ${far}`;
  if (sources.system) return `${label} — ${far}`;
  return `${label} — ${near}`;
}

/** What the rail button will actually do. While recording it SURFACES the
 *  panel (a misclick must never end a live meeting) — the tooltip used to say
 *  "Stop recording and save the note", promising the one thing it won't do. */
/** One honest line for where a saved meeting's Orchestrator triage stands.
 *  `tone` picks the colour; nothing here claims more than the receipt says. */
export function triageStatusLine(view: MeetingTriageView): { text: string; tone: 'muted' | 'ok' | 'danger' } {
  const r = view.receipt;
  if (view.unavailable && !r) return { text: "This daemon didn't report triage status for the note.", tone: 'muted' };
  if (!r) return { text: 'Checking the triage…', tone: 'muted' };
  const n = r.cardIds.length;
  switch (r.status) {
    case 'pending':
      return { text: view.stalled ? 'Triage still queued — check again later.' : 'Triage queued for the Orchestrator.', tone: 'muted' };
    case 'running':
      return { text: view.stalled ? 'Triage still running — check again later.' : 'The Orchestrator is triaging the meeting…', tone: 'muted' };
    case 'completed':
      return {
        text: n > 0 ? `Triage done — ${n} to-do card${n === 1 ? '' : 's'} on the board.` : 'Triage done — no to-dos found.',
        tone: 'ok',
      };
    case 'failed':
      return { text: `Triage failed${r.lastError ? `: ${r.lastError}` : '.'}`, tone: 'danger' };
    case 'skipped':
      // The daemon skips when no model it may use is reachable: local-only
      // mode without a local route, or no model configured at all.
      return { text: 'Triage skipped — no permitted model was available. Check local-only mode and your model settings.', tone: 'muted' };
  }
}

export function recordButtonTooltip(state: MeetingDictationState): string {
  if (state === 'recording') return 'Show the recording panel — Stop & save is there';
  if (state === 'pausing' || state === 'paused' || state === 'stop-unconfirmed' || state === 'resuming') return 'Show the paused meeting panel';
  if (state === 'finishing') return 'Transcribing & saving…';
  return 'Record a meeting to a project note';
}

export function MeetingRecorder({ open }: { open: boolean }) {
  const { colors, gradient, reduceMotion } = useTheme();
  // Hook form, so the Reduce-Transparency bridge is started by the surface
  // that asks for glass rather than being inherited from whoever mounted first.
  const floatingGlass = useGlass('glass');
  const {
    state, error, elapsedSeconds, failedChunks, target, hasUnsavedTranscript, unsavedRecovery, stopRequested, dictationReadiness,
    start, pause, resume, stop, retrySave, discard,
    systemAudio, setSystemAudio, systemAudioError, systemAudioAvailable,
    recordMic, setRecordMic, systemAudioApp, setSystemAudioApp, listSystemAudioApps, activeSources,
    farChunksHeard, nearChunksHeard,
    liveTranscript, pendingTranscriptions,
    recoveredDrafts, recoverDraft, dismissDraft, draftPersistenceError, captureRecoveryWriteFailed,
    userNotes, setUserNotes,
    meetingTitle, setMeetingTitle, attendees, addAttendee, removeAttendee, clearMeetingFields,
    triage, retryTriage, refreshTriage, dismissTriage,
  } = useMeetingDictation();
  const [recovering, setRecovering] = useState<string | null>(null);
  // Whether this build carries the capture helper at all. Checked rather than
  // assumed so the toggle is never offered where it cannot work.
  const [canCaptureSystem, setCanCaptureSystem] = useState(false);
  useEffect(() => { void systemAudioAvailable().then(setCanCaptureSystem); }, [systemAudioAvailable]);

  const [pickerOpen, setPickerOpen] = useState(false);
  const [filter, setFilter] = useState('');
  // Closing the picker without starting abandons that session: the title and
  // people chosen in it must not ride into the NEXT meeting (a wrong person
  // would be filed on it). Starting keeps them; every other way out clears.
  const closePicker = useCallback(() => {
    setPickerOpen(false);
    setFilter('');
    // Only when no meeting is in hand: a paused or live meeting's title and
    // people belong to IT, not to this picker session.
    if (state === 'idle' || state === 'error') clearMeetingFields();
  }, [clearMeetingFields, state]);
  const recordOpenRequest = useAppNavigationRequests(s => s.recordOpen);
  useEffect(() => {
    if (!recordOpenRequest) return;
    // Match the rail's navigation behavior. Never call start/stop or acquire media.
    if (state === 'recording' || state === 'pausing' || state === 'paused' || state === 'stop-unconfirmed' || state === 'resuming') useCommandCenter.getState().openChatDock();
    else if (state !== 'finishing') setPickerOpen(true);
    consumeNavigationRequest('recordOpen', recordOpenRequest);
  }, [recordOpenRequest, state]);

  // The native browser webview composites above ALL DOM (the corner-cede
  // trap) — without this, the picker modal opens BEHIND an open web call.
  const pushBrowserOverlay = useCommandCenter(s => s.pushBrowserOverlay);
  const popBrowserOverlay = useCommandCenter(s => s.popBrowserOverlay);
  useEffect(() => {
    if (!pickerOpen) return;
    pushBrowserOverlay();
    return () => popBrowserOverlay();
  }, [pickerOpen, pushBrowserOverlay, popBrowserOverlay]);
  // Apps the native can capture on their own: undefined while asking, null
  // when this native cannot target an app (then only "all system audio" is
  // offered — never a picker that would claim isolation it can't deliver).
  const [captureApps, setCaptureApps] = useState<SystemAudioApp[] | null | undefined>(undefined);
  useEffect(() => {
    if (!pickerOpen || !systemAudio) return;
    let live = true;
    setCaptureApps(undefined);
    // A chosen app that has gone away is KEPT, shown as unavailable, and
    // blocks Start — never silently widened to all system audio.
    void listSystemAudioApps().then(apps => { if (live) setCaptureApps(apps); });
    return () => { live = false; };
  }, [pickerOpen, systemAudio, listSystemAudioApps]);
  const hasSource = recordMic || systemAudio;
  const chosenApp = systemAudio ? systemAudioApp : null;
  const chosenAppState = chosenApp ? appAvailability(chosenApp, captureApps) : 'available';
  const canStart = hasSource && chosenAppState === 'available' && dictationReadiness.status === 'ready';

  // Modal focus: move focus INTO the dialog when it opens, keep Tab inside it
  // while open, and hand focus back to the Record button on close. Without
  // this, focus stayed on the rail behind the scrim and keyboard/assistive
  // users were operating a page they could not see.
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const scrimRef = useRef<HTMLDivElement | null>(null);
  // H2 (review): dismiss on a click OUTSIDE THE DIALOG that both went down
  // and came up outside it (lib/outsideClick.ts) — a text drag that starts
  // in the filter field and is released over the scrim no longer closes the
  // picker (or navigates). The scrim covers the rail too, so a click on a nav
  // row used to only dismiss the modal and leave the nav highlighting a view
  // the content never switched to (QA 2026-10-07 Q16): close, then hand the
  // click to the rail control under the pointer.
  useEffect(() => {
    if (!pickerOpen) return;
    return listenOutsideClick(
      t => Boolean(dialogRef.current?.contains(t)),
      e => {
        closePicker();
        if (e.type !== 'click') return;
        const scrim = scrimRef.current;
        const under = document.elementsFromPoint?.(e.clientX, e.clientY)?.find(el => el !== scrim && !scrim?.contains(el));
        const target = under?.closest('button, a, [role="button"]') as HTMLElement | null;
        if (target && target.closest('[data-pa-rail]')) {
          // After the portal unmounts, so the nav sees a clean page.
          setTimeout(() => target.click(), 0);
        }
      },
    );
  }, [pickerOpen, closePicker]);
  const returnFocusRef = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (!pickerOpen) return;
    returnFocusRef.current = document.activeElement as HTMLElement | null;
    const dialog = dialogRef.current;
    const raf = requestAnimationFrame(() => {
      if (dialog && !dialog.contains(document.activeElement)) {
        (firstFocusable(dialog) ?? dialog).focus();
      }
    });
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Tab' || !dialog) return;
      const items = focusables(dialog);
      if (items.length === 0) { e.preventDefault(); dialog.focus(); return; }
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      if (e.shiftKey && (active === first || !dialog.contains(active))) { e.preventDefault(); last.focus(); }
      else if (!e.shiftKey && (active === last || !dialog.contains(active))) { e.preventDefault(); first.focus(); }
    };
    document.addEventListener('keydown', onKey, true);
    return () => {
      cancelAnimationFrame(raf);
      document.removeEventListener('keydown', onKey, true);
      const back = returnFocusRef.current;
      if (back && back.isConnected) back.focus();
    };
  }, [pickerOpen]);

  const [projects, setProjects] = useState<Project[] | null>(null);
  const [loadError, setLoadError] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  /** The notepad given room to write in. Sticky for the session. */
  const [expanded, setExpanded] = useState(false);
  const notepadRef = useRef<HTMLTextAreaElement | null>(null);
  const filterRef = useRef<HTMLInputElement | null>(null);

  const busy = state === 'recording' || state === 'pausing' || state === 'paused' || state === 'stop-unconfirmed' || state === 'resuming' || state === 'finishing';

  // Dock the live panel into the chat sidebar when it's open: the dock is a
  // flex SIBLING of <main>, so it sits beside the native browser webview
  // rather than under it — the floating bottom-right card was invisible
  // during a web call (the corner-cede trap) and collided with the chat pill.
  const chatDockOpen = useCommandCenter(s => s.chatDockOpen);
  const [dockSlot, setDockSlot] = useState<HTMLElement | null>(null);
  useEffect(() => {
    const wantDock = chatDockOpen && (busy || state === 'error');
    if (!wantDock) { setDockSlot(null); return; }
    // The dock mounts in the same commit as chatDockOpen flips — look for the
    // slot now and once more on the next tick.
    const find = () => setDockSlot(document.getElementById('meeting-dock-slot'));
    find();
    const t = setTimeout(find, 50);
    return () => clearTimeout(t);
  }, [chatDockOpen, busy, state]);
  const docked = dockSlot !== null;

  const loadProjects = useCallback(() => {
    setLoadError(false);
    apiFetch<Project[]>('/api/projects')
      .then(list => setProjects(list.filter(p => p.status !== 'archived')))
      .catch(() => { setProjects(null); setLoadError(true); });
  }, []);

  useEffect(() => { if (pickerOpen) loadProjects(); }, [pickerOpen, loadProjects]);
  useEffect(() => { if (state !== 'recording') setConfirmDiscard(false); }, [state]);

  const visibleProjects = useMemo(() => {
    if (!projects) return [];
    const needle = filter.trim().toLowerCase();
    return needle ? projects.filter(p => p.name.toLowerCase().includes(needle)) : projects;
  }, [projects, filter]);

  const handleStart = useCallback(async () => {
    const project = visibleProjects.find(p => p.id === selectedId);
    // G11: no source (or an unavailable app / unready dictation) never leaves the
    // dialog and never reaches getUserMedia. The inline "Choose at least one
    // source" alert is already on screen whenever hasSource is false.
    if (!project || !hasSource || !canStart) return;
    setPickerOpen(false);
    setFilter('');
    await start({ projectId: project.id, projectName: project.name });
    // The notepad is the point of the panel — put the cursor in it.
    requestAnimationFrame(() => notepadRef.current?.focus());
  }, [visibleProjects, selectedId, start, canStart, hasSource]);

  // Escape closes the picker and Enter starts with the current selection: a
  // modal you can only leave with the mouse is the one that feels stuck.
  useEffect(() => {
    if (!pickerOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !isPopoverOpen()) { e.stopPropagation(); closePicker(); }
      // Native controls own Enter. In particular Cancel/Retry must never
      // have their activation intercepted into acquiring microphone access.
      const shortcutTarget = e.target === filterRef.current || e.target === dialogRef.current;
      if (e.key === 'Enter' && selectedId && shortcutTarget) {
        e.preventDefault();
        if (!hasSource || !canStart) return; // G11: the shortcut honours the same gate as the button
        void handleStart();
      }
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [pickerOpen, selectedId, handleStart, hasSource, canStart, closePicker]);

  // A single match after filtering is unambiguous — preselect it so Enter works.
  useEffect(() => {
    if (visibleProjects.length === 1) setSelectedId(visibleProjects[0].id);
    else if (selectedId && !visibleProjects.some(p => p.id === selectedId)) setSelectedId(null);
  }, [visibleProjects, selectedId]);

  useEffect(() => {
    if (pickerOpen && projects && projects.length > FILTER_THRESHOLD) filterRef.current?.focus();
  }, [pickerOpen, projects]);

  const onButton = () => {
    if (state === 'recording' || state === 'pausing' || state === 'paused' || state === 'stop-unconfirmed' || state === 'resuming') {
      // While a meeting is live or paused, the rail button SURFACES the panel (docked in the
      // chat sidebar) instead of stop-saving — a collapsed-rail misclick must
      // never end a live meeting. Stop & save lives on the panel.
      useCommandCenter.getState().openChatDock();
      return;
    }
    if (state === 'finishing') return; // saving — let it finish
    setPickerOpen(true);
  };

  /** Deep-link toast: clicking it lands on the note, expanded, in Projects. */
  const savedToast = (body: string, saved: { projectId: string; noteId: string }) => {
    toast('Meeting note saved', body, () =>
      useCommandCenter.getState().focusProjectNote(saved.projectId, saved.noteId));
  };

  // Both of these resolve to whether a note actually landed: `stop`/`retrySave`
  // report failure by returning null and setting `error`, so a button that
  // ticked on a null would be claiming a save that did not happen.
  const handleStop = async () => {
    const name = target?.projectName;
    const saved = await stop();
    // Saved is all this claims: the Orchestrator's triage runs afterwards and
    // reports on its own card — "writing up the notes now" read as done.
    if (saved && name) savedToast(`Saved to "${name}" — click to open the note.`, saved);
    return saved !== null;
  };

  const handleRetry = async () => {
    const name = target?.projectName;
    const saved = await retrySave();
    if (saved && name) savedToast(`The transcript was saved as a note on "${name}" — click to open it.`, saved);
    return saved !== null;
  };

  // G11: a failed start must not light the rail row as if a recording were
  // live; the error is shown by the dock/panel, not by the nav item.
  const active = busy;
  const panelWidth = expanded ? 520 : 360;

  /** Shared button look — the panel had five near-identical inline copies, and
   *  an inline style cannot express hover or press. Same three faces, now fed
   *  to `.pa-btn` as custom properties so the states come with them. */
  const btnVars = (kind: 'primary' | 'quiet' | 'danger'): CSSProperties => {
    const fill = kind === 'primary' ? colors.cyanSoft : kind === 'danger' ? alpha(colors.danger, 0.141) : 'transparent';
    const line = kind === 'primary' ? colors.borderHi : kind === 'danger' ? colors.danger : colors.border;
    const ink = kind === 'primary' ? colors.cyan : kind === 'danger' ? colors.danger : colors.textMuted;
    return {
      '--pa-btn-bg': fill,
      '--pa-btn-fg': ink,
      '--pa-btn-border': line,
      '--pa-btn-bg-hover': kind === 'quiet' ? colors.surfaceHi : kind === 'danger' ? alpha(colors.danger, 0.22) : fill,
      '--pa-btn-border-hover': kind === 'quiet' ? colors.borderHi : kind === 'primary' ? colors.cyan : line,
      '--pa-btn-fg-hover': kind === 'quiet' ? colors.text : ink,
      '--pa-btn-bg-active': fill,
      // C8: colours only — the box (24px, 13px label; was a 6px-pad box with
      // an 11px label) is the caller's size="regular".
      '--pa-btn-weight': kind === 'primary' ? 600 : 400,
      fontFamily: font.body,
    } as CSSProperties;
  };

  /**
   * The card the recovery prompt and the live panel sit in.
   *
   * Floating, it is real glass now: a fixed card at z-index 999 pinned to the
   * window corner over whatever screen happens to be underneath is the floating
   * control layer by definition (D1). It was `gradient.dropdown` — a
   * near-opaque 0.98 fill — under a hand-written `blur(16px)`, which is the
   * standing bug the glass tokens exist to stop: the filter sampled the
   * backdrop and the fill painted over it, so the blur cost a compositing pass
   * every frame and never reached a pixel.
   *
   * DOCKED, it is not: it becomes a block inside the chat dock's opaque column,
   * where there is nothing behind it to refract and glass would just be a
   * second material on the same plane. So the docked branch takes the flat
   * surface, and takes the ambient shadow off with it.
   */
  const cardStyle = (accent: string, floating: boolean) => ({
    ...(floating
      ? {
          position: 'fixed' as const, right: space.xxl, bottom: space.xxl, zIndex: z.recorder,
          ...floatingGlass,
        }
      : { background: colors.surface }),
    border: `1px solid ${accent}`, borderRadius: radius.lg,
    padding: `${space.lg}px ${space.xxl}px`, fontFamily: font.body,
    display: 'flex', flexDirection: 'column' as const, gap: space.md,
  });

  const newestDraft = recoveredDrafts[0];
  const interruptedSources = [
    newestDraft?.captureInFlightSources?.mic ? 'microphone' : '',
    newestDraft?.captureInFlightSources?.system ? 'system audio' : '',
  ].filter(Boolean);
  const recoveryInterruptionNotice = interruptedSources.length > 0
    ? `Capture was still active for ${interruptedSources.join(' and ')} when the recording ended. Audio or transcript segments may be missing.`
    : 'This recording ended before it was saved.';

  return (
    <>
      {/* Sidebar row (mirrors SidebarRow styling; red while recording). The
          hover it never had now comes from `.pa-btn`, matching SidebarRow's
          (lift toward the selected look) rather than inventing a third one.
          `` dissolves the primitive's label wrapper
          so the icon, the text and the REC beacon stay direct flex children of
          the row, exactly as before. This row declares NO inline transition:
          it snaps with the rail, like every other nav row. See the margin note
          below — an inline `all` here is what used to make it jiggle. */}
      <Tooltip content={recordButtonTooltip(state)} placement="right">
        <Button size="legacy"
          colors={colors}
          variant="bare"
          onClick={onButton}
          aria-label="Record meeting"
          style={{
            '--pa-btn-bg': state === 'recording' ? alpha(colors.danger, 0.141) : active ? colors.cyanSoft : 'transparent',
            '--pa-btn-fg': state === 'recording' ? colors.danger : active ? colors.accentText : colors.textMuted,
            '--pa-btn-border': state === 'recording' ? colors.danger : active ? colors.borderHi : 'transparent',
            '--pa-btn-bg-hover': state === 'recording' ? alpha(colors.danger, 0.141) : active ? colors.cyanSoft : colors.borderHi,
            '--pa-btn-border-hover': state === 'recording' ? colors.danger : active ? colors.borderHi : 'transparent',
            '--pa-btn-fg-hover': state === 'recording' ? colors.danger : colors.accentText,
            '--pa-btn-bg-active': state === 'recording' ? alpha(colors.danger, 0.141) : active ? colors.cyanSoft : colors.borderHi,
            '--pa-btn-pad': open ? `0 ${space.xl}px` : '0',
            // This row IS a SidebarRow visually, so it takes the same role
            // radius the rail rows do (shape.selection, Sidebar.tsx).
            '--pa-btn-radius': `${shape.selection}px`,
            '--pa-btn-weight': active ? 600 : 500,
            width: open ? `calc(100% - ${space.xxl}px)` : 40,
            height: 40,
            gap: space.xl,
            justifyContent: open ? 'flex-start' : 'center',
            // EXACTLY the rule `SidebarRow` uses, and that is the point.
            //
            // This row previously wrote the collapsed margin as a length
            // (`rail.collapsed - 40) / 2`, i.e. 18px) on the theory that a
            // length interpolates where `auto` does not. Nothing here
            // transitions margin, so there was nothing to interpolate — and
            // the length centres the button against a rail that is ALREADY
            // 76px wide, while its neighbours' `auto` re-centres against the
            // rail's true width on every frame of the slide. So the button
            // tracked the rail differently from the three rows under it, which
            // is the wobble: not a jump of its own, but drift against History,
            // Notifications and Settings.
            //
            // Sharing one rule is the only thing that can keep four rows in
            // step. If the rail geometry ever changes, it changes for all of
            // them at once.
            margin: open ? `0 ${space.md}px` : '0 auto',
            cursor: state === 'finishing' ? 'default' : 'pointer',
            // No `transition: all` here, and that is the fix rather than a
            // retune of it. The nav rows above deliberately declare none: their
            // geometry snaps in the same frame the flag flips and then tracks
            // the rail's own width animation frame for frame. A second, shorter
            // timeline on a percentage width whose reference is still moving is
            // what made this row lag and overshoot the rail edge.
            // `.pa-btn` still transitions colour, shadow and transform.
            fontFamily: font.body, fontSize: textSize.small,
            textAlign: 'left',
          } as CSSProperties}
        >
          <FiMic size={18} style={{ flexShrink: 0 }} />
          {open && (
            <span style={{ whiteSpace: 'nowrap' }}>
              {state === 'recording' ? `Recording ${formatElapsed(elapsedSeconds)}`
                : state === 'finishing' ? 'Saving…'
                : 'Record'}
            </span>
          )}
          {/* Collapsed-rail REC beacon: the rail is real DOM outside <main>, so
              unlike a floating chip it can never be buried by the browser. */}
          {!open && state === 'recording' && (
            <span className="pa-rec-dot" style={{
              position: 'absolute', top: space.xs, right: space.xs, width: 7, height: 7,
              borderRadius: radius.pill, background: colors.danger,
              animation: 'pa-rec-pulse 1.4s ease-in-out infinite',
            }} />
          )}
        </Button>
      </Tooltip>

      {/* Confirm-first project picker. */}
      {pickerOpen && createPortal(
        <div
          ref={scrimRef}
          data-testid="record-picker-scrim"
          style={{
            position: 'fixed', inset: 0, zIndex: z.recorderPicker,
            // The theme's own scrim. `rgba(0,0,0,0.45)` is a blackout on the
            // pearl theme and the wrong weight on the void; `veil` is the
            // token that knows which ground it is dimming.
            background: colors.veil,
            display: 'flex', alignItems: 'center', justifyContent: 'center',
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-label="Record a meeting"
            aria-describedby="pa-record-sources-summary"
            ref={dialogRef}
            tabIndex={-1}
            style={{
              width: 380, maxWidth: `calc(100vw - ${space.huge * 2}px)`, maxHeight: '70vh',
              display: 'flex', flexDirection: 'column', overflowY: 'auto',
              // A modal BODY is content, not chrome — Apple's own list, and the
              // reason the blur that used to be here is gone rather than made
              // real (D1). The dimming behind it is the `veil` above; this
              // surface is simply opaque, and reads the same on every theme.
              background: gradient.dropdownSolid,
              border: `1px solid ${colors.borderHi}`, borderRadius: radius.lg,
              boxShadow: colors.elevationFloating,
              padding: space.xxl, fontFamily: font.body,
            }}
          >
            <div style={{ fontSize: textSize.body, fontWeight: 600, color: colors.text, marginBottom: space.xs }}>
              Record a meeting
            </div>
            <div id="pa-record-sources-summary" style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5, marginBottom: space.lg }}>
              {pickerDescription({ mic: recordMic, system: systemAudio, app: systemAudio ? systemAudioApp : null })}
            </div>

            <div role="status" style={{ fontSize: textSize.micro, color: dictationReadiness.status === 'ready' ? colors.textMuted : colors.danger, lineHeight: 1.5, marginBottom: space.lg }}>
              {dictationReadiness.message || (dictationReadiness.status === 'checking' ? 'Checking local transcription…' : 'Local transcription setup needs attention.')}
              {dictationReadiness.status !== 'ready' && dictationReadiness.status !== 'checking' && (
                <Button size="regular" colors={colors} flashSuccess={false} onClick={() => { void dictationReadiness.retry(); }} style={btnVars('quiet')}>
                  Retry transcription setup
                </Button>
              )}
            </div>

            {/* The transcript is written up by the configured model, and that
                is a separate question from where the audio was transcribed.
                Saying only "transcribed locally" here read as a blanket privacy
                guarantee and was not one: the write-up sends the transcript
                text to whichever provider the user has configured, which is a
                cloud provider unless they have set a local one. A user
                recording a private meeting deserves to be told that at the
                moment they record it, not to find it in an egress log. */}
            {/* Stated unconditionally rather than computed. The signals the UI
                can cheaply reach — `localProviderAvailable` from the
                sovereignty endpoint — say a local provider EXISTS, not that it
                is the configured one, and a privacy line that is right most of
                the time is worse than one that is always right. */}
            <div style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5, marginBottom: space.lg }}>
              Afterwards the transcript text is sent to your configured model to
              write the summary and pull out to-dos. Configure a local model, or
              turn on Sovereign mode, to keep the text on this device too.
            </div>

            {/* Far-side capture. Off by default and stated plainly: recording
                the other participants is a materially different act from
                recording yourself, and it should never be a silent default.
                macOS asks for Screen Recording the first time — that grant is
                what makes system audio reachable at all. */}
            <div role="group" aria-label="What to record" style={{ display: 'flex', flexDirection: 'column', gap: space.md, marginBottom: space.lg }}>
              <label style={{
                display: 'flex', alignItems: 'flex-start', gap: space.md,
                fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5, cursor: 'pointer',
              }}>
                <input
                  type="checkbox"
                  checked={recordMic}
                  onChange={e => setRecordMic(e.target.checked)}
                  style={{ marginTop: space.xs / 2, accentColor: colors.cyan }}
                />
                <span>
                  <span style={{ color: colors.text, fontWeight: 600 }}>Record my microphone</span>
                  {' '}— this device's current input. {canCaptureSystem
                    ? 'To record call audio only, enable system audio and turn off your microphone.'
                    : 'Microphone is the only recording source available here. Use the desktop app to also capture call audio.'}
                </span>
              </label>
              {canCaptureSystem && (
                <label style={{
                  display: 'flex', alignItems: 'flex-start', gap: space.md,
                  fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5, cursor: 'pointer',
                }}>
                  <input
                    type="checkbox"
                    checked={systemAudio}
                    onChange={e => setSystemAudio(e.target.checked)}
                    style={{ marginTop: space.xs / 2, accentColor: colors.cyan }}
                  />
                  <span>
                    <span style={{ color: colors.text, fontWeight: 600 }}>Also record the other participants</span>
                    {' '}— captures this Mac's audio output so the transcript has both
                    sides of the call. macOS will ask for Screen Recording permission
                    the first time. Check that everyone on the call is happy to be
                    recorded.
                  </span>
                </label>
              )}
              {/* Which audio. "All system audio" is everything this Mac plays
                  — notifications, music, other tabs. A single app is offered
                  only when the native can actually isolate one; otherwise the
                  line says plainly that it cannot, rather than a picker that
                  would record everything under one app's name. */}
              {canCaptureSystem && systemAudio && (
                captureApps === undefined ? (
                  <div style={{ fontSize: textSize.micro, color: colors.textDim }}>Looking for apps to capture…</div>
                ) : captureApps === null ? (
                  chosenApp ? (
                    <div style={{ display: 'flex', gap: space.md, alignItems: 'center', flexWrap: 'wrap' }}>
                      <span style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5 }}>
                        Chosen: {chosenApp.name} — can't be captured by this build.
                      </span>
                      <Button size="regular" colors={colors} flashSuccess={false} onClick={() => setSystemAudioApp(null)} style={btnVars('quiet')}>
                        Use all system audio
                      </Button>
                    </div>
                  ) : (
                    <div style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
                      Captures all system audio. This build can't limit capture to one app.
                    </div>
                  )
                ) : (
                  <label style={{ display: 'flex', flexDirection: 'column', gap: space.xs, fontSize: textSize.micro, color: colors.textMuted }}>
                    Capture from
                    {/* C8: the Field primitive's Select (24px, rim, hover rim,
                        the invalid rim, the ring; its token chevron). */}
                    <Select
                      value={systemAudioApp?.bundleId ?? ''}
                      onChange={e => {
                        const v = e.target.value;
                        // Re-picking the unavailable entry keeps it (still blocked).
                        if (chosenApp && v === chosenApp.bundleId) return;
                        setSystemAudioApp(captureApps.find(a => a.bundleId === v) ?? null);
                      }}
                      invalid={chosenAppState === 'unavailable'}
                      style={{ fontFamily: font.body }}
                      wrapperStyle={{ display: 'flex', width: '100%' }}
                    >
                      <option value="">All system audio — everything this Mac plays</option>
                      {captureApps.map(a => (
                        <option key={a.bundleId} value={a.bundleId}>{a.name} only</option>
                      ))}
                      {chosenApp && chosenAppState === 'unavailable' && (
                        <option value={chosenApp.bundleId}>{chosenApp.name} — not running</option>
                      )}
                    </Select>
                  </label>
                )
              )}
              {chosenApp && chosenAppState === 'unavailable' && (
                <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.5 }}>
                  {unavailableAppMessage(chosenApp, captureApps)}
                </div>
              )}
              {!hasSource && (
                <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger }}>
                  Choose at least one source to record.
                </div>
              )}
            </div>

            {systemAudioError && (
              <div style={{
                fontSize: textSize.micro, color: colors.danger, marginBottom: space.md, lineHeight: 1.5,
              }}>{systemAudioError}</div>
            )}

            {loadError && (
              <div style={{ fontSize: textSize.micro, color: colors.danger, marginBottom: space.md, display: 'flex', gap: space.md, alignItems: 'center' }}>
                Couldn't load projects.
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  onClick={loadProjects}
                  style={{
                    '--pa-btn-fg': colors.accentText,
                    '--pa-btn-bg-hover': 'transparent',
                    '--pa-btn-pad': '0',
                    '--pa-btn-weight': 600,
                    fontFamily: font.body, fontSize: textSize.micro,
                  } as CSSProperties}
                >Retry</Button>
              </div>
            )}
            {!loadError && projects === null && (
              <div style={{ fontSize: textSize.micro, color: colors.textDim, marginBottom: space.md }}>Loading projects…</div>
            )}

            {projects !== null && projects.length > FILTER_THRESHOLD && (
              // C8: the Field primitive (24px, rim, hover rim, the global
              // ring hard on its edge — its own ring was suppressed inline).
              <TextField
                ref={filterRef}
                value={filter}
                onChange={e => setFilter(e.target.value)}
                placeholder="Filter projects…"
                aria-label="Filter projects"
                style={{ marginBottom: space.md }}
              />
            )}

            {projects !== null && (
              <div style={{ overflow: 'auto', flex: '1 0 auto', maxHeight: 220, minHeight: 72, display: 'flex', flexDirection: 'column', gap: space.xs, marginBottom: space.xl }}>
                {visibleProjects.length === 0 && (
                  <div style={{ fontSize: textSize.micro, color: colors.textDim }}>
                    {projects.length === 0 ? 'No projects available.' : 'No project matches that.'}
                  </div>
                )}
                {visibleProjects.map(p => (
                  <Button
                    key={p.id}
                    colors={colors}
                    onClick={() => setSelectedId(p.id)}
                    onDoubleClick={() => { setSelectedId(p.id); void handleStart(); }}
                    aria-pressed={selectedId === p.id}
                    // C8: the large control box (an 8px pad), keeping its row
                    // corner — a full-width row, not a capsule; no press scale.
                    size="large"
                    className="pa-btn--row"
                    style={{
                      '--pa-btn-bg': selectedId === p.id ? colors.cyanSoft : 'transparent',
                      '--pa-btn-fg': selectedId === p.id ? colors.accentText : colors.text,
                      '--pa-btn-border': selectedId === p.id ? colors.borderHi : colors.border,
                      '--pa-btn-bg-hover': selectedId === p.id ? colors.cyanSoft : colors.surfaceHi,
                      '--pa-btn-border-hover': selectedId === p.id ? colors.borderHi : colors.borderHi,
                      '--pa-btn-fg-hover': selectedId === p.id ? colors.accentText : colors.text,
                      '--pa-btn-bg-active': selectedId === p.id ? colors.cyanSoft : colors.surface,
                      '--pa-btn-radius': `${radius.md}px`,
                      '--pa-btn-weight': selectedId === p.id ? 600 : 400,
                      // The list is a column of full-width rows: the name reads
                      // from the left edge, not from the middle of the row.
                      justifyContent: 'flex-start',
                      textAlign: 'left', fontFamily: font.body,
                    } as CSSProperties}
                  >
                    {/* R3: one line in the 28px row — a long project name
                        ellipsizes instead of wrapping out of the box. */}
                    <span style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{p.name}</span>
                  </Button>
                ))}
              </div>
            )}

            {/* Optional: a name for the meeting and who is in it. Neither blocks
                Start — leave both empty and the title is the automatic one. */}
            <div style={{ display: 'flex', flexDirection: 'column', gap: space.lg, marginBottom: space.xl }}>
              <TextField
                value={meetingTitle}
                onChange={e => setMeetingTitle(e.target.value)}
                maxLength={MEETING_TITLE_MAX}
                label="Meeting title (optional)"
                placeholder={meetingNoteTitle(new Date())}
                autoComplete="off"
              />
              <MeetingAttendeesField
                attendees={attendees}
                onAdd={addAttendee}
                onRemove={removeAttendee}
                helper={ATTENDEES_HELPER}
              />
            </div>

            <div style={{ display: 'flex', gap: space.md, justifyContent: 'flex-end', alignItems: 'center' }}>
              <span style={{ fontSize: textSize.caption1, color: colors.textMuted, marginRight: 'auto' }}>
                Esc to cancel · Enter to start
              </span>
              <Button
                colors={colors}
                onClick={closePicker}
                size="large"
                style={{
                  '--pa-btn-bg': 'transparent',
                  '--pa-btn-fg': colors.textMuted,
                  '--pa-btn-border': colors.border,
                  '--pa-btn-bg-hover': colors.surfaceHi,
                  '--pa-btn-border-hover': colors.borderHi,
                  '--pa-btn-fg-hover': colors.text,
                  fontFamily: font.body,
                } as CSSProperties}
              >
                Cancel
              </Button>
              <Button
                colors={colors}
                onClick={handleStart}
                disabled={!selectedId || !canStart}
                aria-disabled={!selectedId || !canStart}
                data-testid="meeting-start"
                size="large"
                style={{
                  '--pa-btn-bg': colors.cyanSoft,
                  '--pa-btn-fg': colors.accentText,
                  '--pa-btn-border': colors.borderHi,
                  '--pa-btn-bg-hover': colors.cyanSoft,
                  '--pa-btn-border-hover': colors.cyan,
                  '--pa-btn-bg-active': colors.cyanSoft,
                  '--pa-btn-weight': 600,
                  fontFamily: font.body,
                } as CSSProperties}
              >
                Start recording
              </Button>
            </div>
          </div>
        </div>,
        document.body,
      )}

      {/* A transcript stranded by a crash/quit mid-recording: offer it back
          before it can be forgotten. One card at a time, newest first, so a
          stack of interrupted meetings is worked through rather than buried.
          Renders only while idle so it never competes with a live recording. */}
      {newestDraft && state === 'idle' && createPortal(
        <div data-pa-launcher-footer="" style={{ ...cardStyle(colors.borderHi, true), maxWidth: 340 }}>
          <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md }}>
            <div style={{ fontSize: textSize.caption, fontWeight: 600, color: colors.text }}>
              Recording draft recovered
            </div>
            {recoveredDrafts.length > 1 && (
              <span style={{ fontSize: textSize.caption1, color: colors.textMuted }}>
                1 of {recoveredDrafts.length}
              </span>
            )}
          </div>
          <div style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
            A recording for "{newestDraft.projectName}" was interrupted before it was saved.
            {' '}{recoveryInterruptionNotice} Save it as a meeting note, or discard it.
          </div>
          {/* Who the notes will be filed under is shown before saving: a draft
              can be days old, and a person may since have been merged or removed. */}
          <div style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
            {recoveryAttendeeNames(newestDraft).length > 0
              ? `Filed with: ${recoveryAttendeeNames(newestDraft).join(', ')}.`
              : 'No people are listed on this meeting.'}
          </div>
          {/* A failed recovery save used to set an error that nothing on screen
              could render: the button simply sprang back to "Save the
              transcript" and the user had no idea why. */}
          {error && (
            <div style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.4 }}>{error}</div>
          )}
          {draftPersistenceError && draftPersistenceError !== error && (
            <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.4 }}>{draftPersistenceError}</div>
          )}
          <div style={{ display: 'flex', gap: space.md, flexWrap: 'wrap' }}>
            <Button size="regular"
              colors={colors}
              onClick={async () => {
                setRecovering(newestDraft.startedAt);
                const saved = await recoverDraft(newestDraft);
                setRecovering(null);
                if (saved) savedToast(`The recovered draft was saved as a note on "${newestDraft.projectName}" — click to open it.`, saved);
                // `recoverDraft` reports failure by returning null (and setting
                // `error`, rendered above) — never tick on that.
                return saved !== null;
              }}
              disabled={recovering === newestDraft.startedAt}
              style={{ ...btnVars('primary'), cursor: recovering ? 'default' : 'pointer' } as CSSProperties}
            >
              {recovering === newestDraft.startedAt ? 'Saving…' : 'Save recovered note'}
            </Button>
            <Button size="regular" colors={colors} onClick={() => dismissDraft(newestDraft)} style={btnVars('quiet')}>
              Discard
            </Button>
            <Button size="regular"
              colors={colors}
              onClick={() => {
                const url = URL.createObjectURL(new Blob([meetingDraftExportJson(newestDraft)], { type: 'application/json' }));
                const link = document.createElement('a');
                link.href = url;
                link.download = `meeting-draft-${newestDraft.startedAt.replace(/[:.]/g, '-')}.json`;
                link.click();
                window.setTimeout(() => URL.revokeObjectURL(url), 0);
              }}
              style={btnVars('quiet')}
            >
              Download draft
            </Button>
          </div>
        </div>,
        document.body,
      )}

      {/* The last saved meeting's triage. Two separate facts on one card: the
          note IS saved (link to it), and the Orchestrator's triage is at
          whatever stage its receipt says. Yields to the recovery card, and
          only shows while idle so it never competes with a live recording. */}
      {triage && !newestDraft && state === 'idle' && createPortal(
        (() => {
          const line = triageStatusLine(triage);
          const r = triage.receipt;
          const { projectId, projectName, noteId } = triage.meeting;
          const canRetry = r?.status === 'failed' || r?.status === 'skipped';
          const firstCard = r?.status === 'completed' ? r.cardIds[0] : undefined;
          return (
            <div data-pa-launcher-footer="" role="status" style={{ ...cardStyle(colors.borderHi, true), maxWidth: 340 }}>
              <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md }}>
                <div style={{ fontSize: textSize.caption, fontWeight: 600, color: colors.text }}>
                  Meeting note saved
                </div>
                <span style={{ fontSize: textSize.micro, color: colors.textDim, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
                  → {projectName}
                </span>
              </div>
              <div style={{
                fontSize: textSize.micro, lineHeight: 1.5,
                color: line.tone === 'danger' ? colors.danger : line.tone === 'ok' ? colors.text : colors.textDim,
              }}>
                {line.text}
              </div>
              {triage.error && (
                <div style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.4 }}>{triage.error}</div>
              )}
              <div style={{ display: 'flex', gap: space.md, flexWrap: 'wrap' }}>
                <Button size="regular"
                  colors={colors}
                  flashSuccess={false}
                  onClick={() => useCommandCenter.getState().focusProjectNote(projectId, noteId)}
                  style={btnVars('quiet')}
                >Open note</Button>
                {firstCard && (
                  <Button size="regular"
                    colors={colors}
                    flashSuccess={false}
                    onClick={() => useCommandCenter.getState().openCardOnBoard(projectId, firstCard)}
                    style={btnVars('quiet')}
                  >Open board</Button>
                )}
                {r?.sessionId && (
                  <Button size="regular"
                    colors={colors}
                    flashSuccess={false}
                    onClick={() => {
                      void useCommandCenter.getState().switchToSession(r.sessionId!)
                        .catch(err => console.error('[record] open triage session failed:', err));
                    }}
                    style={btnVars('quiet')}
                  >Open triage session</Button>
                )}
                {canRetry && (
                  <Button size="regular" colors={colors} onClick={retryTriage} style={btnVars('primary')}>Retry triage</Button>
                )}
                {triage.stalled && (
                  <Button size="regular" colors={colors} flashSuccess={false} onClick={refreshTriage} style={btnVars('quiet')}>Check again</Button>
                )}
                <Button size="regular" colors={colors} flashSuccess={false} onClick={dismissTriage} style={btnVars('quiet')}>Dismiss</Button>
              </div>
            </div>
          );
        })(),
        document.body,
      )}

      {/* Always-visible recording / saving / error panel. Docks into the chat
          sidebar's slot when the dock is open; floats bottom-right otherwise. */}
      {(busy || state === 'error') && createPortal(
        <div data-pa-launcher-footer={docked ? undefined : ''} style={{
          ...cardStyle(state === 'recording' ? colors.danger : colors.borderHi, !docked),
          width: state === 'recording' ? panelWidth : 340,
          maxWidth: `calc(100vw - ${space.huge + space.md}px)`,
          transition: reduceMotion ? 'none' : `width ${duration.smooth}ms ${ease.smooth}`,
          ...(docked ? {
            position: 'relative' as const, right: 'auto', bottom: 'auto', zIndex: 1,
            width: '100%', maxWidth: '100%', boxShadow: 'none', borderRadius: radius.md,
          } : null),
        }}>
          <style>{
            '@keyframes pa-rec-pulse { 0%,100% { opacity: 1; } 50% { opacity: 0.25; } }' +
            '@media (prefers-reduced-motion: reduce) { .pa-rec-dot { animation: none !important; } }'
          }</style>
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
            {state === 'recording' && (
              <span className="pa-rec-dot" style={{
                width: 9, height: 9, borderRadius: '50%', background: colors.danger,
                animation: 'pa-rec-pulse 1.4s ease-in-out infinite', flexShrink: 0,
              }} />
            )}
            <span style={{ fontSize: textSize.caption, fontWeight: 600, color: state === 'error' ? colors.danger : colors.text }}>
              {state === 'recording' && `Recording ${formatElapsed(elapsedSeconds)}`}
              {state === 'pausing' && 'Pausing · finishing captured audio…'}
              {state === 'paused' && `Paused at ${formatElapsed(elapsedSeconds)}`}
              {state === 'stop-unconfirmed' && `Capture stop unconfirmed · ${formatElapsed(elapsedSeconds)}`}
              {state === 'resuming' && `Resuming · ${formatElapsed(elapsedSeconds)}`}
              {state === 'finishing' && 'Transcribing & writing your notes…'}
              {state === 'error' && 'Meeting dictation'}
            </span>
            {target && (
              <span style={{ fontSize: textSize.micro, color: colors.textDim, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
                → {target.projectName}
              </span>
            )}
            {/* C8: the expand toggle is a glyph button — IconButton small
                (20px; was a 2px-pad bare box round the 14px chevron). */}
            {state === 'recording' && !docked && (
              <Tooltip content={expanded ? 'Collapse the notepad' : 'Give the notepad more room'}>
                <IconButton
                  colors={colors}
                  size="small"
                  onClick={() => setExpanded(v => !v)}
                  label={expanded ? 'Collapse the notepad' : 'Expand the notepad'}
                  style={{ marginLeft: 'auto' }}
                >
                  <FiChevronDown size={14}
                    style={{ transform: expanded ? 'rotate(180deg)' : 'none', transition: reduceMotion ? 'none' : `transform ${duration.snappy}ms ${ease.snappy}` }} />
                </IconButton>
              </Tooltip>
            )}
          </div>

          {(state === 'recording' || state === 'paused' || state === 'stop-unconfirmed' || state === 'pausing' || state === 'resuming') && (
            <div style={{ fontSize: textSize.caption1, color: colors.textMuted }}>
              {activeSources && captureLine(activeSources, nearChunksHeard, farChunksHeard)}
              {' · transcribed locally on this device'}
              {failedChunks > 0 && ` · ${failedChunks} segment${failedChunks > 1 ? 's' : ''} failed to transcribe`}
            </div>
          )}

          {/* People join late and titles get settled mid-call: both stay
              editable until Stop & save. */}
          {(state === 'recording' || state === 'paused') && (
            <>
              <TextField
                value={meetingTitle}
                onChange={e => setMeetingTitle(e.target.value)}
                maxLength={MEETING_TITLE_MAX}
                aria-label="Meeting title"
                placeholder="Meeting title — automatic if left blank"
                autoComplete="off"
              />
              <MeetingAttendeesField attendees={attendees} onAdd={addAttendee} onRemove={removeAttendee} />
            </>
          )}

          {(state === 'recording' || state === 'paused' || state === 'stop-unconfirmed' || state === 'pausing' || state === 'resuming') && (
            <section aria-label="Live transcript preview" style={{
              border: `1px solid ${colors.border}`, borderRadius: radius.md,
              padding: `${space.sm}px ${space.md}px`, maxHeight: 180, overflowY: 'auto',
            }}>
              <div style={{ fontSize: textSize.caption1, color: colors.textMuted, marginBottom: space.xs }}>
                Completed transcript chunks · updates in 45-second audio windows
              </div>
              {liveTranscript ? (
                <div style={{ whiteSpace: 'pre-wrap', fontSize: textSize.micro, color: colors.text, lineHeight: 1.5 }}>
                  {liveTranscript.replace(/\*\*(Others \(system audio\)|You \(microphone\)):\*\*/g, '$1:')}
                </div>
              ) : (
                <div style={{ fontSize: textSize.micro, color: colors.textDim }}>
                  Transcript appears after the first audio window is transcribed.
                </div>
              )}
              {pendingTranscriptions > 0 && (
                <div role="status" style={{ fontSize: textSize.caption1, color: colors.textMuted, marginTop: space.xs }}>
                  Transcribing captured audio locally…
                </div>
              )}
            </section>
          )}

          {state === 'recording' && noSpeechFeedback(activeSources, elapsedSeconds, nearChunksHeard, farChunksHeard) && (
            <div role="status" style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.4 }}>
              {noSpeechFeedback(activeSources, elapsedSeconds, nearChunksHeard, farChunksHeard)}
            </div>
          )}

          {/* The notepad. Granola's core insight: while the meeting runs the
              surface is the user's own cursor, not the machine's output — and
              what they jot STEERS the summary rather than merely bookmarking
              it. Sparse by design; empty is fine and changes nothing. */}
          {(state === 'recording' || state === 'paused') && (
            <>
              {/* C8: the Field primitive's TextArea (rim, hover rim, the global
                  ring; its own ring was suppressed inline). Its expand height
                  and that height's transition stay as they were. */}
              <TextArea
                ref={notepadRef}
                value={userNotes}
                onChange={e => setUserNotes(e.target.value)}
                placeholder="Jot what matters — I'll build the notes around it"
                aria-label="Meeting notepad"
                style={{
                  width: '100%', resize: 'vertical',
                  height: expanded ? 260 : 96,
                  fontFamily: font.body, lineHeight: 1.6,
                  transition: reduceMotion ? 'none' : `height ${duration.smooth}ms ${ease.smooth}`,
                }}
              />
              <div style={{ fontSize: textSize.micro, color: colors.textDim }}>
                {draftPersistenceError
                  ? 'Local recovery save failed · stop and save now, or keep this window open while you free storage'
                  : userNotes.trim()
                    ? 'Your notes stay verbatim and steer the write-up · saved as you type'
                    : 'Optional — the transcript is captured either way'}
              </div>
            </>
          )}

          {/* A far-side failure mid-recording (e.g. Screen Recording permission
              missing) used to be set only where the closed picker would have
              shown it — the user recorded a whole call believing both sides
              were captured. Surface it here, where they are looking. */}
          {(state === 'recording' || state === 'paused' || state === 'stop-unconfirmed' || state === 'pausing' || state === 'resuming') && systemAudioError && (
            <div style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.4 }}>{systemAudioError}</div>
          )}

          {error && (
            <div style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.4 }}>{error}</div>
          )}
          {draftPersistenceError && draftPersistenceError !== error && (
            <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger, lineHeight: 1.4 }}>{draftPersistenceError}</div>
          )}

          <div style={{ display: 'flex', gap: space.md }}>
            {state === 'recording' && (
              <>
                <Button size="regular" colors={colors} onClick={() => { void pause(); }} flashSuccess={false} style={btnVars('quiet')}>
                  Pause
                </Button>
                {/* Stopping is confirmed by the panel changing to "Transcribing
                    & writing your notes…" and then going away — a tick on top
                    of that would be a second, later claim about the same act. */}
                <Button size="regular" colors={colors} onClick={handleStop} flashSuccess={false} style={btnVars('primary')}>
                  Stop &amp; save
                </Button>
                <Button size="regular"
                  colors={colors}
                  onClick={() => (confirmDiscard ? discard() : setConfirmDiscard(true))}
                  style={confirmDiscard ? btnVars('danger') : btnVars('quiet')}
                >
                  {confirmDiscard ? 'Discard — sure?' : 'Discard'}
                </Button>
              </>
            )}
            {state === 'pausing' && (
              <span role="status" style={{ fontSize: textSize.micro, color: colors.textDim }}>
                Stopping capture and finishing its last audio…
              </span>
            )}
            {state === 'resuming' && (
              <span role="status" style={{ fontSize: textSize.micro, color: colors.textDim }}>
                Starting capture…
              </span>
            )}
            {state === 'stop-unconfirmed' && (
              <span role="alert" style={{ fontSize: textSize.micro, color: colors.danger }}>
                System audio may still be capturing. Retry resume to confirm shutdown before restarting capture, or stop and save the captured audio.
              </span>
            )}
            {(state === 'paused' || state === 'stop-unconfirmed') && (
              <>
                {!stopRequested && !draftPersistenceError && !captureRecoveryWriteFailed && (
                  <Button size="regular" colors={colors} onClick={() => { void resume(); }} flashSuccess={false} style={btnVars('primary')}>
                    {state === 'stop-unconfirmed' ? 'Confirm shutdown & resume' : 'Resume recording'}
                  </Button>
                )}
                <Button size="regular" colors={colors} onClick={handleStop} flashSuccess={false} style={btnVars('quiet')}>
                  {stopRequested ? 'Retry stop & save' : 'Stop & save'}
                </Button>
                <Button size="regular"
                  colors={colors}
                  onClick={() => (confirmDiscard ? discard() : setConfirmDiscard(true))}
                  style={confirmDiscard ? btnVars('danger') : btnVars('quiet')}
                >
                  {confirmDiscard ? 'Discard — sure?' : 'Discard'}
                </Button>
              </>
            )}
            {state === 'error' && (
              <>
                {hasUnsavedTranscript && (
                  <>
                    <Button size="regular" colors={colors} onClick={handleRetry} style={btnVars('primary')}>Retry save</Button>
                    {unsavedRecovery && (
                      <Button size="regular"
                        colors={colors}
                        onClick={() => {
                          const url = URL.createObjectURL(new Blob([unsavedMeetingExportJson(unsavedRecovery)], { type: 'application/json' }));
                          const link = document.createElement('a');
                          link.href = url;
                          link.download = `meeting-transcript-${unsavedRecovery.recordingId}.json`;
                          link.click();
                          window.setTimeout(() => URL.revokeObjectURL(url), 0);
                        }}
                        style={btnVars('quiet')}
                      >
                        Download transcript
                      </Button>
                    )}
                  </>
                )}
                {/* With a transcript still unsaved, Dismiss deletes it — the
                    whole meeting — so it takes the same two steps as Discard. */}
                {hasUnsavedTranscript ? (
                  <Button size="regular"
                    colors={colors}
                    onClick={() => (confirmDiscard ? discard() : setConfirmDiscard(true))}
                    style={confirmDiscard ? btnVars('danger') : btnVars('quiet')}
                  >
                    {confirmDiscard ? 'Delete transcript — sure?' : 'Dismiss'}
                  </Button>
                ) : (
                  <Button size="regular" colors={colors} onClick={discard} style={btnVars('quiet')}>Dismiss</Button>
                )}
              </>
            )}
          </div>
        </div>,
        dockSlot ?? document.body,
      )}
    </>
  );
}
