import { useEffect, useState } from 'react';
import { MESH_SPLIT_LIMITS, type MeshSplitRole } from '../../../services/meshSplitExecutor';
import type { MeshRoomController, MeshRoomSnapshot, MeshSplitProgress } from './meshRoom';
import './splitStageMap.css';

function Stage({ name, first, local }: { name: string; first: boolean; local?: boolean }) {
  return <div className="mesh-stage">
    <bdi>{name}</bdi>
    <span>{local && 'This Mac · '}{first ? 'Reads prompt' : 'Picks tokens'}</span>
    <span className="mesh-layers" aria-hidden />
    <span>Layers {first ? '1–15' : '16–30'}</span>
  </div>;
}

/** Sample only these counters. The room and the 3D scene do not re-render
 * with individual tokens. Never render the prompt, keys or token IDs here. */
export function SplitStageMap({ room, snapshot, role }: {
  room: MeshRoomController;
  snapshot: MeshRoomSnapshot;
  role: MeshSplitRole;
}) {
  const { jobId, phase, outputLimit } = snapshot.splitJob;
  const live = phase === 'running' || phase === 'offered' || phase === 'waiting-peer';
  const [sample, setSample] = useState<MeshSplitProgress | null>(null);
  useEffect(() => {
    if (!live || !jobId) return;
    const read = () => setSample(room.getSplitProgress(jobId));
    read();
    const id = setInterval(read, 500);
    return () => clearInterval(id);
  }, [room, live, jobId]);
  const peer = snapshot.peerAgent;
  if (!peer || !snapshot.peerPresent || snapshot.trust !== 'verified') return null;
  const completed = phase === 'complete' && snapshot.splitJob.role === role && snapshot.splitJob.peerAgentId === peer;
  const receipt = completed ? snapshot.splitJob.receipt : undefined;
  const running = phase === 'running';
  const counts = receipt ?? (running ? sample : null);
  const link = snapshot.icePath === 'direct' ? 'Direct' : snapshot.icePath === 'relay' ? 'Relay' : 'WebRTC';
  const state = phase === 'waiting-peer' ? 'Awaiting approval' : phase === 'offered' ? 'Your approval needed'
    : running ? sample?.tokenExchanges ? 'Generating' : 'Reading prompt'
      : receipt ? 'Run receipt' : 'Local stage ready';

  return <section className="mesh-stage-map" aria-label={receipt ? 'Local split receipt' : 'Shared model stages'}>
    <div className="mesh-stage-row">
      <Stage name={receipt?.requesterAgentId ?? (role === 'rank0' ? 'This Mac' : peer)}
        local={!!receipt && role === 'rank0'} first />
      <div className="mesh-link">
        <svg aria-hidden viewBox="0 0 56 28" fill="none" stroke="currentColor" strokeWidth="1.5">
          <path d="M2 8h50m-6-5 6 5-6 5M54 20H4m6-5-6 5 6 5" />
          {running && <path className="mesh-current" d="M2 8h50M54 20H4" />}
        </svg>
        {!receipt && link}
      </div>
      <Stage name={receipt?.contributorAgentId ?? (role === 'rank1' ? 'This Mac' : peer)}
        local={!!receipt && role === 'rank1'} first={false} />
    </div>
    <div className="mesh-stage-readout">
      <strong role="status">{state}</strong>
      {live && sample && <span>{Math.ceil(sample.remainingMs / 1000)}s left</span>}
      {receipt && <span>{(receipt.activationBytes / 1024).toFixed(1)} KiB of activations {role === 'rank0' ? 'sent' : 'received'}</span>}
    </div>
    {counts ? <>
      <div className="mesh-stage-readout">
        <span>{counts.promptPositions} input tokens</span>
        <span>{counts.tokenExchanges} / {outputLimit} token steps</span>
      </div>
      {running && <progress aria-label="Token exchanges" max={outputLimit} value={counts.tokenExchanges} />}
    </> : live && <span>Up to {MESH_SPLIT_LIMITS.maxPromptTokens} input · {outputLimit} output tokens</span>}
    <small>Device keys verified · Compute opt-ins checked{receipt && ' · Request accepted'}</small>
    {receipt && <small>Measured on this Mac. Hardware and remote execution are unverified.</small>}
  </section>;
}
