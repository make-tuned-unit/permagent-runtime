/**
 * The REAL container: `MeetingRecorder` mounted in the harness over a mocked
 * recorder hook (its `dictation` prop). Nothing is drawn by hand: the rail row,
 * the Start popover, the panel, the cards and the hints are the shipped code,
 * fed the state each scenario names. People search and the project list are
 * answered by routes in the screenshot script, never by a service.
 * Ids are `real-<scenario>`; the script drops nothing, the file keeps the name.
 */
import { useEffect, useState } from 'react';
import type { CSSProperties } from 'react';
import { readingLeading, shape, space, textSize, type } from '../src/styles/tokens';
import { useTheme } from '../src/styles/useTheme';
import { useCommandCenter } from '../src/lib/store';
import { MeetingRecorder, type DictationSource } from '../src/components/voice/MeetingRecorder';
import { ProjectBackdrop, Shell } from './Shell';
import type { Screen } from './screens';

const noop = () => {};
// Stable identities: the container re-runs effects when a hook function changes,
// and a mock that makes new ones every render would loop.
const asyncNull = async () => null;
const noApps = async () => [];
const yes = async () => true;
const addYes = () => true;
const EMPTY: never[] = [];
const APPS = [{ bundleId: 'us.zoom.xos', name: 'Zoom' }, { bundleId: 'com.microsoft.teams2', name: 'Microsoft Teams' }];
const someApps = async () => APPS;
const MANY = ['Dana Whitfield', 'Priya Raman', 'Marcus Lee', 'Ines Okafor', 'Samir Patel', 'Tomas Berg', 'Hana Ito', 'Olu Adeyemi'].map((n, i) => ({ entityUuid: `ent-${i}`, displayName: n, source: 'manual' }));
const DRAFT = { projectId: 'acme', projectName: 'Acme renewal', startedAt: '2026-11-16T09:00:00.000Z', parts: ['x'], farParts: [], attendees: [{ displayName: 'Ines Okafor', source: 'manual' as const }] };

type Over = Record<string, unknown>;
const TARGET = { projectId: 'acme', projectName: 'Acme renewal' };
const READINESS = { status: 'ready', message: '', retry: noop };
const ATTENDEES = [{ entityUuid: 'ent-dana', displayName: 'Dana Whitfield', source: 'manual' }];
const SOURCES = { mic: true, system: true, app: null };

export function base(over: Over): Record<string, unknown> {
  return {
    state: 'idle', error: null, errorCode: null, systemAudioErrorCode: null, elapsedSeconds: 0, failedChunks: 0,
    target: TARGET, hasUnsavedTranscript: false, stopRequested: false, unsavedRecovery: null,
    dictationReadiness: READINESS,
    start: noop, pause: noop, resume: noop, stop: asyncNull, retrySave: asyncNull, discard: noop,
    systemAudio: true, setSystemAudio: noop, setRecordMic: noop, setSystemAudioApp: noop, systemAudioApp: null,
    listSystemAudioApps: noApps, systemAudioAvailable: yes, recordMic: true,
    recoveredDrafts: EMPTY, triage: null, userNotes: 'Dana wants 12 months, same price\nreporting add-on: pilot in Jan?', setUserNotes: noop,
    meetingTitle: 'Acme renewal sync', setMeetingTitle: noop,
    attendees: ATTENDEES,
    addAttendee: addYes, removeAttendee: noop, clearMeetingFields: noop,
    activeSources: SOURCES, nearChunksHeard: 1, farChunksHeard: 1,
    liveTranscript: '**Others (system audio):** Seat usage is down about a fifth.\n\n**You (microphone):** That is what the reporting add-on is for.',
    draftPersistenceError: null, captureRecoveryWriteFailed: false,
    retryTriage: noop, refreshTriage: noop, dismissTriage: noop, recoverDraft: asyncNull, dismissDraft: noop,
    ...over,
  };
}

// The native recorder's levels and lines, as the hook hands them (recorder pipeline).
const YOU = [0.2, 0.5, 0.8, 0.45, 0.3, 0.15, 0.1, 0.25, 0.6, 0.4, 0.2, 0.1];
const THEM = [0.1, 0.15, 0.3, 0.7, 0.95, 0.6, 0.8, 0.5, 0.25, 0.4, 0.75, 0.55];
const FLAT = Array.from({ length: 12 }, () => 0.05);
const LINES = [
  { who: 'Them', text: 'Seat usage is down about a fifth since the summer.', at: '11:52' },
  { who: 'You', text: 'That is what the reporting add-on is for.', at: '11:58' },
];
export const REC: Over = {
  pipeline: 'recorder', state: 'recording', elapsedSeconds: 724, levels: { you: YOU, them: THEM }, liveLines: LINES,
  nativeWarnings: [], nativeHeard: { you: true, them: true, since: 0 },
};
const nowMs = Date.now();
const TRIAGE_WRITING = {
  meeting: { projectId: 'acme', projectName: 'Acme renewal', recordingId: 'rec-1', noteId: 'n1', savedAt: new Date().toISOString(), title: 'Acme renewal sync', durationSeconds: 32 * 60, backfill: 3 },
  receipt: { status: 'running', cardIds: [] }, unavailable: false, stalled: false, error: null,
};

const RAW = 'RAW recorder text: system audio capture segment failed (daemon)';

export const SCENARIOS: Record<string, Over> = {
  'rail-recording': { state: 'recording', elapsedSeconds: 724 },
  'rail-paused': { state: 'paused', elapsedSeconds: 724 },
  'err-mic-refused': { state: 'error', error: RAW, errorCode: 'mic-refused' },
  'err-no-mic': { state: 'error', error: RAW, errorCode: 'no-mic' },
  'err-mic-busy': { state: 'error', error: RAW, errorCode: 'mic-busy' },
  'err-other-side-refused': { state: 'error', error: RAW, errorCode: 'other-side-refused' },
  'err-other-side-failed': { state: 'error', error: RAW, errorCode: 'other-side-failed' },
  'err-single-app': { state: 'error', error: RAW, errorCode: 'single-app-unavailable' },
  'err-no-side': { state: 'error', error: RAW, errorCode: 'no-side-chosen' },
  'err-pause-resume': { state: 'error', error: RAW, errorCode: 'pause-resume-failed', elapsedSeconds: 1900 },
  'err-not-ready': { state: 'error', error: RAW, errorCode: 'transcription-not-ready' },
  'err-draft-unwritable': { state: 'error', error: RAW, errorCode: 'draft-unwritable' },
  'err-unknown': { state: 'error', error: RAW, errorCode: 'unknown' },
  'err-nothing-said': { state: 'error', error: RAW, errorCode: 'nothing-said', elapsedSeconds: 600 },
  'hint-other-refused': { state: 'recording', elapsedSeconds: 724, systemAudioErrorCode: 'other-side-refused', systemAudioError: RAW, farChunksHeard: 0 },
  'hint-other-failed': { state: 'recording', elapsedSeconds: 724, systemAudioErrorCode: 'other-side-failed', systemAudioError: RAW, farChunksHeard: 0 },
  'recovered-slots-full': { state: 'idle', recoveredDrafts: [DRAFT], error: RAW, errorCode: 'recovery-slots-full' },
  'recovered-save-failed': { state: 'idle', recoveredDrafts: [DRAFT], error: RAW, errorCode: 'recovered-save-failed' },
  'hint-paused-other-refused': { state: 'paused', elapsedSeconds: 724, systemAudioErrorCode: 'other-side-refused', systemAudioError: RAW },
  // The native recorder pipeline (C2b): the shipped container over the hook's recorder fields.
  'rec-live': { ...REC },
  'rec-far-quiet': { ...REC, elapsedSeconds: 84, levels: { you: YOU, them: FLAT }, nativeHeard: { you: true, them: false, since: nowMs - 84_000 }, nativeWarnings: [{ code: 'far-side-quiet', since: nowMs - 2000 }], liveLines: [] },
  'rec-restarting': { ...REC, nativeWarnings: [{ code: 'recorder-restarting', since: nowMs }] },
  'rec-no-transcription': { ...REC, nativeWarnings: [{ code: 'transcription-unavailable', detail: 'unreachable', since: nowMs }] },
  'rec-no-system-audio': { ...REC, levels: { you: YOU, them: FLAT }, nativeHeard: { you: true, them: false, since: nowMs - 30_000 }, nativeWarnings: [{ code: 'no-system-audio', detail: 'tap-create', since: nowMs }], liveLines: [LINES[1]] },
  'rec-paused': { ...REC, state: 'paused', levels: { you: FLAT, them: FLAT } },
  'rec-stopped-by-itself': { pipeline: 'recorder', state: 'error', error: RAW, errorCode: 'recorder-failed', elapsedSeconds: 1900, draftKept: true, activeSources: SOURCES, recoveredDrafts: [DRAFT] },
  'rec-starting': { pipeline: 'recorder', state: 'idle', nativeStarting: true },
  'rec-meeting-lost': { pipeline: 'recorder', state: 'error', error: RAW, errorCode: 'meeting-lost', elapsedSeconds: 0 },
  'rec-paused-after-reload': { ...REC, state: 'paused', levels: { you: FLAT, them: FLAT }, pausedTimeKnown: false },
  'rec-after-backfill': { pipeline: 'recorder', state: 'idle', triage: TRIAGE_WRITING },
  'start-tall': { state: 'idle', listSystemAudioApps: someApps, attendees: MANY },
  'start-local': { state: 'idle' },
  dock: { state: 'recording', elapsedSeconds: 724 },
  start: { state: 'idle' },
  'start-options': { state: 'idle' },
};

const RESUMED_PAUSED = (() => PAUSED_VALUE) as unknown as DictationSource;
const RESUMED_LIVE = (() => LIVE_VALUE) as unknown as DictationSource;
const PAUSED_VALUE = base({ state: 'paused', elapsedSeconds: 724 });
const LIVE_VALUE = base({ state: 'recording', elapsedSeconds: 724 });

function ResumedSilent() {
  // Paused with both sides heard earlier, then resumed: nothing is claimed until each side is heard again.
  const [state, setState] = useState('paused');
  useEffect(() => { const t = setTimeout(() => setState('recording'), 250); return () => clearTimeout(t); }, []);
  const dictation = (state === 'paused' ? RESUMED_PAUSED : RESUMED_LIVE);
  return <MeetingRecorder open dictation={dictation} />;
}

export function Dock({ children }: { children: React.ReactNode }) {
  const { colors } = useTheme();
  const bubble = (mine: boolean, text: string) => (
    <div style={{ alignSelf: mine ? 'flex-end' : 'flex-start', maxWidth: '86%', padding: `${space.md}px ${space.xl}px`, borderRadius: shape.card, background: mine ? colors.userBubble : colors.surface, color: mine ? colors.userBubbleText : colors.text, fontSize: textSize.body, lineHeight: readingLeading }}>{text}</div>
  );
  return (
    <div style={{ display: 'flex', flex: 1, minHeight: 0 }}>
      <div style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' }}><ProjectBackdrop /></div>
      <div style={{ width: 380, flexShrink: 0, display: 'flex', flexDirection: 'column', background: colors.bg, borderLeft: `1px solid ${colors.border}` }}>
        <div style={{ minHeight: 64, boxSizing: 'border-box', padding: space.xxl, borderBottom: `1px solid ${colors.border}`, ...type.headline, display: 'flex', alignItems: 'center' }}>Chat</div>
        <div aria-hidden style={{ flex: 1, minHeight: 0, overflow: 'hidden', padding: space.xxl, display: 'flex', flexDirection: 'column', gap: space.lg, justifyContent: 'flex-end' }}>
          {bubble(true, 'What did we agree with Dana last week?')}
          {bubble(false, 'On 12 November you agreed to hold the current price if Acme signs for 12 months.')}
        </div>
        {children}
        <div aria-hidden style={{ margin: `0 ${space.xl}px ${space.xl}px`, height: 36, borderRadius: shape.card, background: colors.inputBg, border: `1px solid ${colors.border}`, display: 'flex', alignItems: 'center', padding: `0 ${space.xl}px`, fontSize: textSize.body, color: colors.textDim } as CSSProperties}>Message your agent</div>
      </div>
    </div>
  );
}

const stableCache = new Map<string, DictationSource>();
function useStable(key: string): DictationSource {
  // One hook function per scenario, returning one object: nothing changes identity between renders.
  if (!stableCache.has(key)) { const value = base(SCENARIOS[key]); stableCache.set(key, (() => value) as unknown as DictationSource); }
  return stableCache.get(key)!;
}

function RealScreen({ id }: { id: string }) {
  // The project open in Projects now (pre-fills Start), and the dock for the docked scenario.
  useEffect(() => { useCommandCenter.setState({ currentProjectId: 'acme', chatDockOpen: id === 'real-dock' }); }, [id]);
  const key = id.replace(/^real-/, '');
  if (key === 'resumed-silent') {
    return <Shell at="projects" recordSlot={<ResumedSilent />}><ProjectBackdrop /></Shell>;
  }
  const dictation = useStable(key);
  const recorder = <MeetingRecorder open dictation={dictation} />;
  if (key === 'dock') {
    return (
      <Shell at="projects" recordSlot={recorder}>
        <Dock><div id="meeting-dock-slot" style={{ flex: '0 0 auto' }} /></Dock>
      </Shell>
    );
  }
  return <Shell at="projects" recordSlot={recorder}><ProjectBackdrop /></Shell>;
}

export const REAL: Record<string, Screen> = {
  ...Object.fromEntries(Object.keys(SCENARIOS).map(k => [`real-${k}`, { name: `REAL container: ${k}`, render: () => <RealScreen id={`real-${k}`} /> }])),
  'real-resumed-silent': { name: 'REAL container: after Resume, before anyone speaks', render: () => <RealScreen id="real-resumed-silent" /> },
};
