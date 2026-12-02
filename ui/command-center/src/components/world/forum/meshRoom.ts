/**
 * Session-only, two-person Agora presence over a WebRTC data channel.
 * Signaling is an offer/answer pasted privately by the two people. There is no
 * built-in relay, daemon credential, peer directory, or inference/compute
 * permission. A person may supply an optional session-only TURN relay.
 */
import {
  deviceChallengePayload,
  signGroupPayload,
  type VerifiedAgentPresence,
  type VerifiedAgentGroupService,
  type VerifiedPeerEvidence,
  type VerificationChallenge,
  type OwnerInvitation,
  type IssuerGrant,
  type OwnerRosterAttestation,
  type DeviceComputeConsentProof,
} from '../../../services/verifiedAgentGroup';

export const MESH_SIGNAL_PROTOCOL = 'permagent-mesh-presence';
export const MESH_SIGNAL_TTL_MS = 5 * 60_000;
export const MESH_SIGNAL_MAX_CHARS = 64_000;
const MESH_CHANNEL = 'permagent-mesh-presence-v1';
const MAX_CANDIDATES = 64;
const HELLO = (roomId: string) => JSON.stringify({ v: 1, type: 'hello', roomId });
const LOCATION = (location: MeshRoomLocation) => JSON.stringify({ v: 1, type: 'location', location });

export type MeshRoomPhase = 'idle' | 'preparing' | 'waiting-answer' | 'connecting' | 'connected' | 'disconnected' | 'error';
export type MeshIcePath = 'unknown' | 'direct' | 'relay';
export interface MeshLinkDiagnostics {
  /** Latest browser sample from the selected pair. Null when unavailable. */
  roundTripTimeMs: number | null;
  /** Browser estimate in bits per second; it may be absent until ICE has traffic. */
  availableOutgoingBitrateBps: number | null;
  /** Route of the same selected pair used for RTT and bitrate. */
  icePath: MeshIcePath;
}
export type MeshRoomLocation = 'agora' | 'forum';
export interface MeshRoomSnapshot {
  phase: MeshRoomPhase;
  peerPresent: boolean;
  roomId: string | null;
  location: MeshRoomLocation;
  peerLocation: MeshRoomLocation | null;
  signal: string;
  message: string;
  trust: 'guest' | 'verifying' | 'verified' | 'failed';
  peerAgent: string | null;
  peerScopes: string[];
  icePath: MeshIcePath;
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

const IDLE: MeshRoomSnapshot = { phase: 'idle', peerPresent: false, roomId: null, location: 'agora', peerLocation: null, signal: '', message: '', trust: 'guest', peerAgent: null, peerScopes: [], icePath: 'unknown' };

export interface MeshTurnInput {
  url: string;
  username: string;
  credential: string;
  relayOnly: boolean;
}

/** Validate a user-supplied TURN URI and return only the browser ICE config. */
export function turnIceConfiguration(input: MeshTurnInput): RTCConfiguration {
  const url = input.url.trim();
  const username = input.username;
  const credential = input.credential;
  const match = /^(turn|turns):(\[[0-9a-f:]+\]|[a-z0-9.-]+)(?::(\d{1,5}))?(?:\?transport=(udp|tcp))?$/i.exec(url);
  if (!match || url.includes('@') || url.includes('#') || url.includes('/')) {
    throw new Error('Enter a TURN address such as turn:relay.example:3478?transport=udp or turns:relay.example:5349.');
  }
  try {
    const parsedHost = new URL(`http://${match[2]}`);
    if (!parsedHost.hostname || parsedHost.username || parsedHost.password) throw new Error();
  } catch {
    throw new Error('The TURN address has an invalid host.');
  }
  const port = match[3] ? Number(match[3]) : undefined;
  if (port !== undefined && (port < 1 || port > 65_535)) throw new Error('The TURN port must be between 1 and 65535.');
  if (match[1].toLowerCase() === 'turns' && match[4]?.toLowerCase() === 'udp') {
    throw new Error('A turns: address uses TLS over TCP; remove transport=udp.');
  }
  if (!username || username.length > 256 || /[\u0000-\u001f\u007f]/.test(username)) {
    throw new Error('Enter a TURN username of at most 256 characters.');
  }
  if (!credential || credential.length > 512 || /[\u0000-\u001f\u007f]/.test(credential)) {
    throw new Error('Enter a TURN password of at most 512 characters.');
  }
  const normalizedUrl = `${match[1].toLowerCase()}:${match[2]}${match[3] ? `:${match[3]}` : ''}${match[4] ? `?transport=${match[4].toLowerCase()}` : ''}`;
  return {
    iceServers: [{ urls: normalizedUrl, username, credential }],
    ...(input.relayOnly ? { iceTransportPolicy: 'relay' as const } : {}),
  };
}

export interface MeshVerifiedIdentity {
  service: VerifiedAgentGroupService;
  groupId: string;
  invitation: OwnerInvitation;
  grant: IssuerGrant;
  devicePrivateKey: CryptoKey;
  peerDeviceKeyId: string;
  pinAssurance: 'founder-created' | 'out-of-band-confirmed';
  /** Reads the owner's durable current roster and signs the fresh room challenge. */
  ownerRosterProvider?: (challenge: VerificationChallenge) => Promise<{
    service: VerifiedAgentGroupService;
    invitation: OwnerInvitation;
    grant: IssuerGrant;
    attestation: OwnerRosterAttestation;
  }>;
  computeConsentProvider?: (challenge: VerificationChallenge) => Promise<DeviceComputeConsentProof | undefined>;
}

export interface VerifiedRoomBinding {
  local: { agentId: string; deviceKeyId: string; groupId: string; scopes: readonly string[] };
  peer: { agentId: string; deviceKeyId: string; groupId: string; scopes: readonly string[] };
  pinAssurance: 'founder-created' | 'out-of-band-confirmed';
  peerAgentId: string;
  peerDeviceKeyId: string;
  groupId: string;
  roomId: string;
  sessionId: string;
  scopes: readonly string[];
  expiresAt: number;
  localDtlsFingerprint: string;
  remoteDtlsFingerprint: string;
  assurance: 'group-admin-approved device presence; local owner/issuer keys pinned; hardware not attested';
}

export interface VerifiedRoomText {
  body: string;
  senderAgentId: string;
  senderDeviceKeyId: string;
  receivedAt: number;
}

const VERIFIED_AUDIENCE = 'permagent-agora-peer-v1';
const MAX_PROOF_CHARS = 16_000;

function dtlsFingerprint(sdp: string | undefined): string {
  if (!sdp) throw new Error('The WebRTC session has no negotiated DTLS identity fingerprint.');
  const values = [...sdp.matchAll(/^a=fingerprint:sha-256\s+([0-9a-f:]{32,95})\s*$/gim)]
    .map(match => match[1].toUpperCase());
  const distinct = [...new Set(values)];
  if (distinct.length !== 1 || !/^([0-9A-F]{2}:){31}[0-9A-F]{2}$/.test(distinct[0] ?? '')) {
    throw new Error('The WebRTC session has no single valid SHA-256 DTLS fingerprint. Use a supported WebRTC browser.');
  }
  return distinct[0];
}

function currentFingerprints(pc: RTCPeerConnection) {
  return {
    localDtlsFingerprint: dtlsFingerprint(pc.localDescription?.sdp ?? undefined),
    remoteDtlsFingerprint: dtlsFingerprint(pc.remoteDescription?.sdp ?? undefined),
  };
}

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
    throw new Error('That invitation has no usable network candidate. Ask the host to create a new invite with local network access or TURN configured.');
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
  private verifiedHandshakeStarted = false;
  private verifiedIdentity: MeshVerifiedIdentity | null = null;
  private issuedChallenges = new Map<string, VerificationChallenge>();
  private verifiedPresence: VerifiedAgentPresence | null = null;
  private textListeners = new Set<(message: VerifiedRoomText) => void>();
  private turnConfiguration: RTCConfiguration | null = null;

  constructor(
    private readonly makePeerConnection: (configuration: RTCConfiguration) => RTCPeerConnection = configuration => new RTCPeerConnection(configuration),
    private readonly now: () => number = Date.now,
  ) {}

  getSnapshot = (): MeshRoomSnapshot => this.snapshot;
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  private publish(next: MeshRoomSnapshot) { this.snapshot = next; this.listeners.forEach(listener => listener()); }

  /** Keep TURN credentials in this controller's memory for one room only. */
  configureTurnRelay(input: MeshTurnInput | null): void {
    if (this.pc) throw new Error('Disconnect before changing the connection relay.');
    this.turnConfiguration = input ? turnIceConfiguration(input) : null;
  }

  private createPeerConnection(): RTCPeerConnection {
    return this.makePeerConnection(this.turnConfiguration ?? { iceServers: [] });
  }

  private noCandidateMessage(): string {
    if (this.turnConfiguration?.iceTransportPolicy === 'relay') {
      return 'No TURN relay candidate was gathered. Check the TURN address, username and password, and confirm the relay service is reachable.';
    }
    if (this.turnConfiguration) {
      return 'No network candidate was gathered. Check the TURN settings or try both devices on the same LAN.';
    }
    return 'No direct network candidate was found. Try both devices on the same LAN and allow local network access. This room has no relay configured.';
  }

  /** Select an enrolled, human-pinned group and the exact peer device before hosting/joining. */
  configureVerifiedIdentity(identity: MeshVerifiedIdentity | null) {
    if (this.pc) throw new Error('Disconnect before changing the room trust mode.');
    this.verifiedIdentity = identity;
    this.issuedChallenges.clear();
    this.verifiedPresence = null;
    this.publish({ ...this.snapshot, trust: 'guest', peerAgent: null, peerScopes: [], message: '' });
  }

  /** Returns a current process-local authorization binding, never a persisted badge. */
  getVerifiedPeerBinding(): VerifiedRoomBinding | null {
    const identity = this.verifiedIdentity;
    const presence = this.verifiedPresence;
    const pc = this.pc;
    const roomId = this.snapshot.roomId;
    if (!identity || !presence || !pc || !roomId || !this.snapshot.peerPresent) return null;
    try {
      const fingerprints = currentFingerprints(pc);
      if (!identity.service.isPresenceAuthorized(presence, {
        audience: VERIFIED_AUDIENCE, groupId: identity.groupId, roomId, sessionId: roomId, ...fingerprints,
      })) {
        if (this.snapshot.trust === 'verified') this.invalidateVerifiedPeer('The verified membership changed or expired. Disconnect and verify again.');
        return null;
      }
      return {
        local: {
          agentId: identity.invitation.agentId, deviceKeyId: identity.invitation.deviceKeyId,
          groupId: identity.invitation.groupId, scopes: [...identity.invitation.scopes],
        },
        peer: {
          agentId: presence.agentId, deviceKeyId: presence.deviceKeyId,
          groupId: presence.groupId, scopes: [...presence.scopes],
        },
        pinAssurance: identity.pinAssurance,
        peerAgentId: presence.agentId, peerDeviceKeyId: presence.deviceKeyId, groupId: presence.groupId,
        roomId, sessionId: roomId, scopes: [...presence.scopes], expiresAt: presence.expiresAt,
        ...fingerprints,
        assurance: 'group-admin-approved device presence; local owner/issuer keys pinned; hardware not attested',
      };
    } catch { return null; }
  }

  /** Read browser-provided stats for the selected ICE pair. No traffic is sent. */
  async readVerifiedLinkDiagnostics(): Promise<MeshLinkDiagnostics> {
    const unavailable: MeshLinkDiagnostics = {
      roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'unknown',
    };
    const pc = this.pc;
    const binding = this.getVerifiedPeerBinding();
    if (!pc || !binding) return unavailable;
    const report = await pc.getStats();
    const current = this.getVerifiedPeerBinding();
    if (this.pc !== pc || !current || current.sessionId !== binding.sessionId
      || current.peerDeviceKeyId !== binding.peerDeviceKeyId
      || current.localDtlsFingerprint !== binding.localDtlsFingerprint
      || current.remoteDtlsFingerprint !== binding.remoteDtlsFingerprint) return unavailable;

    // A succeeded pair may be a backup route. Sample only the selected pair.
    let selectedPair: RTCStats | undefined;
    report.forEach(stat => {
      if (stat.type === 'transport' && stat.selectedCandidatePairId) {
        const pair = report.get(stat.selectedCandidatePairId);
        if (pair?.type === 'candidate-pair' && pair.state === 'succeeded') selectedPair = pair;
      } else if (stat.type === 'candidate-pair' && stat.selected === true && stat.state === 'succeeded') {
        selectedPair = stat;
      }
    });
    if (!selectedPair) return unavailable;

    const pair = selectedPair as RTCIceCandidatePairStats;
    const seconds = pair.currentRoundTripTime;
    const bitrate = (pair as RTCIceCandidatePairStats & { availableOutgoingBitrate?: number }).availableOutgoingBitrate;
    let icePath: MeshIcePath = 'unknown';
    const local = pair.localCandidateId ? report.get(pair.localCandidateId) : undefined;
    const remote = pair.remoteCandidateId ? report.get(pair.remoteCandidateId) : undefined;
    if (local?.type === 'local-candidate' && remote?.type === 'remote-candidate') {
      icePath = local.candidateType === 'relay' || remote.candidateType === 'relay' ? 'relay' : 'direct';
    }
    return {
      roundTripTimeMs: typeof seconds === 'number' && Number.isFinite(seconds) && seconds >= 0 ? seconds * 1_000 : null,
      availableOutgoingBitrateBps: typeof bitrate === 'number' && Number.isFinite(bitrate) && bitrate >= 0 ? bitrate : null,
      icePath,
    };
  }

  /** Compatibility helper for existing callers that only need round-trip time. */
  async readVerifiedLinkLatency(): Promise<number | null> {
    return (await this.readVerifiedLinkDiagnostics()).roundTripTimeMs;
  }

  /** Report the selected ICE pair without mixing in unselected backups. */
  async refreshIcePath(): Promise<MeshIcePath> {
    const pc = this.pc;
    if (!pc) return 'unknown';
    let path: MeshIcePath = 'unknown';
    try {
      const report = await pc.getStats();
      if (this.pc !== pc) return 'unknown';
      let selectedId: string | undefined;
      report.forEach(stat => {
        if (stat.type === 'transport' && stat.selectedCandidatePairId) selectedId = stat.selectedCandidatePairId;
        else if (stat.type === 'candidate-pair' && stat.selected === true && stat.state === 'succeeded') selectedId = stat.id;
      });
      const pair = selectedId ? report.get(selectedId) : undefined;
      if (pair?.type === 'candidate-pair') {
        const local = pair.localCandidateId ? report.get(pair.localCandidateId) : undefined;
        const remote = pair.remoteCandidateId ? report.get(pair.remoteCandidateId) : undefined;
        if (local?.type === 'local-candidate' && remote?.type === 'remote-candidate') {
          path = local.candidateType === 'relay' || remote.candidateType === 'relay' ? 'relay' : 'direct';
        }
      }
    } catch { /* stats are optional; unknown is safer than a guessed path */ }
    if (this.pc === pc) this.publish({ ...this.snapshot, icePath: path });
    return path;
  }

  /** Recheck durable local membership after enrollment/import/revoke mutations. */
  refreshVerifiedState(): void {
    const wasVerified = this.snapshot.trust === 'verified';
    const binding = this.getVerifiedPeerBinding();
    if (wasVerified && !binding) {
      const channel = this.channel;
      const roomId = this.snapshot.roomId;
      if (channel?.readyState === 'open' && roomId) {
        try { channel.send(JSON.stringify({ v: 1, type: 'verified-invalidated', roomId, sessionId: roomId })); }
        catch { /* local trust is already cleared; notification is best effort */ }
      }
    }
  }

  subscribeVerifiedText(listener: (message: VerifiedRoomText) => void): () => void {
    this.textListeners.add(listener);
    return () => this.textListeners.delete(listener);
  }

  /** Direct, bounded text only; the DTLS identity was just checked against pinned device proof. */
  publishVerifiedText(body: string): void {
    const identity = this.verifiedIdentity;
    const binding = this.getVerifiedPeerBinding();
    const channel = this.channel;
    if (!identity || !binding || !channel || channel.readyState !== 'open') throw new Error('Text is available only while a verified group member is connected.');
    const value = body.trim();
    if (!value || value.length > 2_000) throw new Error('Enter text from 1 to 2,000 characters.');
    channel.send(JSON.stringify({
      v: 1, type: 'verified-text', roomId: binding.roomId, sessionId: binding.sessionId,
      senderDeviceKeyId: identity.invitation.deviceKeyId,
      recipientDeviceKeyId: binding.peerDeviceKeyId, body: value,
    }));
  }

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
      const pc = this.createPeerConnection();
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
      if (candidateCount < 1) throw new Error(this.noCandidateMessage());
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
      const pc = this.createPeerConnection();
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
      if (candidateCount < 1) throw new Error(this.noCandidateMessage());
      if (candidateCount > MAX_CANDIDATES) throw new Error('Too many network candidates were gathered. Check the network configuration and try again.');
      const signal = signalText(offer.roomId, { type: 'answer', sdp }, this.now(), offer.expiresAt);
      this.activeExpiresAt = offer.expiresAt;
      this.setExpiry(offer.roomId, offer.expiresAt);
      this.publish({ ...IDLE, phase: 'connecting', peerPresent: false, roomId: offer.roomId, signal, message: 'Share this answer privately with the host. It expires in five minutes.' });
      if (this.channel?.readyState === 'open' && this.verifiedIdentity) void this.beginVerifiedHandshake(this.channel, offer.roomId);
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
      if (this.channel?.readyState === 'open' && this.verifiedIdentity) void this.beginVerifiedHandshake(this.channel, roomId);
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
    this.verifiedHandshakeStarted = false;
    this.issuedChallenges.clear(); this.verifiedPresence = null;
    this.turnConfiguration = null;
    try { channel?.close(); } catch { /* already closed */ }
    try { pc?.close(); } catch { /* already closed */ }
    this.publish(IDLE);
  }

  private attachChannel(pc: RTCPeerConnection, channel: RTCDataChannel, roomId: string) {
    if (pc !== this.pc || channel.label !== MESH_CHANNEL || this.channel) { channel.close(); return; }
    this.channel = channel;
    channel.onopen = () => this.sendHello(channel, roomId);
    channel.onmessage = event => { void this.handleMessage(pc, channel, roomId, event.data); };
    channel.onclose = () => {
      if (this.channel !== channel) return;
      this.clearExpiry();
      this.activeExpiresAt = null;
      this.channel = null;
      const oldPc = this.pc;
      this.pc = null;
      this.helloSent = false;
      this.issuedChallenges.clear(); this.verifiedPresence = null;
      this.verifiedHandshakeStarted = false;
      try { oldPc?.close(); } catch { /* already closed */ }
      this.publish({ ...this.snapshot, phase: 'disconnected', peerPresent: false, peerLocation: null, roomId, signal: '', trust: 'guest', peerAgent: null, peerScopes: [], message: 'The friend left or the direct connection closed.' });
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
      if (this.verifiedIdentity) void this.beginVerifiedHandshake(channel, roomId);
    } catch {
      if (this.channel === channel) this.fail(new Error('Could not confirm friend presence. Create a fresh invitation.'));
    }
  }

  private async beginVerifiedHandshake(channel: RTCDataChannel, roomId: string) {
    const identity = this.verifiedIdentity;
    const pc = this.pc;
    if (!identity || !pc || !pc.localDescription || !pc.remoteDescription
      || this.channel !== channel || channel.readyState !== 'open' || this.verifiedHandshakeStarted) return;
    try {
      const fingerprints = currentFingerprints(pc);
      this.verifiedHandshakeStarted = true;
      const challenge = identity.service.createChallenge({
        audience: VERIFIED_AUDIENCE, roomId, groupId: identity.groupId,
        deviceKeyId: identity.peerDeviceKeyId, sessionId: roomId, ...fingerprints,
      });
      this.issuedChallenges.set(challenge.challengeId, challenge);
      this.publish({ ...this.snapshot, trust: 'verifying', peerAgent: null, peerScopes: [], message: 'Checking the other device against the pinned group…' });
      channel.send(JSON.stringify({ v: 1, type: 'verify-challenge', roomId, challenge }));
    } catch (error) {
      this.publish({ ...this.snapshot, trust: 'failed', message: actionableError(error) });
    }
  }

  private async handleMessage(pc: RTCPeerConnection, channel: RTCDataChannel, roomId: string, data: unknown) {
    if (this.channel !== channel || typeof data !== 'string' || data.length > MAX_PROOF_CHARS) { channel.close(); return; }
    let packet: unknown;
    try { packet = JSON.parse(data); } catch { channel.close(); return; }
    if (!packet || typeof packet !== 'object' || Array.isArray(packet)) { channel.close(); return; }
    const message = packet as Record<string, unknown>;
    const keys = Object.keys(message).sort().join(',');
    if (keys === 'roomId,type,v' && message.v === 1 && message.type === 'hello' && message.roomId === roomId) {
      this.clearExpiry();
      this.publish({ ...this.snapshot, phase: 'connected', peerPresent: true, roomId, signal: '', trust: this.verifiedIdentity ? 'verifying' : 'guest', message: this.verifiedIdentity ? 'Friend connected; verifying their pinned device…' : 'Friend is present in this Agora (guest, unverified).' });
      return;
    }
    if (keys === 'location,type,v' && message.v === 1 && message.type === 'location' &&
        (message.location === 'agora' || message.location === 'forum') && this.snapshot.peerPresent) {
      this.publish({ ...this.snapshot, phase: 'connected', peerLocation: message.location, message: `Friend is in the ${message.location === 'forum' ? 'Forum' : 'Agora'}.` });
      return;
    }
    if (!this.verifiedIdentity || message.v !== 1 || message.roomId !== roomId) { channel.close(); return; }
    if (keys === 'challenge,roomId,type,v' && message.type === 'verify-challenge') {
      try { await this.answerVerifiedChallenge(pc, channel, roomId, message.challenge); }
      catch (error) { if (this.pc === pc && this.channel === channel) this.invalidateVerifiedPeer(`Could not answer the device challenge. ${actionableError(error)} This session remains unverified.`); }
      return;
    }
    if (keys === 'evidence,roomId,type,v' && message.type === 'verify-response') {
      try { await this.acceptVerifiedProof(pc, channel, roomId, message.evidence); }
      catch { if (this.pc === pc && this.channel === channel) this.invalidateVerifiedPeer('Could not verify the device proof. Disconnect and check the pinned group package.'); }
      return;
    }
    if (keys === 'body,recipientDeviceKeyId,roomId,senderDeviceKeyId,sessionId,type,v'
      && message.type === 'verified-text') {
      this.acceptVerifiedText(roomId, message);
      return;
    }
    if (keys === 'roomId,sessionId,type,v' && message.type === 'verified-invalidated'
      && message.sessionId === roomId) {
      this.invalidateVerifiedPeer('The other device changed or revoked its group membership. Reconnect and verify the current membership.');
      return;
    }
    channel.close();
  }

  private acceptVerifiedText(roomId: string, message: Record<string, unknown>) {
    const identity = this.verifiedIdentity;
    const binding = this.getVerifiedPeerBinding();
    if (!identity || !binding || message.roomId !== roomId || message.sessionId !== roomId
      || message.senderDeviceKeyId !== binding.peerDeviceKeyId
      || message.recipientDeviceKeyId !== identity.invitation.deviceKeyId
      || typeof message.body !== 'string' || !message.body.trim() || message.body.length > 2_000) return;
    const received: VerifiedRoomText = {
      body: message.body, senderAgentId: binding.peerAgentId,
      senderDeviceKeyId: binding.peerDeviceKeyId, receivedAt: this.now(),
    };
    this.textListeners.forEach(listener => listener(received));
  }

  private async answerVerifiedChallenge(pc: RTCPeerConnection, channel: RTCDataChannel, roomId: string, raw: unknown) {
    const identity = this.verifiedIdentity;
    if (!identity || !raw || typeof raw !== 'object' || Array.isArray(raw)) { channel.close(); return; }
    const challenge = raw as VerificationChallenge;
    const fingerprints = currentFingerprints(pc);
    if (challenge.roomId !== roomId || challenge.groupId !== identity.groupId
      || challenge.audience !== VERIFIED_AUDIENCE || challenge.sessionId !== roomId
      || challenge.deviceKeyId !== identity.invitation.deviceKeyId
      || challenge.localDtlsFingerprint !== fingerprints.remoteDtlsFingerprint
      || challenge.remoteDtlsFingerprint !== fingerprints.localDtlsFingerprint
      || !Number.isFinite(challenge.expiresAt) || challenge.expiresAt <= this.now()) {
      this.invalidateVerifiedPeer('The peer proof does not match this room, group, device, or negotiated WebRTC fingerprints.');
      return;
    }
    let ownerRosterAttestation;
    if (identity.ownerRosterProvider) {
      const current = await identity.ownerRosterProvider(challenge);
      if (current.invitation.deviceKeyId !== identity.invitation.deviceKeyId) {
        throw new Error('The owner profile device changed. Re-select the stored group before reconnecting.');
      }
      identity.service.refreshFrom(current.service);
      identity.invitation = current.invitation;
      identity.grant = current.grant;
      ownerRosterAttestation = current.attestation;
    }
    const computeConsent = await identity.computeConsentProvider?.(challenge);
    const signature = await signGroupPayload(identity.devicePrivateKey, deviceChallengePayload(identity.invitation, challenge));
    const evidence: VerifiedPeerEvidence = {
      challenge, invitation: identity.invitation, grant: identity.grant,
      deviceProof: {
        challengeId: challenge.challengeId, challenge, signature,
        ...(computeConsent ? { computeConsent } : {}),
      },
      ...(ownerRosterAttestation ? { ownerRosterAttestation } : {}),
    };
    if (this.channel === channel && channel.readyState === 'open') {
      channel.send(JSON.stringify({ v: 1, type: 'verify-response', roomId, evidence }));
    }
  }

  private async acceptVerifiedProof(pc: RTCPeerConnection, channel: RTCDataChannel, roomId: string, raw: unknown) {
    const identity = this.verifiedIdentity;
    if (!identity || !raw || typeof raw !== 'object' || Array.isArray(raw) || this.pc !== pc || this.channel !== channel) return;
    const evidence = raw as VerifiedPeerEvidence;
    if (!evidence.challenge || !evidence.invitation || !evidence.grant || !evidence.deviceProof
      || evidence.invitation.deviceKeyId !== identity.peerDeviceKeyId
      || evidence.challenge.deviceKeyId !== identity.peerDeviceKeyId
      || evidence.challenge.roomId !== roomId || evidence.challenge.groupId !== identity.groupId) {
      this.invalidateVerifiedPeer('The peer proof is not for the selected enrolled device and group.');
      return;
    }
    const issued = this.issuedChallenges.get(evidence.challenge.challengeId);
    if (!issued) {
      this.invalidateVerifiedPeer('The peer proof is unknown or already used. Disconnect and start a fresh room.');
      return;
    }
    const fingerprints = currentFingerprints(pc);
    const result = await identity.service.verifyPeer({
      challengeId: issued.challengeId,
      expectedAudience: VERIFIED_AUDIENCE,
      expectedRoomId: roomId,
      expectedSessionId: roomId,
      expectedGroupId: identity.groupId,
      expectedLocalDtlsFingerprint: fingerprints.localDtlsFingerprint,
      expectedRemoteDtlsFingerprint: fingerprints.remoteDtlsFingerprint,
      invitation: evidence.invitation,
      grant: evidence.grant,
      deviceProof: evidence.deviceProof,
    });
    this.issuedChallenges.delete(issued.challengeId);
    if (this.pc !== pc || this.channel !== channel || channel.readyState !== 'open'
      || this.snapshot.roomId !== roomId || this.verifiedIdentity !== identity) return;
    const ownerDevice = Boolean(identity.ownerRosterProvider);
    const rosterResult = result.ok && !ownerDevice
      ? await identity.service.verifyOwnerRosterAttestation(evidence.ownerRosterAttestation, issued)
      : { ok: true as const };
    // WebCrypto verification is async; a room can close or be replaced while it runs.
    if (this.pc !== pc || this.channel !== channel || channel.readyState !== 'open'
      || this.snapshot.roomId !== roomId || this.verifiedIdentity !== identity) return;
    if (!result.ok || !rosterResult.ok || !identity.service.isPresenceAuthorized(result.presence, {
      audience: VERIFIED_AUDIENCE, groupId: identity.groupId, roomId, sessionId: roomId,
      ...fingerprints,
    })) {
      const reason = !result.ok ? result.reason : !rosterResult.ok ? rosterResult.reason : 'membership_changed';
      const recovery = reason === 'owner_attestation_missing'
        ? ' Only the owner-held device can attest the current roster; reconnect with that device or import a current signed member update.'
        : reason === 'stale_membership'
          ? ' Import the owner’s current signed member update, then reconnect.'
          : ' Disconnect and check the pinned group package.';
      this.invalidateVerifiedPeer(`Peer verification failed: ${reason.replace(/_/g, ' ')}.${recovery} This session remains unverified; you can stay as a guest for presence only, and verified text stays disabled.`);
      return;
    }
    this.verifiedPresence = result.presence;
    const pinDescription = identity.pinAssurance === 'out-of-band-confirmed'
      ? 'owner/issuer fingerprints were confirmed out of band'
      : 'owner/issuer keys were created and pinned on this device';
    this.publish({ ...this.snapshot, phase: 'connected', peerPresent: true, trust: 'verified', peerAgent: result.presence.agentId, peerScopes: [...result.presence.scopes], message: `Verified ${result.presence.agentId} for group-admin-approved presence; ${pinDescription}. Hardware is not attested.` });
  }

  private invalidateVerifiedPeer(message: string) {
    this.verifiedPresence = null;
    this.issuedChallenges.clear();
    this.publish({ ...this.snapshot, trust: 'failed', peerAgent: null, peerScopes: [], message });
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
    this.verifiedHandshakeStarted = false;
    this.issuedChallenges.clear(); this.verifiedPresence = null;
    this.turnConfiguration = null;
    try { channel?.close(); } catch { /* already closed */ }
    try { pc?.close(); } catch { /* already closed */ }
    this.publish({ ...this.snapshot, phase: 'disconnected', peerPresent: false, peerLocation: null, roomId, signal: '', trust: 'guest', peerAgent: null, peerScopes: [], message });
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
    this.verifiedHandshakeStarted = false;
    this.issuedChallenges.clear(); this.verifiedPresence = null;
    this.turnConfiguration = null;
    try { channel?.close(); } catch { /* already closed */ }
    try { pc?.close(); } catch { /* already closed */ }
    this.publish({ ...IDLE, phase: 'error', message });
  }
}

/** Browser-native RTC is preferred; unsupported WebViews remain clearly offline. */
export function meshRtcSupported(): boolean {
  return typeof globalThis.RTCPeerConnection === 'function' && typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function';
}
