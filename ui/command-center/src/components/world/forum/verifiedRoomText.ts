import type { VerifiedRoomBinding, VerifiedRoomText } from './meshRoom';

export const VERIFIED_TEXT_MAX_BYTES = 2_000;
export const VERIFIED_TEXT_HISTORY_LIMIT = 100;

export interface VerifiedTextAdapter {
  getVerifiedPeerBinding(): VerifiedRoomBinding | null;
  publishVerifiedText(body: string): void;
  subscribeVerifiedText(listener: (message: VerifiedRoomText) => void): () => void;
}

export interface VerifiedTextEntry {
  id: string;
  body: string;
  senderAgentId: string;
  senderDeviceKeyId: string;
  direction: 'sent' | 'received';
  receivedAt: number;
}

export interface VerifiedTextSnapshot {
  active: boolean;
  groupId: string | null;
  roomId: string | null;
  peerAgentId: string | null;
  messages: readonly VerifiedTextEntry[];
}

export type VerifiedTextSendResult =
  | { ok: true }
  | { ok: false; reason: 'unverified' | 'empty' | 'too_long' | 'send_failed' };

function usableBinding(binding: VerifiedRoomBinding | null, now: number): binding is VerifiedRoomBinding {
  return !!binding && Number.isFinite(binding.expiresAt) && binding.expiresAt > now
    && !!binding.groupId && binding.groupId === binding.local.groupId && binding.groupId === binding.peer.groupId
    && !!binding.roomId && binding.roomId === binding.sessionId
    && !!binding.local.agentId && !!binding.local.deviceKeyId
    && !!binding.peer.agentId && !!binding.peer.deviceKeyId
    && binding.local.scopes.includes('presence') && binding.peer.scopes.includes('presence')
    && binding.scopes.includes('presence')
    && (binding.pinAssurance === 'founder-created' || binding.pinAssurance === 'out-of-band-confirmed')
    && !!binding.localDtlsFingerprint && !!binding.remoteDtlsFingerprint;
}

function bindingKey(b: VerifiedRoomBinding): string {
  return [b.groupId, b.roomId, b.sessionId, b.local.deviceKeyId, b.peer.deviceKeyId,
    b.localDtlsFingerprint, b.remoteDtlsFingerprint].join('\u0000');
}

export class VerifiedRoomTextSession {
  private readonly listeners = new Set<() => void>();
  private stopMessages: (() => void) | null = null;
  private currentKey: string | null = null;
  private snapshot: VerifiedTextSnapshot = {
    active: false, groupId: null, roomId: null, peerAgentId: null, messages: [],
  };

  constructor(private readonly adapter: VerifiedTextAdapter, private readonly now: () => number = Date.now) {}

  // Attach only after React commits. StrictMode can render an abandoned
  // session and can detach and reattach the same mounted instance.
  connect() {
    this.stopMessages ??= this.adapter.subscribeVerifiedText((message) => this.receive(message));
    this.refresh();
    return this;
  }

  getSnapshot = (): VerifiedTextSnapshot => this.snapshot;
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  refresh(): void {
    const binding = this.adapter.getVerifiedPeerBinding();
    if (!usableBinding(binding, this.now())) {
      this.currentKey = null;
      this.setSnapshot({ active: false, groupId: null, roomId: null, peerAgentId: null, messages: [] });
      return;
    }
    const key = bindingKey(binding);
    const same = this.currentKey === key;
    this.currentKey = key;
    this.setSnapshot({
      active: true, groupId: binding.groupId, roomId: binding.roomId,
      peerAgentId: binding.peer.agentId, messages: same ? this.snapshot.messages : [],
    });
  }

  send(body: string): VerifiedTextSendResult {
    const binding = this.adapter.getVerifiedPeerBinding();
    if (!usableBinding(binding, this.now())) {
      this.refresh();
      return { ok: false, reason: 'unverified' };
    }
    const value = body.trim();
    if (!value) return { ok: false, reason: 'empty' };
    if (new TextEncoder().encode(value).byteLength > VERIFIED_TEXT_MAX_BYTES) return { ok: false, reason: 'too_long' };
    this.refresh();
    if (!this.snapshot.active || this.currentKey !== bindingKey(binding)) return { ok: false, reason: 'unverified' };
    try {
      // The transport derives sender and recipient device IDs from its current
      // verifier state; the caller cannot supply an identity or command.
      this.adapter.publishVerifiedText(value);
    } catch {
      this.refresh();
      return { ok: false, reason: 'send_failed' };
    }
    this.append({
      id: crypto.randomUUID(), body: value, senderAgentId: binding.local.agentId,
      senderDeviceKeyId: binding.local.deviceKeyId, direction: 'sent', receivedAt: this.now(),
    });
    return { ok: true };
  }

  dispose(): void {
    this.stopMessages?.();
    this.stopMessages = null;
    this.currentKey = null;
    this.snapshot = { active: false, groupId: null, roomId: null, peerAgentId: null, messages: [] };
    this.listeners.clear();
  }

  private receive(message: VerifiedRoomText): void {
    const binding = this.adapter.getVerifiedPeerBinding();
    if (!usableBinding(binding, this.now()) || !this.snapshot.active || this.currentKey !== bindingKey(binding)) {
      this.refresh();
      return;
    }
    if (message.senderDeviceKeyId !== binding.peer.deviceKeyId
      || message.senderAgentId !== binding.peer.agentId
      || !message.body.trim()
      || new TextEncoder().encode(message.body).byteLength > VERIFIED_TEXT_MAX_BYTES) return;
    this.append({
      id: crypto.randomUUID(), body: message.body, senderAgentId: binding.peer.agentId,
      senderDeviceKeyId: binding.peer.deviceKeyId, direction: 'received', receivedAt: message.receivedAt,
    });
  }

  private append(entry: VerifiedTextEntry): void {
    this.setSnapshot({ ...this.snapshot, messages: [...this.snapshot.messages, entry].slice(-VERIFIED_TEXT_HISTORY_LIMIT) });
  }

  private setSnapshot(next: VerifiedTextSnapshot): void {
    if (this.snapshot.active === next.active && this.snapshot.groupId === next.groupId
      && this.snapshot.roomId === next.roomId && this.snapshot.peerAgentId === next.peerAgentId
      && this.snapshot.messages === next.messages) return;
    this.snapshot = next;
    this.listeners.forEach((listener) => listener());
  }
}
