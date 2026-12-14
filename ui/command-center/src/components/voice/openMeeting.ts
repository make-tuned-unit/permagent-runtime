import { useCommandCenter } from '../../lib/store';

/**
 * The one place "Open notes" / "Open meeting" goes. Today a meeting is a note in
 * its project, so this focuses that note; when the meeting page lands, only this
 * function changes. `meetingId` is the recording id.
 */
export function openMeeting(meetingId: string, noteId: string, projectId: string): void {
  void meetingId; // unused until the meeting page can open by id
  useCommandCenter.getState().focusProjectNote(projectId, noteId);
}
