import { RoomPassports } from './AgentPassport';
import { useEffect, useId, useState, useSyncExternalStore } from 'react';
import { Button } from '../../common/Button';
import { ROSTER } from '../agents/roster';
import { Select, TextArea, TextField } from '../../common/Field';
import { Toggle } from '../../common/Toggle';
import { useTheme } from '../../../styles/useTheme';
import { meshRtcSupported, type MeshRoomController, type VerifiedRoomBinding } from './meshRoom';
import { VerifiedGroupEnrollment } from './VerifiedGroupEnrollment';
import { VerifiedRoomText, type OnRoomTurn } from './VerifiedRoomTextPanel';

/** Manual, private signaling for one presence-only WebRTC room. */
export function MeshAgoraControls({ room: controller, visible = true, onEnterForum, onReturnToAgora,
  proof, onTurn, collapsed, identityRequest, onCollapse, preview }: {
  preview?: { host: string; partner: string; select: (id:string) => void; active: boolean };
  proof?: VerifiedRoomBinding | null;
  onTurn?: OnRoomTurn;
  collapsed?: boolean;
  identityRequest?: number;
  onCollapse?: () => void;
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
  const [turnUrl, setTurnUrl] = useState('');
  const [turnUsername, setTurnUsername] = useState('');
  const [turnPassword, setTurnPassword] = useState('');
  const [relayOnly, setRelayOnly] = useState(false);
  const [relayConfigured, setRelayConfigured] = useState(false);
  const [relayMessage, setRelayMessage] = useState('');
  const supported = meshRtcSupported();
  const terminal = room.phase === 'disconnected' || room.phase === 'error';
  const currentProof = proof && room.trust === 'verified' && room.peerPresent && proof.roomId === room.roomId
    && proof.sessionId === room.roomId && proof.peer.agentId === room.peerAgent
    && proof.peerAgentId === room.peerAgent && proof.expiresAt > Date.now() ? proof : null;
  const statusText = room.peerPresent ? room.trust === 'verified'
    ? currentProof ? `Verified device · ${currentProof.peer.agentId}${room.peerLocation ? ` · ${room.peerLocation === 'forum' ? 'Forum' : 'Agora'}` : ''}`
      : 'Connected · checking device proof'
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
      setTurnUrl(''); setTurnUsername(''); setTurnPassword(''); setRelayOnly(false); setRelayConfigured(false); setRelayMessage('');
      return;
    }
    return () => controller.leave();
  }, [controller, visible]);

  useEffect(() => {
    if (!room.peerPresent || room.phase !== 'connected') return;
    void controller.refreshIcePath();
    const timer = window.setInterval(() => void controller.refreshIcePath(), 2_000);
    return () => window.clearInterval(timer);
  }, [controller, room.peerPresent, room.phase]);

  useEffect(() => {
    if (room.phase === 'error' || room.phase === 'disconnected') {
      setRelayMessage(relayConfigured ? 'TURN credentials were cleared when this room ended.' : '');
      setRelayConfigured(false);
      setTurnUrl(''); setTurnUsername(''); setTurnPassword(''); setRelayOnly(false);
    }
  }, [room.phase, relayConfigured]);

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
  const leave = () => {
    controller.leave(); setMode('idle'); setOffer(''); setAnswer(''); setCopyMessage('');
    setTurnUrl(''); setTurnUsername(''); setTurnPassword(''); setRelayOnly(false); setRelayConfigured(false); setRelayMessage('');
  };

  const applyRelay = () => {
    // Replacing settings is destructive first: invalid edits must never leave
    // a previously configured secret active behind an "unconfigured" UI.
    try { controller.configureTurnRelay(null); } catch (error) {
      setRelayConfigured(false);
      setRelayMessage(error instanceof Error ? error.message : 'Disconnect before changing TURN settings.');
      return;
    }
    setRelayConfigured(false);
    try {
      controller.configureTurnRelay({ url: turnUrl, username: turnUsername, credential: turnPassword, relayOnly });
      setRelayConfigured(true);
      setTurnPassword('');
      setRelayMessage('TURN is configured in this browser for the next room. The password is not included in the invitation.');
    } catch (error) {
      setRelayConfigured(false);
      setRelayMessage(error instanceof Error ? error.message : 'Could not configure this TURN relay.');
    }
  };

  const editRelayField = (update: () => void) => {
    if (relayConfigured) {
      try { controller.configureTurnRelay(null); } catch { /* active rooms lock connection settings */ }
      setRelayConfigured(false);
      setRelayMessage('TURN settings changed. Apply them again before creating or joining a room.');
    }
    update();
  };

  const useDirectOnly = () => {
    try {
      controller.configureTurnRelay(null);
      setRelayConfigured(false);
      setTurnUrl(''); setTurnUsername(''); setTurnPassword(''); setRelayOnly(false);
      setRelayMessage('Direct-only networking is selected for the next room.');
    } catch (error) {
      setRelayMessage(error instanceof Error ? error.message : 'Disconnect before changing the connection relay.');
    }
  };

  return <section className="forum-mesh-controls" hidden={collapsed} role="region" aria-label="Private friend presence">
    <header>
      <strong>{room.peerPresent ? 'Private room' : 'Meet a friend'}</strong>
      {onCollapse && <Button size="small" colors={colors} variant="ghost" flashSuccess={false} onClick={onCollapse}>Minimize</Button>}
    </header>
    <div className="agora-presence" data-trust={room.trust === 'verified' && !currentProof ? 'verifying' : room.trust}>
      <span role="status" aria-live="polite">{statusText}</span>
    </div>
    {currentProof && <details className="agora-proof">
      <summary>Permagent ID · View device proof</summary>
      <dl>
        <div><dt>Local agent</dt><dd><bdi>{currentProof.local.agentId}</bdi></dd></div>
        <div><dt>Peer agent</dt><dd><bdi>{currentProof.peer.agentId}</bdi></dd></div>
        <div><dt>Group</dt><dd>{currentProof.groupId}</dd></div>
        <div><dt>Peer key</dt><dd>{currentProof.peer.deviceKeyId}</dd></div>
        <div><dt>Roster epoch</dt><dd>{currentProof.membershipEpoch}</dd></div>
        <div><dt>Expires</dt><dd>{new Date(currentProof.expiresAt).toLocaleString()}</dd></div>
      </dl>
      <p>This connection proved control of an enrolled device key. It does not establish a person’s identity or grant permission to run a model.</p>
    </details>}
    {currentProof &&
      <RoomPassports key={JSON.stringify([currentProof.roomId,currentProof.local.deviceKeyId,currentProof.peer.deviceKeyId,
        currentProof.membershipEpoch,currentProof.localDtlsFingerprint,currentProof.remoteDtlsFingerprint])} room={controller} proof={currentProof} />}
    <p>{room.peerPresent
      ? 'Choose where to meet. Moving to the Forum keeps the room connected. Leaving World ends the session.'
      : 'Invite a guest for presence only. For private messages, set up Permagent ID in Verified groups before connecting.'}</p>

    {!supported && <p role="status">This WebView does not support secure WebRTC room IDs and data channels.</p>}
    {supported && room.phase === 'idle' && mode === 'idle' && <div className="forum-mesh-actions">
      <Button size="regular" colors={colors} variant="primary" flashSuccess={false} onClick={() => void startHost()}>Invite a friend</Button>
      <Button size="regular" colors={colors} flashSuccess={false} onClick={() => setMode('join')}>Join with a code</Button>
    </div>}
    {supported && mode === 'join' && room.phase === 'idle' && <div>
      <TextArea id={offerId} label="Paste the host’s one-time offer" className="forum-mesh-code" value={offer} onChange={event => setOffer(event.target.value)} rows={4} autoComplete="off" spellCheck={false} />
      <div className="forum-mesh-actions">
        <Button size="regular" colors={colors} variant="primary" flashSuccess={false} disabled={!offer.trim()} onClick={() => void join()}>Join friend</Button>
        <Button size="small" colors={colors} flashSuccess={false} onClick={leave}>Cancel</Button>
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
    {supported && room.message && (room.trust !== 'verified' || currentProof) && room.phase !== 'preparing' && room.phase !== 'idle' && !(room.peerPresent && room.message.replace(/[.!?]$/, '') === statusText) && <p role={room.phase === 'error' ? 'alert' : 'status'}>{room.message}</p>}
    {copyMessage && <p role="status">{copyMessage}</p>}
    {(room.phase !== 'idle') &&
      <Button size="regular" colors={colors} variant="ghost" flashSuccess={false} onClick={terminal ? () => { leave(); onReturnToAgora?.(); } : leave}>{terminal ? 'Start again' : 'Disconnect'}</Button>}
    {preview && room.phase === 'idle' && <label className="agora-rehearsal">
      Preview partner
      <Select aria-label="Preview partner" value={preview.partner} disabled={preview.active} onChange={event => preview.select(event.target.value)}>
        {ROSTER.filter(agent => agent.id !== preview.host).map(agent => <option key={agent.id} value={agent.id}>{agent.name}</option>)}
      </Select>
      <small>Preview exchange is a local animation. It sends nothing and starts no jobs.</small>
    </label>}
    <VerifiedRoomText room={controller} onTurn={onTurn} />
    <VerifiedGroupEnrollment room={controller} request={identityRequest} />
    <details>
      <summary>Connection details</summary>
      <p>Invite codes contain network candidates and act as one-time invitations; anyone who receives one can try to join. The guest path remains unverified. Verified group admission checks group-admin-approved device control and binds it to the negotiated DTLS fingerprints and a fresh nonce. Owner/issuer fingerprints are compared out of band; hardware is not attested.</p>
      <p role="status">Selected network path: {room.icePath === 'relay' ? 'TURN relay' : room.icePath === 'direct' ? 'direct' : 'not connected or not yet reported'}.</p>
      <p>By default, rooms try direct WebRTC only. If both people have a TURN service, either can enter its address and credentials here; the details stay in this browser’s memory until the room ends. The one-time invitation does not contain the TURN username or password.</p>
      <div className="forum-mesh-turn-fields">
        <TextField label="TURN address" value={turnUrl} onChange={event => editRelayField(() => setTurnUrl(event.target.value))} placeholder="turn:relay.example:3478?transport=udp" autoComplete="off" spellCheck={false} disabled={room.phase !== 'idle'} />
        <TextField label="TURN username" value={turnUsername} onChange={event => editRelayField(() => setTurnUsername(event.target.value))} autoComplete="off" spellCheck={false} disabled={room.phase !== 'idle'} />
        <TextField label="TURN password" type="password" value={turnPassword} onChange={event => editRelayField(() => setTurnPassword(event.target.value))} autoComplete="new-password" spellCheck={false} disabled={room.phase !== 'idle'} />
        <Toggle label="Require relay-only path" on={relayOnly} onChange={value => editRelayField(() => setRelayOnly(value))} disabled={relayConfigured || room.phase !== 'idle'} disabledReason={relayConfigured ? 'Clear the current relay before changing its policy.' : 'Disconnect before changing the connection relay.'} />
        <Button size="small" colors={colors} flashSuccess={false} disabled={!turnUrl.trim() || !turnUsername || !turnPassword || room.phase !== 'idle'} onClick={applyRelay}>Use TURN for next room</Button>
        <Button size="small" colors={colors} flashSuccess={false} disabled={room.phase !== 'idle' || (!relayConfigured && !turnUrl && !turnUsername && !turnPassword)} onClick={useDirectOnly}>Use direct only</Button>
        {relayConfigured && <span role="status">TURN settings are held in this browser until disconnect.</span>}
        {relayMessage && <span role={relayConfigured ? 'status' : 'alert'}>{relayMessage}</span>}
      </div>
    </details>
  </section>;
}
