/**
 * REAL-COMPONENT screens for UP-A (docs/design/MEETINGS_EXPERIENCE_DESIGN_2026-11-18.md
 * §4a-4c). Unlike screens.tsx (static mockups drawn from primitives), every
 * screen here mounts the shipped components with fixture props: MeetingStartPopover,
 * PanelFrame + LivePanel, PanelFrame + AfterCardBody. Nothing talks to a service.
 * Ids are prefixed `built-`; the screenshot script drops the prefix so each file
 * pairs with its mockup of the same name.
 */
import { useEffect, useRef, useState } from 'react';
import type { CSSProperties } from 'react';
import { readingLeading, shape, space, textSize, type } from '../src/styles/tokens';
import { useTheme } from '../src/styles/useTheme';
import { MeetingStartPopover } from '../src/components/voice/MeetingStartPopover';
import { PanelFrame } from '../src/components/voice/PanelFrame';
import { CouldNotStartBody, LivePanel, type LivePanelProps } from '../src/components/voice/LivePanel';
import { AfterCardBody, type AfterCardProps } from '../src/components/voice/AfterCard';
import { ProjectBackdrop, Shell } from './Shell';
import type { Screen } from './screens';

const noop = () => {};
const NOTES = 'Dana wants 12 months, same price\nreporting add-on: pilot in Jan?\nask Marcus about the SSO clause';

function StartScreen({ options }: { options?: boolean }) {
  const anchor = useRef<HTMLDivElement>(null);
  const [ready, setReady] = useState(false);
  const [title, setTitle] = useState('');
  useEffect(() => { setReady(true); }, []);
  return (
    <Shell at="record" overlay={
      <>
        {/* The Record row's box in the rail, so the popover anchors where it does in the app. */}
        <div ref={anchor} aria-hidden style={{ position: 'absolute', left: 12, top: 570, width: 188, height: 40, pointerEvents: 'none' }} />
        {ready && (
          <MeetingStartPopover
            anchorRef={anchor} open onClose={noop}
            projects={[{ id: 'acme', name: 'Acme renewal' }, { id: 'o', name: 'Onboarding' }]} projectsState="ready" onRetryProjects={noop} onNewProject={noop}
            projectId="acme" onProjectId={noop}
            readiness="ready" onSetUp={noop}
            canHearOtherSide listenYou listenThem onListen={noop}
            apps={null} app={null} appProblem={null} onApp={noop}
            title={title} onTitle={setTitle} autoTitle="Meeting, Wed 18 Nov 2:04 PM"
            attendees={options ? [{ entityUuid: 'ent-dana', displayName: 'Dana Whitfield', source: 'manual' }] : []}
            onAddAttendee={() => true} onRemoveAttendee={noop}
            onStart={noop}
            initialOptionsOpen={options}
          />
        )}
      </>
    }><ProjectBackdrop /></Shell>
  );
}

const YOU = [0.2, 0.5, 0.8, 0.45, 0.3, 0.15, 0.1, 0.25, 0.6, 0.4, 0.2, 0.1];
const THEM = [0.1, 0.15, 0.3, 0.7, 0.95, 0.6, 0.8, 0.5, 0.25, 0.4, 0.75, 0.55];

function liveProps(over: Partial<LivePanelProps> = {}): LivePanelProps {
  return {
    state: 'recording', title: 'Acme renewal sync', autoTitle: 'Meeting, Wed 18 Nov 2:04 PM', onTitle: noop,
    elapsed: '12:04', notes: NOTES, onNotes: noop,
    sides: 'both', youHeard: true, themHeard: true, hint: null,
    transcript: '**Others (system audio):** Seat usage is down about a fifth since the summer.\n\n**You (microphone):** That is what the reporting add-on is for.',
    attendees: [{ entityUuid: 'ent-dana', displayName: 'Dana Whitfield', source: 'manual' }, { displayName: 'Sam', source: 'manual' }],
    onAddAttendee: () => true, onRemoveAttendee: noop,
    canResume: true, onEnd: noop, onPause: noop, onResume: noop, onDiscard: noop,
    ...over,
  };
}

function Live({ over }: { over?: Partial<LivePanelProps> }) {
  return (
    <Shell at="projects" recording={over?.state === 'paused' ? undefined : over?.elapsed ?? '12:04'}
      overlay={<PanelFrame docked={false} label="Meeting in progress"><LivePanel {...liveProps(over)} /></PanelFrame>}>
      <ProjectBackdrop />
    </Shell>
  );
}

function DockedLive() {
  const { colors } = useTheme();
  const bubble = (mine: boolean, text: string) => (
    <div style={{
      alignSelf: mine ? 'flex-end' : 'flex-start', maxWidth: '86%', padding: `${space.md}px ${space.xl}px`, borderRadius: shape.card,
      background: mine ? colors.userBubble : colors.surface, color: mine ? colors.userBubbleText : colors.text,
      fontSize: textSize.body, lineHeight: readingLeading,
    }}>{text}</div>
  );
  return (
    <Shell at="projects" recording="12:04">
      <div style={{ display: 'flex', flex: 1, minHeight: 0 }}>
        <div style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' }}><ProjectBackdrop /></div>
        <div style={{ width: 380, flexShrink: 0, display: 'flex', flexDirection: 'column', background: colors.bg, borderLeft: `1px solid ${colors.border}` }}>
          <div style={{ minHeight: 64, boxSizing: 'border-box', padding: `${space.xxl}px`, borderBottom: `1px solid ${colors.border}`, ...type.headline, display: 'flex', alignItems: 'center' }}>Chat</div>
          <div aria-hidden style={{ flex: 1, minHeight: 0, padding: space.xxl, display: 'flex', flexDirection: 'column', gap: space.lg, justifyContent: 'flex-end' }}>
            {bubble(true, 'What did we agree with Dana last week?')}
            {bubble(false, 'On 12 November you agreed to hold the current price if Acme signs for 12 months.')}
          </div>
          {/* The real dock slot: its own non-shrinking row above the composer. */}
          <div id="meeting-dock-slot" style={{ flex: '0 0 auto' }}>
            <PanelFrame docked label="Meeting in progress"><LivePanel {...liveProps()} /></PanelFrame>
          </div>
          <div aria-hidden style={{ margin: `0 ${space.xl}px ${space.xl}px`, height: 36, borderRadius: shape.card, background: colors.inputBg, border: `1px solid ${colors.border}`, display: 'flex', alignItems: 'center', padding: `0 ${space.xl}px`, fontSize: textSize.body, color: colors.textDim } as CSSProperties}>
            Message your agent
          </div>
        </div>
      </div>
    </Shell>
  );
}

function After({ over, failedStart }: { over?: Partial<AfterCardProps>; failedStart?: boolean }) {
  return (
    <Shell at="projects" overlay={
      <PanelFrame docked={false} label={over?.status === 'ready' ? 'Notes are ready' : 'Your notes'}>
        {failedStart
          ? <CouldNotStartBody body="Permagent cannot use the microphone. Allow it in System Settings, Privacy & Security, Microphone." onTryAgain={noop} onOpenSettings={noop} onDismiss={noop} />
          : <AfterCardBody meeting={{ title: 'Acme renewal sync', durationSeconds: 32 * 60 }} status="writing" onOpen={noop} onDismiss={noop} {...over} />}
      </PanelFrame>
    }><ProjectBackdrop /></Shell>
  );
}

export const BUILT: Record<string, Screen> = {
  'built-start': { name: 'UP-A a. Start (real component)', render: () => <StartScreen /> },
  'built-start-options': { name: 'UP-A a. Start, Options open', render: () => <StartScreen options /> },
  'built-live': { name: 'UP-A b. In the call, resting', render: () => <Live /> },
  'built-live-hint': { name: 'UP-A b. In the call, not hearing the other side yet', render: () => <Live over={{ elapsed: '1:04', themHeard: false, hint: { code: 'far-silent' }, notes: '' }} /> },
  'built-live-docked': { name: 'UP-A b. In the call, docked', render: () => <DockedLive /> },
  'built-live-more': { name: 'UP-A b. More menu open', render: () => <Live over={{ attendees: [{ entityUuid: 'ent-dana', displayName: 'Dana Whitfield', source: 'manual' }], initial: { menuOpen: true } }} /> },
  'built-live-paused': { name: 'UP-A b. Paused', render: () => <Live over={{ state: 'paused', elapsed: '12:04' }} /> },
  'built-live-bars': { name: 'UP-A b. With level bars (recorder pipeline form)', render: () => <Live over={{ levels: { you: YOU, them: THEM } }} /> },
  'built-after-writing': { name: 'UP-A c. Writing', render: () => <After /> },
  'built-after': {
    name: 'UP-A c. Notes ready (interim: no Decided label)',
    render: () => <After over={{
      status: 'ready', lines: ['Renew for 12 months at the current price.', 'Pilot the reporting add-on in January.'], todoCount: 4,
    }} />,
  },
  'built-after-failed': { name: 'UP-A c. Writing failed', render: () => <After over={{ status: 'failed', onRetry: noop }} /> },
  'built-after-start-failed': { name: 'UP-A b12. Could not start', render: () => <After failedStart /> },
};
