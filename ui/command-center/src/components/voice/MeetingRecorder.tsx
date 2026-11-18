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

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { createPortal } from 'react-dom';
import { useCommandCenter, navigateToTool } from '../../lib/store';
import { api, apiFetch, type MeetingTriageReceipt } from '../../lib/api';
import { font, radius, shape, space, textSize, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import {
  useMeetingDictation, formatElapsed, appAvailability, meetingNoteTitle, meetingSidesOf,
  type MeetingDictationState, type MeetingDraft, type MeetingTriageView, type RecordingSources,
} from '../../hooks/useMeetingDictation';
import type { SystemAudioApp } from '../../lib/systemAudio';
import { FiMic } from 'react-icons/fi';
import { Button } from '../common/Button';
import { Tooltip } from '../common/Tooltip';
import type { Project } from '../projects/types';
import { AfterCardBody, type AfterStatus } from './AfterCard';
import { type LiveHintValue } from './LiveHint';
import { CouldNotStartBody, LivePanel } from './LivePanel';
import { MeetingStartPopover } from './MeetingStartPopover';
import { PanelFrame } from './PanelFrame';
import { RecoveredMeetingCardBody, recoveredSummary } from './RecoveredMeetingCard';
import { openMeeting } from './openMeeting';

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
 * The hint line the recorder can truly justify today. No words from a side is a
 * useful nudge, not proof of silence: transcription may still be pending, so the
 * line says "yet" and clears itself when words arrive. First match wins.
 * Pure; tested.
 */
export function interimHint(o: {
  state: MeetingDictationState; sources: RecordingSources | null; seconds: number; near: number; far: number;
  draftPersistenceError: string | null; audioError: string | null;
}): LiveHintValue | null {
  if (o.state === 'stop-unconfirmed') return { code: 'stop-unconfirmed' };
  if (o.draftPersistenceError) return { code: 'save-failing' };
  if (o.audioError) return { code: 'audio-error', detail: o.audioError };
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

export function MeetingRecorder({ open }: { open: boolean }) {
  const { colors } = useTheme();
  const {
    state, error, elapsedSeconds, target, hasUnsavedTranscript, unsavedRecovery, stopRequested, dictationReadiness,
    start, pause, resume, stop, retrySave, discard,
    systemAudio, setSystemAudio, recordMic, setRecordMic, systemAudioApp, setSystemAudioApp, systemAudioError, systemAudioAvailable, listSystemAudioApps, activeSources,
    farChunksHeard, nearChunksHeard, liveTranscript,
    recoveredDrafts, recoverDraft, dismissDraft, draftPersistenceError, captureRecoveryWriteFailed,
    userNotes, setUserNotes,
    meetingTitle, setMeetingTitle, attendees, addAttendee, removeAttendee, clearMeetingFields,
    triage, retryTriage, refreshTriage, dismissTriage,
  } = useMeetingDictation();
  const [recovering, setRecovering] = useState<string | null>(null);
  // Whether this build carries the capture helper at all. Checked rather than
  // assumed so the other side is never offered where it cannot work.
  const [canCaptureSystem, setCanCaptureSystem] = useState(false);
  useEffect(() => { void systemAudioAvailable().then(setCanCaptureSystem); }, [systemAudioAvailable]);

  const recordRef = useRef<HTMLButtonElement>(null);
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
  const recordOpenRequest = useAppNavigationRequests(s => s.recordOpen);
  useEffect(() => {
    if (!recordOpenRequest) return;
    // Match the rail's navigation behavior. Never call start/stop or acquire media.
    if (live) useCommandCenter.getState().openChatDock();
    else if (state !== 'finishing') setStartOpen(true);
    consumeNavigationRequest('recordOpen', recordOpenRequest);
  }, [recordOpenRequest, state, live]);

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
  const showPanel = busy || state === 'error' || showAfter || showRecovered;
  const chatDockOpen = useCommandCenter(s => s.chatDockOpen);
  const [dockSlot, setDockSlot] = useState<HTMLElement | null>(null);
  useEffect(() => {
    if (!(chatDockOpen && showPanel)) { setDockSlot(null); return; }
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
    if (startOpen) closeStart(); else setStartOpen(true);
  };

  // Both resolve to whether a note actually landed: `stop`/`retrySave` report
  // failure by returning null and setting `error`.
  const handleStop = async () => (await stop()) !== null;
  const handleRetry = async () => (await retrySave()) !== null;

  const summary = useSummaryLines(triage);
  const title = meetingTitle || autoTitle;
  const hint = interimHint({
    state, sources: activeSources, seconds: elapsedSeconds, near: nearChunksHeard, far: farChunksHeard,
    draftPersistenceError, audioError: live ? (systemAudioError ?? error) : null,
  });

  const settings = () => useCommandCenter.getState().setActivePanel('settings');
  const openLast = () => {
    if (!triage) return;
    const m = triage.meeting;
    openMeeting(m.recordingId, m.noteId, m.projectId);
    dismissTriage();
  };

  const startFailureBody = /microphone|permission|denied|not allowed/i.test(error ?? '')
    ? 'Permagent cannot use the microphone. Allow it in System Settings, Privacy & Security, Microphone.'
    : (error || 'Something stopped the meeting from starting.');

  /** The surface content for whichever meeting surface is due. */
  const panel = (() => {
    if (live) {
      return (
        <PanelFrame docked={docked} label="Meeting in progress">
          <LivePanel
            state={state as 'recording' | 'pausing' | 'paused' | 'stop-unconfirmed' | 'resuming'}
            title={meetingTitle} autoTitle={autoTitle} onTitle={setMeetingTitle}
            elapsed={formatElapsed(elapsedSeconds)}
            notes={userNotes} onNotes={setUserNotes} notepadRef={notepadRef}
            sides={meetingSidesOf(activeSources) ?? 'mic'}
            youHeard={nearChunksHeard > 0} themHeard={farChunksHeard > 0}
            hint={hint}
            transcript={liveTranscript}
            attendees={attendees} onAddAttendee={addAttendee} onRemoveAttendee={removeAttendee}
            appName={activeSources?.app?.name ?? null}
            canResume={!stopRequested && !draftPersistenceError && !captureRecoveryWriteFailed}
            onEnd={handleStop} onPause={pause} onResume={resume} onDiscard={discard}
          />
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
      return (
        <PanelFrame docked={docked} label={hasUnsavedTranscript ? 'The meeting could not be saved' : 'Could not start the meeting'}>
          {hasUnsavedTranscript ? (
            <AfterCardBody
              meeting={{ title: target ? title : 'Meeting', durationSeconds: elapsedSeconds }} status="save-failed"
              onRetry={handleRetry}
              onSaveCopy={unsavedRecovery ? () => download(`meeting-transcript-${unsavedRecovery.recordingId}.json`, unsavedMeetingExportJson(unsavedRecovery)) : undefined}
              onDelete={() => { void discard(); }}
            />
          ) : (
            <CouldNotStartBody
              body={startFailureBody}
              onTryAgain={() => { void discard(); setStartOpen(true); }}
              onOpenSettings={/microphone/i.test(startFailureBody) ? () => { window.open('x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone'); } : undefined}
              onDismiss={discard}
            />
          )}
        </PanelFrame>
      );
    }
    if (showRecovered && newestDraft) {
      const name = newestDraft.meetingTitle || newestDraft.title || meetingNoteTitle(new Date(newestDraft.startedAt));
      return (
        <PanelFrame docked={docked} label="A meeting ended before it was saved">
          <RecoveredMeetingCardBody
            title={name} summary={recoveredSummary(newestDraft)} index={1} count={recoveredDrafts.length}
            saving={recovering === newestDraft.startedAt} error={error}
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
            status={status} lines={summary.lines} todoCount={cards}
            onOpen={openLast} onRetry={retryTriage} onCheckAgain={refreshTriage} onDismiss={dismissTriage} onChooseModel={settings}
          />
        </PanelFrame>
      );
    }
    return null;
  })();

  const recording = state === 'recording';
  return (
    <>
      {/* The rail's Record row. Red text while recording (a static dot — nothing
          pulses). Mirrors SidebarRow styling; it declares NO inline transition,
          so it snaps with the rail like every other nav row. */}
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
            '--pa-btn-bg': recording ? alpha(colors.danger, 0.141) : busy || startOpen ? colors.cyanSoft : 'transparent',
            '--pa-btn-fg': recording ? colors.danger : busy || startOpen ? colors.accentText : colors.textMuted,
            '--pa-btn-border': recording ? colors.danger : busy || startOpen ? colors.borderHi : 'transparent',
            '--pa-btn-bg-hover': recording ? alpha(colors.danger, 0.141) : busy || startOpen ? colors.cyanSoft : colors.borderHi,
            '--pa-btn-border-hover': recording ? colors.danger : busy || startOpen ? colors.borderHi : 'transparent',
            '--pa-btn-fg-hover': recording ? colors.danger : colors.accentText,
            '--pa-btn-bg-active': recording ? alpha(colors.danger, 0.141) : busy || startOpen ? colors.cyanSoft : colors.borderHi,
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
          <FiMic size={18} style={{ flexShrink: 0 }} />
          {open && (
            <span style={{ whiteSpace: 'nowrap' }}>
              {recording ? `Recording ${formatElapsed(elapsedSeconds)}` : state === 'finishing' ? 'Saving…' : 'Record'}
            </span>
          )}
          {/* Collapsed-rail beacon: the rail is real DOM outside <main>, so
              unlike a floating chip it can never be buried by the browser. */}
          {!open && recording && (
            <span aria-hidden style={{
              position: 'absolute', top: space.xs, right: space.xs, width: 7, height: 7,
              borderRadius: radius.pill, background: colors.dangerStrong,
            }} />
          )}
        </Button>
      </Tooltip>

      <MeetingStartPopover
        anchorRef={recordRef} open={startOpen} onClose={closeStart}
        projects={projects ? projects.map(p => ({ id: p.id, name: p.name })) : null}
        projectsState={projectsState} onRetryProjects={loadProjects}
        onNewProject={() => { setStartOpen(false); navigateToTool('projects'); }}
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

      {panel && createPortal(panel, dockSlot ?? document.body)}
    </>
  );
}
