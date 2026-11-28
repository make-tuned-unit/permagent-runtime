/**
 * Session-only, two-person Agora presence over a WebRTC data channel.
 * Signaling is an offer/answer pasted privately by the two people. There is no
 * relay, daemon credential, peer directory, or inference/compute permission.
 */
export const MESH_SIGNAL_PROTOCOL = 'permagent-mesh-presence';
export const MESH_SIGNAL_TTL_MS = 5 * 60_000;
export const MESH_SIGNAL_MAX_CHARS = 64_000;
const MESH_CHANNEL = 'permagent-mesh-presence-v1';
const MAX_CANDIDATES = 64;
const HELLO = (roomId: string) => JSON.stringify({ v: 1, type: 'hello', roomId });
const LOCATION = (location: MeshRoomLocation) => JSON.stringify({ v: 1, type: 'location', location });

export type MeshRoomPhase = 'idle' | 'preparing' | 'waiting-answer' | 'connecting' | 'connected' | 'disconnected' | 'error';
export type MeshRoomLocation = 'agora' | 'forum';
export interface MeshRoomSnapshot {
  phase: MeshRoomPhase;
  peerPresent: boolean;
  roomId: string | null;
  location: MeshRoomLocation;
  peerLocation: MeshRoomLocation | null;
  signal: string;
  message: string;
}
type SignalDescription = { type: 'offer' | 'answer'; sdp: string };
type MeshSignal = {
  protocol: typeof MESH_SIGNAL_PROTOCOL;
  version: 1;
  roomId: string;
  createdAt: number;
  expiresAt: number;
  description: SignalDescription;
};

const IDLE: MeshRoomSnapshot = { phase: 'idle', peerPresent: false, roomId: null, location: 'agora', peerLocation: null, signal: '', message: '' };

function randomRoomId(): string {
  if (typeof crypto === 'undefined' || typeof crypto.randomUUID !== 'function') {
    throw new Error('This WebView cannot create a secure room ID. Update the app or use a supported browser.');
  }
  return crypto.randomUUID();
}

function signalText(roomId: string, description: SignalDescription, now: number, expiresAt = now + MESH_SIGNAL_TTL_MS): string {
  return JSON.stringify({
    protocol: MESH_SIGNAL_PROTOCOL,
    version: 1,
    roomId,
    createdAt: now,
    expiresAt,
    description,
  } satisfies MeshSignal);
}

function parseSignal(raw: string, expectedType: SignalDescription['type'], now: number): MeshSignal {
  if (typeof raw !== 'string' || raw.length === 0 || raw.length > MESH_SIGNAL_MAX_CHARS) {
    throw new Error('That invitation is empty or too large. Paste the complete, unedited code.');
  }
  let parsed: unknown;
  try { parsed = JSON.parse(raw); } catch { throw new Error('That is not a valid Mesh invitation code.'); }
  if (!parsed || typeof parsed !== 'object') throw new Error('That is not a valid Mesh invitation code.');
  const value = parsed as Partial<MeshSignal>;
  const desc = value.description;
  if (value.protocol !== MESH_SIGNAL_PROTOCOL || value.version !== 1 ||
      typeof value.roomId !== 'string' || !/^[0-9a-f-]{36}$/i.test(value.roomId) ||
      typeof value.createdAt !== 'number' || typeof value.expiresAt !== 'number' ||
      !desc || desc.type !== expectedType || typeof desc.sdp !== 'string' ||
      desc.sdp.length === 0 || desc.sdp.length > MESH_SIGNAL_MAX_CHARS ||
      !desc.sdp.startsWith('v=0\r\n')) {
    throw new Error('That code is not a compatible Mesh offer/answer. Copy it again from the other person.');
  }
  if (!Number.isFinite(value.createdAt) || !Number.isFinite(value.expiresAt) ||
      value.createdAt > now + 30_000 || value.expiresAt <= value.createdAt ||
      value.expiresAt - value.createdAt > MESH_SIGNAL_TTL_MS ||
      value.expiresAt <= now) {
    throw new Error('That invitation expired. Ask the other person to create a new one.');
  }
  const candidates = desc.sdp.split(/\r?\n/).filter(line => line.startsWith('a=candidate:')).length;
  if (candidates < 1 || candidates > MAX_CANDIDATES) {
    throw new Error('That invitation has no usable direct network path. Try both devices on the same LAN.');
  }
  return value as MeshSignal;
}

function candidatesIn(sdp: string): number {
  return sdp.split(/\r?\n/).filter(line => line.startsWith('a=candidate:')).length;
}

function waitForIceGathering(pc: RTCPeerConnection, timeoutMs: number): Promise<RTCSessionDescriptionInit> {
  if (pc.iceGatheringState === 'complete') {
    const description = pc.localDescription?.toJSON();
    return description ? Promise.resolve(description) : Promise.reject(new Error('WebRTC did not produce a local description.'));
  }
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => finish(new Error('Network candidate gathering timed out. Check local network permissions and try again.')), timeoutMs);
    const onChange = () => {
      if (pc.iceGatheringState === 'complete') finish();
    };
    const finish = (error?: Error) => {
      clearTimeout(timer);
      pc.removeEventListener('icegatheringstatechange', onChange);
      if (error) reject(error);
      else {
        const description = pc.localDescription?.toJSON();
        if (!description) reject(new Error('WebRTC did not produce a local description.'));
        else resolve(description);
      }
    };
    pc.addEventListener('icegatheringstatechange', onChange);
    onChange();
  });
}

function actionableError(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  return message.slice(0, 220);
}

/**
 * One local, in-memory room controller. `createDataChannel` / `ondatachannel`
 * permit one remote occupant; the data channel accepts only versioned hello
 * and bounded Agora/Forum location packets.
 */
export class MeshRoomController {
  private snapshot: MeshRoomSnapshot = IDLE;
  private listeners = new Set<() => void>();
  private pc: RTCPeerConnection | null = null;
  private channel: RTCDataChannel | null = null;
  private expiryTimer: ReturnType<typeof setTimeout> | null = null;
  private helloSent = false;
  private activeExpiresAt: number | null = null;

  constructor(
    private readonly makePeerConnection: () => RTCPeerConnection = () => new RTCPeerConnection({ iceServers: [] }),
    private readonly now: () => number = Date.now,
  ) {}

  getSnapshot = (): MeshRoomSnapshot => this.snapshot;
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  private publish(next: MeshRoomSnapshot) { this.snapshot = next; this.listeners.forEach(listener => listener()); }

  /** Share only the small, fixed set of room places; callers cannot send poses or URLs. */
  setLocation(location: MeshRoomLocation) {
    if (location !== 'agora' && location !== 'forum') throw new Error('Only Agora and Forum locations can be shared.');
    if (location === this.snapshot.location) return;
    this.publish({ ...this.snapshot, location });
    const channel = this.channel;
    if (channel?.readyState === 'open' && this.helloSent) this.sendLocation(channel, location);
  }

  async host(): Promise<string> {
    if (this.pc) throw new Error('A Mesh room is already active in this window. Leave it before creating another.');
    this.publish({ ...IDLE, phase: 'preparing', message: 'Preparing a private, one-person invite…' });
    let ownedPc: RTCPeerConnection | null = null;
    try {
      const roomId = randomRoomId();
      const pc = this.makePeerConnection();
      ownedPc = pc;
      this.pc = pc;
      pc.onconnectionstatechange = () => this.onConnectionState(pc);
      const channel = pc.createDataChannel(MESH_CHANNEL, { ordered: true });
      this.attachChannel(pc, channel, roomId);
      const offer = await pc.createOffer();
      if (this.pc !== pc) throw new Error('This Agora session was closed. Start again to create a fresh invitation.');
      await pc.setLocalDescription(offer);
      const local = await waitForIceGathering(pc, 12_000);
      if (this.pc !== pc) throw new Error('This Agora session was closed. Start again to create a fresh invitation.');
      const sdp = local.sdp ?? '';
      const candidateCount = candidatesIn(sdp);
      if (candidateCount < 1) throw new Error('No direct network candidate was found. Try both devices on the same LAN and allow local network access. This room has no relay service.');
      if (candidateCount > MAX_CANDIDATES) throw new Error('Too many network candidates were gathered. Check the network configuration and try again.');
      const createdAt = this.now();
      this.activeExpiresAt = createdAt + MESH_SIGNAL_TTL_MS;
      const signal = signalText(roomId, { type: 'offer', sdp }, createdAt, this.activeExpiresAt);
      this.setExpiry(roomId, this.activeExpiresAt);
      this.publish({ ...IDLE, phase: 'waiting-answer', peerPresent: false, roomId, signal, message: 'Share this one-time offer privately. It expires in five minutes.' });
      return signal;
    } catch (error) {
      if (!ownedPc || this.pc === ownedPc) this.fail(error);
      throw error;
    }
  }

  async join(offerText: string): Promise<string> {
    if (this.pc) throw new Error('A Mesh room is already active in this window. Leave it before joining another.');
    this.publish({ ...IDLE, phase: 'preparing', message: 'Checking the one-time offer…' });
    let ownedPc: RTCPeerConnection | null = null;
    try {
      const offer = parseSignal(offerText, 'offer', this.now());
      const pc = this.makePeerConnection();
      ownedPc = pc;
      this.pc = pc;
      pc.onconnectionstatechange = () => this.onConnectionState(pc);
      pc.ondatachannel = event => this.attachChannel(pc, event.channel, offer.roomId);
      await pc.setRemoteDescription(offer.description);
      if (this.pc !== pc) throw new Error('This Agora session was closed. Start again to join.');
      const answer = await pc.createAnswer();
      await pc.setLocalDescription(answer);
      const local = await waitForIceGathering(pc, 12_000);
      if (this.pc !== pc) throw new Error('This Agora session was closed. Start again to join.');
      if (offer.expiresAt <= this.now()) throw new Error('That invitation expired while preparing the answer. Ask the host to create a new offer.');
      const sdp = local.sdp ?? '';
      const candidateCount = candidatesIn(sdp);
      if (candidateCount < 1) throw new Error('No direct network candidate was found. Try both devices on the same LAN and allow local network access. This room has no relay service.');
      if (candidateCount > MAX_CANDIDATES) throw new Error('Too many network candidates were gathered. Check the network configuration and try again.');
      const signal = signalText(offer.roomId, { type: 'answer', sdp }, this.now(), offer.expiresAt);
      this.activeExpiresAt = offer.expiresAt;
      this.setExpiry(offer.roomId, offer.expiresAt);
      this.publish({ ...IDLE, phase: 'connecting', peerPresent: false, roomId: offer.roomId, signal, message: 'Share this answer privately with the host. It expires in five minutes.' });
      return signal;
    } catch (error) {
      if (!ownedPc || this.pc === ownedPc) this.fail(error);
      throw error;
    }
  }

  async acceptAnswer(answerText: string): Promise<void> {
    const pc = this.pc;
    const roomId = this.snapshot.roomId;
    if (!pc || !roomId || this.snapshot.phase !== 'waiting-answer') {
      throw new Error('Create a fresh host offer before applying an answer.');
    }
    try {
      const answer = parseSignal(answerText, 'answer', this.now());
      if (answer.roomId !== roomId) throw new Error('That answer belongs to a different invitation. Create a fresh offer and ask the friend to join it.');
      if (answer.expiresAt !== this.activeExpiresAt || answer.createdAt < (this.activeExpiresAt ?? 0) - MESH_SIGNAL_TTL_MS) {
        throw new Error('That answer is not bound to this invitation or has expired. Ask the friend to join the current offer.');
      }
      await pc.setRemoteDescription(answer.description);
      if (this.pc !== pc || this.snapshot.roomId !== roomId) throw new Error('This Agora session was closed. Create a fresh invitation.');
      const current = this.getSnapshot();
      if (!current.peerPresent && current.phase !== 'connected') {
        this.publish({ ...current, phase: 'connecting', signal: '', message: 'Answer accepted. Waiting for the friend to join…' });
      }
    } catch (error) {
      if (this.pc === pc && this.snapshot.roomId === roomId) {
        const message = actionableError(error);
        this.publish({ ...this.snapshot, message });
      }
      throw error;
    }
  }

  leave() {
    this.clearExpiry();
    this.activeExpiresAt = null;
    const channel = this.channel;
    const pc = this.pc;
    this.channel = null; this.pc = null; this.helloSent = false;
    try { channel?.close(); } catch { /* already closed */ }
    try { pc?.close(); } catch { /* already closed */ }
    this.publish(IDLE);
  }

  private attachChannel(pc: RTCPeerConnection, channel: RTCDataChannel, roomId: string) {
    if (pc !== this.pc || channel.label !== MESH_CHANNEL || this.channel) { channel.close(); return; }
    this.channel = channel;
    channel.onopen = () => this.sendHello(channel, roomId);
    channel.onmessage = event => {
      if (this.channel !== channel || typeof event.data !== 'string' || event.data.length > 256) { channel.close(); return; }
      let packet: unknown;
      try { packet = JSON.parse(event.data); } catch { channel.close(); return; }
      if (!packet || typeof packet !== 'object') { channel.close(); return; }
      const message = packet as { v?: unknown; type?: unknown; roomId?: unknown; location?: unknown };
      const keys = Object.keys(packet as Record<string, unknown>).sort().join(',');
      if (keys === 'roomId,type,v' && message.v === 1 && message.type === 'hello' && message.roomId === roomId) {
        this.clearExpiry();
        this.publish({ ...this.snapshot, phase: 'connected', peerPresent: true, roomId, signal: '', message: 'Friend is present in this Agora.' });
        return;
      }
      if (keys === 'location,type,v' && message.v === 1 && message.type === 'location' &&
          (message.location === 'agora' || message.location === 'forum') && this.snapshot.peerPresent) {
        this.publish({ ...this.snapshot, phase: 'connected', peerLocation: message.location, message: `Friend is in the ${message.location === 'forum' ? 'Forum' : 'Agora'}.` });
        return;
      }
      channel.close();
    };
    channel.onclose = () => {
      if (this.channel !== channel) return;
      this.clearExpiry();
      this.activeExpiresAt = null;
      this.channel = null;
      const oldPc = this.pc;
      this.pc = null;
      this.helloSent = false;
      try { oldPc?.close(); } catch { /* already closed */ }
      this.publish({ ...this.snapshot, phase: 'disconnected', peerPresent: false, peerLocation: null, roomId, signal: '', message: 'The friend left or the direct connection closed.' });
    };
    channel.onerror = () => {
      if (this.channel !== channel) return;
      if (this.snapshot.peerPresent || this.snapshot.phase === 'connected') {
        this.dropConnection('Connection ended. Create a new invitation if you want to reconnect.');
      } else {
        this.fail(new Error('The direct connection failed. Create a new invitation and try again on the same LAN.'));
      }
    };
    // A remotely-created channel can already be open when `ondatachannel`
    // arrives. Install all handlers before checking readyState so its first
    // hello cannot race ahead of our message listener.
    this.sendHello(channel, roomId);
  }

  private sendHello(channel: RTCDataChannel, roomId: string) {
    if (this.channel !== channel || channel.readyState !== 'open' || this.helloSent) return;
    this.helloSent = true;
    try {
      channel.send(HELLO(roomId));
      this.sendLocation(channel, this.snapshot.location);
    } catch {
      if (this.channel === channel) this.fail(new Error('Could not confirm friend presence. Create a fresh invitation.'));
    }
  }

  private sendLocation(channel: RTCDataChannel, location: MeshRoomLocation) {
    if (this.channel !== channel || channel.readyState !== 'open') return;
    try {
      channel.send(LOCATION(location));
    } catch {
      if (this.channel === channel) {
        if (this.snapshot.peerPresent) this.dropConnection('Connection ended. Create a new invitation if you want to reconnect.');
        else this.fail(new Error('Could not share your room location. Create a fresh invitation.'));
      }
    }
  }

  private onConnectionState(pc: RTCPeerConnection) {
    if (pc !== this.pc) return;
    if (pc.connectionState === 'disconnected' || pc.connectionState === 'failed' || pc.connectionState === 'closed') {
      // Treat disconnection as terminal, even though WebRTC can sometimes
      // recover from its transient `disconnected` state. Presence requires a
      // new invitation/hello after any break; never leave a stale occupant.
      this.dropConnection('The direct connection ended. Create a new invitation to reconnect.');
    }
  }

  private dropConnection(message: string) {
    const channel = this.channel; const pc = this.pc;
    const roomId = this.snapshot.roomId;
    this.clearExpiry(); this.activeExpiresAt = null;
    this.channel = null; this.pc = null; this.helloSent = false;
    try { channel?.close(); } catch { /* already closed */ }
    try { pc?.close(); } catch { /* already closed */ }
    this.publish({ ...this.snapshot, phase: 'disconnected', peerPresent: false, peerLocation: null, roomId, signal: '', message });
  }

  private setExpiry(roomId: string, expiresAt: number) {
    this.clearExpiry();
    this.expiryTimer = setTimeout(() => {
      if (this.snapshot.roomId === roomId && this.snapshot.phase !== 'connected') {
        this.fail(new Error('This one-time invitation expired. Create a new offer.'));
      }
    }, Math.max(0, expiresAt - this.now()));
  }

  private clearExpiry() { if (this.expiryTimer) clearTimeout(this.expiryTimer); this.expiryTimer = null; }

  private fail(error: unknown) {
    const message = actionableError(error);
    this.clearExpiry();
    this.activeExpiresAt = null;
    const channel = this.channel; const pc = this.pc;
    this.channel = null; this.pc = null; this.helloSent = false;
    try { channel?.close(); } catch { /* already closed */ }
    try { pc?.close(); } catch { /* already closed */ }
    this.publish({ ...IDLE, phase: 'error', message });
  }
}

/** Browser-native RTC is preferred; unsupported WebViews remain clearly offline. */
export function meshRtcSupported(): boolean {
  return typeof globalThis.RTCPeerConnection === 'function' && typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function';
}
