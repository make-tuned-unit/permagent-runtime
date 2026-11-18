/**
 * MeetingsView — the Meetings destination: the library, or one meeting's page.
 * Moving between them slides in the direction of travel (forward in from the
 * right, back from the left); the direction is stored in state, not inferred.
 * Reduced motion turns the slide into the 150ms fade (meetings.css).
 */
import { useRef } from 'react';
import { useCommandCenter } from '../../lib/store';
import { MeetingPage } from './MeetingPage';
import { MeetingsLibrary } from './MeetingsLibrary';
import { motionVars, type Travel } from './motion';
import './meetings.css';

export function MeetingsView() {
  const active = useCommandCenter(s => s.activeMeeting);
  const openMeeting = useCommandCenter(s => s.openMeeting);
  const closeMeeting = useCommandCenter(s => s.closeMeeting);
  // Direction of travel, set by the action that moves (kept in a ref so the
  // class is chosen for the view that is arriving).
  const travel = useRef<Travel>('forward');
  return (
    <div style={{ ...motionVars, height: '100%', overflow: 'hidden' }}>
      {active ? (
        <div key={`page:${active.meetingId}`} className={travel.current === 'forward' ? 'ms-slide-forward' : 'ms-slide-back'} style={{ height: '100%' }}>
          <MeetingPage meetingId={active.meetingId} onBack={() => { travel.current = 'back'; closeMeeting(); }} />
        </div>
      ) : (
        <div key="library" className={travel.current === 'back' ? 'ms-slide-back' : undefined} style={{ height: '100%' }}>
          <MeetingsLibrary onOpen={(id, noteId) => { travel.current = 'forward'; openMeeting(id, noteId); }} />
        </div>
      )}
    </div>
  );
}
