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
import {
  MESH_SPLIT_LIMITS, MESH_SPLIT_MODEL, isPinnedMeshSplitExecutor, isPinnedMeshSplitModel, isSplitOutputLimit,
  type MeshSplitActivationFrame, type MeshSplitEndReason, type MeshSplitExecutionResult,
  type MeshSplitExecutor, type MeshSplitJob, type MeshSplitRole, type MeshSplitTokenFrame,
  type MeshSplitTransport,
} from '../../../services/meshSplitExecutor';

import { decodeActivation, encodeActivation } from '../../../services/meshActivationCodec';
import { SplitTimer, type SplitTiming } from './splitTiming';
import { PASSPORT_LIMIT } from '../../../services/agentPassport';

export const MESH_SIGNAL_PROTOCOL = 'permagent-mesh-presence';
export const MESH_SIGNAL_TTL_MS = 5 * 60_000;
export const MESH_SIGNAL_MAX_CHARS = 64_000;
const MESH_CHANNEL = 'permagent-mesh-presence-v1';
const MAX_CANDIDATES = 64;
const MAX_QUEUED_ROOM_MESSAGES = 132; // 64 prefill chunks + 64 decode activations/tokens + bounded control packets.
const MAX_ROOM_BUFFERED_BYTES = 1_000_000;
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
  splitJob: MeshSplitJobSnapshot;
}
export type MeshSplitJobPhase = 'unavailable' | 'idle' | 'checking' | 'offered' | 'waiting-peer' | 'running' | 'complete' | 'cancelled' | 'error';
export interface MeshSplitProgress {
  promptPositions: number;
  tokenExchanges: number;
  remainingMs: number;
}

/** Session-only evidence observed by this stage. No job handles, keys, prompt or token IDs. */
interface MeshSplitReceipt {
  requesterAgentId: string;
  contributorAgentId: string;
  promptPositions: number;
  tokenExchanges: number;
  activationBytes: number;
}

export interface MeshSplitJobSnapshot {
  /** Display deadline for this pair's local result. Never sent to the peer. */
  resultExpiresAt?: number;
  receipt?: MeshSplitReceipt;
  outputLimit?: number;
  timing?: SplitTiming;
  phase: MeshSplitJobPhase;
  jobId: string | null;
  role: MeshSplitRole | null;
  peerAgentId: string | null;
  answer: string | null;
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

const IDLE_SPLIT: MeshSplitJobSnapshot = { phase: 'unavailable', jobId: null, role: null, peerAgentId: null, answer: null, message: 'A pinned local split runner is not connected.' };
const IDLE: MeshRoomSnapshot = { phase: 'idle', peerPresent: false, roomId: null, location: 'agora', peerLocation: null, signal: '', message: '', trust: 'guest', peerAgent: null, peerScopes: [], icePath: 'unknown', splitJob: IDLE_SPLIT };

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
  /** Reads the current durable local roster and opt-in (not a tab-local cache). */
  currentComputeAuthorizationProvider?: () => Promise<LocalMeshComputeAuthorization | null>;
}

export interface LocalMeshComputeAuthorization {
  groupId: string;
  membershipEpoch: number;
  localDeviceKeyId: string;
  localComputeEligible: boolean;
  peerDeviceKeyId: string;
  peerComputeEligible: boolean;
  localComputeConsentExpiresAt: number | null;
}

export interface VerifiedRoomBinding {
  local: { agentId: string; deviceKeyId: string; groupId: string; scopes: readonly string[]; computeConsentExpiresAt: number | null };
  peer: { agentId: string; deviceKeyId: string; groupId: string; scopes: readonly string[]; computeConsentExpiresAt: number | null };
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
  membershipEpoch: number;
  assurance: 'group-admin-approved device presence; local owner/issuer keys pinned; hardware not attested';
}

const CONSENT_CHECK_MS = 3_000;

// The watch carries no prompt, answer, timing, executor or execution buffers.
interface CompletedSplit {
  jobId: string;
  bindingKey: string;
  expiresAt: number;
  timer?: ReturnType<typeof setTimeout>;
}

interface ActiveMeshSplitJob {
  job: MeshSplitJob;
  role: MeshSplitRole;
  executor: MeshSplitExecutor;
  bindingKey: string;
  agents: Pick<MeshSplitReceipt, 'requesterAgentId' | 'contributorAgentId'>;
  controller: AbortController;
  prompt?: string;
  transport: MeshSplitTransport;
  nextSendSequence: number;
  nextReceiveSequence: number;
  nextTokenCount: number;
  pendingTokenSequence: number | null;
  nextActivationPosition: number;
  promptPositions: number;
  consentTimer: ReturnType<typeof setTimeout> | null;
  lastAuthorizedAt: number;
  timing?: SplitTimer;
  sawFinalPrefill: boolean;
  receivedCompletion: boolean;
  inbox: Array<{ type: 'activation'; frame: MeshSplitActivationFrame } | { type: 'token'; frame: MeshSplitTokenFrame } | { type: 'end'; reason: MeshSplitEndReason }>;
  inboxWaiters: Array<(item: ActiveMeshSplitJob['inbox'][number]) => void>;
  timer: ReturnType<typeof setTimeout> | null;
}

interface SplitBindingTag {
  groupId: string;
  membershipEpoch: number;
  initiatorDeviceKeyId: string;
  responderDeviceKeyId: string;
  initiatorDtlsFingerprint: string;
  responderDtlsFingerprint: string;
}

function stableBindingKey(binding: VerifiedRoomBinding): string {
  return [binding.groupId, binding.roomId, binding.sessionId, binding.membershipEpoch,
    ...[binding.local.deviceKeyId, binding.peer.deviceKeyId].sort(),
    ...[binding.localDtlsFingerprint, binding.remoteDtlsFingerprint].sort()].join('\u0000');
}

function splitBindingTag(binding: VerifiedRoomBinding, initiator: boolean): SplitBindingTag {
  return {
    groupId: binding.groupId, membershipEpoch: binding.membershipEpoch,
    initiatorDeviceKeyId: initiator ? binding.local.deviceKeyId : binding.peer.deviceKeyId,
    responderDeviceKeyId: initiator ? binding.peer.deviceKeyId : binding.local.deviceKeyId,
    initiatorDtlsFingerprint: initiator ? binding.localDtlsFingerprint : binding.remoteDtlsFingerprint,
    responderDtlsFingerprint: initiator ? binding.remoteDtlsFingerprint : binding.localDtlsFingerprint,
  };
}

function bindingTagMatches(binding: VerifiedRoomBinding, tag: unknown, localIsInitiator = false): tag is SplitBindingTag {
  if (!tag || typeof tag !== 'object') return false;
  const received = tag as SplitBindingTag;
  const expected = splitBindingTag(binding, localIsInitiator);
  return received.groupId === expected.groupId && received.membershipEpoch === expected.membershipEpoch
    && received.initiatorDeviceKeyId === expected.initiatorDeviceKeyId
    && received.responderDeviceKeyId === expected.responderDeviceKeyId
    && received.initiatorDtlsFingerprint === expected.initiatorDtlsFingerprint
    && received.responderDtlsFingerprint === expected.responderDtlsFingerprint;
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
  private localResponse: VerificationChallenge | null = null;
  private localComputeConsentExpiresAt: number | null = null;
  private passportListeners = new Set<(source: string) => void>();
  private textListeners = new Set<(message: VerifiedRoomText) => void>();
  private turnConfiguration: RTCConfiguration | null = null;
  private splitExecutor: MeshSplitExecutor | null = null;
  private activeSplitJob: ActiveMeshSplitJob | null = null;
  private completedSplit: CompletedSplit | null = null;
  private usedSplitJobIds = new Set<string>();

  constructor(
    private readonly makePeerConnection: (configuration: RTCConfiguration) => RTCPeerConnection = configuration => new RTCPeerConnection(configuration),
    private readonly now: () => number = Date.now,
  ) {}

  getSnapshot = (): MeshRoomSnapshot => this.snapshot;
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  private publish(next: MeshRoomSnapshot) {
    // A completed result belongs only to the verified pair that produced it.
    const clearResult = next.splitJob.phase === 'complete' && (
      next.trust !== 'verified' || !next.peerPresent || next.roomId !== this.snapshot.roomId
      || next.peerAgent !== next.splitJob.peerAgentId
    );
    if (this.completedSplit && (clearResult || next.splitJob.phase !== 'complete'
      || next.splitJob.jobId !== this.completedSplit.jobId)) {
      clearTimeout(this.completedSplit.timer);
      this.completedSplit = null;
    }
    this.snapshot = clearResult ? { ...next, splitJob: IDLE_SPLIT } : next;
    this.listeners.forEach(listener => listener());
  }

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
    // Keep the selected endpoint independent of edits to the enrollment form.
    this.verifiedIdentity = identity && { ...identity,
      invitation: structuredClone(identity.invitation), grant: structuredClone(identity.grant) };
    this.issuedChallenges.clear(); this.localResponse = null;
    this.verifiedPresence = null;
    this.localComputeConsentExpiresAt = null;
    this.cancelSplitJob('rejected', 'Verified device identity changed; split work was stopped.');
    this.publish({ ...this.snapshot, trust: 'guest', peerAgent: null, peerScopes: [], message: '' });
  }

  /** Attach the application-owned local runner. Null keeps split jobs unavailable. */
  configureSplitExecutor(executor: MeshSplitExecutor | null): void {
    if (executor !== this.splitExecutor) this.cancelSplitJob('cancelled', 'The local split runner changed; the job was stopped.');
    this.splitExecutor = executor;
    if (!executor && !this.activeSplitJob) {
      this.publish({ ...this.snapshot, splitJob: { ...IDLE_SPLIT, message: 'A pinned local split runner is not connected.' } });
    } else if (executor && !this.activeSplitJob) {
      this.publish({ ...this.snapshot, splitJob: { ...IDLE_SPLIT, phase: 'idle', message: 'Local runner is available. A verified compute session is required.' } });
    }
  }

  private currentPair(identity: MeshVerifiedIdentity, presence: VerifiedAgentPresence,
    pc: RTCPeerConnection, roomId: string) {
    const local = identity.invitation;
    const challenge = this.localResponse;
    const now = this.now();
    if (!challenge || this.channel?.readyState !== 'open' || !this.snapshot.peerPresent
      || local.deviceKeyId === presence.deviceKeyId || identity.peerDeviceKeyId !== presence.deviceKeyId
      || local.groupId !== identity.groupId || local.membershipEpoch !== presence.membershipEpoch
      || !identity.service.isMembershipCurrent(local, now)) return null;
    try {
      const fingerprints = currentFingerprints(pc);
      if (challenge.localDtlsFingerprint !== fingerprints.remoteDtlsFingerprint
        || challenge.remoteDtlsFingerprint !== fingerprints.localDtlsFingerprint
        || !identity.service.isPresenceAuthorized(presence, {
          audience: VERIFIED_AUDIENCE, groupId: identity.groupId, roomId, sessionId: roomId, ...fingerprints, now,
        })) return null;
      return fingerprints;
    } catch { return null; }
  }

  /** Returns a current process-local authorization binding, never a persisted badge. */
  getVerifiedPeerBinding(): VerifiedRoomBinding | null {
    const identity = this.verifiedIdentity;
    const presence = this.verifiedPresence;
    const pc = this.pc;
    const roomId = this.snapshot.roomId;
    if (!identity || !presence || !pc || !roomId || this.snapshot.trust !== 'verified') return null;
    const fingerprints = this.currentPair(identity, presence, pc, roomId);
    if (!fingerprints) {
      this.invalidateVerifiedPeer('The verified membership changed or expired. Disconnect and verify again.');
      return null;
    }
    return {
      local: {
        agentId: identity.invitation.agentId, deviceKeyId: identity.invitation.deviceKeyId,
        groupId: identity.invitation.groupId, scopes: [...identity.invitation.scopes],
        computeConsentExpiresAt: this.localComputeConsentExpiresAt,
      },
      peer: {
        agentId: presence.agentId, deviceKeyId: presence.deviceKeyId,
        groupId: presence.groupId, scopes: [...presence.scopes],
        computeConsentExpiresAt: presence.computeConsentExpiresAt,
      },
      pinAssurance: identity.pinAssurance,
      peerAgentId: presence.agentId, peerDeviceKeyId: presence.deviceKeyId, groupId: presence.groupId,
      roomId, sessionId: roomId, scopes: [...presence.scopes], expiresAt: Math.min(identity.invitation.expiresAt, presence.expiresAt),
      membershipEpoch: presence.membershipEpoch,
      ...fingerprints,
      assurance: 'group-admin-approved device presence; local owner/issuer keys pinned; hardware not attested',
    };
  }

  /** A current bilateral compute grant plus signed local opt-in, not presence alone. */
  getVerifiedComputeBinding(): VerifiedRoomBinding | null {
    const binding = this.getVerifiedPeerBinding();
    const identity = this.verifiedIdentity;
    const presence = this.verifiedPresence;
    const now = this.now();
    if (!binding || !identity || !presence || !Number.isFinite(now)
      || !identity.currentComputeAuthorizationProvider
      || identity.invitation.membershipEpoch !== presence.membershipEpoch
      || !binding.local.scopes.includes('compute') || !binding.peer.scopes.includes('compute')
      || binding.local.computeConsentExpiresAt === null || binding.local.computeConsentExpiresAt <= now
      || binding.peer.computeConsentExpiresAt === null || binding.peer.computeConsentExpiresAt <= now
      || !identity.service.isComputeAuthorized(presence, {
        audience: VERIFIED_AUDIENCE, groupId: identity.groupId, roomId: binding.roomId,
        sessionId: binding.sessionId, localDtlsFingerprint: binding.localDtlsFingerprint,
        remoteDtlsFingerprint: binding.remoteDtlsFingerprint, now,
      })) {
      if (this.completedSplit) this.clearSplitResult(this.completedSplit);
      return null;
    }
    return {
      ...binding,
      expiresAt: Math.min(binding.expiresAt, identity.invitation.expiresAt,
        binding.local.computeConsentExpiresAt, binding.peer.computeConsentExpiresAt),
    };
  }

  /** Read counters for one job without publishing every frame to the World scene.
   * Exchanges include a possible stop token. Only rank 0 knows the visible count. */
  getSplitProgress(jobId: string): MeshSplitProgress | null {
    const active = this.activeSplitJob;
    if (!active || active.job.jobId !== jobId || active.controller.signal.aborted) return null;
    return {
      promptPositions: active.promptPositions,
      tokenExchanges: active.nextTokenCount,
      remainingMs: Math.max(0, active.job.expiresAt - this.now()),
    };
  }

  /** Report runner and bilateral authorization state without sending any data. */
  async getSplitAvailability(): Promise<{ available: boolean; reason: string; role?: MeshSplitRole; expiresAt?: number }> {
    const executor = this.splitExecutor;
    const initial = this.snapshot.splitJob;
    const changed = () => executor !== this.splitExecutor || initial !== this.snapshot.splitJob;
    const binding = this.getVerifiedComputeBinding();
    if (!binding) return { available: false, reason: 'Both enrolled devices need current owner compute eligibility and signed local opt-in.' };
    try { await this.assertLocalComputeAuthorization(binding); }
    catch (error) { return { available: false, reason: actionableError(error) }; }
    if (!executor) return { available: false, reason: 'No local split runner is connected on this device.' };
    if (changed() || this.activeSplitJob) return { available: false, reason: 'The room or runner is busy or changed.' };
    try {
      const description = await executor.describe();
      if (!description || !isPinnedMeshSplitExecutor(description, description.role)) {
        return { available: false, reason: `The local runner does not report a pinned ${MESH_SPLIT_MODEL.modelId} stage and required capacity.` };
      }
      try { await this.assertLocalComputeAuthorization(binding); }
      catch { return { available: false, reason: 'The current local membership or compute consent changed while checking the runner.' }; }
      if (changed() || binding.expiresAt <= this.now()) return { available: false, reason: 'The room or runner changed during the check.' };
      return { available: true, role: description.role, expiresAt: binding.expiresAt, reason: `${description.role} stage is ready for a bounded, user-selected prompt.` };
    } catch (error) {
      return { available: false, reason: actionableError(error) };
    }
  }

  /** Start rank 0 with a fresh plain prompt only; no Chat transcript is accepted by this API. */
  async startSplitJob(prompt: string, maxOutputTokens: number = MESH_SPLIT_LIMITS.maxOutputTokens): Promise<void> {
    if (!isSplitOutputLimit(maxOutputTokens)) throw new Error('Choose an output limit of 16, 32 or 64 tokens.');
    const executor = this.splitExecutor;
    const initial = this.snapshot.splitJob;
    if (this.activeSplitJob) throw new Error('A split job is already active in this room.');
    const value = prompt.trim();
    if (!value) throw new Error('Enter a prompt for the local split model.');
    if (new TextEncoder().encode(value).byteLength > 4_096) throw new Error('Shorten the prompt to 4,096 UTF-8 bytes. The runner also checks the 512-token limit.');
    const binding = this.getVerifiedComputeBinding();
    if (!binding || this.snapshot.trust !== 'verified' || !this.snapshot.peerPresent) {
      throw new Error('A current verified room with compute eligibility and opt-in on both devices is required.');
    }
    await this.assertLocalComputeAuthorization(binding);
    if (initial !== this.snapshot.splitJob || executor !== this.splitExecutor) throw new Error('The room or runner changed.');
    if (!executor) throw new Error('No local split runner is connected on this device.');
    const description = await executor.describe();
    const current = this.getVerifiedComputeBinding();
    if (!current || stableBindingKey(current) !== stableBindingKey(binding)) throw new Error('The verified compute session changed while checking the local runner.');
    await this.assertLocalComputeAuthorization(current);
    // A second press, incoming offer or local runner change can win during
    // describe()/authorization. Never replace a job and orphan its lease.
    if (initial !== this.snapshot.splitJob || this.activeSplitJob || this.splitExecutor !== executor) throw new Error('The room or runner changed. Check the current job before trying again.');
    if (!isPinnedMeshSplitExecutor(description, 'rank0')) {
      throw new Error(`This device does not have the pinned ${MESH_SPLIT_MODEL.modelId} rank 0 stage available.`);
    }
    if (this.usedSplitJobIds.size >= 32) throw new Error('This room has reached its bounded split-job limit. Reconnect before another job.');
    const jobId = crypto.randomUUID();
    const expiresAt = Math.min(this.now() + MESH_SPLIT_LIMITS.jobTtlMs, current.expiresAt);
    const job: MeshSplitJob = {
      jobId, model: MESH_SPLIT_MODEL, role: 'rank0', layerStart: 0, layerEndExclusive: 15,
      maxPromptTokens: MESH_SPLIT_LIMITS.maxPromptTokens, maxOutputTokens,
      chunkPositions: MESH_SPLIT_LIMITS.maxChunkPositions, maxActivationBytes: MESH_SPLIT_LIMITS.maxActivationBytes,
      expiresAt,
    };
    const active = this.createActiveSplitJob(job, 'rank0', executor, binding, value);
    this.usedSplitJobIds.add(jobId);
    this.activeSplitJob = active;
    this.publish({ ...this.snapshot, splitJob: {
      phase: 'waiting-peer', jobId, role: 'rank0', outputLimit: job.maxOutputTokens, peerAgentId: current.peer.agentId, answer: null,
      message: 'Waiting for the verified peer to accept. The prompt stays on this device until they accept.',
    } });
    try {
      this.sendSplitPacket(active, 'split-offer', {
        binding: splitBindingTag(current, true), job: {
          jobId, model: MESH_SPLIT_MODEL, maxPromptTokens: job.maxPromptTokens,
          maxOutputTokens: job.maxOutputTokens, chunkPositions: job.chunkPositions,
          maxActivationBytes: job.maxActivationBytes, expiresAt,
          dataScope: 'user-selected-plain-prompt-only-no-chat-history',
        },
      });
      this.armSplitExpiry(active);
    } catch (error) {
      this.finishSplitJob(active, 'failed', actionableError(error));
      throw error;
    }
  }

  private armSplitExpiry(active: ActiveMeshSplitJob) {
    active.timer = setTimeout(() => {
      const running = this.snapshot.splitJob.phase === 'running';
      this.finishSplitJob(active, 'expired', running
        ? 'The compute lease expired during generation. Check both devices and try a shorter request.'
        : 'The split request expired before it was accepted.');
    }, Math.max(0, active.job.expiresAt - this.now()));

    // A quiet offer, stalled peer or blocked runner can go a long time
    // between frames. Recheck durable opt-in even with the panel closed.
    const interval = CONSENT_CHECK_MS;
    const check = async () => {
      if (this.activeSplitJob !== active) return;
      if (this.now() - active.lastAuthorizedAt >= interval) {
        try {
          this.assertSplitCurrent(active);
          await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
        } catch {
          if (this.activeSplitJob === active) this.cancelSplitJob('rejected', 'Compute permission could not be confirmed.');
          return;
        }
      }
      if (this.activeSplitJob === active) active.consentTimer = setTimeout(check, interval);
    };
    active.consentTimer = setTimeout(check, interval);
  }

  private clearSplitResult(result: CompletedSplit) {
    if (this.completedSplit !== result) return;
    this.publish({ ...this.snapshot, splitJob: { ...IDLE_SPLIT, phase: 'idle', message: 'Compute consent changed or expired.' } });
  }

  private scheduleResultCheck(result: CompletedSplit) {
    clearTimeout(result.timer);
    result.timer = setTimeout(() => {
      if (this.completedSplit === result) void this.recheckSplitResult(result.jobId);
    }, Math.max(0, Math.min(CONSENT_CHECK_MS, result.expiresAt - this.now())));
  }

  /** Recheck only the local durable roster. No runner probe or remote traffic.
   * A suspended window may miss a timer, so check again before sharing. */
  async recheckSplitResult(jobId: string): Promise<boolean> {
    const result = this.completedSplit;
    if (!result || result.jobId !== jobId) return false;
    const binding = this.getVerifiedComputeBinding();
    if (!binding || stableBindingKey(binding) !== result.bindingKey
      || binding.expiresAt !== result.expiresAt || result.expiresAt <= this.now()) {
      this.clearSplitResult(result);
      return false;
    }
    // An unresponsive local store must not keep the answer visible indefinitely.
    // Superseding a check cannot extend the signed deadline.
    clearTimeout(result.timer);
    const timer = setTimeout(() => this.clearSplitResult(result), Math.min(CONSENT_CHECK_MS, result.expiresAt - this.now()));
    result.timer = timer;
    try { await this.assertLocalComputeAuthorization(binding); }
    catch {
      this.clearSplitResult(result);
      return false;
    }
    if (this.completedSplit !== result || result.timer !== timer) return false;
    this.scheduleResultCheck(result);
    return true;
  }

  /** Explicitly accept the current remote rank-0 offer. */
  async acceptSplitJob(jobId: string): Promise<void> {
    const active = this.activeSplitJob;
    if (!active || active.job.jobId !== jobId || active.role !== 'rank1'
      || this.snapshot.splitJob.phase !== 'offered') throw new Error('That split request is no longer available.');
    this.assertSplitCurrent(active);
    await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
    if (active.job.expiresAt <= this.now()) throw new Error('That split request expired. Ask the peer to send it again.');
    const description = await active.executor.describe();
    this.assertSplitCurrent(active);
    await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
    if (!isPinnedMeshSplitExecutor(description, 'rank1')) throw new Error('The local rank 1 runner is no longer available for the pinned model.');
    if (this.snapshot.splitJob.phase !== 'offered') throw new Error('This request has already been accepted.');
    this.sendSplitPacket(active, 'split-decision', {
      binding: splitBindingTag(this.getVerifiedComputeBinding()!, false), decision: 'accept',
    });
    this.publish({ ...this.snapshot, splitJob: { ...this.snapshot.splitJob, phase: 'running', message: 'Processing the approved request on this Mac.' } });
    void this.runSplitRank1(active);
  }

  rejectSplitJob(jobId: string): void {
    const active = this.activeSplitJob;
    if (!active || active.job.jobId !== jobId || active.role !== 'rank1') return;
    try { this.sendSplitPacket(active, 'split-decision', {
      binding: splitBindingTag(this.getVerifiedComputeBinding()!, false), decision: 'reject',
    }); } catch { /* peer may already be gone */ }
    this.finishSplitJob(active, 'rejected', 'You declined the split request. No prompt was sent.');
  }

  /** Cancel locally and notify the peer; both runners must release stage cache/KV state. */
  cancelSplitJob(reason: Exclude<MeshSplitEndReason, 'complete'> = 'cancelled', message = 'The split job was cancelled.') {
    const active = this.activeSplitJob;
    if (!active) return;
    this.sendSplitTerminal(active, reason);
    this.finishSplitJob(active, reason, message);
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
    if (binding && this.completedSplit) void this.recheckSplitResult(this.completedSplit.jobId);
    if (wasVerified && !binding) {
      const channel = this.channel;
      const roomId = this.snapshot.roomId;
      if (channel?.readyState === 'open' && roomId) {
        try { channel.send(JSON.stringify({ v: 1, type: 'verified-invalidated', roomId, sessionId: roomId })); }
        catch { /* local trust is already cleared; notification is best effort */ }
      }
    }
  }

  // Separate from chat and compute. This transports an untrusted document.
  // Only the recipient's independent issuer policy can establish its meaning.
  subscribePassports(listener: (source: string) => void) {
    this.passportListeners.add(listener);
    return () => { this.passportListeners.delete(listener); };
  }

  passportSession(expected: VerifiedRoomBinding, issuer: string): boolean {
    const live = this.getVerifiedPeerBinding();
    const admin = this.verifiedIdentity?.invitation;
    return !!live && !!issuer && !!admin && live.roomId === expected.roomId && live.sessionId === expected.sessionId
      && live.groupId === expected.groupId && live.membershipEpoch === expected.membershipEpoch
      && live.local.deviceKeyId === expected.local.deviceKeyId && live.peer.deviceKeyId === expected.peer.deviceKeyId
      && live.local.agentId === expected.local.agentId && live.peer.agentId === expected.peer.agentId
      && live.localDtlsFingerprint === expected.localDtlsFingerprint && live.remoteDtlsFingerprint === expected.remoteDtlsFingerprint
      && ![admin.ownerKeyId, admin.issuerKeyId, live.local.deviceKeyId, live.peer.deviceKeyId].includes(issuer);
  }

  presentPassport(expected: VerifiedRoomBinding, issuer: string, source: string) {
    const channel = this.channel;
    if (!this.passportSession(expected, issuer) || !channel || channel.readyState !== 'open'
      || !source || source.length > PASSPORT_LIMIT || channel.bufferedAmount > MAX_ROOM_BUFFERED_BYTES)
      throw Error('Check the room, peer and independent issuer before presenting.');
    channel.send(JSON.stringify({ v: 1, type: 'agent-passport', roomId: expected.roomId,
      sender: expected.local.deviceKeyId, recipient: expected.peer.deviceKeyId, source }));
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
    this.cancelSplitJob('cancelled', 'The room ended; split work was stopped.');
    this.clearExpiry();
    this.activeExpiresAt = null;
    const channel = this.channel;
    const pc = this.pc;
    this.channel = null; this.pc = null; this.helloSent = false;
    this.verifiedHandshakeStarted = false;
    this.issuedChallenges.clear(); this.localResponse = null; this.verifiedPresence = null; this.localComputeConsentExpiresAt = null;
    this.usedSplitJobIds.clear();
    this.turnConfiguration = null;
    try { channel?.close(); } catch { /* already closed */ }
    try { pc?.close(); } catch { /* already closed */ }
    this.publish(IDLE);
  }

  private attachChannel(pc: RTCPeerConnection, channel: RTCDataChannel, roomId: string) {
    if (pc !== this.pc || channel.label !== MESH_CHANNEL || this.channel) { channel.close(); return; }
    this.channel = channel;
    channel.onopen = () => this.sendHello(channel, roomId);
    let messageQueue: Promise<void> = Promise.resolve();
    let queuedMessageCount = 0;
    channel.onmessage = event => {
      if (this.channel !== channel) return;
      if (queuedMessageCount >= MAX_QUEUED_ROOM_MESSAGES) {
        this.cancelSplitJob('failed', 'The peer sent too many queued room packets; split work was stopped.');
        channel.close();
        return;
      }
      queuedMessageCount++;
      messageQueue = messageQueue.then(async () => {
        try { await this.handleMessage(pc, channel, roomId, event.data); }
        catch (error) {
          const active = this.activeSplitJob;
          if (active) {
            this.sendSplitTerminal(active, 'failed');
            this.finishSplitJob(active, 'failed', `Split packet or local consent check failed: ${actionableError(error)}`);
          } else if (this.channel === channel) channel.close();
        } finally { queuedMessageCount = Math.max(0, queuedMessageCount - 1); }
      });
    };
    channel.onclose = () => {
      if (this.channel !== channel) return;
      this.clearExpiry();
      this.activeExpiresAt = null;
      this.cancelSplitJob('cancelled', 'The verified room disconnected; split work was stopped.');
      this.channel = null;
      const oldPc = this.pc;
      this.pc = null;
      this.helloSent = false;
      this.issuedChallenges.clear(); this.localResponse = null; this.verifiedPresence = null; this.localComputeConsentExpiresAt = null;
      this.usedSplitJobIds.clear();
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
        deviceKeyId: identity.peerDeviceKeyId, sessionId: roomId, ...fingerprints, now: this.now(),
      });
      this.issuedChallenges.set(challenge.challengeId, challenge);
      if (this.snapshot.peerPresent) this.watchChallengeExpiry(challenge);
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
      if (this.snapshot.peerPresent) return; // A duplicate hello cannot reset a proof or its deadline.
      this.clearExpiry();
      for (const challenge of this.issuedChallenges.values()) this.watchChallengeExpiry(challenge);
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
    if (keys === 'recipient,roomId,sender,source,type,v' && message.type === 'agent-passport') {
      const binding = this.getVerifiedPeerBinding();
      const source = message.source;
      if (binding && binding.roomId === roomId && message.sender === binding.peer.deviceKeyId
        && message.recipient === binding.local.deviceKeyId && typeof source === 'string'
        && source.length > 0 && source.length <= PASSPORT_LIMIT) {
        this.passportListeners.forEach(listener => listener(source));
      }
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
    if (typeof message.type === 'string' && message.type.startsWith('split-')) {
      await this.handleSplitMessage(pc, channel, roomId, message, keys);
      return;
    }
    channel.close();
  }

  private async handleSplitMessage(
    pc: RTCPeerConnection, channel: RTCDataChannel, roomId: string,
    message: Record<string, unknown>, keys: string,
  ) {
    if (this.pc !== pc || this.channel !== channel || this.snapshot.roomId !== roomId) return;
    if (message.type === 'split-offer' && keys === 'binding,job,jobId,roomId,sessionId,type,v'
      && message.roomId === roomId && message.sessionId === roomId) {
      await this.receiveSplitOffer(message);
      return;
    }
    const active = this.activeSplitJob;
    if (!active || message.jobId !== active.job.jobId || message.sessionId !== roomId) { channel.close(); return; }
    try { this.assertSplitCurrent(active); } catch { this.finishSplitJob(active, 'rejected', 'Verified compute authorization changed; the split job stopped.'); return; }
    if (message.type === 'split-decision' && keys === 'binding,decision,jobId,roomId,sessionId,type,v'
      && bindingTagMatches(this.getVerifiedComputeBinding()!, message.binding, true)
      && active.role === 'rank0' && this.snapshot.splitJob.phase === 'waiting-peer') {
      if (message.decision === 'reject') {
        this.finishSplitJob(active, 'rejected', 'The peer declined. The prompt was not sent.');
      } else if (message.decision === 'accept' && active.prompt !== undefined) {
        active.timing = new SplitTimer();
        this.publish({ ...this.snapshot, splitJob: { ...this.snapshot.splitJob, phase: 'running', message: 'The peer accepted. The two devices are exchanging activations and tokens.' } });
        void this.runSplitRank0(active);
      } else channel.close();
      return;
    }
    if ((message.type === 'split-activation' || message.type === 'split-token')
        && this.snapshot.splitJob.phase !== 'running') throw new Error('The split job has not been accepted.');
    if (message.type === 'split-activation' && keys === 'binding,frame,jobId,payload,roomId,sessionId,type,v'
      && active.role === 'rank1' && message.payload && typeof message.payload === 'string'
      && bindingTagMatches(this.getVerifiedComputeBinding()!, message.binding)) {
      try { await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active); }
      catch { return; }
      const frameObject = message.frame as Omit<MeshSplitActivationFrame, 'bytes'>;
      if (!frameObject || typeof frameObject !== 'object'
        || Object.keys(frameObject).sort().join(',') !== 'dtype,finalPrefill,hiddenSize,phase,positionCount,positionStart,returnToken,sequence') {
        channel.close(); return;
      }
      const frame = { ...frameObject, bytes: decodeActivation(message.payload) } as MeshSplitActivationFrame;
      this.validateActivationFrame(active, frame);
      if (frame.sequence !== active.nextReceiveSequence) { channel.close(); return; }
      active.nextReceiveSequence++;
      active.nextActivationPosition += frame.positionCount;
      if (frame.returnToken) active.pendingTokenSequence = frame.sequence;
      this.deliverSplitInbox(active, { type: 'activation', frame });
      return;
    }
    if (message.type === 'split-token' && keys === 'binding,frame,jobId,roomId,sessionId,type,v'
      && active.role === 'rank0' && bindingTagMatches(this.getVerifiedComputeBinding()!, message.binding, true)) {
      try { await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active); }
      catch { return; }
      const frame = message.frame as MeshSplitTokenFrame;
      this.validateTokenFrame(frame);
      if (!frame || Object.keys(frame).sort().join(',') !== 'sequence,tokenId'
        || frame.sequence !== active.pendingTokenSequence || active.nextTokenCount >= active.job.maxOutputTokens) { channel.close(); return; }
      active.pendingTokenSequence = null;
      active.nextTokenCount++;
      this.deliverSplitInbox(active, { type: 'token', frame });
      return;
    }
    if (message.type === 'split-end' && keys === 'binding,jobId,reason,roomId,sessionId,type,v'
      && bindingTagMatches(this.getVerifiedComputeBinding()!, message.binding, active.role === 'rank0')
      && ['complete', 'cancelled', 'rejected', 'expired', 'failed'].includes(String(message.reason))) {
      const reason = message.reason as MeshSplitEndReason;
      // Only the requesting executor can finish the answer. The second
      // stage cannot turn an unaccepted or incomplete job into a success.
      if (reason === 'complete' && (active.role !== 'rank1' || this.snapshot.splitJob.phase !== 'running'
          || !active.nextTokenCount || active.pendingTokenSequence !== null)) {
        throw new Error('Unexpected completion before the final token exchange.');
      }
      if (reason === 'complete') {
        this.deliverSplitInbox(active, { type: 'end', reason });
      } else {
        this.deliverSplitInbox(active, { type: 'end', reason });
        this.finishSplitJob(active, reason, `The peer ended the split job (${reason}).`);
      }
      return;
    }
    channel.close();
  }

  private async receiveSplitOffer(message: Record<string, unknown>) {
    const binding = this.getVerifiedComputeBinding();
    const rawJob = message.job;
    const executor = this.splitExecutor;
    const initial = this.snapshot.splitJob;
    if (!binding || this.snapshot.trust !== 'verified' || !this.snapshot.peerPresent
      || !bindingTagMatches(binding, message.binding) || this.activeSplitJob || !executor
      || !rawJob || typeof rawJob !== 'object' || Array.isArray(rawJob)) {
      this.rejectIncomingSplitOffer(message, 'This device is not available for that verified compute request.');
      return;
    }
    try { await this.assertLocalComputeAuthorization(binding); }
    catch { this.rejectIncomingSplitOffer(message, 'Local compute consent or the current roster changed. Reconnect after restoring owner authorization.'); return; }
    const offer = rawJob as Record<string, unknown>;
    const allowedKeys = 'chunkPositions,dataScope,expiresAt,jobId,maxActivationBytes,maxOutputTokens,maxPromptTokens,model';
    if (Object.keys(offer).sort().join(',') !== allowedKeys
      || typeof offer.jobId !== 'string' || offer.jobId !== message.jobId
      || !/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(offer.jobId)
      || this.usedSplitJobIds.has(offer.jobId) || this.usedSplitJobIds.size >= 32
      || offer.dataScope !== 'user-selected-plain-prompt-only-no-chat-history'
      || offer.maxPromptTokens !== MESH_SPLIT_LIMITS.maxPromptTokens
      || !isSplitOutputLimit(offer.maxOutputTokens)
      || offer.chunkPositions !== MESH_SPLIT_LIMITS.maxChunkPositions
      || offer.maxActivationBytes !== MESH_SPLIT_LIMITS.maxActivationBytes
      || !Number.isSafeInteger(offer.expiresAt) || (offer.expiresAt as number) <= this.now()
      || (offer.expiresAt as number) > Math.min(this.now() + MESH_SPLIT_LIMITS.jobTtlMs, binding.expiresAt)
      || !isPinnedMeshSplitModel(offer.model)) {
      this.rejectIncomingSplitOffer(message, 'The split request is malformed, expired, replayed, or exceeds the fixed local limits.');
      return;
    }
    if (initial !== this.snapshot.splitJob || executor !== this.splitExecutor) {
      this.rejectIncomingSplitOffer(message, 'The room or runner changed while checking the offer.');
      return;
    }
    let description;
    try { description = await executor.describe(); } catch { description = null; }
    const current = this.getVerifiedComputeBinding();
    if (!current || stableBindingKey(current) !== stableBindingKey(binding)
      || !isPinnedMeshSplitExecutor(description, 'rank1')) {
      this.rejectIncomingSplitOffer(message, 'The pinned local rank 1 runner is unavailable or the verified session changed.');
      return;
    }
    try { await this.assertLocalComputeAuthorization(current); }
    catch { this.rejectIncomingSplitOffer(message, 'Local compute consent or the current roster changed. Reconnect after restoring owner authorization.'); return; }
    if (initial !== this.snapshot.splitJob || this.activeSplitJob || executor !== this.splitExecutor || Number(offer.expiresAt) <= this.now()) {
      this.rejectIncomingSplitOffer(message, 'The room or runner changed while checking the offer.');
      return;
    }
    const job: MeshSplitJob = {
      jobId: offer.jobId, model: MESH_SPLIT_MODEL, role: 'rank1', layerStart: 15, layerEndExclusive: 30,
      maxPromptTokens: MESH_SPLIT_LIMITS.maxPromptTokens, maxOutputTokens: offer.maxOutputTokens,
      chunkPositions: MESH_SPLIT_LIMITS.maxChunkPositions, maxActivationBytes: MESH_SPLIT_LIMITS.maxActivationBytes,
      expiresAt: offer.expiresAt as number,
    };
    const active = this.createActiveSplitJob(job, 'rank1', this.splitExecutor, current);
    this.activeSplitJob = active;
    this.usedSplitJobIds.add(job.jobId);
    this.armSplitExpiry(active);
    this.publish({ ...this.snapshot, splitJob: {
      phase: 'offered', jobId: job.jobId, role: 'rank1', outputLimit: job.maxOutputTokens, peerAgentId: current.peer.agentId, answer: null,
      message: `A verified peer requests up to ${job.maxOutputTokens} output tokens. Accept to process activations from one prompt.`,
    } });
  }

  private rejectIncomingSplitOffer(message: Record<string, unknown>, reason: string) {
    const binding = this.getVerifiedPeerBinding();
    const channel = this.channel;
    if (!binding || message.roomId !== binding.roomId || message.sessionId !== binding.sessionId
      || !channel || channel.readyState !== 'open' || typeof message.job !== 'object' || !message.job) return;
    const jobId = (message.job as Record<string, unknown>).jobId;
    if (typeof jobId !== 'string' || jobId.length > 64) return;
    try {
      channel.send(JSON.stringify({ v: 1, type: 'split-decision', roomId: binding.roomId, sessionId: binding.sessionId,
        jobId, binding: splitBindingTag(binding, false), decision: 'reject' }));
    } catch { /* the sender will time out */ }
    if (!this.splitExecutor) this.publish({ ...this.snapshot, splitJob: { ...this.snapshot.splitJob, phase: 'unavailable', message: reason } });
  }

  private createActiveSplitJob(
    job: MeshSplitJob, role: MeshSplitRole, executor: MeshSplitExecutor,
    binding: VerifiedRoomBinding, prompt?: string,
  ): ActiveMeshSplitJob {
    const active: ActiveMeshSplitJob = {
      job, role, executor, bindingKey: stableBindingKey(binding), controller: new AbortController(),
      agents: {
        requesterAgentId: role === 'rank0' ? binding.local.agentId : binding.peer.agentId,
        contributorAgentId: role === 'rank1' ? binding.local.agentId : binding.peer.agentId,
      },
      ...(prompt !== undefined ? { prompt } : {}),
      transport: undefined as unknown as MeshSplitTransport,
      nextSendSequence: 0, nextReceiveSequence: 0, nextActivationPosition: 0,
      nextTokenCount: 0, pendingTokenSequence: null, promptPositions: 0,
      consentTimer: null, lastAuthorizedAt: this.now(),
      sawFinalPrefill: false, receivedCompletion: false,
      inbox: [], inboxWaiters: [], timer: null,
    };
    active.transport = {
      sendActivation: async frame => {
        this.assertSplitCurrent(active);
        await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
        this.assertSplitCurrent(active);
        if (role !== 'rank0') throw new Error('Only rank 0 can send hidden-state activations.');
        this.validateActivationFrame(active, frame);
        if (frame.sequence !== active.nextSendSequence) throw new Error('Rank 0 sent an out-of-order activation frame.');
        active.nextSendSequence++;
        if (frame.returnToken) active.pendingTokenSequence = frame.sequence;
        const sent = this.sendSplitPacket(active, 'split-activation', {
          binding: splitBindingTag(this.getVerifiedComputeBinding()!, true),
          frame: { ...frame, bytes: undefined }, payload: encodeActivation(frame.bytes),
        });
        active.timing?.sent(sent, frame.phase === 'prefill' ? frame.positionCount : 0);
        active.nextActivationPosition += frame.positionCount;
      },
      receiveActivation: async signal => {
        this.assertSplitCurrent(active);
        await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
        if (role !== 'rank1') throw new Error('Only rank 1 receives hidden-state activations.');
        const item = await this.waitSplitInbox(active, signal);
        this.assertSplitCurrent(active);
        await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
        if (item.type === 'end') {
          if (item.reason === 'complete') {
            active.receivedCompletion = true;
            return null;
          }
          throw new Error(`Peer ended the split stage (${item.reason}).`);
        }
        if (item.type !== 'activation') throw new Error('Received an unexpected split-stage token.');
        return item.frame;
      },
      sendToken: async frame => {
        this.assertSplitCurrent(active);
        await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
        this.assertSplitCurrent(active);
        if (role !== 'rank1') throw new Error('Only rank 1 can return generated token IDs.');
        this.validateTokenFrame(frame);
        if (frame.sequence !== active.pendingTokenSequence || active.nextTokenCount >= active.job.maxOutputTokens) throw new Error('Rank 1 returned a token without a matching generation request.');
        active.pendingTokenSequence = null;
        active.nextTokenCount++;
        this.sendSplitPacket(active, 'split-token', {
          binding: splitBindingTag(this.getVerifiedComputeBinding()!, false), frame,
        });
      },
      receiveToken: async signal => {
        this.assertSplitCurrent(active);
        await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
        if (role !== 'rank0') throw new Error('Only rank 0 receives generated token IDs.');
        const item = await this.waitSplitInbox(active, signal);
        this.assertSplitCurrent(active);
        await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
        if (item.type !== 'token') throw new Error('Received an unexpected split-stage frame.');
        active.timing?.returned();
        return item.frame;
      },
    };
    return active;
  }

  private assertSplitCurrent(active: ActiveMeshSplitJob) {
    if (this.activeSplitJob !== active || active.controller.signal.aborted) throw new Error('The split job is no longer active.');
    const binding = this.getVerifiedComputeBinding();
    if (!binding || stableBindingKey(binding) !== active.bindingKey || active.job.expiresAt <= this.now()) {
      this.finishSplitJob(active, 'rejected', 'Membership, compute consent, or the verified room changed; split work stopped.');
      throw new Error('The verified compute authorization changed.');
    }
    if (!this.channel || this.channel.readyState !== 'open') {
      this.finishSplitJob(active, 'cancelled', 'The verified room disconnected; split work stopped.');
      throw new Error('The verified room disconnected.');
    }
  }

  private async assertLocalComputeAuthorization(expected: VerifiedRoomBinding, active?: ActiveMeshSplitJob): Promise<void> {
    const identity = this.verifiedIdentity;
    if (!identity?.currentComputeAuthorizationProvider) {
      throw new Error('This app cannot recheck the current local compute consent. Reconnect after configuring a trusted local runner.');
    }
    const result = this.completedSplit;
    let stored: LocalMeshComputeAuthorization | null;
    try { stored = await identity.currentComputeAuthorizationProvider(); }
    catch { stored = null; }
    if (active && (this.activeSplitJob !== active || active.controller.signal.aborted)) {
      throw new Error('The split job ended while checking current local consent.');
    }
    const binding = this.getVerifiedComputeBinding();
    const valid = !!stored && !!binding && stableBindingKey(binding) === stableBindingKey(expected)
      && stored.groupId === binding.groupId && stored.membershipEpoch === binding.membershipEpoch
      && stored.localDeviceKeyId === binding.local.deviceKeyId
      && stored.peerDeviceKeyId === binding.peer.deviceKeyId
      && stored.localComputeEligible === true && stored.peerComputeEligible === true
      && stored.localComputeConsentExpiresAt === binding.local.computeConsentExpiresAt
      && Number.isFinite(stored.localComputeConsentExpiresAt)
      && (stored.localComputeConsentExpiresAt as number) > this.now();
    if (!valid) {
      // Availability and a new offer can also discover a revoked local opt-in.
      if (result) this.clearSplitResult(result);
      if (active && this.activeSplitJob === active) this.cancelSplitJob('rejected', 'Current local membership or compute opt-in changed in another tab; split work stopped. Reconnect after both devices are authorized.');
      throw new Error('Current local membership or compute opt-in is no longer valid. Reconnect after both devices are authorized.');
    }
    if (active) active.lastAuthorizedAt = this.now();
  }

  private validateActivationFrame(active: ActiveMeshSplitJob, frame: MeshSplitActivationFrame) {
    if (!frame || !Number.isInteger(frame.sequence) || frame.sequence < 0
      || !Number.isInteger(frame.positionStart) || frame.positionStart < 0
      || !Number.isInteger(frame.positionCount) || frame.positionCount < 1
      || frame.positionCount > active.job.chunkPositions
      || frame.dtype !== MESH_SPLIT_MODEL.activationDtype || frame.hiddenSize !== MESH_SPLIT_MODEL.hiddenSize
      || !(frame.bytes instanceof Uint8Array)
      || frame.bytes.byteLength !== frame.positionCount * MESH_SPLIT_MODEL.activationBytesPerPosition
      || frame.bytes.byteLength > active.job.maxActivationBytes
      || typeof frame.finalPrefill !== 'boolean' || typeof frame.returnToken !== 'boolean'
      || (frame.phase === 'prefill' && frame.returnToken !== frame.finalPrefill)
      || (frame.phase === 'decode' && (frame.positionCount !== 1 || frame.finalPrefill || !frame.returnToken))
      || (frame.phase !== 'prefill' && frame.phase !== 'decode')
      || frame.positionStart !== active.nextActivationPosition
      || active.nextActivationPosition + frame.positionCount > active.job.maxPromptTokens + active.job.maxOutputTokens
      || active.pendingTokenSequence !== null || active.nextTokenCount >= active.job.maxOutputTokens
      || (frame.phase === 'prefill' && (active.sawFinalPrefill
        || frame.positionStart + frame.positionCount > active.job.maxPromptTokens))
      || (frame.phase === 'decode' && !active.sawFinalPrefill)) {
      throw new Error('The stage returned a malformed or out-of-order BF16 activation frame.');
    }
    if (frame.phase === 'prefill') {
      active.promptPositions += frame.positionCount;
      if (frame.finalPrefill) active.sawFinalPrefill = true;
    }
  }

  private validateTokenFrame(frame: MeshSplitTokenFrame) {
    if (!frame || !Number.isInteger(frame.sequence) || frame.sequence < 0
      || !Number.isInteger(frame.tokenId) || frame.tokenId < 0 || frame.tokenId >= 49_152) {
      throw new Error('Rank 1 returned an invalid or over-budget token ID.');
    }
  }

  private sendSplitPacket(active: ActiveMeshSplitJob, type: string, fields: Record<string, unknown>) {
    this.assertSplitCurrent(active);
    const binding = this.getVerifiedComputeBinding();
    const channel = this.channel;
    if (!binding || !channel || channel.readyState !== 'open') throw new Error('The verified room is not available.');
    const packet = JSON.stringify({ v: 1, type, roomId: binding.roomId, sessionId: binding.sessionId,
      jobId: active.job.jobId, ...fields });
    if (packet.length > MAX_PROOF_CHARS) throw new Error('The split packet exceeds the local size limit.');
    const packetBytes = new TextEncoder().encode(packet).byteLength;
    if (channel.bufferedAmount + packetBytes > MAX_ROOM_BUFFERED_BYTES) throw new Error('The verified room transport is at its bounded queue limit; cancel or retry after it drains.');
    channel.send(packet);
    return packetBytes;
  }

  private sendSplitTerminal(active: ActiveMeshSplitJob, reason: MeshSplitEndReason) {
    if (this.activeSplitJob !== active) return;
    try {
      this.sendSplitPacket(active, 'split-end', {
        binding: splitBindingTag(this.getVerifiedComputeBinding()!, active.role === 'rank0'), reason,
      });
    } catch (error) {
      // A failed send must not turn into a successful completion on rank 0.
      // Cancellation and failure still tear down the local job if the peer left.
      if (reason === 'complete') throw error;
    }
  }

  private waitSplitInbox(active: ActiveMeshSplitJob, signal: AbortSignal): Promise<ActiveMeshSplitJob['inbox'][number]> {
    if (signal.aborted || active.controller.signal.aborted) return Promise.reject(new Error('The split job was cancelled.'));
    const queued = active.inbox.shift();
    if (queued) return Promise.resolve(queued);
    return new Promise((resolve, reject) => {
      const waiter = (item: ActiveMeshSplitJob['inbox'][number]) => { signal.removeEventListener('abort', abort); resolve(item); };
      const abort = () => {
        const index = active.inboxWaiters.indexOf(waiter);
        if (index >= 0) active.inboxWaiters.splice(index, 1);
        reject(new Error('The split job was cancelled.'));
      };
      active.inboxWaiters.push(waiter);
      signal.addEventListener('abort', abort, { once: true });
      active.controller.signal.addEventListener('abort', abort, { once: true });
    });
  }

  private deliverSplitInbox(active: ActiveMeshSplitJob, item: ActiveMeshSplitJob['inbox'][number]) {
    if (this.activeSplitJob !== active) return;
    const waiter = active.inboxWaiters.shift();
    if (waiter) waiter(item); else active.inbox.push(item);
  }

  private async runSplitRank0(active: ActiveMeshSplitJob) {
    if (active.role !== 'rank0' || active.prompt === undefined) return;
    try {
      this.assertSplitCurrent(active);
      await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
      this.assertSplitCurrent(active);
      const result: MeshSplitExecutionResult = await active.executor.runRank0({
        job: active.job, prompt: active.prompt, transport: active.transport, signal: active.controller.signal,
      });
      this.assertSplitCurrent(active);
      if (typeof result.answer !== 'string' || !Number.isInteger(result.generatedTokens)
        || result.generatedTokens < 0 || result.generatedTokens > active.job.maxOutputTokens) {
        throw new Error('The local rank 0 runner returned an invalid result.');
      }
      if (!active.sawFinalPrefill || !active.nextTokenCount || active.pendingTokenSequence !== null
        || result.generatedTokens > active.nextTokenCount || active.nextTokenCount - result.generatedTokens > 1) {
        throw new Error('The local result does not match the returned token count.');
      }
      await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
      this.assertSplitCurrent(active);
      this.sendSplitTerminal(active, 'complete');
      this.finishSplitJob(active, 'complete', 'This Mac received the token replies and finished its stage.', result.answer, active.timing?.finish(result.generatedTokens));
    } catch (error) {
      if (this.activeSplitJob === active) {
        this.sendSplitTerminal(active, 'failed');
        this.finishSplitJob(active, 'failed', actionableError(error));
      }
    }
  }

  private async runSplitRank1(active: ActiveMeshSplitJob) {
    try {
      this.assertSplitCurrent(active);
      await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
      this.assertSplitCurrent(active);
      const result = await active.executor.runRank1({ job: active.job, transport: active.transport, signal: active.controller.signal });
      this.assertSplitCurrent(active);
      if (!active.receivedCompletion || result.generatedTokens !== active.nextTokenCount) {
        throw new Error('Rank 1 stopped without a matching completion from the requester.');
      }
      await this.assertLocalComputeAuthorization(this.getVerifiedComputeBinding()!, active);
      this.assertSplitCurrent(active);
      this.finishSplitJob(active, 'complete', 'Rank 1 finished and released its request cache.');
    } catch (error) {
      if (this.activeSplitJob === active) {
        this.sendSplitTerminal(active, 'failed');
        this.finishSplitJob(active, 'failed', actionableError(error));
      }
    }
  }

  private finishSplitJob(active: ActiveMeshSplitJob, reason: MeshSplitEndReason, message: string, answer?: string, timing?: SplitTiming) {
    if (this.activeSplitJob !== active) return;
    this.activeSplitJob = null;
    if (active.timer) clearTimeout(active.timer);
    active.timer = null;
    if (active.consentTimer !== null) clearTimeout(active.consentTimer);
    active.consentTimer = null;
    active.controller.abort();
    active.inbox.length = 0;
    active.prompt = undefined;
    for (const waiter of active.inboxWaiters.splice(0)) waiter({ type: 'end', reason });
    try { void Promise.resolve(active.executor.cancel(active.job.jobId)).catch(() => {}); } catch { /* best effort */ }
    const phase: MeshSplitJobPhase = reason === 'complete' ? 'complete'
      : reason === 'cancelled' ? 'cancelled'
        : reason === 'rejected' ? 'cancelled' : 'error';
    if (reason === 'complete') {
      const binding = this.getVerifiedComputeBinding();
      if (!binding || stableBindingKey(binding) !== active.bindingKey
        || this.snapshot.splitJob.jobId !== active.job.jobId || this.splitExecutor !== active.executor) {
        if (this.snapshot.splitJob.jobId === active.job.jobId) this.publish({ ...this.snapshot, splitJob: IDLE_SPLIT });
        return;
      }
      this.completedSplit = { jobId: active.job.jobId, bindingKey: active.bindingKey, expiresAt: binding.expiresAt };
      this.scheduleResultCheck(this.completedSplit);
    }
    this.publish({ ...this.snapshot, splitJob: {
      phase, jobId: active.job.jobId, role: active.role, peerAgentId: this.snapshot.peerAgent, outputLimit: active.job.maxOutputTokens,
      answer: answer ?? null, message, ...(timing ? { timing } : {}),
      ...(reason === 'complete' ? { resultExpiresAt: this.completedSplit?.expiresAt, receipt: {
        ...active.agents,
        promptPositions: active.promptPositions,
        tokenExchanges: active.nextTokenCount,
        // Each validated BF16 frame carries exactly this many bytes per position.
        activationBytes: active.nextActivationPosition * MESH_SPLIT_MODEL.activationBytesPerPosition,
      } } : {}),
    } });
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
    if (!this.issuedChallenges.size || this.localResponse || challenge.roomId !== roomId || challenge.groupId !== identity.groupId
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
      if (this.pc !== pc || this.channel !== channel || this.verifiedIdentity !== identity || !this.issuedChallenges.size) return;
      if (current.invitation.deviceKeyId !== identity.invitation.deviceKeyId) {
        throw new Error('The owner profile device changed. Re-select the stored group before reconnecting.');
      }
      identity.service.refreshFrom(current.service);
      identity.invitation = structuredClone(current.invitation);
      identity.grant = structuredClone(current.grant);
      ownerRosterAttestation = current.attestation;
    }
    const computeConsent = await identity.computeConsentProvider?.(challenge);
    if (this.pc !== pc || this.channel !== channel || this.snapshot.roomId !== roomId || this.verifiedIdentity !== identity
      || !this.issuedChallenges.size) return;
    this.localComputeConsentExpiresAt = computeConsent
      && computeConsent.challengeId === challenge.challengeId
      && computeConsent.membershipEpoch === identity.invitation.membershipEpoch
      && Number.isFinite(computeConsent.expiresAt) && computeConsent.expiresAt > this.now()
      && computeConsent.expiresAt <= identity.invitation.expiresAt
      ? computeConsent.expiresAt : null;
    this.publish({ ...this.snapshot, splitJob: this.snapshot.splitJob });
    const signature = await signGroupPayload(identity.devicePrivateKey, deviceChallengePayload(identity.invitation, challenge));
    const localValid = await identity.service.verifyLocalResponse(
      identity.invitation, identity.grant, challenge, signature, this.now());
    if (this.pc !== pc || this.channel !== channel || this.verifiedIdentity !== identity || !this.issuedChallenges.size) return;
    if (!localValid || challenge.expiresAt <= this.now() || !identity.service.isMembershipCurrent(identity.invitation, this.now())) {
      this.invalidateVerifiedPeer('This device no longer has a current signed membership. Check the group and reconnect.');
      return;
    }
    this.localResponse = challenge;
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
      challengeId: issued.challengeId, now: this.now(),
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
    if (this.pc !== pc || this.channel !== channel || channel.readyState !== 'open'
      || this.snapshot.roomId !== roomId || this.verifiedIdentity !== identity) return;
    const ownerDevice = Boolean(identity.ownerRosterProvider);
    const rosterResult = result.ok && !ownerDevice
      ? await identity.service.verifyOwnerRosterAttestation(evidence.ownerRosterAttestation, issued)
      : { ok: true as const };
    // WebCrypto verification is async; a room can close or be replaced while it runs.
    if (this.pc !== pc || this.channel !== channel || channel.readyState !== 'open'
      || this.snapshot.roomId !== roomId || this.verifiedIdentity !== identity) return;
    if (this.issuedChallenges.get(issued.challengeId) !== issued) return;
    this.issuedChallenges.delete(issued.challengeId);
    if (!result.ok || !rosterResult.ok || issued.expiresAt <= this.now()
      || !this.currentPair(identity, result.presence, pc, roomId)) {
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
    this.watchMembershipExpiry(result.presence, Math.min(identity.invitation.expiresAt, result.presence.expiresAt));
    const pinDescription = identity.pinAssurance === 'out-of-band-confirmed'
      ? 'owner/issuer fingerprints were confirmed out of band'
      : 'owner/issuer keys were created and pinned on this device';
    this.publish({ ...this.snapshot, phase: 'connected', peerPresent: true, trust: 'verified', peerAgent: result.presence.agentId, peerScopes: [...result.presence.scopes], message: `Verified ${result.presence.agentId} for group-admin-approved presence; ${pinDescription}. Hardware is not attested.` });
  }

  // After hello, reuse the invitation timer for the challenge, then the
  // membership deadline. Every disconnect path cancels the active timer.
  private watchChallengeExpiry(challenge: VerificationChallenge) {
    this.clearExpiry();
    this.expiryTimer = setTimeout(() => {
      if (this.issuedChallenges.get(challenge.challengeId) === challenge) {
        this.invalidateVerifiedPeer('Device verification timed out. Disconnect and verify again.');
      }
    }, Math.max(0, challenge.expiresAt - this.now()));
  }

  private watchMembershipExpiry(presence: VerifiedAgentPresence, expiresAt: number) {
    this.clearExpiry();
    this.expiryTimer = setTimeout(() => {
      if (this.verifiedPresence !== presence) return;
      this.refreshVerifiedState();
      // Browser timers are signed 32-bit. Longer memberships need another slice.
      if (this.verifiedPresence === presence) this.watchMembershipExpiry(presence, expiresAt);
    }, Math.min(2_147_483_647, Math.max(1, expiresAt - this.now())));
  }

  private invalidateVerifiedPeer(message: string) {
    if (this.snapshot.peerPresent) this.clearExpiry();
    this.verifiedPresence = null;
    this.localComputeConsentExpiresAt = null;
    this.cancelSplitJob('rejected', 'Verified membership changed; split work was stopped.');
    this.issuedChallenges.clear(); this.localResponse = null;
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
    this.cancelSplitJob('cancelled', 'The verified room disconnected; split work was stopped.');
    const channel = this.channel; const pc = this.pc;
    const roomId = this.snapshot.roomId;
    this.clearExpiry(); this.activeExpiresAt = null;
    this.channel = null; this.pc = null; this.helloSent = false;
    this.verifiedHandshakeStarted = false;
    this.issuedChallenges.clear(); this.localResponse = null; this.verifiedPresence = null; this.localComputeConsentExpiresAt = null;
    this.usedSplitJobIds.clear();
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
    this.cancelSplitJob('cancelled', 'The verified room ended; split work was stopped.');
    const message = actionableError(error);
    this.clearExpiry();
    this.activeExpiresAt = null;
    const channel = this.channel; const pc = this.pc;
    this.channel = null; this.pc = null; this.helloSent = false;
    this.verifiedHandshakeStarted = false;
    this.issuedChallenges.clear(); this.localResponse = null; this.verifiedPresence = null; this.localComputeConsentExpiresAt = null;
    this.usedSplitJobIds.clear();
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
