import { useEffect, useState } from 'react';
import { api } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { space } from '../../styles/tokens';
import { Chip } from '../common/Chip';
import { dayWord } from '../meetings/format';

const id = (value: unknown): string | null => typeof value === 'string' && value.trim() ? value.trim() : null;

/**
 * Where a to-do came from: one line, "From Acme renewal sync, Today", that
 * opens the meeting page. No buttons, nothing about how the to-do was made.
 * When the service has no meetings routes the line still names the meeting's
 * note and opens that note in the project instead.
 */
export function MeetingCardSource({ projectId, metadata, onNavigate }: {
  projectId: string;
  metadata: Record<string, unknown>;
  onNavigate: () => void;
}) {
  const noteId = id(metadata.source_note_id);
  const recordingId = id(metadata.source_recording_id);
  const [meeting, setMeeting] = useState<{ title: string; startedAt: string | null } | 'none' | null>(null);
  useEffect(() => {
    if (!recordingId) { setMeeting('none'); return; }
    let live = true;
    setMeeting(null);
    api.getMeeting(recordingId).then(
      m => { if (live) setMeeting(m && typeof m.title === 'string' && m.title ? { title: m.title, startedAt: m.startedAt ?? null } : 'none'); },
      () => { if (live) setMeeting('none'); },
    );
    return () => { live = false; };
  }, [recordingId]);

  if (!recordingId && !noteId) return null;
  const known = meeting && meeting !== 'none' ? meeting : null;
  const label = known ? `From ${known.title}${known.startedAt ? `, ${dayWord(known.startedAt)}` : ''}` : 'From a meeting';
  const open = () => {
    const store = useCommandCenter.getState();
    if (known && recordingId) { store.closePersonDetail(); store.openMeeting(recordingId, noteId, known.title); }
    else if (noteId) store.focusProjectNote(projectId, noteId);
    else return;
    onNavigate();
  };
  return (
    <section aria-label="Source meeting" style={{ display: 'flex', marginTop: space.xs }}>
      <Chip kind="link" tone="neutral" onClick={open}>{label}</Chip>
    </section>
  );
}
