/**
 * Native-recorder screens (node C2b). The shipped components with the recorder pipeline's inputs:
 * the transcript with each line's time, and the after card with the count of stretches that were not
 * transcribed. (The other recorder states mount the real container: `real-rec-*` in real.tsx.)
 * Ids are prefixed `c2b-`.
 */
import { LivePanel, type LivePanelProps } from '../src/components/voice/LivePanel';
import { AfterCardBody } from '../src/components/voice/AfterCard';
import { PanelFrame } from '../src/components/voice/PanelFrame';
import { backfillNotice } from '../src/components/voice/meetingFailureCopy';
import { ProjectBackdrop, Shell } from './Shell';
import type { Screen } from './screens';

const noop = () => {};
const YOU = [0.2, 0.5, 0.8, 0.45, 0.3, 0.15, 0.1, 0.25, 0.6, 0.4, 0.2, 0.1];
const THEM = [0.1, 0.15, 0.3, 0.7, 0.95, 0.6, 0.8, 0.5, 0.25, 0.4, 0.75, 0.55];
const LINES: LivePanelProps['lines'] = [
  { who: 'Them', text: 'Thanks for making time. Seat usage is down about a fifth since the summer.', at: '11:52' },
  { who: 'You', text: 'That is what the reporting add-on is for. Can we pilot it in January?', at: '11:58' },
  { who: 'Them', text: 'Dana wants twelve months at the same price.', at: '12:04' },
];

function Live() {
  const props: LivePanelProps = {
    state: 'recording', title: 'Acme renewal sync', autoTitle: 'Meeting, Wed 18 Nov 2:04 PM', onTitle: noop, elapsed: '12:04',
    notes: 'Dana wants 12 months, same price\nask Marcus about the SSO clause', onNotes: noop,
    sides: 'both', youHeard: true, themHeard: true, levels: { you: YOU, them: THEM }, hint: null, transcript: '', lines: LINES,
    attendees: [{ entityUuid: 'ent-dana', displayName: 'Dana Whitfield', source: 'manual' }], onAddAttendee: () => true, onRemoveAttendee: noop,
    canResume: true, onEnd: noop, onPause: noop, onResume: noop, onDiscard: noop, initial: { section: 'transcript' },
  };
  return (
    <Shell at="projects" recording="12:04" overlay={<PanelFrame docked={false} label="Meeting in progress"><LivePanel {...props} /></PanelFrame>}>
      <ProjectBackdrop />
    </Shell>
  );
}

function AfterReady() {
  return (
    <Shell at="projects" overlay={
      <PanelFrame docked={false} label="Notes are ready">
        <AfterCardBody
          meeting={{ title: 'Acme renewal sync', durationSeconds: 32 * 60 }} status="ready"
          lines={['Renew for 12 months at the current price.', 'Pilot the reporting add-on in January.']} todoCount={4}
          notice={backfillNotice(3)} onOpen={noop} onDismiss={noop}
        />
      </PanelFrame>
    }><ProjectBackdrop /></Shell>
  );
}

export const BUILT_C2B: Record<string, Screen> = {
  'c2b-live-transcript': { name: 'C2b. In the call, transcript with times', render: () => <Live /> },
  'c2b-after-ready-backfill': { name: 'C2b. Notes ready, with the not-transcribed note', render: () => <AfterReady /> },
};
