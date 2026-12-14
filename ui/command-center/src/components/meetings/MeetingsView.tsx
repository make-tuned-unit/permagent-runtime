/**
 * MeetingsView — the Meetings destination: the library, or one meeting's page.
 * Moving between them slides in the direction of travel (forward in from the
 * right, back from the left); the direction is stored in state, not inferred.
 * The library stays mounted (hidden) while a page is open, so its search,
 * filters, loaded pages and scroll position are where you left them on Back.
 * Reduced motion turns the slide into the 150ms fade (meetings.css).
 */
import { useState } from 'react';
import { useCommandCenter } from '../../lib/store';
import { MeetingPage } from './MeetingPage';
import { MeetingsLibrary } from './MeetingsLibrary';
import { motionVars } from './motion';
import './meetings.css';

export function MeetingsView() {
  const active = useCommandCenter(s => s.activeMeeting);
  const openMeeting = useCommandCenter(s => s.openMeeting);
  const closeMeeting = useCommandCenter(s => s.closeMeeting);
  const [libraryArrivals, setLibraryArrivals] = useState(0);
  return (
    <div style={{ ...motionVars, height: '100%', overflow: 'hidden' }}>
      <div className={libraryArrivals > 0 && !active ? 'ms-slide-back' : undefined}
        style={{ height: '100%', display: active ? 'none' : 'block' }}>
        <MeetingsLibrary visible={!active} onOpen={(id, noteId, title) => openMeeting(id, noteId, title)} />
      </div>
      {active && (
        <div key={`page:${active.meetingId}`} className="ms-slide-forward" style={{ height: '100%' }}>
          <MeetingPage meetingId={active.meetingId} initialTitle={active.title}
            onBack={() => { setLibraryArrivals(n => n + 1); closeMeeting(); }} />
        </div>
      )}
    </div>
  );
}
