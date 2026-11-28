import { useEffect, useState, useSyncExternalStore } from 'react';
import { meshRtcSupported, type MeshRoomController } from './meshRoom';

/** Manual, private signaling for one presence-only WebRTC room. */
export function MeshAgoraControls({ room: controller, visible = true }: { room: MeshRoomController; visible?: boolean }) {
  const room = useSyncExternalStore(controller.subscribe, controller.getSnapshot, controller.getSnapshot);
  const [mode, setMode] = useState<'idle' | 'host' | 'join' | 'answer'>('idle');
  const [offer, setOffer] = useState('');
  const [answer, setAnswer] = useState('');
  const [copyMessage, setCopyMessage] = useState('');
  const supported = meshRtcSupported();
  const statusText = room.peerPresent ? 'Friend is here' : ({
    idle: 'No one connected', preparing: 'Preparing invite…', 'waiting-answer': 'Waiting for their answer',
    connecting: 'Connecting…', connected: 'Friend is here', disconnected: 'Connection ended', error: 'Could not connect',
  } as const)[room.phase];

  // The Agora is a room-scoped session. Leaving its stage drops peer presence
  // and closes the data channel; nothing continues in the background.
  useEffect(() => {
    if (!visible) {
      controller.leave();
      setMode('idle'); setOffer(''); setAnswer(''); setCopyMessage('');
      return;
    }
    return () => controller.leave();
  }, [controller, visible]);

  const copySignal = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopyMessage('Copied. Share it privately; it contains network candidates.');
    } catch {
      setCopyMessage('Copy is unavailable here. Select the code and copy it manually.');
    }
  };

  const startHost = async () => {
    setMode('host'); setAnswer(''); setCopyMessage('');
    try { await controller.host(); } catch { /* state carries the actionable reason */ }
  };
  const join = async () => {
    setCopyMessage('');
    try { await controller.join(offer); setMode('answer'); } catch { /* state carries the actionable reason */ }
  };
  const applyAnswer = async () => {
    setCopyMessage('');
    try { await controller.acceptAnswer(answer); } catch { /* keep the current offer available */ }
  };
  const leave = () => { controller.leave(); setMode('idle'); setOffer(''); setAnswer(''); setCopyMessage(''); };

  return <section className="forum-mesh-controls" role="region" aria-label="Private friend presence">
    <header>
      <strong>Meet a friend</strong>
      <span role="status" aria-live="polite">{statusText}</span>
    </header>
    <p>Friend presence only. No chat, files, or model access. Works best when both devices are on the same network. Leaving Agora closes the connection.</p>

    {!supported && <p role="status">This WebView does not support secure WebRTC room IDs and data channels.</p>}
    {supported && room.phase === 'idle' && mode === 'idle' && <div className="forum-mesh-actions">
      <button type="button" onClick={() => void startHost()}>Invite a friend</button>
      <button type="button" onClick={() => setMode('join')}>Join with a code</button>
    </div>}
    {supported && mode === 'join' && room.phase === 'idle' && <div>
      <label htmlFor="mesh-offer">Paste the host’s one-time offer</label>
      <textarea id="mesh-offer" value={offer} onChange={event => setOffer(event.target.value)} rows={4} autoComplete="off" spellCheck={false} />
      <div className="forum-mesh-actions">
        <button type="button" disabled={!offer.trim()} onClick={() => void join()}>Join friend</button>
        <button type="button" onClick={() => setMode('idle')}>Cancel</button>
      </div>
    </div>}
    {supported && room.signal && mode === 'host' && <div>
      <label htmlFor="mesh-signal">One-time host offer</label>
      <textarea id="mesh-signal" readOnly value={room.signal} rows={4} spellCheck={false} onFocus={event => event.currentTarget.select()} />
      <button type="button" onClick={() => void copySignal(room.signal)}>Copy offer</button>
    </div>}
    {supported && room.phase === 'waiting-answer' && mode === 'host' && <div>
      <label htmlFor="mesh-answer">Paste the friend’s answer</label>
      <textarea id="mesh-answer" value={answer} onChange={event => setAnswer(event.target.value)} rows={4} autoComplete="off" spellCheck={false} />
      <button type="button" disabled={!answer.trim()} onClick={() => void applyAnswer()}>Connect</button>
    </div>}
    {supported && room.signal && mode === 'answer' && <div>
      <label htmlFor="mesh-answer-code">One-time answer for the host</label>
      <textarea id="mesh-answer-code" readOnly value={room.signal} rows={4} spellCheck={false} onFocus={event => event.currentTarget.select()} />
      <button type="button" onClick={() => void copySignal(room.signal)}>Copy answer</button>
    </div>}
    {supported && room.phase === 'preparing' && <p role="status">{room.message}</p>}
    {supported && room.message && room.phase !== 'preparing' && room.phase !== 'idle' && <p role={room.phase === 'error' ? 'alert' : 'status'}>{room.message}</p>}
    {copyMessage && <p role="status">{copyMessage}</p>}
    {(room.phase !== 'idle') &&
      <button type="button" onClick={leave}>Disconnect</button>}
    <details>
      <summary>Connection details</summary>
      <p>Invite codes contain network candidates and act as one-time invitations; anyone who receives one can try to join. This flow does not verify identity. Connection is encrypted and direct, with no relay configured, so some networks cannot connect.</p>
    </details>
  </section>;
}
