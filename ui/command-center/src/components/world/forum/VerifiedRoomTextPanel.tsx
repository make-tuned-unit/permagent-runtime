import { useEffect, useMemo, useState, useSyncExternalStore, type FormEvent } from 'react';
import { Button } from '../../common/Button';
import { TextArea } from '../../common/Field';
import { useTheme } from '../../../styles/useTheme';
import type { MeshRoomController } from './meshRoom';
import { VerifiedRoomTextSession } from './verifiedRoomText';

function LinkLatency({ room }: { room: MeshRoomController }) {
  const { colors } = useTheme();
  const [reading, setReading] = useState(false);
  const [result, setResult] = useState('');
  const measure = async () => {
    setReading(true);
    try {
      const ms = await room.readVerifiedLinkLatency();
      setResult(ms === null ? 'No link measurement yet. Check again after exchanging a message.'
        : `Connection round trip: ${ms < 1 ? 'under 1' : Math.round(ms)} ms.`);
    } catch {
      setResult('Connection statistics are unavailable in this session.');
    } finally {
      setReading(false);
    }
  };
  return (
    <div className="verified-link-latency">
      <Button type="button" colors={colors} size="small" disabled={reading} onClick={() => void measure()}>
        {reading ? 'Checking…' : 'Check link latency'}
      </Button>
      <span role="status">{result}</span>
    </div>
  );
}

/** Plain text only. The room adapter owns the cryptographic transport checks. */
export function VerifiedRoomText({ room }: { room: MeshRoomController }) {
  const { colors } = useTheme();
  const session = useMemo(() => new VerifiedRoomTextSession(room), [room]);
  const snapshot = useSyncExternalStore(session.subscribe, session.getSnapshot, session.getSnapshot);
  const roomSnapshot = useSyncExternalStore(room.subscribe, room.getSnapshot, room.getSnapshot);
  const [draft, setDraft] = useState('');
  const [status, setStatus] = useState('');

  useEffect(() => { session.refresh(); setStatus(''); }, [session, roomSnapshot]);
  useEffect(() => () => session.dispose(), [session]);

  const send = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const result = session.send(draft);
    if (result.ok) {
      setDraft('');
      setStatus('Sent');
    } else {
      setStatus(result.reason === 'too_long' ? 'Messages are limited to 2,000 UTF-8 bytes.'
        : result.reason === 'empty' ? 'Write a message first.'
          : result.reason === 'unverified' ? 'Text is available only during a verified group session.'
            : 'The verified room closed before the message could be sent.');
    }
  };

  return (
    <section aria-label="Verified room text" className="verified-room-text">
      <h3>Verified text {snapshot.peerAgentId ? `with ${snapshot.peerAgentId}` : ''}</h3>
      <ol aria-live="polite" aria-label="Verified text history">
        {snapshot.messages.map((message) => (
          <li key={message.id} data-direction={message.direction}>
            <strong>{message.direction === 'sent' ? 'You' : message.senderAgentId}:</strong>{' '}
            <span>{message.body}</span>
          </li>
        ))}
      </ol>
      <form onSubmit={send}>
        <label>
          Message
          <TextArea
            value={draft}
            onChange={(event) => setDraft(event.currentTarget.value)}
            maxLength={2_000}
            rows={2}
            disabled={!snapshot.active}
            aria-describedby="verified-room-text-status"
          />
        </label>
        <Button type="submit" colors={colors} size="small" variant="primary" flashSuccess={false}
          disabled={!snapshot.active || !draft.trim()}>Send text</Button>
      </form>
      <p id="verified-room-text-status" role="status">
        {snapshot.active
          ? status || `Direct text to ${snapshot.peerAgentId}; this is not a command channel.`
          : 'Connect with a verified group member to use text. Guests can still move in the room.'}
      </p>
      <small>Messages stay in this session. Each message can use up to 2,000 bytes.</small>
      {snapshot.active && <LinkLatency key={snapshot.roomId} room={room} />}
    </section>
  );
}
