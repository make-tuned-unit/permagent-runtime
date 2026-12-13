import { useEffect, useMemo, useState, useSyncExternalStore, type FormEvent } from 'react';
import { Button } from '../../common/Button';
import { TextArea, TextField } from '../../common/Field';
import { useTheme } from '../../../styles/useTheme';
import type { MeshLinkDiagnostics, MeshRoomController } from './meshRoom';
import { VerifiedRoomTextSession } from './verifiedRoomText';
import { MESH_SPLIT_LIMITS, MESH_SPLIT_MODEL, type MeshSplitRole } from '../../../services/meshSplitExecutor';

function LinkLatency({ room }: { room: MeshRoomController }) {
  const { colors } = useTheme();
  const [reading, setReading] = useState(false);
  const [result, setResult] = useState('');
  const [tokens, setTokens] = useState('128');
  const [sample, setSample] = useState<MeshLinkDiagnostics | null>(null);
  const tokenCount = Number(tokens);
  const validTokenCount = Number.isInteger(tokenCount) && tokenCount >= 1 && tokenCount <= 4096;
  const bytesPerToken = 1_152;
  const payloadBytes = validTokenCount ? tokenCount * bytesPerToken : 0;
  const rtt = sample?.roundTripTimeMs;
  const uploadBps = sample?.availableOutgoingBitrateBps;
  const estimateMs = validTokenCount && rtt != null && uploadBps != null && uploadBps > 0
    ? tokenCount * rtt + payloadBytes * 8_000 / uploadBps
    : null;
  const measure = async () => {
    setReading(true);
    try {
      const next = await room.readVerifiedLinkDiagnostics();
      setSample(next);
      const path = next.icePath === 'direct' ? 'Direct connection'
        : next.icePath === 'relay' ? 'TURN relay' : 'Path unreported';
      const latency = next.roundTripTimeMs === null ? 'round trip unreported'
        : next.roundTripTimeMs < 1 ? 'under 1 ms round trip' : `${Math.round(next.roundTripTimeMs)} ms round trip`;
      setResult(`${path} · ${latency}`);
    } catch {
      setSample(null);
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
      <details>
        <summary>Network estimate</summary>
        <div className="verified-link-estimate">
          <label className="verified-link-token-count">
            Tokens to estimate
            <TextField
              aria-label="Tokens to estimate"
              type="number"
              min={1}
              max={4096}
              step={1}
              size="small"
              value={tokens}
              onChange={event => setTokens(event.currentTarget.value)}
            />
          </label>
          {!validTokenCount && <p role="alert">Enter a whole number from 1 to 4,096.</p>}
          {validTokenCount && (
            <dl className="verified-link-readout" aria-live="polite">
              <div><dt>One-way payload</dt><dd>{(payloadBytes / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 })} KiB</dd></div>
              {uploadBps != null && uploadBps > 0 && (
                <div><dt>Estimated upload</dt><dd>{(uploadBps / 1_000_000).toFixed(2)} Mbps</dd></div>
              )}
              {estimateMs !== null && (
                <div><dt>Estimated network time</dt><dd>{Math.ceil(estimateMs).toLocaleString()} ms</dd></div>
              )}
            </dl>
          )}
          {estimateMs === null && validTokenCount && (
            <p>{sample ? 'A time estimate needs both round-trip latency and upload capacity from the browser.'
              : 'Check link latency to read this connection.'}</p>
          )}
          <small>Assumes 1,152 bytes and one round trip per token, based on SmolLM2. Excludes model time, queuing and protocol overhead.</small>
        </div>
      </details>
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
  const [splitPrompt, setSplitPrompt] = useState('');
  const [splitAvailability, setSplitAvailability] = useState<{ available: boolean; reason: string; role?: MeshSplitRole }>({
    available: false, reason: 'Checking the pinned local runner…',
  });
  const [splitActionError, setSplitActionError] = useState('');

  useEffect(() => { session.refresh(); setStatus(''); }, [session, roomSnapshot]);
  useEffect(() => () => session.dispose(), [session]);
  useEffect(() => { setDraft(''); }, [snapshot.roomId, snapshot.peerAgentId, snapshot.active]);
  useEffect(() => {
    let active = true;
    if (!snapshot.active || typeof room.getSplitAvailability !== 'function') {
      setSplitAvailability({ available: false, reason: 'A pinned local split runner is not connected.' });
      return () => { active = false; };
    }
    void room.getSplitAvailability().then(result => { if (active) setSplitAvailability(result); });
    return () => { active = false; };
  }, [room, snapshot.active, roomSnapshot.trust, roomSnapshot.peerPresent, roomSnapshot.splitJob.phase]);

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

  if (!snapshot.active) return null;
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
            aria-describedby="verified-room-text-status"
          />
        </label>
        <Button type="submit" colors={colors} size="small" variant="primary" flashSuccess={false}
          disabled={!draft.trim()}>Send text</Button>
      </form>
      <p id="verified-room-text-status" role="status">
        {status}
      </p>
      <small>Messages stay in this session. Each message can use up to 2,000 bytes.</small>
      <section aria-label="Two-device split inference" className="verified-room-split-inference">
        {roomSnapshot.splitJob.phase === 'offered' && roomSnapshot.splitJob.jobId && <div>
          <h4>Shared model · SmolLM2 135M</h4>
          <p>A verified peer requests this device’s split stage. This Mac processes model activations and returns token IDs; the initiating Mac keeps its prompt.</p>
          <Button type="button" colors={colors} size="small" variant="primary" flashSuccess={false}
            onClick={() => { setSplitActionError(''); void room.acceptSplitJob(roomSnapshot.splitJob.jobId!).catch(error => setSplitActionError(error instanceof Error ? error.message : String(error))); }}>Accept and process prompt</Button>{' '}
          <Button type="button" colors={colors} size="small" flashSuccess={false}
            onClick={() => room.rejectSplitJob(roomSnapshot.splitJob.jobId!)}>Decline</Button>
        </div>}
        {roomSnapshot.splitJob.phase !== 'offered' && <details open={['waiting-peer', 'running', 'complete', 'cancelled', 'error'].includes(roomSnapshot.splitJob.phase)}>
          <summary>Shared model · SmolLM2 135M</summary>
          <p>Your Mac keeps the prompt. The other Mac receives model activations and returns token IDs.</p>
          {!splitAvailability.available && <p role="status">Unavailable: {splitAvailability.reason}</p>}
          {roomSnapshot.splitJob.role === 'rank0' && roomSnapshot.splitJob.phase === 'waiting-peer' && <div>
            <p>{roomSnapshot.splitJob.message}</p>
            <Button type="button" colors={colors} size="small" flashSuccess={false}
              onClick={() => room.cancelSplitJob()}>Cancel request</Button>
          </div>}
          {roomSnapshot.splitJob.phase === 'running' && <div>
            <p>{roomSnapshot.splitJob.message}</p>
            <Button type="button" colors={colors} size="small" flashSuccess={false}
              onClick={() => room.cancelSplitJob()}>Cancel split job</Button>
          </div>}
          {roomSnapshot.splitJob.phase === 'complete' && <div>
            {roomSnapshot.splitJob.answer && <div aria-label="Model response" style={{ margin: '1rem 0', fontSize: '1.05em', lineHeight: 1.5 }}>
              <strong>Model response</strong>
              <p style={{ margin: '0.4rem 0 0' }}>{roomSnapshot.splitJob.answer}</p>
            </div>}
          </div>}
          {roomSnapshot.splitJob.phase === 'error' && <p role="alert">{roomSnapshot.splitJob.message}</p>}
          {roomSnapshot.splitJob.phase === 'cancelled' && <p role="status">{roomSnapshot.splitJob.message}</p>}
          {splitActionError && <p role="alert">{splitActionError}</p>}
          {splitAvailability.available && splitAvailability.role === 'rank0' && !['waiting-peer', 'running'].includes(roomSnapshot.splitJob.phase) && <form onSubmit={event => {
            event.preventDefault(); setSplitActionError('');
            void room.startSplitJob(splitPrompt).then(() => setSplitPrompt('')).catch(error => setSplitActionError(error instanceof Error ? error.message : String(error)));
          }}>
            <TextArea label="Prompt to share" value={splitPrompt} onChange={event => setSplitPrompt(event.currentTarget.value)} rows={3} maxLength={4_096} />
            <Button type="submit" colors={colors} size="small" variant="primary" flashSuccess={false}
              disabled={!splitPrompt.trim()}>Send to peer</Button>
          </form>}
          {splitAvailability.available && splitAvailability.role === 'rank1' && roomSnapshot.splitJob.phase === 'idle' && <p>This device is ready to process a peer-approved prompt as the second stage.</p>}
          <details>
            <summary>Model and request limits</summary>
            <p>Optional research model, separate from usual Chat. Each Mac runs 15 consecutive layers. Maximum {MESH_SPLIT_LIMITS.maxPromptTokens} input tokens, {MESH_SPLIT_LIMITS.maxOutputTokens} output tokens, eight activation positions per message, one job per room, and a two-minute request lifetime.</p>
            <small>Model: {MESH_SPLIT_MODEL.modelId}@{MESH_SPLIT_MODEL.revision}. Manifest SHA-256: <code style={{ overflowWrap: 'anywhere' }}>{MESH_SPLIT_MODEL.manifestSha256}</code>. BF16 activations, hidden size {MESH_SPLIT_MODEL.hiddenSize}, {MESH_SPLIT_MODEL.activationBytesPerPosition} bytes per position.</small>
          </details>
        </details>}
      </section>
      <LinkLatency key={snapshot.roomId} room={room} />
    </section>
  );
}
