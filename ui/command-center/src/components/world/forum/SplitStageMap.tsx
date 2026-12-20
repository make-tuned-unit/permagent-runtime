import { useEffect, useState } from 'react';
import { MESH_SPLIT_LIMITS, type MeshSplitRole } from '../../../services/meshSplitExecutor';
import type { MeshRoomController, MeshRoomSnapshot, MeshSplitProgress } from './meshRoom';
import './splitStageMap.css';

function Stage({ name, first }: { name: string; first: boolean }) {
  return <div className="mesh-stage">
    <bdi>{name}</bdi>
    <span>{first ? 'Reads prompt' : 'Picks tokens'}</span>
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
  const running = phase === 'running';
  const link = snapshot.icePath === 'direct' ? 'Direct' : snapshot.icePath === 'relay' ? 'Relay' : 'WebRTC';
  const state = phase === 'waiting-peer' ? 'Awaiting approval' : phase === 'offered' ? 'Your approval needed'
    : running ? sample?.tokenExchanges ? 'Generating' : 'Reading prompt'
      : 'Local stage ready';

  return <section className="mesh-stage-map" aria-label="Shared model stages">
    <div className="mesh-stage-row">
      <Stage name={role === 'rank0' ? 'This Mac' : peer} first />
      <div className="mesh-link">
        <svg aria-hidden viewBox="0 0 56 28" fill="none" stroke="currentColor" strokeWidth="1.5">
          <path d="M2 8h50m-6-5 6 5-6 5M54 20H4m6-5-6 5 6 5" />
          {running && <path className="mesh-current" d="M2 8h50M54 20H4" />}
        </svg>
        {link}
      </div>
      <Stage name={role === 'rank1' ? 'This Mac' : peer} first={false} />
    </div>
    <div className="mesh-stage-readout">
      <strong role="status">{state}</strong>
      {live && sample && <span>{Math.ceil(sample.remainingMs / 1000)}s left</span>}
    </div>
    {live && (running && sample ? <>
      <div className="mesh-stage-readout">
        <span>{sample.promptPositions} input tokens</span>
        <span>{sample.tokenExchanges} / {outputLimit} token steps</span>
      </div>
      <progress aria-label="Token exchanges" max={outputLimit} value={sample.tokenExchanges} />
    </> : <span>Up to {MESH_SPLIT_LIMITS.maxPromptTokens} input · {outputLimit} output tokens</span>)}
    <small>Device keys verified · Compute opt-ins checked</small>
  </section>;
}
