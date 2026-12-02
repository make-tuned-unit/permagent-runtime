import { useEffect, useId, useState, useSyncExternalStore } from 'react';
import { Button } from '../../common/Button';
import { TextArea } from '../../common/Field';
import { useTheme } from '../../../styles/useTheme';
import { meshRtcSupported, type MeshRoomController } from './meshRoom';
import { VerifiedGroupEnrollment } from './VerifiedGroupEnrollment';
import { VerifiedRoomText } from './VerifiedRoomTextPanel';

/** Manual, private signaling for one presence-only WebRTC room. */
export function MeshAgoraControls({ room: controller, visible = true, onEnterForum, onReturnToAgora }: {
  room: MeshRoomController;
  visible?: boolean;
  onEnterForum?: () => void;
  onReturnToAgora?: () => void;
}) {
  const room = useSyncExternalStore(controller.subscribe, controller.getSnapshot, controller.getSnapshot);
  const { colors } = useTheme();
  const id = useId();
  const offerId = `mesh-offer-${id}`;
  const answerId = `mesh-answer-${id}`;
  const offerCodeId = `mesh-offer-code-${id}`;
  const answerCodeId = `mesh-answer-code-${id}`;
  const [mode, setMode] = useState<'idle' | 'host' | 'join' | 'answer'>('idle');
  const [offer, setOffer] = useState('');
  const [answer, setAnswer] = useState('');
  const [copyMessage, setCopyMessage] = useState('');
  const supported = meshRtcSupported();
  const terminal = room.phase === 'disconnected' || room.phase === 'error';
  const statusText = room.peerPresent ? room.trust === 'verified'
    ? `Verified ${room.peerAgent ?? 'group member'}${room.peerLocation ? ` is in the ${room.peerLocation === 'forum' ? 'Forum' : 'Agora'}` : ' is connected'}`
    : room.trust === 'verifying' ? 'Friend connected; checking enrolled device'
      : room.trust === 'failed' ? 'Friend connected; device proof failed (unverified)'
        : room.peerLocation ? `Friend is in the ${room.peerLocation === 'forum' ? 'Forum' : 'Agora'} (unverified guest)` : 'Friend is connected (unverified guest)' : ({
    idle: 'No one connected', preparing: 'Preparing invite…', 'waiting-answer': 'Waiting for their answer',
    connecting: 'Connecting…', connected: 'Friend is here', disconnected: 'Connection ended', error: 'Could not connect',
  } as const)[room.phase];

  // The room can continue across an explicit local Agora ↔ Forum move, but it
  // is torn down when the World is hidden or this view unmounts.
  useEffect(() => {
    setMode('idle'); setOffer(''); setAnswer(''); setCopyMessage('');
  }, [controller]);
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
    try { await controller.join(offer); setOffer(''); setMode('answer'); } catch { /* state carries the actionable reason */ }
  };
  const applyAnswer = async () => {
    setCopyMessage('');
    try { await controller.acceptAnswer(answer); setAnswer(''); } catch { /* keep the current offer available */ }
  };
  const leave = () => { controller.leave(); setMode('idle'); setOffer(''); setAnswer(''); setCopyMessage(''); };

  return <section className="forum-mesh-controls" role="region" aria-label="Private friend presence">
    <header>
      <strong>Meet a friend</strong>
      <span role="status" aria-live="polite">{statusText}</span>
    </header>
    <p>{room.peerPresent
      ? 'Choose where to meet. Moving to the Forum keeps the room connected. Leaving World ends the session.'
      : 'Invite someone to meet you in the Agora. Verified group members can also message each other.'}</p>

    {!supported && <p role="status">This WebView does not support secure WebRTC room IDs and data channels.</p>}
    {supported && room.phase === 'idle' && mode === 'idle' && <div className="forum-mesh-actions">
      <Button size="regular" colors={colors} variant="primary" flashSuccess={false} onClick={() => void startHost()}>Invite a friend</Button>
      <Button size="regular" colors={colors} flashSuccess={false} onClick={() => setMode('join')}>Join with a code</Button>
    </div>}
    {supported && mode === 'join' && room.phase === 'idle' && <div>
      <TextArea id={offerId} label="Paste the host’s one-time offer" className="forum-mesh-code" value={offer} onChange={event => setOffer(event.target.value)} rows={4} autoComplete="off" spellCheck={false} />
      <div className="forum-mesh-actions">
        <Button size="regular" colors={colors} variant="primary" flashSuccess={false} disabled={!offer.trim()} onClick={() => void join()}>Join friend</Button>
        <Button size="small" colors={colors} flashSuccess={false} onClick={() => setMode('idle')}>Cancel</Button>
      </div>
    </div>}
    {supported && room.signal && mode === 'host' && <div>
      <TextArea id={offerCodeId} label="One-time host offer" className="forum-mesh-code" readOnly value={room.signal} rows={4} spellCheck={false} onFocus={event => event.currentTarget.select()} />
      <Button size="small" colors={colors} flashSuccess={false} onClick={() => void copySignal(room.signal)}>Copy offer</Button>
    </div>}
    {supported && room.phase === 'waiting-answer' && mode === 'host' && <div>
      <TextArea id={answerId} label="Paste the friend’s answer" className="forum-mesh-code" value={answer} onChange={event => setAnswer(event.target.value)} rows={4} autoComplete="off" spellCheck={false} />
      <Button size="regular" colors={colors} variant="primary" flashSuccess={false} disabled={!answer.trim()} onClick={() => void applyAnswer()}>Connect</Button>
    </div>}
    {supported && room.signal && mode === 'answer' && <div>
      <TextArea id={answerCodeId} label="One-time answer for the host" className="forum-mesh-code" readOnly value={room.signal} rows={4} spellCheck={false} onFocus={event => event.currentTarget.select()} />
      <Button size="small" colors={colors} flashSuccess={false} onClick={() => void copySignal(room.signal)}>Copy answer</Button>
    </div>}
    {room.peerPresent && room.location === 'agora' && <Button size="regular" colors={colors} variant="primary" flashSuccess={false} onClick={() => { controller.setLocation('forum'); onEnterForum?.(); }}>
      {room.peerLocation === 'forum' ? 'Join friend in the Forum' : 'Enter the Forum'}
    </Button>}
    {room.peerPresent && room.location === 'forum' && <Button size="regular" colors={colors} flashSuccess={false} onClick={() => { controller.setLocation('agora'); onReturnToAgora?.(); }}>Return to Agora</Button>}
    {supported && room.phase === 'preparing' && <p role="status">{room.message}</p>}
    {supported && room.message && room.phase !== 'preparing' && room.phase !== 'idle' && !(room.peerPresent && room.message.replace(/[.!?]$/, '') === statusText) && <p role={room.phase === 'error' ? 'alert' : 'status'}>{room.message}</p>}
    {copyMessage && <p role="status">{copyMessage}</p>}
    {(room.phase !== 'idle') &&
      <Button size="regular" colors={colors} variant="ghost" flashSuccess={false} onClick={terminal ? () => { leave(); onReturnToAgora?.(); } : leave}>{terminal ? 'Start again' : 'Disconnect'}</Button>}
    <details>
      <summary>Connection details</summary>
      <p>Invite codes contain network candidates and act as one-time invitations; anyone who receives one can try to join. The guest path remains unverified. Verified group admission checks group-admin-approved device control and binds it to the negotiated DTLS fingerprints and a fresh nonce. Owner/issuer fingerprints are compared out of band; hardware is not attested. Connection is encrypted and direct, with no relay configured, so some networks cannot connect.</p>
    </details>
    <VerifiedGroupEnrollment room={controller} />
    <VerifiedRoomText room={controller} />
  </section>;
}
