import { useAppNavigationRequests, consumeNavigationRequest } from '../../lib/appNavigationRequests';
/**
 * MeetingRecorder — the sidebar Meetings row and the surfaces it drives
 * (spec docs/design/MEETINGS_EXPERIENCE_DESIGN_2026-11-18.md §4a-4c, plus the
 * library that used to be a second rail row under Record):
 *
 *  Start        a popover beside the row (MeetingStartPopover): project
 *               pre-filled, one Start, Options for title / people / sides,
 *               and "All meetings" into the library.
 *  In the call  a fixed-size panel (LivePanel) — floating, or docked in the chat
 *               column when the dock is open (the in-app browser paints over
 *               anything that floats).
 *  Just after   the same panel becomes a card (AfterCard) that follows the
 *               write-up; the app does not navigate and no toast is shown.
 *  Library      expanded-rail list control, Start's "All meetings", or
 *               right-click on the row — same Meetings panel as before.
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

import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type CSSProperties, type ReactElement } from 'react';
import { createPortal } from 'react-dom';
import { useCommandCenter, navigateToTool } from '../../lib/store';
import { api, apiFetch, apiFetchOptional, type MeetingTriageReceipt } from '../../lib/api';
import { duration, font, metrics, radius, shape, space, textSize, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import {
  useMeetingDictation, formatElapsed, appAvailability, meetingNoteTitle, meetingSidesOf,
  type MeetingDictationState, type MeetingDraft, type MeetingFailureCode, type MeetingTriageView, type RecordingSources,
} from '../../hooks/useMeetingDictation';
import type { SystemAudioApp } from '../../lib/systemAudio';
import { FiList, FiMic } from 'react-icons/fi';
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
import { SurfaceSignal } from '../common/SurfaceSignal';
import { feedActivity, useSurfaceMotion } from '../common/useSurfaceMotion';

const isMeetingActivity = (t: { source: string }) => t.source === 'meetings';
let meetingSeq = 0;

/**
 * Tell the motion layer when a meeting really starts or stops recording. The
 * first snapshot (idle or already recording on mount) is a silent baseline;
 * only a later idle -> live edge is a start, and only a terminal state
 * (saving / idle) after live is a confirmed stop.
 */
function useMeetingActivity(live: boolean, state: string) {
  const was = useRef<boolean | null>(null);
  const idRef = useRef(`meeting-${meetingSeq}`);
  useEffect(() => {
    if (live && was.current === false) { meetingSeq += 1; idRef.current = `meeting-${meetingSeq}`; }
    const id = idRef.current;
    const finished = !live && was.current === true && (state === 'finishing' || state === 'idle');
    feedActivity({ source: 'meetings', entities: live ? [{ id, revision: 'live' }] : [], ok: true, terminalIds: finished ? [id] : undefined });
    was.current = live;
  }, [live, state]);
}
import { RecoveredMeetingCardBody, recoveredSummary } from './RecoveredMeetingCard';
import { openMeeting } from './openMeeting';
import { anchorFromRect, onNewMeeting, type NewMeetingAnchor } from '../meetings/newMeeting';
import { meetingSoundBlocked, subscribeMeetingSound } from '../../lib/meetingRecorder';
import { panelVisibleFor, prefillForEvent, prefillForOffer, type StartPrefill } from '../../lib/callDecider';
import { useCallDecision, useCallOfferStore } from '../../lib/callOfferStore';
import { FadePresence, useLastValue } from './CallOfferSurfaces';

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
export function recordButtonTooltip(state: MeetingDictationState, hint?: { dot?: string | null; event?: string | null }): string {
  if (state === 'idle' || state === 'error') {
    if (hint?.dot) return `${hint.dot} Take notes?`;
    if (hint?.event) return `${hint.event}. Start a meeting`;
  }
  if (state === 'recording' || state === 'pausing' || state === 'paused' || state === 'stop-unconfirmed' || state === 'resuming') return 'Show the meeting';
  if (state === 'finishing') return 'Saving the meeting…';
  return 'Start a meeting';
}

/** The rail control's accessible name: the visible state text first (WCAG 2.5.3,
 *  so "click Recording" works), then what pressing it does right now. Pure; tested. */
export function recordRailLabel(state: MeetingDictationState, stateText: string | null, hint?: { dot?: string | null; event?: string | null }): string {
  if (state === 'finishing') return 'Saving… The meeting is being saved';
  const action = recordButtonTooltip(state, hint);
  return stateText ? `${stateText}. ${action}` : action;
}

/** "2:00 PM": the event's start in the owner's own clock. */
export function eventTime(ms: number): string {
  try { return new Date(ms).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }); } catch { return ''; }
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
  const { colors, reduceMotion } = useTheme();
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
    setPrefill(null);
    // Only when no meeting is in hand: a paused or live meeting's title and
    // people belong to IT, not to this popover session.
    if (stateRef.current === 'idle' || stateRef.current === 'error') clearMeetingFields();
  }, [clearMeetingFields]);

  const live = LIVE_STATES.includes(state);
  const busy = live || state === 'finishing';
  /** Open Start beside the Record row, or beside `anchor` when a caller names one. */
  // What a call offer or a calendar event put in Start (design 3.8); null for a plain Start.
  const [prefill, setPrefill] = useState<StartPrefill | null>(null);
  const prefillRef = useRef<StartPrefill | null>(null);
  prefillRef.current = prefill;
  const openStart = useCallback((anchor?: NewMeetingAnchor, withPrefill: StartPrefill | null = null) => {
    popoverAnchor.current = anchor instanceof HTMLElement ? anchor : anchor ? anchorFromRect(anchor) : recordRef.current;
    // Beside the rail row; under any other element (the library's button, the offer's own button).
    setPopoverPlacement(anchor ? 'bottom-end' : 'right-end');
    setPrefill(withPrefill);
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

  // `Take notes` on an offer (in the Browser's strip or the rail block): open Start with the call in it.
  // Detection never starts anything; with a meeting in hand the panel is surfaced instead.
  const callRequest = useCallOfferStore(s => s.request);
  useEffect(() => {
    if (!callRequest) return;
    if (liveRef.current) useCommandCenter.getState().openChatDock();
    else if (!finishingRef.current) openStart(callRequest.anchor ?? undefined, callRequest.prefill);
    useCallOfferStore.getState().consumeRequest(callRequest.seq);
  }, [callRequest, openStart]);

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
    if (prefillRef.current?.detected) {
      // A detected call has two sides, heard through everything this Mac plays; the owner can change it in Options.
      setRecordMic(true); setSystemAudioApp(null); if (canCaptureSystem) setSystemAudio(true);
    } else if (stored) {
      try { const l = JSON.parse(stored) as { mic?: boolean; system?: boolean }; if (typeof l.mic === 'boolean') setRecordMic(l.mic); if (typeof l.system === 'boolean') setSystemAudio(l.system); } catch { /* ignore */ }
    } else if (canCaptureSystem) setSystemAudio(true); // first time: both sides where this Mac can
  }, [startOpen, loadProjects, canCaptureSystem, setRecordMic, setSystemAudio, setSystemAudioApp]);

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

  // The title and people from the call's calendar event, or the tab's cleaned title. Applied once per
  // opening; closing without starting forgets them (closeStart).
  const appliedPrefill = useRef<StartPrefill | null>(null);
  useEffect(() => {
    if (!startOpen || !prefill || appliedPrefill.current === prefill) return;
    appliedPrefill.current = prefill;
    clearMeetingFields();
    if (prefill.title) setMeetingTitle(prefill.title);
    for (const p of prefill.people) addAttendee({ displayName: p.displayName, email: p.email });
  }, [startOpen, prefill, clearMeetingFields, setMeetingTitle, addAttendee]);
  useEffect(() => { if (!startOpen) appliedPrefill.current = null; }, [startOpen]);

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

  // Tell the Decider what the recorder is doing: no offer while a meeting exists, and where the live
  // panel can be read (a floating one sits under the in-app browser). The own-sound gate counts too.
  const browserOnScreen = useCallOfferStore(s => s.state.env.buildVisible);
  const meetingExists = state !== 'idle' && state !== 'error';
  const panelOn = panelVisibleFor({ live, docked, browserOnScreen, documentVisible: typeof document === 'undefined' || document.visibilityState !== 'hidden' });
  // The own-sound gate is followed, not just read: it closes the moment any window's recorder starts.
  const soundBlocked = useSyncExternalStore(subscribeMeetingSound, meetingSoundBlocked, () => false);
  useEffect(() => {
    useCallOfferStore.getState().patchEnv({ recorderIdle: !meetingExists && !soundBlocked, panelVisible: panelOn });
  }, [meetingExists, soundBlocked, panelOn]);
  useEffect(() => { useCallOfferStore.getState().patchEnv({ startOpen }); }, [startOpen]);
  // A finished or failed meeting forgets its call.
  const wasBusy = useRef(false);
  useEffect(() => {
    if (meetingExists) { wasBusy.current = true; return; }
    if (wasBusy.current || state === 'error') { wasBusy.current = false; useCallOfferStore.getState().dispatch({ type: 'unbind' }); }
  }, [meetingExists, state]);

  const canStartNow = Boolean(selectedId) && (recordMic || systemAudio) && chosenAppState === 'available' && dictationReadiness.status === 'ready';
  const handleStart = useCallback(async () => {
    const project = projects?.find(p => p.id === selectedId);
    // No side, an unavailable app or unready transcription never leaves the popover.
    if (!project || !canStartNow) return;
    write(LAST_PROJECT_KEY, project.id);
    // A detected call's two sides are this meeting's choice, not the owner's standing one.
    if (!prefillRef.current?.detected) write(LAST_LISTEN_KEY, JSON.stringify({ mic: recordMic, system: systemAudio }));
    // The meeting is bound to the call it was offered for, or to the call heard in the last 6 seconds.
    const calls = useCallOfferStore.getState();
    const binding = prefillRef.current?.binding ?? null;
    calls.dispatch(binding ? { type: 'bind', binding } : { type: 'bindRecent' });
    setStartOpen(false);
    setPrefill(null);
    // The in-app browser covers a floating panel: a call in a tab is taken notes on in the docked panel.
    if (binding?.kind === 'tab' || useCallOfferStore.getState().state.binding?.kind === 'tab') useCommandCenter.getState().openChatDock();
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
    if (startOpen) { closeStart(); return; }
    // The rail dot, or the calendar's line, opens Start with what it knows; a plain Record opens it empty.
    const d = useCallOfferStore.getState().decision;
    if (d.surface === 'rail-dot' && d.offer) openStart(undefined, prefillForOffer(d.offer));
    else if (d.calendarLine && !d.offer) openStart(undefined, prefillForEvent(d.calendarLine.event));
    else openStart();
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

  // Call detection's two lines (design 4d). The countdown outranks everything (it must never run
  // unseen); "the call looks over" sits below the failing-recording lines.
  const call = useCallDecision();
  const calLine = useLastValue(call.calendarLine);
  const keep = () => useCallOfferStore.getState().dispatch({ type: 'keep' });
  // Hint table rows 1 to 3 (cannot hear the other side, cannot hear you, no safety copy) and the other lines that say the
  // recording itself is at risk outrank "the call looks over"; rows 4 to 8 (soft, self-clearing) sit below it.
  const failing = hint && ['no-system-audio', 'no-mic', 'save-failing', 'stop-unconfirmed', 'pause-resume-failed', 'end-failed', 'other-side-lost', 'audio-not-saved', 'transcription-unavailable'].includes(hint.code);
  const shownHint: LiveHintValue | null = call.hint?.code === 'tab-closed'
    ? { code: 'tab-closed', detail: String(call.hint.seconds ?? 8), action: { label: 'Keep recording', onClick: keep } }
    : failing ? hint : call.hint?.code === 'call-over' ? { code: 'call-over' } : hint;
  // The countdown reached zero while its line was on screen: end the meeting as End meeting would.
  const handleStopRef = useRef<() => Promise<boolean>>(async () => false);
  useEffect(() => {
    if (!call.endMeeting) return;
    useCallOfferStore.getState().endIssued();
    void handleStopRef.current();
  }, [call.endMeeting]);
  handleStopRef.current = handleStop;
  const boundHost = useCallOfferStore(s => (s.state.binding?.kind === 'tab' ? s.state.binding.host : null));

  // One shake per failure: a card that merely remounts (the dock opening) stays still.
  const failureSeq = useRef(0);
  const lastWasError = useRef(false);
  if (lastWasError.current !== (state === 'error')) { if (state === 'error') failureSeq.current = ++failureEvents; lastWasError.current = state === 'error'; }

  const settings = () => useCommandCenter.getState().setActivePanel('settings');
  const meetingsOpen = useCommandCenter(s => s.activePanel === 'meetings');
  const openLibrary = useCallback(() => {
    closeStart();
    // Always the list: from a meeting's page it returns to the library, and it
    // never toggles the owner away to chat.
    const cc = useCommandCenter.getState();
    cc.closeMeeting();
    cc.setActivePanel('meetings');
  }, [closeStart]);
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
        <PanelFrame docked={docked} label="Meeting in progress" signal>
          <LivePanel
            state={state as 'recording' | 'pausing' | 'paused' | 'stop-unconfirmed' | 'resuming'}
            title={meetingTitle} autoTitle={autoTitle} onTitle={setMeetingTitle}
            elapsed={pausedTimeKnown === false && state !== 'recording' && state !== 'resuming' ? '' : formatElapsed(elapsedSeconds)}
            notes={userNotes} onNotes={setUserNotes} notepadRef={notepadRef}
            sides={meetingSidesOf(activeSources) ?? 'mic'}
            youHeard={youHeard} themHeard={themHeard}
            hint={shownHint}
            transcript={liveTranscript}
            lines={recorder ? liveLines : undefined}
            levels={recorder && levels ? levels : undefined}
            attendees={attendees} onAddAttendee={addAttendee} onRemoveAttendee={removeAttendee}
            appName={activeSources?.app?.name ?? null}
            callLabel={boundHost}
            canResume={!stopRequested && !draftPersistenceError && !captureRecoveryWriteFailed}
            onEnd={handleStop} onOpenLibrary={openLibrary} onPause={pause} onResume={resume} onDiscard={discard}
          />
        </PanelFrame>
      );
    }
    if (starting) {
      return (
        <PanelFrame docked={docked} label="Starting the meeting">
          <StartingBody meetingTitle={meetingTitle || autoTitle} />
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
  const railActive = startOpen || meetingsOpen;
  useMeetingActivity(live, state);
  const railSignal = useSurfaceMotion('meeting-rail', isMeetingActivity);
  // What the row says about the meeting; the accessible name leads with the same words.
  const railText = recording ? `Recording ${formatElapsed(elapsedSeconds)}`
    : paused ? (pausedTimeKnown === false ? 'Paused' : `Paused ${formatElapsed(elapsedSeconds)}`)
    : state === 'finishing' ? 'Saving…' : open ? 'Meetings' : null;
  const railHint = { dot: call.surface === 'rail-dot' && call.offer ? call.offer.line1 + '.' : null, event: call.calendarLine ? `${call.calendarLine.event.title}, ${eventTime(call.calendarLine.event.startMs)}` : null };
  const frame = useExitFrame(panel);
  // Collapsed, the rail shows only the mic cell; the library is a link inside Start (idle)
  // or an item in the live panel's menu. Expanded, the visible list button is beside the row.
  const startFromCollapsedRail = !open && popoverPlacement === 'right-end';
  // The mic cell wears the selected fill for Start, and for the library when the rail has no list button.
  // Collapsed, the mic cell stands in for the library, so it is the current page while the library is open and Start is not.
  const libraryIsPage = !open && meetingsOpen && !startOpen;
  const micSelected = startOpen || (meetingsOpen && !open);
  return (
    <>
      {/* One Meetings control: the mic row starts, shows or surfaces the meeting.
          Expanded, a list control beside it is the library (the only aria-current).
          Collapsed there is only the mic cell: the library is a link in Start, an
          item in the live panel's menu, or a right-click. The mic row is neutral
          (the only red is the 8px dot on the mic while a meeting runs) and wears
          the accent fill while Start is open, or the library is open in the
          collapsed rail. */}
      <div
        ref={railSignal as (el: HTMLDivElement | null) => void}
        data-testid="meetings-rail"
        className="pa-meetings-rail"
        style={{
          display: 'flex', alignItems: 'center', gap: open ? space.xs : 0,
          width: open ? `calc(100% - ${space.xxl}px)` : 40,
          margin: open ? `0 ${space.md}px` : '0 auto',
          position: 'relative',
        }}
      >
        <SurfaceSignal radius={`${shape.selection}px`} />
        <span
          aria-hidden
          style={{
            position: 'absolute', left: -8, top: '50%',
            width: 3, height: 18, marginTop: -9,
            borderRadius: shape.mark, background: colors.cyan,
            opacity: railActive ? 1 : 0,
            transform: railActive ? 'scaleY(1)' : 'scaleY(0)',
            // Same grow-from-centre as SidebarRow's mark.
            transition: reduceMotion ? 'none' : `${transition('selection', 'transform')}, ${transition('hover', 'opacity')}`,
            pointerEvents: 'none',
          }}
        />
        <Tooltip content={recordButtonTooltip(state, railHint)} placement="right">
          <Button
            ref={recordRef}
            colors={colors}
            variant="bare"
            size="regular"
            className="pa-rail-row"
            data-testid="meetings-rail-button"
            onClick={onButton}
            onContextMenu={e => { e.preventDefault(); openLibrary(); }}
            aria-label={recordRailLabel(state, railText ?? (libraryIsPage ? 'Meetings' : null), railHint)}
            aria-haspopup="dialog"
            aria-expanded={startOpen}
            aria-current={libraryIsPage ? 'page' : undefined}
            style={{
              '--pa-btn-bg': micSelected ? colors.cyanSoft : 'transparent',
              '--pa-btn-fg': micSelected ? colors.accentText : colors.textMuted,
              '--pa-btn-border': micSelected ? colors.borderHi : 'transparent',
              '--pa-btn-bg-hover': micSelected ? colors.cyanSoft : colors.fillHover,
              '--pa-btn-border-hover': micSelected ? colors.borderHi : 'transparent',
              '--pa-btn-fg-hover': colors.accentText,
              '--pa-btn-bg-active': micSelected ? colors.cyanSoft : colors.fillActive,
              '--pa-btn-pad': open ? `0 ${space.xl}px` : '0',
              '--pa-btn-radius': `${shape.selection}px`,
              '--pa-btn-weight': busy || micSelected ? 600 : 500,
              flex: open ? 1 : undefined,
              minWidth: 0,
              width: open ? undefined : 40,
              height: metrics.row.sidebarLarge,
              gap: space.xl,
              justifyContent: open ? 'flex-start' : 'center',
              cursor: state === 'finishing' ? 'default' : 'pointer',
              fontFamily: font.body, fontSize: textSize.small,
              textAlign: 'left',
            } as CSSProperties}
          >
            <span className="pa-rail-glyph" style={{ display: 'inline-flex', flexShrink: 0, position: 'relative' }}>
              <FiMic size={18} />
              <FadePresence show={call.surface === 'rail-dot' && !recording && !paused}>
                <span aria-hidden data-call-dot="" style={{ position: 'absolute', top: -2, right: -3, width: 6, height: 6, borderRadius: radius.pill, background: colors.cyan }} />
              </FadePresence>
              {(recording || paused) && (
                <span aria-hidden data-rec-dot="" data-live-dot style={{
                  position: 'absolute', top: -2, right: -3, width: 8, height: 8, borderRadius: radius.pill,
                  background: recording ? colors.dangerStrong : colors.textMutedOnGlass,
                }} />
              )}
            </span>
            {open && (
              <span style={{ display: 'flex', flexDirection: 'column', minWidth: 0, textAlign: 'left', lineHeight: 1.2 }}>
                <span data-live-state style={{ whiteSpace: 'nowrap' }}>{railText}</span>
                {/* The calendar's quiet line (design 3.5): a meeting with a call link, 2 minutes before to 10 after. */}
                <FadePresence show={Boolean(call.calendarLine) && !recording && !paused && state !== 'finishing'}>
                  <span data-calendar-line="" style={{ display: 'flex', minWidth: 0, marginRight: -space.xl, fontSize: textSize.micro, fontWeight: 400, color: colors.textMuted, whiteSpace: 'nowrap' }}>
                    {/* The time is the part that matters: the title gives way first. It may run into the row's right padding. */}
                    <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0 }}>{calLine?.event.title}</span>
                    <span style={{ flexShrink: 0 }}>, {calLine ? eventTime(calLine.event.startMs) : ''}</span>
                  </span>
                </FadePresence>
              </span>
            )}
          </Button>
        </Tooltip>
        {open && (
          <Tooltip content="All meetings" placement="right">
            <Button
              colors={colors}
              variant="bare"
              size="regular"
              data-testid="meetings-library-rail"
              aria-label="All meetings"
              aria-current={meetingsOpen ? 'page' : undefined}
              onClick={openLibrary}
              style={{
                '--pa-btn-bg': meetingsOpen ? colors.cyanSoft : 'transparent',
                '--pa-btn-fg': meetingsOpen ? colors.accentText : colors.textMuted,
                '--pa-btn-border': 'transparent',
                '--pa-btn-bg-hover': meetingsOpen ? colors.cyanSoft : colors.fillHover,
                '--pa-btn-fg-hover': colors.accentText,
                '--pa-btn-bg-active': meetingsOpen ? colors.cyanSoft : colors.fillActive,
                '--pa-btn-pad': '0',
                '--pa-btn-radius': `${shape.selection}px`,
                width: 32, height: metrics.row.sidebarLarge, flexShrink: 0,
                justifyContent: 'center',
              } as CSSProperties}
            >
              <FiList size={16} />
            </Button>
          </Tooltip>
        )}
      </div>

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
        heading={prefill ? { title: prefill.heading, sub: prefill.sub } : null}
        attendees={attendees} onAddAttendee={addAttendee} onRemoveAttendee={removeAttendee}
        onStart={handleStart}
        onOpenLibrary={startFromCollapsedRail ? openLibrary : undefined}
      />

      {frame && createPortal(frame, dockSlot ?? document.body)}
    </>
  );
}
