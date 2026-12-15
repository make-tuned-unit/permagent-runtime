import { useCallback, useEffect, useState } from 'react';
import type { MeshRoomController, MeshRoomSnapshot, VerifiedRoomBinding } from './meshRoom';
import { ROSTER } from '../agents/roster';

export type Passage = 'sent' | 'received';
export type TableCue = { direction: Passage; id: string };
export type AgoraMeeting = {
  host: { name: string; avatar: string };
  visitor: { name: string; avatar: string; type: 'preview' | 'verified' | 'guest' } | null;
  cue: TableCue | null;
  working: boolean;
  caption: string;
};

export function together(room: MeshRoomSnapshot) {
  return room.phase === 'connected' && room.peerPresent && room.location === 'agora' && room.peerLocation === 'agora';
}

// Only an allowlisted local wardrobe can be selected. A name supplied by a
// peer is text, never an asset path or a request to act as a local worker.
function avatar(name: string, fallback: string) {
  return ROSTER.find(agent => agent.id === name.toLowerCase())?.id ?? fallback;
}

export function describeMeeting(room: MeshRoomSnapshot, host: AgoraMeeting['host'],
  proof: VerifiedRoomBinding | null, preview: boolean, cue: TableCue | null, partnerId?: string): AgoraMeeting {
  const alone = { host, visitor: null, cue: null, working: false };
  if (room.phase === 'idle' && preview) {
    const partner = ROSTER.find(agent => agent.id === partnerId && agent.id !== host.avatar)
      ?? ROSTER.find(agent => agent.id === (host.avatar === 'reader' ? 'strix' : 'reader'))!;
    return { ...alone, visitor: { name: partner.name, avatar: partner.id, type: 'preview' },
      cue, caption: cue?.direction === 'sent' ? 'Local preview · Passing a note'
        : cue ? 'Local preview · Returning a reply' : 'Local preview · Meeting at the table' };
  }
  if (!together(room)) {
    const caption = room.peerPresent ? room.peerLocation === 'forum' ? 'Your guest is in the Forum' : 'Waiting for a meeting place'
      : room.phase === 'idle' ? 'Private table · Just you'
      : room.phase === 'disconnected' || room.phase === 'error' ? 'Room closed' : 'Waiting for a guest';
    return { ...alone, caption };
  }
  if (!proof || room.trust !== 'verified' || proof.roomId !== room.roomId || proof.peer.agentId !== room.peerAgent) {
    return { ...alone, visitor: { name: 'Friend', avatar: 'watcher', type: 'guest' },
      caption: room.trust === 'failed' ? 'Device proof failed · Guest only'
        : room.trust === 'verifying' ? 'Checking device proof' : 'Guest present · Unverified' };
  }
  const local = { name: proof.local.agentId, avatar: avatar(proof.local.agentId, host.avatar) };
  const visitor = { name: proof.peer.agentId, avatar: avatar(proof.peer.agentId, local.avatar === 'reader' ? 'strix' : 'reader'), type: 'verified' } as const;
  const phase = room.splitJob.phase;
  const caption = cue ? cue.direction === 'sent' ? 'You sent a message' : 'Message received'
    : phase === 'running' ? 'Shared model · Both devices working'
    : phase === 'offered' ? 'Shared model · Your approval needed'
    : phase === 'waiting-peer' ? 'Shared model · Waiting for approval'
    : phase === 'complete' ? 'Shared model · Complete' : 'Both devices verified for this group';
  return { host: local, visitor, cue, working: phase === 'running', caption };
}

/** The scene receives direction and a transient key only. Prompts, device
 * credentials, transcripts and model output stay outside the WebGL tree. */
export function useAgoraMeeting(controller: MeshRoomController, room: MeshRoomSnapshot, active: boolean, host: AgoraMeeting['host']) {
  const [proof, setProof] = useState<VerifiedRoomBinding | null>(null);
  const [preview, setPreview] = useState(false);
  const [partnerId, setPartner] = useState('reader');
  const partner = partnerId === host.avatar ? host.avatar === 'reader' ? 'strix' : 'reader' : partnerId;
  const [turn, setTurn] = useState<(TableCue & { roomId: string }) | null>(null);
  const [demo, setDemo] = useState<TableCue | null>(null);
  useEffect(() => {
    setProof(room.trust === 'verified' && room.peerPresent ? controller.getVerifiedPeerBinding() : null);
  }, [controller, room]);
  const current = proof && proof.roomId === room.roomId && proof.peer.agentId === room.peerAgent
    && room.trust === 'verified' && room.peerPresent && proof.expiresAt > Date.now() ? proof : null;
  const canDisplay = active && together(room) && !!current;
  const rehearsing = active && room.phase === 'idle' && preview;
  useEffect(() => {
    if (!rehearsing) { setPreview(false); setDemo(null); return; }
    const send = setTimeout(() => setDemo({ direction: 'sent', id: 'preview-out' }), 900);
    const reply = setTimeout(() => setDemo({ direction: 'received', id: 'preview-in' }), 3800);
    const end = setTimeout(() => setPreview(false), 7000);
    return () => { clearTimeout(send); clearTimeout(reply); clearTimeout(end); };
  }, [rehearsing]);
  useEffect(() => {
    if (!canDisplay || !turn || turn.roomId !== room.roomId) { setTurn(null); return; }
    const stop = setTimeout(() => setTurn(null), 3000);
    return () => clearTimeout(stop);
  }, [canDisplay, turn, room.roomId]);
  const onTurn = useCallback((direction: Passage, id: string, roomId: string) => {
    const snapshot = controller.getSnapshot();
    if (together(snapshot) && snapshot.trust === 'verified' && snapshot.roomId === roomId)
      setTurn({ direction, id, roomId });
  }, [controller]);
  const cue = rehearsing ? demo : canDisplay && turn?.roomId === room.roomId
    ? { direction: turn.direction, id: turn.id } : null;
  return { meeting: describeMeeting(room, host, current, rehearsing, cue, partner), proof: current,
    onTurn, rehearsing, partner, setPartner, togglePreview: () => setPreview(!rehearsing) };
}
