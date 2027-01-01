import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type FormEvent } from 'react';
import { Segmented } from '../../common/SegmentedControl';
import { SplitStageMap } from './SplitStageMap';
import { Button } from '../../common/Button';
import { TextArea, TextField } from '../../common/Field';
import { useTheme } from '../../../styles/useTheme';
import type { SplitTiming } from './splitTiming';
import type { MeshLinkDiagnostics, MeshRoomController } from './meshRoom';
import { AgentHandoff } from './AgentHandoff';
import { createRoomText } from './roomHandoff';
import { MESH_OUTPUT_LIMITS, MESH_SPLIT_LIMITS, MESH_SPLIT_MODEL } from '../../../services/meshSplitExecutor';

const ms = (n: number) => `${n.toLocaleString(undefined, { maximumFractionDigits: 1 })} ms`;
const kib = (n: number) => `${(n / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 })} KiB`;

function RunDetails({ timing }: { timing: SplitTiming }) {
  return <details>
    <summary>Run details · {timing.generatedTokens} output tokens in {ms(timing.totalMs)}</summary>
    <div className="verified-link-estimate">
      <dl className="verified-link-readout">
        <div><dt>Prompt with template</dt><dd>{timing.promptPositions} tokens</dd></div>
        {timing.firstTokenMs !== null && <div><dt>First token</dt><dd>{ms(timing.firstTokenMs)}</dd></div>}
        {timing.decodeTokensPerSecond != null && <div><dt>Decode speed</dt><dd>{timing.decodeTokensPerSecond.toLocaleString(undefined, { maximumFractionDigits: 1 })} tokens/s</dd></div>}
        {timing.medianGapMs !== null && <div><dt>Median gap</dt><dd>{ms(timing.medianGapMs)}</dd></div>}
        {timing.p95GapMs !== null && <div><dt>95th percentile gap</dt><dd>{ms(timing.p95GapMs)}</dd></div>}
        <div><dt>Activation messages sent</dt><dd>{kib(timing.activationPacketBytes)}</dd></div>
      </dl>
      <small>Measured on this Mac from peer acceptance, including both runners and the link. Message sizes include JSON and base64, excluding transport headers and replies.</small>
    </div>
  </details>;
}

function LinkLatency({ room }: { room: MeshRoomController }) {
  const { colors } = useTheme();
  const [reading, setReading] = useState(false);
  const [result, setResult] = useState('');
  const [tokens, setTokens] = useState('128');
  const [sample, setSample] = useState<MeshLinkDiagnostics | null>(null);
  const [output, setOutput] = useState('32');
  const prompt = Number(tokens);
  const generated = Number(output);
  const { maxPromptTokens, maxOutputTokens, maxChunkPositions } = MESH_SPLIT_LIMITS;
  const valid = Number.isInteger(prompt) && prompt >= 1 && prompt <= maxPromptTokens
    && Number.isInteger(generated) && generated >= 1 && generated <= maxOutputTokens;
  // Nonfinal prefill chunks stream without a return. The last prefill chunk
  // obtains token one. All subsequent tokens require one serial exchange.
  const encoded = Math.ceil(MESH_SPLIT_MODEL.activationBytesPerPosition / 3) * 4;
  const rtt = sample?.roundTripTimeMs;
  const uploadBps = sample?.availableOutgoingBitrateBps;
  const transfer = uploadBps != null && uploadBps > 0 ? encoded * 8_000 / uploadBps : null;
  const first = rtt != null && transfer !== null ? rtt + prompt * transfer : null;
  const next = rtt != null && transfer !== null ? rtt + transfer : null;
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
            Prompt with template
            <TextField type="number" min={1} max={maxPromptTokens} step={1} size="small"
              value={tokens} onChange={event => setTokens(event.currentTarget.value)} />
          </label>
          <label className="verified-link-token-count">
            Output tokens
            <TextField type="number" min={1} max={maxOutputTokens} step={1} size="small"
              value={output} onChange={event => setOutput(event.currentTarget.value)} />
          </label>
          {!valid && <p role="alert">Use 1–{maxPromptTokens} prompt tokens and 1–{maxOutputTokens} output tokens. Enter whole numbers.</p>}
          {valid && <>
            <dl className="verified-link-readout" aria-live="polite">
              <div><dt>Prompt messages</dt><dd>{Math.ceil(prompt / maxChunkPositions)}</dd></div>
              <div><dt>Encoded activations</dt><dd>{kib((prompt + generated - 1) * encoded)}</dd></div>
              {uploadBps != null && uploadBps > 0 && (
                <div><dt>Browser upload estimate</dt><dd>{(uploadBps / 1_000_000).toFixed(2)} Mbps</dd></div>
              )}
              {first !== null && next !== null && <>
                <div><dt>Network to first token</dt><dd>{ms(first)}</dd></div>
                {generated > 1 && <div><dt>Each later token</dt><dd>{ms(next)}</dd></div>}
                <div><dt>Estimated network time</dt><dd>{ms(first + (generated - 1) * next)}</dd></div>
              </>}
            </dl>
            {first === null && <p>{sample ? 'A time estimate needs both round-trip latency and upload capacity from the browser.'
              : 'Check link latency to read this connection.'}</p>}
            {first !== null && next !== null && generated > 1 && (
              <p>{first > next * (generated - 1) ? 'The prompt accounts for most of this estimate. A shorter prompt will help.'
                : 'Waiting for output accounts for most of this estimate. A shorter answer will help.'}</p>
            )}
          </>}
          <small>From this Mac as requester. Prompt chunks stream in order. Each output costs one round trip. Uses base64 payload sizes and a browser bitrate estimate. Excludes model time, queueing, reply bytes and protocol overhead.</small>
        </div>
      </details>
    </div>
  );
}

/** Plain text only. The room adapter owns the cryptographic transport checks. */
export type OnRoomTurn = (direction: 'sent' | 'received', id: string, roomId: string) => void;
export function VerifiedRoomText({ room, onTurn }: { room: MeshRoomController; onTurn?: OnRoomTurn }) {
  const { colors } = useTheme();
  const { session, share } = useMemo(() => createRoomText(room), [room]);
  const snapshot = useSyncExternalStore(session.subscribe, session.getSnapshot, session.getSnapshot);
  const roomSnapshot = useSyncExternalStore(room.subscribe, room.getSnapshot, room.getSnapshot);
  const [draft, setDraft] = useState('');
  const [status, setStatus] = useState('');
  const [splitPrompt, setSplitPrompt] = useState('');
  const [limit, setLimit] = useState(String(MESH_SPLIT_LIMITS.maxOutputTokens));
  const job = roomSnapshot.splitJob;
  const activeJob = ['offered', 'waiting-peer', 'running'].includes(job.phase);
  type Availability = Awaited<ReturnType<MeshRoomController['getSplitAvailability']>>;
  // Do not hold the answer in the availability cache after this job is cleared.
  const checkKey = useMemo(() => ({}), [room, job]);
  const [checked, setChecked] = useState<{ key: typeof checkKey; result: Availability }>();
  const splitAvailability: Availability = checked?.key === checkKey ? checked.result
    : { available: false, reason: 'Checking the pinned local runner…' };
  const complete = job.phase === 'complete' && job.peerAgentId === roomSnapshot.peerAgent
    && job.resultExpiresAt !== undefined && job.resultExpiresAt > Date.now()
    && splitAvailability.available && splitAvailability.role === job.role;
  const stageRole = activeJob ? job.role
    : splitAvailability.available && (job.phase !== 'complete' || complete) ? splitAvailability.role : null;
  const stages = stageRole && <SplitStageMap key={job.jobId ?? 'ready'} room={room} snapshot={roomSnapshot} role={stageRole} />;
  const [splitActionError, setSplitActionError] = useState('');
  const [starting, setStarting] = useState(false);
  const promptBytes = new TextEncoder().encode(splitPrompt.trim()).byteLength;
  const requestVersion = useRef(0);
  useEffect(() => {
    setSplitPrompt('');
    setSplitActionError('');
    setStarting(false);
    setLimit(String(MESH_SPLIT_LIMITS.maxOutputTokens));
    return () => { requestVersion.current++; };
  }, [room, snapshot.roomId, snapshot.peerAgentId, snapshot.active]);

  useEffect(() => {
    if (roomSnapshot.splitJob.phase === 'complete') setSplitPrompt('');
  }, [roomSnapshot.splitJob.phase]);

  const latest = snapshot.messages[snapshot.messages.length - 1];
  const seen = useRef<string>();
  useEffect(() => {
    if (!latest || !snapshot.active || !snapshot.roomId || seen.current === latest.id) return;
    seen.current = latest.id;
    onTurn?.(latest.direction, latest.id, snapshot.roomId);
  }, [latest, snapshot.active, snapshot.roomId, onTurn]);

  useEffect(() => { session.refresh(); setStatus(''); }, [session, roomSnapshot]);
  useEffect(() => {
    session.connect();
    return () => session.dispose();
  }, [session]);
  useEffect(() => { setDraft(''); }, [snapshot.roomId, snapshot.peerAgentId, snapshot.active]);
  useEffect(() => {
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    if (!snapshot.active || activeJob || typeof room.getSplitAvailability !== 'function') {
      setChecked(undefined);
      return;
    }
    void room.getSplitAvailability().then(result => {
      if (!active) return;
      const expires = job.phase === 'complete'
        ? Math.min(job.resultExpiresAt ?? 0, result.expiresAt ?? Infinity)
        : result.expiresAt;
      if (result.available && expires !== undefined) {
        // Group presence can outlive compute permission. The controller
        // independently rechecks the durable roster before every admission.
        const expire = () => {
          if (!active) return;
          const left = expires - Date.now();
          if (left > 0) timer = setTimeout(expire, Math.min(left, 2_147_483_647));
          else setChecked({ key: checkKey, result: { available: false, reason: 'Compute permission expired. Reconnect to verify both devices.' } });
        };
        setChecked({ key: checkKey, result });
        expire();
      } else setChecked({ key: checkKey, result });
    }).catch(() => {
      if (active) setChecked({ key: checkKey, result: { available: false, reason: 'Couldn’t verify the local stage.' } });
    });
    return () => { active = false; clearTimeout(timer); };
  }, [room, snapshot.active, snapshot.roomId, snapshot.peerAgentId, roomSnapshot.trust, roomSnapshot.peerPresent, job, activeJob, checkKey]);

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

  if (!snapshot.active || !roomSnapshot.peerPresent || roomSnapshot.trust !== 'verified'
    || roomSnapshot.roomId !== snapshot.roomId || roomSnapshot.peerAgent !== snapshot.peerAgentId) return null;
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
      <AgentHandoff key={`handoff-${snapshot.roomId}`} room={room} share={share} resultId={complete ? job.jobId : null} />
      <section aria-label="Two-device split inference" className="verified-room-split-inference">
        {roomSnapshot.splitJob.phase === 'offered' && roomSnapshot.splitJob.jobId && <div>
          <h4>Shared model · SmolLM2 135M</h4>
          {stages}
          <p>This Mac returns token IDs while the initiating Mac keeps its prompt text. Activations can reveal prompt content. Only accept work from someone you trust.</p>
          {splitActionError && <p role="alert">{splitActionError}</p>}
          <Button type="button" colors={colors} size="small" variant="primary" flashSuccess={false}
            onClick={() => { setSplitActionError(''); void room.acceptSplitJob(roomSnapshot.splitJob.jobId!).catch(error => setSplitActionError(error instanceof Error ? error.message : String(error))); }}>Accept and process prompt</Button>{' '}
          <Button type="button" colors={colors} size="small" flashSuccess={false}
            onClick={() => room.rejectSplitJob(roomSnapshot.splitJob.jobId!)}>Decline</Button>
        </div>}
        {roomSnapshot.splitJob.phase !== 'offered' && <details open={['waiting-peer', 'running', 'complete', 'cancelled', 'error'].includes(roomSnapshot.splitJob.phase)}>
          <summary>Shared model · SmolLM2 135M</summary>
          {stages}
          {!activeJob && <p>Both participants may learn the content. Use public test material only. Chat history stays out of this request.</p>}
          {!activeJob && !splitAvailability.available && <p role="status">{splitAvailability.reason}</p>}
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
          {complete && <div>
            {(!job.receipt || stageRole !== job.role) && <p role="status">{job.message}</p>}
            {roomSnapshot.splitJob.role === 'rank0' && !roomSnapshot.splitJob.answer && <p>The model stopped without returning text. Try a more specific prompt.</p>}
            {roomSnapshot.splitJob.timing && <RunDetails timing={roomSnapshot.splitJob.timing} />}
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
            if (starting || !promptBytes || promptBytes > 4096) return;
            const version = requestVersion.current;
            setStarting(true);
            const request = Number(limit) === MESH_SPLIT_LIMITS.maxOutputTokens
              ? room.startSplitJob(splitPrompt) : room.startSplitJob(splitPrompt, Number(limit));
            void request.catch(error => {
              if (requestVersion.current === version) setSplitActionError(error instanceof Error ? error.message : String(error));
            }).finally(() => { if (requestVersion.current === version) setStarting(false); });
          }}>
            <TextArea disabled={starting} label="Prompt to share" value={splitPrompt} onChange={event => setSplitPrompt(event.currentTarget.value)} rows={3} maxLength={4_096} />
            {promptBytes > 4096 && <p role="alert">Shorten this prompt to 4,096 UTF-8 bytes or less.</p>}
            <span>Output token limit</span>
            <Segmented kind="value" label="Output token limit" value={limit} onChange={setLimit}
              items={MESH_OUTPUT_LIMITS.map(value => ({ key: String(value), label: value, disabled: starting }))} />
            {Number(limit) < MESH_SPLIT_LIMITS.maxOutputTokens && <small>Older peers may require 64 tokens.</small>}
            <Button type="submit" colors={colors} size="small" variant="primary" flashSuccess={false}
              disabled={starting || !promptBytes || promptBytes > 4096}>{starting ? 'Checking runner…' : 'Send to peer'}</Button>
          </form>}
          {splitAvailability.available && splitAvailability.role === 'rank1' && roomSnapshot.splitJob.phase === 'idle' && <p>You decide whether to accept each prompt.</p>}
          <details>
            <summary>Model and request limits</summary>
            <p>Optional research model, separate from usual Chat. Each Mac runs 15 consecutive layers. Maximum {MESH_SPLIT_LIMITS.maxPromptTokens} input tokens, {MESH_SPLIT_LIMITS.maxOutputTokens} output tokens, eight activation positions per message, one job per room, and a two-minute request lifetime.</p>
            <small>Model: {MESH_SPLIT_MODEL.modelId}@{MESH_SPLIT_MODEL.revision}. Manifest SHA-256: <code style={{ overflowWrap: 'anywhere' }}>{MESH_SPLIT_MODEL.manifestSha256}</code>. BF16 activations, hidden size {MESH_SPLIT_MODEL.hiddenSize}, {MESH_SPLIT_MODEL.activationBytesPerPosition} bytes per position.</small>
          </details>
        </details>}
      </section>
      <LinkLatency key={`latency-${snapshot.roomId}`} room={room} />
    </section>
  );
}
