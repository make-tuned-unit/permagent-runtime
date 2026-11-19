import { useAppNavigationRequests, consumeNavigationRequest } from '../../lib/appNavigationRequests';
/**
 * MeetingRecorder — the sidebar "Record" row and the three meeting surfaces it
 * drives (spec docs/design/MEETINGS_EXPERIENCE_DESIGN_2026-11-18.md §4a-4c):
 *
 *  Start        a popover beside the row (MeetingStartPopover): project
 *               pre-filled, one Start, Options for title / people / sides.
 *  In the call  a fixed-size panel (LivePanel) — floating, or docked in the chat
 *               column when the dock is open (the in-app browser paints over
 *               anything that floats).
 *  Just after   the same panel becomes a card (AfterCard) that follows the
 *               write-up; the app does not navigate and no toast is shown.
 *
 * This file is the container: it owns the recorder hook and maps what the hook
 * truly knows onto the props-only components. It never invents data — the level
 * bars and the 20-second hint wait for the recorder pipeline (see SidesIndicator
 * / LiveHint); today's interim forms are driven from the hook's per-side counts.
 *
 * Lives inside the Sidebar (which never unmounts in the main window), so a
 * recording survives workspace/overlay switches. Surfaces render through
 * portals so the collapsed sidebar never clips them.
 */

import { useCallback, useEffect, useRef, useState, type CSSProperties, type ReactElement } from 'react';
import { createPortal } from 'react-dom';
import { useCommandCenter, navigateToTool } from '../../lib/store';
import { api, apiFetch, apiFetchOptional, type MeetingTriageReceipt } from '../../lib/api';
import { duration, font, radius, shape, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import {
  useMeetingDictation, formatElapsed, appAvailability, meetingNoteTitle, meetingSidesOf,
  type MeetingDictationState, type MeetingDraft, type MeetingFailureCode, type MeetingTriageView, type RecordingSources,
} from '../../hooks/useMeetingDictation';
import type { SystemAudioApp } from '../../lib/systemAudio';
import { FiMic } from 'react-icons/fi';
import { Button } from '../common/Button';
import { Tooltip } from '../common/Tooltip';
import type { Project } from '../projects/types';
import { AfterCardBody, type AfterStatus } from './AfterCard';
import { type LiveHintValue } from './LiveHint';
import { CouldNotStartBody, LivePanel, StartingBody } from './LivePanel';
import { SYSTEM_SETTING_NAME, backfillNotice, recoveredNotice, startFailureCopy, systemSettingName } from './meetingFailureCopy';
import { nativeHint } from '../../hooks/nativeMeeting';
import { useExitFrame } from './meetingMotion';
import { MeetingStartPopover } from './MeetingStartPopover';
import { PanelFrame } from './PanelFrame';
import { RecoveredMeetingCardBody, recoveredSummary } from './RecoveredMeetingCard';
import { openMeeting } from './openMeeting';
import { anchorFromRect, onNewMeeting, type NewMeetingAnchor } from '../meetings/newMeeting';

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

/** Seconds of "no words" before the interim hint (today's threshold; the
 *  recorder pipeline's level events will bring it to the spec's 20). */
export const INTERIM_SILENCE_SECONDS = 60;

/**
 * The hint line the recorder can truly justify today. Driven by typed failure
 * codes and the per-side counts, never by the recorder's prose. No words from a
 * side is a useful nudge, not proof of silence: transcription may still be
 * pending, so the line says "yet" and clears itself when words arrive. A single
 * piece that could not be transcribed is not mentioned during the call (spec).
 * First match wins. Pure; tested.
 */
export function interimHint(o: {
  state: MeetingDictationState; sources: RecordingSources | null; seconds: number; near: number; far: number;
  draftPersistenceError: string | null; systemAudioCode: MeetingFailureCode | null; errorCode: MeetingFailureCode | null;
}): LiveHintValue | null {
  if (o.state === 'stop-unconfirmed') return { code: 'stop-unconfirmed' };
  if (o.draftPersistenceError) return { code: 'save-failing' };
  // Today's helper needs Screen Recording; the new helper will say System Audio Recording.
  // A failed pause or resume comes first, from either code: the other-side lines
  // describe a meeting that is recording, and this one is not.
  if (o.errorCode === 'pause-resume-failed' || o.systemAudioCode === 'pause-resume-failed') return { code: 'pause-resume-failed' };
  if (o.systemAudioCode === 'other-side-refused') return { code: 'no-system-audio', detail: SYSTEM_SETTING_NAME, ...(o.state === 'recording' ? null : { paused: true }) };
  if (o.systemAudioCode) return { code: 'other-side-lost', ...(o.state === 'recording' ? null : { paused: true }) };
  if (o.state !== 'recording' || !o.sources || o.seconds < INTERIM_SILENCE_SECONDS) return null;
  if (o.sources.system && o.far === 0) return { code: 'far-silent' };
  if (o.sources.mic && o.near === 0) return { code: 'near-silent' };
  return null;
}

/**
 * Where the write-up stands, in the card's own terms. Nothing here claims more
 * than the receipt says: "ready" only for `completed`. Pure; tested.
 */
export function afterStatusOf(view: MeetingTriageView): AfterStatus {
  const r: MeetingTriageReceipt | null = view.receipt;
  if (!r) return view.unavailable ? 'unknown' : 'writing';
  switch (r.status) {
    case 'pending':
    case 'running': return view.stalled ? 'slow' : 'writing';
    case 'completed': return 'ready';
    case 'failed': return 'failed';
    case 'skipped': return r.privacyRoute === 'local_unreachable' ? 'local-unreachable' : 'no-model';
  }
}

/** The first lines of a write-up, as plain sentences (markdown stripped). Pure; tested. */
export function summaryLeadLines(markdown: string | null | undefined, max = 2): string[] {
  const out: string[] = [];
  for (const raw of (markdown ?? '').split('\n')) {
    const t = raw.trim();
    if (!t || /^#{1,6}\s/.test(t) || /^[-*_]{3,}$/.test(t)) continue;
    const plain = t.replace(/^([-*+]|\d+[.)])\s+/, '').replace(/\*\*|__|`/g, '').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1').trim();
    if (plain) out.push(plain);
    if (out.length >= max) break;
  }
  return out;
}

/** What the rail row will actually do. While a meeting is live it SURFACES the
 *  panel (a misclick must never end a live meeting). */
export function recordButtonTooltip(state: MeetingDictationState): string {
  if (state === 'recording' || state === 'pausing' || state === 'paused' || state === 'stop-unconfirmed' || state === 'resuming') return 'Show the meeting';
  if (state === 'finishing') return 'Saving the meeting…';
  return 'Start a meeting';
}

const LIVE_STATES: MeetingDictationState[] = ['recording', 'pausing', 'paused', 'stop-unconfirmed', 'resuming'];
const LAST_PROJECT_KEY = 'permagent-meeting-last-project';
const LAST_LISTEN_KEY = 'permagent-meeting-last-listen';
const read = (k: string): string | null => { try { return localStorage.getItem(k); } catch { return null; } };
const write = (k: string, v: string) => { try { localStorage.setItem(k, v); } catch { /* storage unavailable */ } };

function download(name: string, json: string) {
  const url = URL.createObjectURL(new Blob([json], { type: 'application/json' }));
  const link = document.createElement('a');
  link.href = url; link.download = name; link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 0);
}

/** The write-up's lead lines, once the receipt says it is done. */
function useSummaryLines(view: MeetingTriageView | null): { lines: string[]; state: 'idle' | 'loading' | 'done' | 'failed' } {
  const done = view?.receipt?.status === 'completed';
  const id = view?.meeting.recordingId;
  const [res, setRes] = useState<{ id: string; lines: string[]; ok: boolean } | null>(null);
  useEffect(() => {
    if (!done || !id) return;
    let live = true;
    api.getMeeting(id).then(m => { if (live) setRes({ id, lines: summaryLeadLines(m?.summaryMarkdown), ok: m !== null && m !== undefined }); })
      .catch(() => { if (live) setRes({ id, lines: [], ok: false }); });
    return () => { live = false; };
  }, [done, id]);
  if (!done) return { lines: [], state: 'idle' };
  if (!res || res.id !== id) return { lines: [], state: 'loading' };
  return { lines: res.lines, state: res.ok ? 'done' : 'failed' };
}

/** Counts failure events across the app's life, so each one has its own shake key. */
let failureEvents = 0;

/** The recorder hook, or a stand-in for it (tests and the design harness mount the
 *  real container over a mocked recorder). */
export type DictationSource = typeof useMeetingDictation;

export function MeetingRecorder({ open, dictation = useMeetingDictation }: { open: boolean; dictation?: DictationSource }) {
  const { colors } = useTheme();
  const useDictation = dictation;
  const {
    state, elapsedSeconds, target, hasUnsavedTranscript, unsavedRecovery, stopRequested, dictationReadiness,
    start, pause, resume, stop, retrySave, discard, errorCode, systemAudioErrorCode, draftKept,
    systemAudio, setSystemAudio, recordMic, setRecordMic, systemAudioApp, setSystemAudioApp, systemAudioAvailable, listSystemAudioApps, activeSources,
    farChunksHeard, nearChunksHeard, liveTranscript,
    recoveredDrafts, recoverDraft, dismissDraft, draftPersistenceError, captureRecoveryWriteFailed,
    userNotes, setUserNotes,
    meetingTitle, setMeetingTitle, attendees, addAttendee, removeAttendee, clearMeetingFields,
    triage, retryTriage, refreshTriage, dismissTriage,
    pipeline, liveLines, levels, nativeWarnings, nativeHeard, nativeStarting, pausedTimeKnown,
  } = useDictation();
  /** The native recorder is in charge (levels, warnings and the other-side setting's name come from it). */
  const recorder = pipeline === 'recorder';
  const [recovering, setRecovering] = useState<string | null>(null);
  /** Whether the card on screen is the B12 card (a recorder that stopped by itself), so a failed Write notes keeps it. */
  const stoppedCardRef = useRef(false);
  /** A Write notes save is out (a ref: two clicks in one frame both see the same render). */
  const writingRef = useRef(false);
  // Whether this build carries the capture helper at all. Checked rather than
  // assumed so the other side is never offered where it cannot work.
  const [canCaptureSystem, setCanCaptureSystem] = useState(false);
  useEffect(() => { void systemAudioAvailable().then(setCanCaptureSystem); }, [systemAudioAvailable]);

  const recordRef = useRef<HTMLButtonElement>(null);
  /** What the Start popover anchors to: the Record row, or the library's New meeting button. */
  const popoverAnchor = useRef<HTMLElement | null>(null);
  const [popoverPlacement, setPopoverPlacement] = useState<'right-end' | 'bottom-end'>('right-end');
  const notepadRef = useRef<HTMLTextAreaElement | null>(null);
  const [startOpen, setStartOpen] = useState(false);
  // Closing the popover without starting abandons that session: the title and
  // people chosen in it must not ride into the NEXT meeting (a wrong person
  // would be filed on it). Starting keeps them; every other way out clears.
  // `closeStart` is stable: the popover re-runs its focus effect when it changes.
  const stateRef = useRef(state);
  stateRef.current = state;
  const closeStart = useCallback(() => {
    setStartOpen(false);
    // Only when no meeting is in hand: a paused or live meeting's title and
    // people belong to IT, not to this popover session.
    if (stateRef.current === 'idle' || stateRef.current === 'error') clearMeetingFields();
  }, [clearMeetingFields]);

  const live = LIVE_STATES.includes(state);
  const busy = live || state === 'finishing';
  /** Open Start beside the Record row, or beside `anchor` when a caller names one. */
  const openStart = useCallback((anchor?: NewMeetingAnchor) => {
    popoverAnchor.current = anchor instanceof HTMLElement ? anchor : anchor ? anchorFromRect(anchor) : recordRef.current;
    // Beside the rail row; under any other element (the library's button).
    setPopoverPlacement(anchor ? 'bottom-end' : 'right-end');
    setStartOpen(true);
  }, []);
  // "New meeting" from the library: with no meeting in hand, open Start there;
  // with one in hand, surface the panel instead (never start a second meeting).
  const liveRef = useRef(live);
  liveRef.current = live;
  const finishingRef = useRef(state === 'finishing');
  finishingRef.current = state === 'finishing';
  useEffect(() => onNewMeeting(anchor => {
    if (liveRef.current) useCommandCenter.getState().openChatDock();
    else if (!finishingRef.current) openStart(anchor);
  }), [openStart]);
  const recordOpenRequest = useAppNavigationRequests(s => s.recordOpen);
  useEffect(() => {
    if (!recordOpenRequest) return;
    // Match the rail's navigation behavior. Never call start/stop or acquire media.
    if (live) useCommandCenter.getState().openChatDock();
    else if (state !== 'finishing') openStart();
    consumeNavigationRequest('recordOpen', recordOpenRequest);
  }, [recordOpenRequest, state, live, openStart]);

  // The native browser webview composites above ALL DOM (the corner-cede
  // trap) — without this, the popover opens BEHIND an open web call.
  const pushBrowserOverlay = useCommandCenter(s => s.pushBrowserOverlay);
  const popBrowserOverlay = useCommandCenter(s => s.popBrowserOverlay);
  useEffect(() => {
    if (!startOpen) return;
    pushBrowserOverlay();
    return () => popBrowserOverlay();
  }, [startOpen, pushBrowserOverlay, popBrowserOverlay]);

  // Apps the native can listen to on their own: undefined while asking, null
  // when it cannot target an app. A chosen app that has gone away is KEPT,
  // shown as not open, and blocks Start — never silently widened.
  const [captureApps, setCaptureApps] = useState<SystemAudioApp[] | null | undefined>(undefined);
  useEffect(() => {
    if (!startOpen || !systemAudio) return;
    let alive = true;
    setCaptureApps(undefined);
    void listSystemAudioApps().then(apps => { if (alive) setCaptureApps(apps); });
    return () => { alive = false; };
  }, [startOpen, systemAudio, listSystemAudioApps]);
  const chosenApp = systemAudio ? systemAudioApp : null;
  const chosenAppState = chosenApp ? appAvailability(chosenApp, captureApps) : 'available';
  const appProblem = chosenApp && chosenAppState === 'unavailable'
    ? (captureApps === null
      ? `Permagent cannot listen to ${chosenApp.name} alone on this Mac. Choose Everything this Mac plays.`
      : `${chosenApp.name} is not open. Open it, or choose Everything this Mac plays.`)
    : null;

  const [projects, setProjects] = useState<Project[] | null>(null);
  const [projectsState, setProjectsState] = useState<'loading' | 'error' | 'ready'>('loading');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // "Write notes on this Mac only": read when Start opens; the row is absent when the
  // service has no such route (404/405) or the read fails.
  const [localOnly, setLocalOnly] = useState<{ value: boolean; forced: boolean } | null>(null);
  const [localOnlyError, setLocalOnlyError] = useState<string | null>(null);
  useEffect(() => {
    if (!startOpen) return;
    let alive = true;
    setLocalOnlyError(null);
    Promise.resolve()
      .then(() => apiFetchOptional<{ localOnly?: boolean; overriddenByEnv?: boolean } | null>('/api/meetings/settings'))
      .then(r => { if (alive) setLocalOnly(r && typeof r.localOnly === 'boolean' ? { value: r.localOnly, forced: Boolean(r.overriddenByEnv) } : null); })
      .catch(() => { if (alive) setLocalOnly(null); });
    return () => { alive = false; };
  }, [startOpen]);
  const [localOnlySaving, setLocalOnlySaving] = useState(false);
  const changeLocalOnly = useCallback(async (next: boolean): Promise<boolean> => {
    setLocalOnlyError(null);
    setLocalOnlySaving(true);
    try {
      const r = await apiFetch<{ localOnly: boolean; overriddenByEnv?: boolean }>('/api/meetings/settings', { method: 'PUT', body: JSON.stringify({ localOnly: next }) });
      setLocalOnly({ value: r.localOnly, forced: Boolean(r.overriddenByEnv) });
      return true;
    } catch (e) {
      // 403: a paired device may not change it; the switch goes back where it was.
      setLocalOnlyError((e as { status?: number }).status === 403 ? 'Only the Mac that runs Permagent can change this.' : 'Could not change this. Try again.');
      // Resolves normally so the switch settles back on the stored value; the reason is
      // our own line under the row (the switch's built-in message would squeeze the row).
      return true;
    } finally {
      setLocalOnlySaving(false);
    }
  }, []);
  const [autoTitle, setAutoTitle] = useState(() => meetingNoteTitle(new Date()));
  const loadProjects = useCallback(() => {
    setProjectsState('loading');
    apiFetch<Project[]>('/api/projects')
      .then(list => { setProjects(list.filter(p => p.status !== 'archived')); setProjectsState('ready'); })
      .catch(() => { setProjects(null); setProjectsState('error'); });
  }, []);

  // On open: fresh project list, automatic title, and what was used last time.
  useEffect(() => {
    if (!startOpen) return;
    loadProjects();
    setAutoTitle(meetingNoteTitle(new Date()));
    const stored = read(LAST_LISTEN_KEY);
    if (stored) {
      try { const l = JSON.parse(stored) as { mic?: boolean; system?: boolean }; if (typeof l.mic === 'boolean') setRecordMic(l.mic); if (typeof l.system === 'boolean') setSystemAudio(l.system); } catch { /* ignore */ }
    } else if (canCaptureSystem) setSystemAudio(true); // first time: both sides where this Mac can
  }, [startOpen, loadProjects, canCaptureSystem, setRecordMic, setSystemAudio]);

  // Pre-fill, in order: the project open in Projects now; the last meeting's
  // project; the only project. Otherwise empty ("Choose a project").
  useEffect(() => {
    if (!startOpen || !projects || selectedId) return;
    const s = useCommandCenter.getState();
    const open = s.currentProjectId && projects.some(p => p.id === s.currentProjectId) ? s.currentProjectId : null;
    const last = read(LAST_PROJECT_KEY);
    const pick = open ?? (last && projects.some(p => p.id === last) ? last : null) ?? (projects.length === 1 ? projects[0].id : null);
    if (pick) setSelectedId(pick);
  }, [startOpen, projects, selectedId]);

  // Dock the panel into the chat sidebar when it's open: the dock is a flex
  // SIBLING of <main>, so it sits beside the native browser webview rather than
  // under it — a floating card is invisible during a web call.
  const newestDraft = recoveredDrafts[0];
  const showAfter = triage !== null && !newestDraft && state === 'idle';
  const showRecovered = Boolean(newestDraft) && state === 'idle';
  const starting = Boolean(nativeStarting) && state !== 'recording';
  const showPanel = busy || starting || state === 'error' || showAfter || showRecovered;
  const chatDockOpen = useCommandCenter(s => s.chatDockOpen);
  const [dockSlot, setDockSlot] = useState<HTMLElement | null>(null);
  useEffect(() => {
    // The slot outlives the panel by its exit fade, so a docked panel leaves in place.
    if (!chatDockOpen) { setDockSlot(null); return; }
    if (!showPanel) {
      const t = setTimeout(() => setDockSlot(null), duration.exit + 50);
      return () => clearTimeout(t);
    }
    // The dock mounts in the same commit as chatDockOpen flips — look for the
    // slot now and once more on the next tick.
    const find = () => setDockSlot(document.getElementById('meeting-dock-slot'));
    find();
    const t = setTimeout(find, 50);
    return () => clearTimeout(t);
  }, [chatDockOpen, showPanel]);
  const docked = dockSlot !== null;

  const canStartNow = Boolean(selectedId) && (recordMic || systemAudio) && chosenAppState === 'available' && dictationReadiness.status === 'ready';
  const handleStart = useCallback(async () => {
    const project = projects?.find(p => p.id === selectedId);
    // No side, an unavailable app or unready transcription never leaves the popover.
    if (!project || !canStartNow) return;
    write(LAST_PROJECT_KEY, project.id);
    write(LAST_LISTEN_KEY, JSON.stringify({ mic: recordMic, system: systemAudio }));
    setStartOpen(false);
    await start({ projectId: project.id, projectName: project.name });
    // The notepad is the point of the panel — put the cursor in it.
    requestAnimationFrame(() => notepadRef.current?.focus());
  }, [projects, selectedId, start, canStartNow, recordMic, systemAudio]);

  const onButton = () => {
    if (live) {
      // While a meeting is live or paused, the rail row SURFACES the panel
      // (docked in the chat sidebar) instead of ending it.
      useCommandCenter.getState().openChatDock();
      return;
    }
    if (state === 'finishing') return; // saving — let it finish
    if (startOpen) closeStart(); else openStart();
  };

  // Both resolve to whether a note actually landed: `stop`/`retrySave` report
  // failure by returning null and setting `error`.
  const handleStop = async () => (await stop()) !== null;
  const handleRetry = async () => (await retrySave()) !== null;

  const summary = useSummaryLines(triage);
  const title = meetingTitle || autoTitle;
  // "Heard" means since Start or the last Resume: remember the counts when the
  // state returns to recording, and treat a side as heard once its count moved.
  const lastState = useRef(state);
  const baseline = useRef({ near: 0, far: 0 });
  if (lastState.current !== state) {
    if (state === 'recording') baseline.current = { near: nearChunksHeard, far: farChunksHeard };
    lastState.current = state;
  }
  const youHeard = recorder ? Boolean(nativeHeard?.you) : nearChunksHeard > baseline.current.near;
  const themHeard = recorder ? Boolean(nativeHeard?.them) : farChunksHeard > baseline.current.far;
  const hint: LiveHintValue | null = recorder
    ? (draftPersistenceError ? { code: 'save-failing' }
      : live && errorCode === 'pause-resume-failed' ? { code: 'pause-resume-failed' }
      : live && errorCode === 'end-failed' ? { code: 'end-failed' }
      : nativeHint({
        warnings: nativeWarnings ?? [], sides: meetingSidesOf(activeSources) ?? 'mic', paused: state !== 'recording' && state !== 'resuming',
        now: Date.now(), heard: nativeHeard ?? { you: false, them: false, since: Date.now() }, settingName: systemSettingName(true),
      }))
    : interimHint({
      state, sources: activeSources, seconds: elapsedSeconds, near: nearChunksHeard, far: farChunksHeard,
      draftPersistenceError, systemAudioCode: live ? systemAudioErrorCode : null, errorCode: live ? errorCode : null,
    });

  // One shake per failure: a card that merely remounts (the dock opening) stays still.
  const failureSeq = useRef(0);
  const lastWasError = useRef(false);
  if (lastWasError.current !== (state === 'error')) { if (state === 'error') failureSeq.current = ++failureEvents; lastWasError.current = state === 'error'; }

  const settings = () => useCommandCenter.getState().setActivePanel('settings');
  const openLast = () => {
    if (!triage) return;
    const m = triage.meeting;
    openMeeting(m.recordingId, m.noteId, m.projectId);
    dismissTriage();
  };

  /** The surface content for whichever meeting surface is due. */
  const panel: ReactElement | null = (() => {
    if (live) {
      return (
        <PanelFrame docked={docked} label="Meeting in progress">
          <LivePanel
            state={state as 'recording' | 'pausing' | 'paused' | 'stop-unconfirmed' | 'resuming'}
            title={meetingTitle} autoTitle={autoTitle} onTitle={setMeetingTitle}
            elapsed={pausedTimeKnown === false && state !== 'recording' && state !== 'resuming' ? '' : formatElapsed(elapsedSeconds)}
            notes={userNotes} onNotes={setUserNotes} notepadRef={notepadRef}
            sides={meetingSidesOf(activeSources) ?? 'mic'}
            youHeard={youHeard} themHeard={themHeard}
            hint={hint}
            transcript={liveTranscript}
            lines={recorder ? liveLines : undefined}
            levels={recorder && levels ? levels : undefined}
            attendees={attendees} onAddAttendee={addAttendee} onRemoveAttendee={removeAttendee}
            appName={activeSources?.app?.name ?? null}
            canResume={!stopRequested && !draftPersistenceError && !captureRecoveryWriteFailed}
            onEnd={handleStop} onPause={pause} onResume={resume} onDiscard={discard}
          />
        </PanelFrame>
      );
    }
    if (starting) {
      return (
        <PanelFrame docked={docked} label="Starting the meeting">
          <StartingBody title={meetingTitle || autoTitle} />
        </PanelFrame>
      );
    }
    if (state === 'finishing') {
      return (
        <PanelFrame docked={docked} label="Saving the meeting">
          <AfterCardBody meeting={{ title, durationSeconds: elapsedSeconds }} status="finishing" />
        </PanelFrame>
      );
    }
    if (state === 'error') {
      if (hasUnsavedTranscript) {
        return (
          <PanelFrame docked={docked} label="The meeting could not be saved">
            <AfterCardBody
              meeting={{ title: target ? title : 'Meeting', durationSeconds: elapsedSeconds }} status="save-failed"
              onRetry={handleRetry}
              onSaveCopy={unsavedRecovery ? () => download(`meeting-transcript-${unsavedRecovery.recordingId}.json`, unsavedMeetingExportJson(unsavedRecovery)) : undefined}
              onDelete={() => { void discard(); }}
            />
          </PanelFrame>
        );
      }
      if (errorCode === 'meeting-deleted') {
        // Final: the meeting is gone elsewhere. No retry; the words stay as a draft on this Mac.
        return (
          <PanelFrame docked={docked} label="The meeting was deleted">
            <AfterCardBody meeting={{ title: target ? title : 'Meeting', durationSeconds: elapsedSeconds }} status="meeting-deleted" onDismiss={() => { void discard(); }} />
          </PanelFrame>
        );
      }
      if (errorCode === 'nothing-said') {
        // The meeting ran and ended with nothing to write: an after-card outcome, not a failed start.
        return (
          <PanelFrame docked={docked} label="Nothing was said">
            <AfterCardBody meeting={{ title, durationSeconds: elapsedSeconds }} status="nothing-said" onDismiss={() => { void discard(); }} />
          </PanelFrame>
        );
      }
      // The B12 card stays when Write notes fails to save: it is still the card of a meeting that stopped by itself.
      const keptCard = (errorCode === 'recorder-failed' || (stoppedCardRef.current && errorCode === 'recovered-save-failed')) && Boolean(draftKept) && Boolean(newestDraft);
      stoppedCardRef.current = keptCard;
      const failure = startFailureCopy(keptCard ? 'recorder-failed' : errorCode, elapsedSeconds, Boolean(draftKept), recorder, formatElapsed(elapsedSeconds));
      const savedNotice = keptCard && errorCode === 'recovered-save-failed' ? recoveredNotice(errorCode) : null;
      const writeFromKept = keptCard && failure.stopped;
      return (
        <PanelFrame docked={docked} label={failure.title}>
          <CouldNotStartBody
            title={failure.title} body={savedNotice ? `${failure.body} ${savedNotice}` : failure.body} shakeKey={`failure-${failureSeq.current}`}
            // A meeting that stopped by itself keeps its words: Try again would discard them.
            onTryAgain={failure.stopped ? undefined : () => { void discard(); openStart(); }}
            onDismiss={discard}
            primary={writeFromKept ? { label: 'Write notes', onClick: async () => {
              // One save at a time: a second click while it is out sends nothing (the same guard as the recovered card).
              if (!newestDraft || recovering || writingRef.current) return;
              writingRef.current = true;
              setRecovering(newestDraft.startedAt);
              const saved = await recoverDraft(newestDraft);
              writingRef.current = false;
              setRecovering(null);
              if (saved !== null) discard();
            } } : undefined}
            secondary={writeFromKept ? { label: 'Start again', onClick: () => { discard(); openStart(); } } : undefined}
          />
        </PanelFrame>
      );
    }
    if (showRecovered && newestDraft) {
      const name = newestDraft.meetingTitle || newestDraft.title || meetingNoteTitle(new Date(newestDraft.startedAt));
      return (
        <PanelFrame docked={docked} label="A meeting ended before it was saved">
          <RecoveredMeetingCardBody
            title={name} summary={recoveredSummary(newestDraft)} index={1} count={recoveredDrafts.length}
            saving={recovering === newestDraft.startedAt} notice={recoveredNotice(errorCode)}
            onSave={async () => { setRecovering(newestDraft.startedAt); const saved = await recoverDraft(newestDraft); setRecovering(null); return saved !== null; }}
            onSaveCopy={() => download(`meeting-draft-${newestDraft.startedAt.replace(/[:.]/g, '-')}.json`, meetingDraftExportJson(newestDraft))}
            onDelete={() => dismissDraft(newestDraft)}
          />
        </PanelFrame>
      );
    }
    if (showAfter && triage) {
      let status = afterStatusOf(triage);
      // "Ready" is shown only once the notes were read back; nothing in them is
      // "nothing was said", and an unreadable service says only "Saved.".
      if (status === 'ready') status = summary.state === 'loading' ? 'writing' : summary.state === 'failed' ? 'unknown' : summary.lines.length === 0 ? 'empty' : 'ready';
      const cards = triage.receipt?.cardIds.length;
      return (
        <PanelFrame docked={docked} label={status === 'ready' ? 'Notes are ready' : 'Your notes'} role={status === 'ready' ? 'status' : 'group'}>
          <AfterCardBody
            meeting={{ title: triage.meeting.title || 'Meeting', durationSeconds: triage.meeting.durationSeconds }}
            status={status} lines={summary.lines} todoCount={cards} notice={backfillNotice(triage.meeting.backfill)}
            onOpen={openLast} onRetry={retryTriage} onCheckAgain={refreshTriage} onDismiss={dismissTriage} onChooseModel={settings}
          />
        </PanelFrame>
      );
    }
    return null;
  })();

  const recording = state === 'recording';
  const paused = state === 'paused' || state === 'pausing' || state === 'stop-unconfirmed' || state === 'resuming';
  const frame = useExitFrame(panel);
  return (
    <>
      {/* The rail's Record row. Neutral in every state: the only red is the 8px
          dot on the icon while a meeting is running (nothing pulses). The accent
          fill marks the row only while its Start popover is open. Mirrors
          SidebarRow; it declares NO inline transition, so it snaps with the
          rail like every other nav row. */}
      <Tooltip content={recordButtonTooltip(state)} placement="right">
        <Button size="legacy"
          ref={recordRef}
          colors={colors}
          variant="bare"
          onClick={onButton}
          aria-label="Record meeting"
          aria-haspopup="dialog"
          aria-expanded={startOpen}
          style={{
            '--pa-btn-bg': startOpen ? colors.cyanSoft : 'transparent',
            '--pa-btn-fg': startOpen ? colors.accentText : colors.textMuted,
            '--pa-btn-border': startOpen ? colors.borderHi : 'transparent',
            '--pa-btn-bg-hover': startOpen ? colors.cyanSoft : colors.borderHi,
            '--pa-btn-border-hover': startOpen ? colors.borderHi : 'transparent',
            '--pa-btn-fg-hover': colors.accentText,
            '--pa-btn-bg-active': startOpen ? colors.cyanSoft : colors.borderHi,
            '--pa-btn-pad': open ? `0 ${space.xl}px` : '0',
            '--pa-btn-radius': `${shape.selection}px`,
            '--pa-btn-weight': busy ? 600 : 500,
            width: open ? `calc(100% - ${space.xxl}px)` : 40,
            height: 40,
            gap: space.xl,
            justifyContent: open ? 'flex-start' : 'center',
            // EXACTLY the rule `SidebarRow` uses: one rule keeps four rows in step.
            margin: open ? `0 ${space.md}px` : '0 auto',
            cursor: state === 'finishing' ? 'default' : 'pointer',
            fontFamily: font.body, fontSize: textSize.small,
            textAlign: 'left',
          } as CSSProperties}
        >
          <span style={{ display: 'inline-flex', flexShrink: 0, position: 'relative' }}>
            <FiMic size={18} />
            {(recording || paused) && (
              <span aria-hidden data-rec-dot="" style={{
                position: 'absolute', top: -2, right: -3, width: 8, height: 8, borderRadius: radius.pill,
                background: recording ? colors.dangerStrong : colors.textMutedOnGlass,
              }} />
            )}
          </span>
          {open && (
            <span style={{ whiteSpace: 'nowrap' }}>
              {recording ? `Recording ${formatElapsed(elapsedSeconds)}`
                : paused ? (pausedTimeKnown === false ? 'Paused' : `Paused ${formatElapsed(elapsedSeconds)}`)
                : state === 'finishing' ? 'Saving…' : 'Record'}
            </span>
          )}
        </Button>
      </Tooltip>

      <MeetingStartPopover
        anchorRef={popoverAnchor} placement={popoverPlacement} open={startOpen}
        localOnly={localOnly} localOnlyError={localOnlyError} localOnlySaving={localOnlySaving} onLocalOnly={changeLocalOnly} onClose={closeStart}
        projects={projects ? projects.map(p => ({ id: p.id, name: p.name })) : null}
        projectsState={projectsState} onRetryProjects={loadProjects}
        onNewProject={() => { closeStart(); navigateToTool('projects'); }}
        projectId={selectedId} onProjectId={setSelectedId}
        readiness={dictationReadiness.status === 'ready' ? 'ready' : dictationReadiness.status === 'checking' ? 'checking' : 'unavailable'}
        onSetUp={() => { void dictationReadiness.retry(); settings(); }}
        canHearOtherSide={canCaptureSystem}
        listenYou={recordMic} listenThem={systemAudio && canCaptureSystem}
        onListen={(you, them) => { setRecordMic(you); setSystemAudio(them); }}
        apps={captureApps} app={chosenApp} appProblem={appProblem} onApp={setSystemAudioApp}
        title={meetingTitle} onTitle={setMeetingTitle} autoTitle={autoTitle}
        attendees={attendees} onAddAttendee={addAttendee} onRemoveAttendee={removeAttendee}
        onStart={handleStart}
      />

      {frame && createPortal(frame, dockSlot ?? document.body)}
    </>
  );
}
