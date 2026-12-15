import { createContext, useEffect, useSyncExternalStore } from 'react';
import { navigateToTool } from '../../../lib/store';
import type { MeshRoomSnapshot } from './meshRoom';

type RoomProof = Pick<MeshRoomSnapshot, 'phase' | 'peerPresent' | 'trust' | 'peerAgent'>;
export const PassportRoom = createContext<{ room: RoomProof; openAgora: () => void } | null>(null);

// The World workspace can mount after the Settings view transition. Keep
// only a one-shot navigation request here, never a room, key or credential.
let pending = false;
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
function requested() { return pending; }
function setRequest(value: boolean) {
  pending = value;
  listeners.forEach(listener => listener());
}

export function openIdentityAgora() {
  if (!navigateToTool('world')) return false;
  setRequest(true);
  return true;
}

export function useAgoraIdentityRequest(visible: boolean, enter: () => void) {
  const waiting = useSyncExternalStore(subscribe, requested, requested);
  useEffect(() => {
    if (!waiting || !visible || !pending) return;
    setRequest(false);
    enter();
  }, [waiting, visible, enter]);
}
