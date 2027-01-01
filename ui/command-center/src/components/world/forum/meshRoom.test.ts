import { afterEach, describe, expect, it, vi } from 'vitest';
import { MESH_SIGNAL_PROTOCOL, MeshRoomController, MESH_SIGNAL_TTL_MS, turnIceConfiguration } from './meshRoom';
import {
  createMembershipArtifacts, createOwnerRosterAttestation, deviceComputeConsentPayload, exportPublicJwk, fingerprintPublicJwk, generateDeviceKeyPair, signGroupPayload,
  VerifiedAgentGroupService, type AgentGroupClaims, type PinnedGroup,
  type VerificationChallenge,
} from '../../../services/verifiedAgentGroup';
import { MESH_SPLIT_LIMITS, MESH_SPLIT_MODEL, type MeshSplitActivationFrame, type MeshSplitExecutor } from '../../../services/meshSplitExecutor';

const candidateSdp = 'v=0\r\na=candidate:1 1 udp 1 192.168.1.2 5000 typ host\r\n';
const fpA = `01:${'02:'.repeat(30)}03`;
const fpB = `11:${'12:'.repeat(30)}13`;
const sdpFor = (fingerprint: string) => `v=0\r\na=fingerprint:sha-256 ${fingerprint}\r\na=candidate:1 1 udp 1 192.168.1.2 5000 typ host\r\n`;
const noCandidateSdp = 'v=0\r\n';

class FakeChannel {
  label = 'permagent-mesh-presence-v1';
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  readyState = 'connecting';
  sent: string[] = [];
  closed = false;
  send(value: string) { this.sent.push(value); }
  close() { this.closed = true; this.readyState = 'closed'; this.onclose?.(); }
  open() { this.readyState = 'open'; this.onopen?.(); }
  receive(value: string) { this.onmessage?.({ data: value }); }
  error() { this.onerror?.(); }
}

class FakePeerConnection extends EventTarget {
  connectionState: RTCPeerConnectionState = 'new';
  iceGatheringState: RTCIceGatheringState = 'complete';
  localDescription: RTCSessionDescription | null = null;
  remoteDescription: RTCSessionDescription | null = null;
  onconnectionstatechange: ((event: Event) => void) | null = null;
  ondatachannel: ((event: RTCDataChannelEvent) => void) | null = null;
  channel = new FakeChannel();
  closed = false;
  stats = new Map<string, Record<string, unknown>>();
  onRemoteDescription: (() => Promise<void>) | null = null;
  constructor(private readonly localSdp = candidateSdp, private readonly incomingChannelAlreadyOpen = false) { super(); }
  createDataChannel() { return this.channel as unknown as RTCDataChannel; }
  async createOffer() { return { type: 'offer' as const, sdp: 'v=0\r\n' }; }
  async createAnswer() { return { type: 'answer' as const, sdp: 'v=0\r\n' }; }
  async setLocalDescription(description: RTCSessionDescriptionInit) {
    this.localDescription = {
      ...description, sdp: this.localSdp,
      toJSON: () => ({ ...description, sdp: this.localSdp }),
    } as RTCSessionDescription;
  }
  async setRemoteDescription(description?: RTCSessionDescriptionInit) {
    if (description) this.remoteDescription = { ...description, toJSON: () => ({ ...description }) } as RTCSessionDescription;
    if (description?.type === 'offer') {
      if (this.incomingChannelAlreadyOpen) this.channel.readyState = 'open';
      this.ondatachannel?.({ channel: this.channel } as unknown as RTCDataChannelEvent);
    }
    await this.onRemoteDescription?.();
  }
  async getStats() { return this.stats as unknown as RTCStatsReport; }
  close() { this.closed = true; this.connectionState = 'closed'; }
  disconnect() { this.connectionState = 'disconnected'; this.onconnectionstatechange?.(new Event('connectionstatechange')); }
}

const rtc = (pc: FakePeerConnection) => new MeshRoomController(() => pc as unknown as RTCPeerConnection, () => 10_000);
async function verifiedPair(compute = false, lifetimes = [50_000, 50_000]) {
  const owner = await generateDeviceKeyPair();
  const issuer = await generateDeviceKeyPair();
  const devices = [await generateDeviceKeyPair(), await generateDeviceKeyPair()];
  const ownerJwk = await exportPublicJwk(owner.publicKey);
  const issuerJwk = await exportPublicJwk(issuer.publicKey);
  const ownerKeyId = await fingerprintPublicJwk(ownerJwk);
  const issuerKeyId = await fingerprintPublicJwk(issuerJwk);
  const deviceJwks = await Promise.all(devices.map(device => exportPublicJwk(device.publicKey)));
  const deviceIds = await Promise.all(deviceJwks.map(jwk => fingerprintPublicJwk(jwk)));
  const claims: AgentGroupClaims[] = devices.map((_, index) => ({
    agentId: `fixture-agent-${index}`, ownerKeyId, issuerKeyId, deviceKeyId: deviceIds[index],
    groupId: 'fixture-group', membershipEpoch: 1, expiresAt: Date.now() + lifetimes[index],
    scopes: compute ? ['presence', 'compute'] : ['presence'],
  }));
  const artifacts = await Promise.all(claims.map(item => createMembershipArtifacts({
    claims: item, ownerPrivateKey: owner.privateKey, issuerPrivateKey: issuer.privateKey,
  })));
  const group: PinnedGroup = { groupId: 'fixture-group', membershipEpoch: 1, members: claims.map(item => ({
    agentId: item.agentId, ownerKeyId, deviceKeyId: item.deviceKeyId, scopes: [...item.scopes], revoked: false,
  })) };
  const makeService = () => new VerifiedAgentGroupService(
    new Map([[issuerKeyId, issuer.publicKey]]), new Map([[ownerKeyId, owner.publicKey]]),
    new Map(devices.map((device, index) => [deviceIds[index], device.publicKey])), new Map([[group.groupId, structuredClone(group)]]),
  );
  return { owner, devices, deviceIds, claims, artifacts, group, makeService };
}

// WebCrypto still completes asynchronously while a test owns the room clock.
const nextCryptoTurn = setTimeout;
async function exchangePackets(first: FakeChannel, second: FakeChannel, rounds = 40) {
  let firstRead = 0; let secondRead = 0;
  for (let round = 0; round < rounds; round++) {
    while (firstRead < first.sent.length) second.receive(first.sent[firstRead++]);
    while (secondRead < second.sent.length) first.receive(second.sent[secondRead++]);
    await new Promise(resolve => nextCryptoTurn(resolve, 0));
  }
}
async function flushRoomMessages() { await new Promise(resolve => setTimeout(resolve, 0)); }
function computeAuthorization(fixture: Awaited<ReturnType<typeof verifiedPair>>, index: number) {
  const claims = fixture.claims[index];
  let consentExpiresAt: number | null = null;
  let localEligible = true;
  let peerEligible = true;
  return {
    computeConsentProvider: async (challenge: VerificationChallenge) => {
      const expiresAt = Math.min(Date.now() + 30_000, claims.expiresAt, challenge.expiresAt);
      consentExpiresAt = expiresAt;
      return {
        challengeId: challenge.challengeId, membershipEpoch: claims.membershipEpoch, expiresAt,
        signature: await signGroupPayload(fixture.devices[index].privateKey,
          deviceComputeConsentPayload(claims, challenge, expiresAt)),
      };
    },
    currentComputeAuthorizationProvider: vi.fn(async () => ({
      groupId: claims.groupId, membershipEpoch: claims.membershipEpoch,
      localDeviceKeyId: claims.deviceKeyId, localComputeEligible: localEligible,
      peerDeviceKeyId: fixture.claims[1 - index].deviceKeyId, peerComputeEligible: peerEligible,
      localComputeConsentExpiresAt: consentExpiresAt,
    })),
    withdraw: () => { localEligible = false; consentExpiresAt = null; },
  };
}
function splitExecutor(role: 'rank0' | 'rank1', impl: Partial<MeshSplitExecutor> = {}): MeshSplitExecutor {
  const description = {
    model: { modelId: MESH_SPLIT_MODEL.modelId, revision: MESH_SPLIT_MODEL.revision, manifestSha256: MESH_SPLIT_MODEL.manifestSha256 },
    role, capacity: { ...MESH_SPLIT_LIMITS },
  };
  return {
    describe: async () => description,
    runRank0: async () => ({ answer: '', generatedTokens: 0 }),
    runRank1: async () => ({ generatedTokens: 0 }),
    cancel: () => undefined,
    ...impl,
  };
}
function activation(sequence: number, phase: 'prefill' | 'decode', positionStart: number, finalPrefill = phase === 'prefill'): MeshSplitActivationFrame {
  return {
    sequence, phase, positionStart, positionCount: 1,
    finalPrefill, returnToken: phase === 'decode' || finalPrefill,
    dtype: 'bfloat16', hiddenSize: 576, bytes: new Uint8Array(1_152),
  };
}
async function setupComputeRoomPair(options: {
  lifetimes?: [number, number];
  mismatchLocalKey?: boolean;
  afterProof?: (pc: FakePeerConnection) => void;
} = {}) {
  const fixture = await verifiedPair(true, options.lifetimes);
  const hostPc = new FakePeerConnection(sdpFor(fpA));
  const guestPc = new FakePeerConnection(sdpFor(fpB), true);
  const host = new MeshRoomController(() => hostPc as unknown as RTCPeerConnection);
  const guest = new MeshRoomController(() => guestPc as unknown as RTCPeerConnection);
  const hostService = fixture.makeService();
  if (options.afterProof) {
    const verify = hostService.verifyPeer.bind(hostService);
    hostService.verifyPeer = async input => {
      const result = await verify(input);
      options.afterProof?.(hostPc);
      return result;
    };
  }
  const ownerRosterProvider = async (challenge: VerificationChallenge) => ({
    service: fixture.makeService(), invitation: fixture.artifacts[0].invitation, grant: fixture.artifacts[0].grant,
    attestation: await createOwnerRosterAttestation(fixture.owner.privateKey, challenge, fixture.group),
  });
  const hostCompute = computeAuthorization(fixture, 0);
  const guestCompute = computeAuthorization(fixture, 1);
  host.configureVerifiedIdentity({
    service: hostService, groupId: 'fixture-group', invitation: fixture.artifacts[0].invitation,
    grant: fixture.artifacts[0].grant, devicePrivateKey: fixture.devices[options.mismatchLocalKey ? 1 : 0].privateKey,
    peerDeviceKeyId: fixture.deviceIds[1], pinAssurance: 'founder-created', ownerRosterProvider,
    ...hostCompute,
  });
  guest.configureVerifiedIdentity({
    service: fixture.makeService(), groupId: 'fixture-group', invitation: fixture.artifacts[1].invitation,
    grant: fixture.artifacts[1].grant, devicePrivateKey: fixture.devices[1].privateKey,
    peerDeviceKeyId: fixture.deviceIds[0], pinAssurance: 'out-of-band-confirmed',
    ...guestCompute,
  });
  const offer = await host.host(); const answer = await guest.join(offer); await host.acceptAnswer(answer); hostPc.channel.open();
  await exchangePackets(hostPc.channel, guestPc.channel);
  hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
  return { fixture, host, guest, hostPc, guestPc, hostService, hostCompute, guestCompute };
}
async function completeOneTokenJob() {
  const pair = await setupComputeRoomPair();
  const { host, guest, hostPc, guestPc } = pair;
  const source = splitExecutor('rank0', {
    runRank0: async ({ transport, signal }) => {
      await transport.sendActivation(activation(0, 'prefill', 0));
      await transport.receiveToken(signal);
      return { answer: 'Public test response', generatedTokens: 1 };
    },
  });
  const describe = vi.spyOn(source, 'describe');
  host.configureSplitExecutor(source);
  guest.configureSplitExecutor(splitExecutor('rank1', {
    runRank1: async ({ transport, signal }) => {
      const frame = await transport.receiveActivation(signal);
      await transport.sendToken({ sequence: frame!.sequence, tokenId: 42 });
      await transport.receiveActivation(signal);
      return { generatedTokens: 1 };
    },
  }));
  const run = async () => {
    await host.startSplitJob('public', 16);
    await exchangePackets(hostPc.channel, guestPc.channel, 8);
    hostPc.channel.sent.length = 0;
    await guest.acceptSplitJob(guest.getSnapshot().splitJob.jobId!);
    await exchangePackets(hostPc.channel, guestPc.channel, 16);
    hostPc.channel.sent.length = 0;
    guestPc.channel.sent.length = 0;
    for (const side of [host, guest]) {
      expect(side.getSnapshot().splitJob).toMatchObject({
        phase: 'complete', receipt: { tokenExchanges: 1 },
        resultExpiresAt: side.getVerifiedComputeBinding()!.expiresAt,
      });
    }
    return host.getSnapshot().splitJob.jobId!;
  };
  const jobId = await run();
  return { ...pair, jobId, run, describe };
}

function expectRetiredResult(side: MeshRoomController) {
  const current = side.getSnapshot();
  expect(current.trust).toBe('verified');
  expect(current.splitJob).toMatchObject({ phase: 'idle', jobId: null, answer: null });
  expect(current.splitJob.receipt).toBeUndefined();
  expect(current.splitJob.timing).toBeUndefined();
  expect(current.splitJob.resultExpiresAt).toBeUndefined();
}

const signal = (roomId: string, type: 'offer' | 'answer', expiresAt = 10_000 + MESH_SIGNAL_TTL_MS) => JSON.stringify({
  protocol: MESH_SIGNAL_PROTOCOL, version: 1, roomId, createdAt: 10_000,
  expiresAt, description: { type, sdp: candidateSdp },
});

afterEach(() => { vi.useRealTimers(); });

describe('MeshRoomController', () => {
  it('keeps direct ICE as the default and accepts only credentialed TURN URIs', async () => {
    expect(turnIceConfiguration({ url: 'turns:relay.example:5349', username: 'fixture-user', credential: 'fixture-secret', relayOnly: true })).toEqual({
      iceServers: [{ urls: 'turns:relay.example:5349', username: 'fixture-user', credential: 'fixture-secret' }],
      iceTransportPolicy: 'relay',
    });
    for (const invalid of [
      { url: 'https://relay.example:3478', username: 'u', credential: 'p', relayOnly: false },
      { url: 'turn://user:pass@relay.example:3478', username: 'u', credential: 'p', relayOnly: false },
      { url: 'turn:relay.example:70000', username: 'u', credential: 'p', relayOnly: false },
      { url: 'turns:relay.example:5349?transport=udp', username: 'u', credential: 'p', relayOnly: false },
    ]) expect(() => turnIceConfiguration(invalid)).toThrow();
    expect(() => turnIceConfiguration({ url: 'turn:relay.example:3478', username: '', credential: 'p', relayOnly: false })).toThrow(/username/);

    const pc = new FakePeerConnection();
    const configurations: RTCConfiguration[] = [];
    const room = new MeshRoomController(configuration => {
      configurations.push(configuration);
      return pc as unknown as RTCPeerConnection;
    }, () => 10_000);
    const directInvite = await room.host();
    expect(configurations[0]).toEqual({ iceServers: [] });
    expect(directInvite).not.toContain('fixture-secret');
    room.leave();
  });

  it('keeps TURN configuration only for one room and labels the selected ICE pair', async () => {
    const first = new FakePeerConnection(); const second = new FakePeerConnection();
    const pcs = [first, second]; const configurations: RTCConfiguration[] = [];
    const room = new MeshRoomController(configuration => {
      configurations.push(configuration);
      return pcs.shift() as unknown as RTCPeerConnection;
    }, () => 10_000);
    room.configureTurnRelay({ url: 'turn:127.0.0.1:3478?transport=udp', username: 'test', credential: 'not-in-signal', relayOnly: true });
    const invite = await room.host();
    expect(configurations[0]).toMatchObject({ iceTransportPolicy: 'relay', iceServers: [{ username: 'test', credential: 'not-in-signal' }] });
    expect(invite).not.toContain('not-in-signal');
    expect(JSON.stringify(room.getSnapshot())).not.toContain('not-in-signal');
    first.stats = new Map([
      ['transport', { id: 'transport', type: 'transport', selectedCandidatePairId: 'pair' }],
      ['pair', { id: 'pair', type: 'candidate-pair', state: 'succeeded', localCandidateId: 'local', remoteCandidateId: 'remote' }],
      ['local', { id: 'local', type: 'local-candidate', candidateType: 'relay' }],
      ['remote', { id: 'remote', type: 'remote-candidate', candidateType: 'host' }],
    ]);
    expect(await room.refreshIcePath()).toBe('relay');
    expect(room.getSnapshot().icePath).toBe('relay');
    room.leave();
    await room.host();
    expect(configurations[1]).toEqual({ iceServers: [] });
    second.stats = new Map([
      ['pair', { id: 'pair', type: 'candidate-pair', selected: true, state: 'succeeded', localCandidateId: 'local', remoteCandidateId: 'remote' }],
      ['local', { id: 'local', type: 'local-candidate', candidateType: 'host' }],
      ['remote', { id: 'remote', type: 'remote-candidate', candidateType: 'srflx' }],
    ]);
    expect(await room.refreshIcePath()).toBe('direct');
    room.leave();
  });

  it('publishes an offer only after gathering at least one candidate and closes on leave', async () => {
    const pc = new FakePeerConnection(); const room = rtc(pc);
    const offer = JSON.parse(await room.host());
    expect(offer.description.type).toBe('offer');
    expect(offer.description.sdp).toContain('a=candidate:');
    expect(room.getSnapshot().phase).toBe('waiting-answer');
    room.leave();
    expect(pc.closed).toBe(true);
    expect(room.getSnapshot()).toMatchObject({ phase: 'idle', peerPresent: false, signal: '' });
  });

  it('sends one hello when the incoming data channel is already open at delivery', async () => {
    const host = rtc(new FakePeerConnection());
    const offer = await host.host();
    const guestPc = new FakePeerConnection(candidateSdp, true);
    const guest = rtc(guestPc);
    const answer = await guest.join(offer);
    expect(JSON.parse(answer).description.type).toBe('answer');
    expect(guestPc.channel.sent).toHaveLength(2);
    expect(JSON.parse(guestPc.channel.sent[0])).toMatchObject({
      v: 1, type: 'hello', roomId: guest.getSnapshot().roomId,
    });
    expect(JSON.parse(guestPc.channel.sent[1])).toMatchObject({
      v: 1, type: 'location', location: 'agora',
    });
    // Some runtimes may follow the event with onopen; the same hello must not
    // be duplicated.
    guestPc.channel.onopen?.();
    expect(guestPc.channel.sent.filter(packet => JSON.parse(packet).type === 'hello')).toHaveLength(1);
    host.leave(); guest.leave();
  });

  it('does not regress connected status when answer application resolves late', async () => {
    const pc = new FakePeerConnection(); const room = rtc(pc);
    const offer = JSON.parse(await room.host());
    let resolveRemote!: () => void;
    pc.onRemoteDescription = () => new Promise<void>(resolve => { resolveRemote = resolve; });
    const applying = room.acceptAnswer(signal(offer.roomId, 'answer', offer.expiresAt));
    await Promise.resolve();
    pc.channel.open();
    pc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId: offer.roomId }));
    await flushRoomMessages();
    expect(room.getSnapshot().phase).toBe('connected');
    resolveRemote();
    await applying;
    expect(room.getSnapshot()).toMatchObject({ phase: 'connected', peerPresent: true });
    room.leave();
  });

  it('does not publish a late answer failure into a replacement session', async () => {
    const first = new FakePeerConnection(); const second = new FakePeerConnection(); const pcs = [first, second];
    const room = new MeshRoomController(() => pcs.shift() as unknown as RTCPeerConnection, () => 10_000);
    const offer = JSON.parse(await room.host());
    let rejectRemote!: (reason: Error) => void;
    first.onRemoteDescription = () => new Promise<void>((_, reject) => { rejectRemote = reject; });
    const applying = room.acceptAnswer(signal(offer.roomId, 'answer', offer.expiresAt));
    await Promise.resolve();
    room.leave();
    await room.host();
    const replacement = room.getSnapshot();
    rejectRemote(new Error('old session failed'));
    await expect(applying).rejects.toThrow('old session failed');
    expect(room.getSnapshot()).toEqual(replacement);
    room.leave();
  });

  it('does not expose an unusable offer when the platform gathers zero candidates', async () => {
    const pc = new FakePeerConnection(noCandidateSdp); const room = rtc(pc);
    await expect(room.host()).rejects.toThrow(/No direct network candidate/);
    expect(room.getSnapshot()).toMatchObject({ phase: 'error', signal: '' });
    expect(pc.closed).toBe(true);
  });

  it('binds answers to the current room and rejects expired offers', async () => {
    const pc = new FakePeerConnection(); const room = rtc(pc);
    await room.host();
    const wrong = signal('aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'answer');
    await expect(room.acceptAnswer(wrong)).rejects.toThrow(/different invitation/);
    const expired = signal('aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', 'offer', 9_999);
    const joining = rtc(new FakePeerConnection());
    await expect(joining.join(expired)).rejects.toThrow(/expired/);
    room.leave(); joining.leave();
  });

  it('allows one occupant only, accepts only the room hello, and removes presence on close', async () => {
    const pc = new FakePeerConnection(); const room = rtc(pc);
    await room.host();
    await expect(room.host()).rejects.toThrow(/already active/);
    pc.channel.open();
    expect(JSON.parse(pc.channel.sent[0])).toMatchObject({ type: 'hello', v: 1 });
    const roomId = room.getSnapshot().roomId;
    pc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId }));
    await flushRoomMessages();
    expect(room.getSnapshot()).toMatchObject({ phase: 'connected', peerPresent: true });
    pc.channel.close();
    expect(room.getSnapshot()).toMatchObject({ phase: 'disconnected', peerPresent: false });
  });

  it('clears a proven occupant and requires a fresh room after peer connection disconnects', async () => {
    const pc = new FakePeerConnection(); const next = new FakePeerConnection();
    const pcs = [pc, next]; const room = new MeshRoomController(() => pcs.shift() as unknown as RTCPeerConnection, () => 10_000);
    await room.host(); pc.channel.open();
    pc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId: room.getSnapshot().roomId }));
    await flushRoomMessages();
    expect(room.getSnapshot().peerPresent).toBe(true);
    pc.disconnect();
    expect(room.getSnapshot()).toMatchObject({ phase: 'disconnected', peerPresent: false, signal: '' });
    expect(room.getSnapshot().message).toMatch(/new invitation/);
    expect(pc.closed).toBe(true);
    expect(pc.channel.closed).toBe(true);
    const firstRoom = room.getSnapshot().roomId;
    const nextOffer = JSON.parse(await room.host());
    expect(nextOffer.roomId).not.toBe(firstRoom);
    expect(room.getSnapshot().phase).toBe('waiting-answer');
    room.leave();
    expect(next.closed).toBe(true);
  });

  it('reports a post-handshake channel error as a normal connection end', async () => {
    const pc = new FakePeerConnection(); const room = rtc(pc);
    await room.host(); pc.channel.open();
    pc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId: room.getSnapshot().roomId }));
    await flushRoomMessages();
    pc.channel.error();
    expect(room.getSnapshot()).toMatchObject({ phase: 'disconnected', peerPresent: false });
    expect(room.getSnapshot().message).toMatch(/^Connection ended/);
    expect(pc.closed).toBe(true);
  });

  it('keeps two Agora controllers isolated when one occupant leaves', async () => {
    const hostPc = new FakePeerConnection(); const otherPc = new FakePeerConnection();
    const hostRoom = rtc(hostPc); const otherRoom = rtc(otherPc);
    const hostOffer = JSON.parse(await hostRoom.host());
    const otherOffer = JSON.parse(await otherRoom.host());
    expect(hostOffer.roomId).not.toBe(otherOffer.roomId);
    otherPc.channel.open();
    otherPc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId: otherOffer.roomId }));
    await flushRoomMessages();
    expect(otherRoom.getSnapshot().peerPresent).toBe(true);
    hostRoom.leave();
    expect(hostRoom.getSnapshot().phase).toBe('idle');
    expect(otherRoom.getSnapshot()).toMatchObject({ phase: 'connected', peerPresent: true, roomId: otherOffer.roomId });
    expect(otherPc.closed).toBe(false);
    otherRoom.leave();
  });

  it('connects, shares local Forum entry, lets the friend join locally, and clears both sides on disconnect', async () => {
    const hostPc = new FakePeerConnection();
    const guestPc = new FakePeerConnection(candidateSdp, true);
    const host = rtc(hostPc); const guest = rtc(guestPc);
    const offer = await host.host();
    const answer = await guest.join(offer);
    await host.acceptAnswer(answer);
    hostPc.channel.open();

    // Exchange only the bounded hello/location protocol on the fake channels.
    for (const packet of guestPc.channel.sent) hostPc.channel.receive(packet);
    for (const packet of hostPc.channel.sent) guestPc.channel.receive(packet);
    await flushRoomMessages();
    expect(host.getSnapshot()).toMatchObject({ peerPresent: true, location: 'agora', peerLocation: 'agora', signal: '' });
    expect(guest.getSnapshot()).toMatchObject({ peerPresent: true, location: 'agora', peerLocation: 'agora', signal: '' });

    host.setLocation('forum');
    guestPc.channel.receive(hostPc.channel.sent[hostPc.channel.sent.length - 1]);
    await flushRoomMessages();
    expect(host.getSnapshot()).toMatchObject({ location: 'forum', peerLocation: 'agora' });
    expect(guest.getSnapshot()).toMatchObject({ location: 'agora', peerLocation: 'forum' });

    guest.setLocation('forum');
    hostPc.channel.receive(guestPc.channel.sent[guestPc.channel.sent.length - 1]);
    await flushRoomMessages();
    expect(host.getSnapshot()).toMatchObject({ location: 'forum', peerLocation: 'forum' });
    expect(guest.getSnapshot()).toMatchObject({ location: 'forum', peerLocation: 'forum' });

    host.leave(); guestPc.channel.close();
    expect(host.getSnapshot().peerPresent).toBe(false);
    expect(guest.getSnapshot()).toMatchObject({ phase: 'disconnected', peerPresent: false, peerLocation: null });
  });

  it('verifies both enrolled devices over live room challenges bound to each DTLS fingerprint', async () => {
    const fixture = await verifiedPair();
    const hostPc = new FakePeerConnection(sdpFor(fpA));
    const guestPc = new FakePeerConnection(sdpFor(fpB), true);
    const host = rtc(hostPc); const guest = rtc(guestPc);
    const ownerRosterProvider = vi.fn(async (challenge: VerificationChallenge) => ({
      service: fixture.makeService(),
      invitation: fixture.artifacts[0].invitation,
      grant: fixture.artifacts[0].grant,
      attestation: await createOwnerRosterAttestation(fixture.owner.privateKey, challenge, fixture.group),
    }));
    host.configureVerifiedIdentity({
      service: fixture.makeService(), groupId: 'fixture-group', invitation: fixture.artifacts[0].invitation,
      grant: fixture.artifacts[0].grant, devicePrivateKey: fixture.devices[0].privateKey,
      peerDeviceKeyId: fixture.deviceIds[1], pinAssurance: 'founder-created',
      ownerRosterProvider,
    });
    guest.configureVerifiedIdentity({
      service: fixture.makeService(), groupId: 'fixture-group', invitation: fixture.artifacts[1].invitation,
      grant: fixture.artifacts[1].grant, devicePrivateKey: fixture.devices[1].privateKey,
      peerDeviceKeyId: fixture.deviceIds[0], pinAssurance: 'out-of-band-confirmed',
    });
    const offer = await host.host();
    const answer = await guest.join(offer);
    await host.acceptAnswer(answer);
    hostPc.channel.open();
    await exchangePackets(hostPc.channel, guestPc.channel);
    hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
    expect(host.getSnapshot()).toMatchObject({ trust: 'verified', peerAgent: 'fixture-agent-1', peerScopes: ['presence'] });
    expect(guest.getSnapshot()).toMatchObject({ trust: 'verified', peerAgent: 'fixture-agent-0', peerScopes: ['presence'] });
    expect(ownerRosterProvider).toHaveBeenCalledTimes(1);
    expect(ownerRosterProvider.mock.calls[0][0]).toMatchObject({ roomId: host.getSnapshot().roomId, groupId: 'fixture-group' });
    expect(host.getVerifiedPeerBinding()).toMatchObject({
      local: { agentId: 'fixture-agent-0' }, peer: { agentId: 'fixture-agent-1' },
      groupId: 'fixture-group', assurance: expect.stringContaining('hardware not attested'),
    });

    hostPc.stats = new Map([
      ['transport', { id: 'transport', type: 'transport', selectedCandidatePairId: 'direct-pair' }],
      ['direct-pair', { id: 'direct-pair', type: 'candidate-pair', state: 'succeeded', currentRoundTripTime: 0.024, availableOutgoingBitrate: 1_600_000, localCandidateId: 'host', remoteCandidateId: 'srflx' }],
      ['host', { id: 'host', type: 'local-candidate', candidateType: 'host' }],
      ['srflx', { id: 'srflx', type: 'remote-candidate', candidateType: 'srflx' }],
      ['backup', { id: 'backup', type: 'candidate-pair', selected: false, state: 'succeeded', currentRoundTripTime: 9, availableOutgoingBitrate: 2_000_000 }],
    ]);
    expect(await host.readVerifiedLinkDiagnostics()).toEqual({
      roundTripTimeMs: 24, availableOutgoingBitrateBps: 1_600_000, icePath: 'direct',
    });
    expect(await host.readVerifiedLinkLatency()).toBe(24);

    // ICE can switch routes while the room stays up. Report only the new selected
    // pair, even if a succeeded direct backup has much better-looking stats.
    hostPc.stats.set('transport', { id: 'transport', type: 'transport', selectedCandidatePairId: 'relay-pair' });
    hostPc.stats.set('relay-pair', { id: 'relay-pair', type: 'candidate-pair', state: 'succeeded', currentRoundTripTime: 0.081, availableOutgoingBitrate: 650_000, localCandidateId: 'relay', remoteCandidateId: 'srflx' });
    hostPc.stats.set('relay', { id: 'relay', type: 'local-candidate', candidateType: 'relay' });
    expect(await host.readVerifiedLinkDiagnostics()).toEqual({
      roundTripTimeMs: 81, availableOutgoingBitrateBps: 650_000, icePath: 'relay',
    });

    // Browser stats are sparse on some paths; missing values remain explicit.
    hostPc.stats.set('relay-pair', { id: 'relay-pair', type: 'candidate-pair', state: 'succeeded', localCandidateId: 'relay', remoteCandidateId: 'srflx' });
    expect(await host.readVerifiedLinkDiagnostics()).toEqual({
      roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'relay',
    });

    const received: string[] = [];
    guest.subscribeVerifiedText(message => received.push(`${message.senderAgentId}:${message.body}`));
    host.publishVerifiedText('hello over verified room');
    guestPc.channel.receive(hostPc.channel.sent[hostPc.channel.sent.length - 1]);
    await flushRoomMessages();
    expect(received).toEqual(['fixture-agent-0:hello over verified room']);

    host.leave(); guest.leave();
    expect(host.getSnapshot()).toMatchObject({ phase: 'idle', trust: 'guest', peerAgent: null, peerScopes: [] });
    expect(host.getVerifiedPeerBinding()).toBeNull();
  });

  it.each([0, 1])('expires both idle badges at the earlier signed grant (device %i)', async first => {
    vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
    const { host, guest, hostPc } = await setupComputeRoomPair({
      lifetimes: first === 0 ? [4_000, 40_000] : [40_000, 4_000],
    });
    const until = Date.now() + 4_000;
    for (const room of [host, guest]) expect(room.getVerifiedPeerBinding()?.expiresAt).toBe(until);
    hostPc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId: host.getSnapshot().roomId }));
    await vi.advanceTimersByTimeAsync(3_999);
    expect(host.getSnapshot().trust).toBe('verified');
    await vi.advanceTimersByTimeAsync(1);
    for (const room of [host, guest]) {
      expect(room.getSnapshot()).toMatchObject({ peerPresent: true, trust: 'failed', peerScopes: [], peerAgent: null });
      expect(room.getVerifiedComputeBinding()).toBeNull();
      expect(() => room.publishVerifiedText('must not send')).toThrow(/verified/);
      room.leave();
    }
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each([0, 1])('removes local authorization when device %i is revoked and notifies the peer', async index => {
    const { host, guest, hostPc, guestPc, hostService, fixture } = await setupComputeRoomPair();
    expect(host.getVerifiedComputeBinding()).not.toBeNull();
    fixture.group.members[index].revoked = true;
    hostService.refreshFrom(fixture.makeService());
    host.refreshVerifiedState();
    expect(host.getSnapshot().trust).toBe('failed');
    expect(host.getVerifiedPeerBinding()).toBeNull();
    expect(() => host.publishVerifiedText('must not send')).toThrow(/verified/);
    await exchangePackets(hostPc.channel, guestPc.channel, 2);
    expect(guest.getSnapshot().trust).toBe('failed');
    expect(guest.getVerifiedComputeBinding()).toBeNull();
    host.leave(); guest.leave();
  });

  it('rejects a mismatched local key and times out the waiting peer without removing guest presence', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
    const { host, guest } = await setupComputeRoomPair({ mismatchLocalKey: true });
    expect(host.getSnapshot().trust).toBe('failed');
    expect(host.getVerifiedPeerBinding()).toBeNull();
    expect(guest.getVerifiedPeerBinding()).toBeNull();
    expect(guest.getSnapshot().trust).toBe('verifying');
    await vi.advanceTimersByTimeAsync(60_000);
    expect(guest.getSnapshot()).toMatchObject({ trust: 'failed', peerPresent: true, message: expect.stringMatching(/timed out/) });
    host.leave(); guest.leave();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('keeps long-lived grants valid across the browser timer limit and clears timers on leave', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
    const { host, guest } = await setupComputeRoomPair({ lifetimes: [3_000_000_000, 3_000_000_001] });
    await vi.advanceTimersByTimeAsync(2_147_483_647);
    expect(host.getSnapshot().trust).toBe('verified');
    expect(guest.getSnapshot().trust).toBe('verified');
    host.leave(); guest.leave();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('re-reads the transport after WebCrypto before publishing a verified badge', async () => {
    const { host, guest } = await setupComputeRoomPair({ afterProof: pc => {
      pc.remoteDescription = { ...pc.remoteDescription!, sdp: sdpFor(fpA) } as RTCSessionDescription;
    } });
    expect(host.getSnapshot().trust).toBe('failed');
    expect(host.getVerifiedPeerBinding()).toBeNull();
    host.leave(); guest.leave();
  });

  it('keeps split inference unavailable without an app runner and sends no prompt or completion', async () => {
    const { host, guest, hostPc } = await setupComputeRoomPair();
    expect(host.getVerifiedComputeBinding()).not.toBeNull();
    expect(guest.getVerifiedComputeBinding()).not.toBeNull();
    expect(await host.getSplitAvailability()).toMatchObject({ available: false, reason: expect.stringContaining('No local split runner') });
    await expect(host.startSplitJob('user-selected test prompt')).rejects.toThrow(/No local split runner/);
    expect(hostPc.channel.sent.some(packet => packet.includes('split-offer'))).toBe(false);
    expect(host.getSnapshot().splitJob.phase).not.toBe('complete');
    host.leave(); guest.leave();
  });

  it('does not report a ready stage or send an offer after a runner is replaced in flight', async () => {
    const { host, guest, hostPc } = await setupComputeRoomPair();
    const original = splitExecutor('rank0');
    const replacement = splitExecutor('rank0');
    const slow = splitExecutor('rank0', { describe: async () => {
      host.configureSplitExecutor(replacement);
      return original.describe();
    } });
    host.configureSplitExecutor(slow);
    expect(await host.getSplitAvailability()).toMatchObject({ available: false });
    host.configureSplitExecutor(slow);
    await expect(host.startSplitJob('public')).rejects.toThrow(/changed/);
    expect(hostPc.channel.sent).toHaveLength(0);
    expect(await host.getSplitAvailability()).toMatchObject({ available: true, role: 'rank0', expiresAt: expect.any(Number) });
    host.leave(); guest.leave();
  });

  it('withdraws a quiet offer when a second tab revokes compute consent', async () => {
    vi.useFakeTimers();
    const { host, guest, hostPc, guestPc, guestCompute } = await setupComputeRoomPair();
    host.configureSplitExecutor(splitExecutor('rank0'));
    guest.configureSplitExecutor(splitExecutor('rank1'));
    await host.startSplitJob('public', 16);
    await exchangePackets(hostPc.channel, guestPc.channel, 8);
    hostPc.channel.sent.length = 0;
    const jobId = guest.getSnapshot().splitJob.jobId!;
    expect(guest.getSnapshot().splitJob).toMatchObject({ phase: 'offered', outputLimit: 16 });
    guestCompute.withdraw();
    await vi.advanceTimersByTimeAsync(3_001);
    await exchangePackets(hostPc.channel, guestPc.channel, 8);
    for (const side of [host, guest]) {
      expect(side.getSnapshot().splitJob.phase).toBe('cancelled');
      expect(side.getSplitProgress(jobId)).toBeNull();
    }
    await expect(guest.acceptSplitJob(jobId)).rejects.toThrow(/no longer available/);
    host.leave(); guest.leave();
  });

  it('retires results at the bilateral compute deadline while verified text remains active', async () => {
    vi.useFakeTimers();
    const { host, guest, hostPc, guestPc, describe, hostCompute } = await completeOneTokenJob();
    describe.mockClear();
    const remaining = host.getSnapshot().splitJob.resultExpiresAt! - Date.now();
    expect(remaining).toBeGreaterThan(0);
    await vi.advanceTimersByTimeAsync(remaining - 1);
    expect(host.getSnapshot().splitJob.answer).toBe('Public test response');
    await vi.advanceTimersByTimeAsync(1);
    expectRetiredResult(host);
    expectRetiredResult(guest);
    hostCompute.currentComputeAuthorizationProvider.mockClear();
    await vi.advanceTimersByTimeAsync(4_000);
    expect(hostCompute.currentComputeAuthorizationProvider).not.toHaveBeenCalled();
    expect(describe).not.toHaveBeenCalled();
    expect(hostPc.channel.sent).toHaveLength(0);
    expect(guestPc.channel.sent).toHaveLength(0);
    expect(() => host.publishVerifiedText('Still here')).not.toThrow();
    host.leave(); guest.leave();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('rechecks retained results on explicit refresh and a second-tab withdrawal without polling the runner', async () => {
    vi.useFakeTimers();
    const { host, guest, hostPc, guestPc, describe, hostCompute, guestCompute } = await completeOneTokenJob();
    describe.mockClear();
    hostCompute.withdraw();
    host.refreshVerifiedState();
    await vi.advanceTimersByTimeAsync(0);
    expectRetiredResult(host);
    // The remote opt-in is not inferred from this controller's local read.
    expect(guest.getSnapshot().splitJob.receipt).toBeDefined();
    guestCompute.withdraw();
    await vi.advanceTimersByTimeAsync(3_000);
    expectRetiredResult(guest);
    expect(describe).not.toHaveBeenCalled();
    expect(hostPc.channel.sent).toHaveLength(0);
    expect(guestPc.channel.sent).toHaveLength(0);
    expect((await host.getSplitAvailability()).available).toBe(false);
    host.leave(); guest.leave();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('never lets a late authorization response clear a newer result or resurrect a disconnected one', async () => {
    vi.useFakeTimers();
    const { host, guest, hostPc, jobId, run, hostCompute } = await completeOneTokenJob();
    const durable = hostCompute.currentComputeAuthorizationProvider;
    const grant = await durable();
    let resolve!: (value: typeof grant) => void;
    durable.mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    const checking = host.recheckSplitResult(jobId);
    const next = await run();
    expect(next).not.toBe(jobId);
    resolve({ ...grant, peerComputeEligible: false });
    expect(await checking).toBe(false);
    expect(host.getSnapshot().splitJob).toMatchObject({ phase: 'complete', jobId: next });
    durable.mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    const finalCheck = host.recheckSplitResult(next);
    hostPc.disconnect();
    resolve(grant);
    expect(await finalCheck).toBe(false);
    expect(host.getSnapshot().splitJob.answer).toBeNull();
    expect(host.getSnapshot().splitJob.receipt).toBeUndefined();
    host.leave(); guest.leave();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('fails closed when the durable roster is unreadable or does not answer', async () => {
    vi.useFakeTimers();
    const { host, guest, jobId, hostCompute, guestCompute } = await completeOneTokenJob();
    hostCompute.currentComputeAuthorizationProvider.mockRejectedValueOnce(new Error('Unavailable'));
    expect(await host.recheckSplitResult(jobId)).toBe(false);
    expectRetiredResult(host);
    guestCompute.currentComputeAuthorizationProvider.mockImplementationOnce(() => new Promise(() => {}));
    guest.refreshVerifiedState();
    await vi.advanceTimersByTimeAsync(3_000);
    expectRetiredResult(guest);
    host.leave(); guest.leave();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('rejects invalid token budgets before dispatch and on incoming offers', async () => {
    const { host, guest, hostPc, guestPc } = await setupComputeRoomPair();
    host.configureSplitExecutor(splitExecutor('rank0'));
    guest.configureSplitExecutor(splitExecutor('rank1'));
    for (const limit of [0, 8, 17, 32.5, 65, Infinity]) {
      await expect(host.startSplitJob('public', limit)).rejects.toThrow(/output limit/);
    }
    expect(hostPc.channel.sent).toHaveLength(0);
    await host.startSplitJob('public');
    const offer = JSON.parse(hostPc.channel.sent[0]);
    offer.job.maxOutputTokens = 65;
    hostPc.channel.sent[0] = JSON.stringify(offer);
    await exchangePackets(hostPc.channel, guestPc.channel, 8);
    expect(guest.getSnapshot().splitJob.phase).toBe('idle');
    expect(host.getSnapshot().splitJob.phase).toBe('cancelled');
    host.leave(); guest.leave();
  });

  it('stops a runner that tries to exceed the approved 16-token budget', async () => {
    const { host, guest, hostPc, guestPc } = await setupComputeRoomPair();
    host.configureSplitExecutor(splitExecutor('rank0', {
      runRank0: async ({ transport, signal }) => {
        for (let i = 0; i < 17; i++) {
          await transport.sendActivation(activation(i, i === 0 ? 'prefill' : 'decode', i));
          await transport.receiveToken(signal);
        }
        return { answer: 'too long', generatedTokens: 17 };
      },
    }));
    guest.configureSplitExecutor(splitExecutor('rank1', {
      runRank1: async ({ transport, signal }) => {
        let frame;
        while ((frame = await transport.receiveActivation(signal))) {
          await transport.sendToken({ sequence: frame.sequence, tokenId: 42 });
        }
        return { generatedTokens: 17 };
      },
    }));
    await host.startSplitJob('public', 16);
    await exchangePackets(hostPc.channel, guestPc.channel, 8);
    hostPc.channel.sent.length = 0;
    await guest.acceptSplitJob(guest.getSnapshot().splitJob.jobId!);
    await exchangePackets(hostPc.channel, guestPc.channel, 52);
    expect(hostPc.channel.sent.filter(packet => JSON.parse(packet).type === 'split-activation')).toHaveLength(16);
    expect(guestPc.channel.sent.filter(packet => JSON.parse(packet).type === 'split-token')).toHaveLength(16);
    for (const side of [host, guest]) expect(side.getSnapshot().splitJob).toMatchObject({ phase: 'error', answer: null });
    host.leave(); guest.leave();
  });

  it.each([16, 32, 64])('runs a bounded, user-accepted two-rank exchange with a %i token limit', async limit => {
    const { host, guest, hostPc, guestPc, fixture, hostService } = await setupComputeRoomPair();
    const rank0 = splitExecutor('rank0', {
      runRank0: async ({ job, prompt, transport, signal }) => {
        expect(prompt).toBe('Summarize the public test input.');
        expect(job).toMatchObject({ layerStart: 0, layerEndExclusive: 15, maxPromptTokens: 512, maxOutputTokens: limit });
        await transport.sendActivation(activation(0, 'prefill', 0, false));
        await transport.sendActivation(activation(1, 'prefill', 1, false));
        await transport.sendActivation(activation(2, 'prefill', 2, false));
        await transport.sendActivation(activation(3, 'prefill', 3, true));
        const first = await transport.receiveToken(signal);
        expect(first).toEqual({ sequence: 3, tokenId: 42 });
        await transport.sendActivation(activation(4, 'decode', 4));
        const second = await transport.receiveToken(signal);
        expect(second).toEqual({ sequence: 4, tokenId: 7 });
        for (const side of [host, guest]) {
          expect(side.getSplitProgress(job.jobId)).toEqual({ promptPositions: 4, tokenExchanges: 2, remainingMs: expect.any(Number) });
          expect(side.getSplitProgress('stale')).toBeNull();
        }
        return { answer: 'fixture tokens 42 7', generatedTokens: 2 };
      },
    });
    const rank1 = splitExecutor('rank1', {
      runRank1: async ({ job, transport, signal }) => {
        expect(job).toMatchObject({ layerStart: 15, layerEndExclusive: 30, maxOutputTokens: limit });
        const prefillChunk = await transport.receiveActivation(signal);
        expect(prefillChunk).toMatchObject({ phase: 'prefill', finalPrefill: false, returnToken: false });
        expect(await transport.receiveActivation(signal)).toMatchObject({ sequence: 1, finalPrefill: false, returnToken: false });
        expect(await transport.receiveActivation(signal)).toMatchObject({ sequence: 2, finalPrefill: false, returnToken: false });
        const finalPrefill = await transport.receiveActivation(signal);
        expect(finalPrefill).toMatchObject({ sequence: 3, phase: 'prefill', finalPrefill: true, returnToken: true, bytes: expect.any(Uint8Array) });
        await transport.sendToken({ sequence: 3, tokenId: 42 });
        const decode = await transport.receiveActivation(signal);
        expect(decode).toMatchObject({ sequence: 4, phase: 'decode', positionStart: 4, returnToken: true });
        await transport.sendToken({ sequence: 4, tokenId: 7 });
        expect(await transport.receiveActivation(signal)).toBeNull();
        return { generatedTokens: 2 };
      },
    });
    host.configureSplitExecutor(rank0); guest.configureSplitExecutor(rank1);
    await host.startSplitJob('Summarize the public test input.', limit === 64 ? undefined : limit);
    await exchangePackets(hostPc.channel, guestPc.channel);
    hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
    expect(guest.getSnapshot().splitJob.phase).toBe('offered');
    const offerId = guest.getSnapshot().splitJob.jobId!;
    expect(guest.getSnapshot().splitJob.outputLimit).toBe(limit);
    await guest.acceptSplitJob(offerId);
    await exchangePackets(hostPc.channel, guestPc.channel, 60);
    expect(host.getSnapshot().splitJob).toMatchObject({ phase: 'complete', role: 'rank0', answer: 'fixture tokens 42 7' });
    const { timing } = host.getSnapshot().splitJob;
    expect(timing).toMatchObject({ promptPositions: 4, generatedTokens: 2 });
    const sent = hostPc.channel.sent.filter(packet => JSON.parse(packet).type === 'split-activation');
    expect(timing!.activationPacketBytes).toBe(sent.reduce((n, packet) => n + new TextEncoder().encode(packet).length, 0));
    expect(timing!.firstTokenMs).toBeGreaterThanOrEqual(0);
    expect(timing!.p95GapMs).toBe(timing!.medianGapMs);
    expect(guest.getSnapshot().splitJob.timing).toBeUndefined();
    expect(guest.getSnapshot().splitJob.phase).toBe('complete');
    expect(guest.getSnapshot().splitJob.message).toContain('released its request cache');
    expect(host.getSnapshot().splitJob.message).toContain('finished its stage');

    // Exact shape on both sides. No prompt, answer, token IDs, job handles or proof material.
    for (const side of [host, guest]) {
      expect(side.getSnapshot().splitJob.receipt).toStrictEqual({
        requesterAgentId: 'fixture-agent-0', contributorAgentId: 'fixture-agent-1',
        promptPositions: 4, tokenExchanges: 2, activationBytes: 5 * 1_152,
      });
    }
    expect(guest.getSnapshot().splitJob.answer).toBeNull();
    hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
    fixture.group.members[1].revoked = true;
    hostService.refreshFrom(fixture.makeService());
    host.refreshVerifiedState();
    await exchangePackets(hostPc.channel, guestPc.channel, 2);
    for (const side of [host, guest]) {
      expect(side.getSnapshot().trust).toBe('failed');
      expect(side.getSnapshot().splitJob.receipt).toBeUndefined();
      expect(side.getSnapshot().splitJob.answer).toBeNull();
    }
    host.leave(); guest.leave();
  });

  it.each(['early return', 'failed terminal send', 'incorrect count'])('checks split completion on %s', async failure => {
    const { host, guest, hostPc, guestPc } = await setupComputeRoomPair();
    if (failure === 'failed terminal send') {
      const send = hostPc.channel.send.bind(hostPc.channel);
      hostPc.channel.send = packet => {
        if (JSON.parse(packet).reason === 'complete') throw new Error('Channel refused completion.');
        send(packet);
      };
    }
    host.configureSplitExecutor(splitExecutor('rank0', {
      runRank0: async ({ transport, signal }) => {
        await transport.sendActivation(activation(0, 'prefill', 0));
        await transport.receiveToken(signal);
        return { answer: 'fixture answer', generatedTokens: 1 };
      },
    }));
    guest.configureSplitExecutor(splitExecutor('rank1', {
      runRank1: async ({ transport, signal }) => {
        await transport.receiveActivation(signal);
        if (failure !== 'early return') {
          await transport.sendToken({ sequence: 0, tokenId: 42 });
          await transport.receiveActivation(signal);
        }
        return { generatedTokens: 0 };
      },
    }));
    await host.startSplitJob('public input');
    await exchangePackets(hostPc.channel, guestPc.channel);
    hostPc.channel.sent.length = 0;
    guestPc.channel.sent.length = 0;
    await guest.acceptSplitJob(guest.getSnapshot().splitJob.jobId!);
    await exchangePackets(hostPc.channel, guestPc.channel);
    expect(guest.getSnapshot().splitJob).toMatchObject({ phase: 'error', answer: null });
    if (failure !== 'failed terminal send') expect(guest.getSnapshot().splitJob.message).toContain('without a matching completion');
    expect(guest.getSnapshot().splitJob.receipt).toBeUndefined();
    expect(host.getSnapshot().splitJob.receipt).toBeUndefined();
    if (failure === 'incorrect count') {
      // A later error from rank 1 closes the channel, dropping any prior local result.
      expect(host.getSnapshot().phase).toBe('disconnected');
      expect(host.getSnapshot().splitJob.answer).toBeNull();
    } else {
      expect(host.getSnapshot().splitJob).toMatchObject({ phase: 'error', answer: null });
    }
    host.leave(); guest.leave();
  });

  it('admits one request and one acceptance even when the user double clicks', async () => {
    const { host, guest, hostPc, guestPc } = await setupComputeRoomPair();
    host.configureSplitExecutor(splitExecutor('rank0'));
    guest.configureSplitExecutor(splitExecutor('rank1', { runRank1: async ({ transport, signal }) => {
      await transport.receiveActivation(signal);
      return { generatedTokens: 0 };
    } }));
    const requests = await Promise.allSettled([host.startSplitJob('one'), host.startSplitJob('two')]);
    expect(requests.filter(r => r.status === 'fulfilled')).toHaveLength(1);
    await exchangePackets(hostPc.channel, guestPc.channel);
    const job = guest.getSnapshot().splitJob.jobId!;
    const accepts = await Promise.allSettled([guest.acceptSplitJob(job), guest.acceptSplitJob(job)]);
    expect(accepts.filter(r => r.status === 'fulfilled')).toHaveLength(1);
    expect(guestPc.channel.sent.filter(item => JSON.parse(item).type === 'split-decision')).toHaveLength(1);
    host.leave(); guest.leave();
  });

  it.each(['split-activation', 'split-end'])('refuses %s before the holder accepts', async type => {
    const { host, guest, hostPc, guestPc } = await setupComputeRoomPair();
    host.configureSplitExecutor(splitExecutor('rank0'));
    const runRank1 = vi.fn(async () => ({ generatedTokens: 0 }));
    guest.configureSplitExecutor(splitExecutor('rank1', { runRank1 }));
    await host.startSplitJob('public fixture');
    await exchangePackets(hostPc.channel, guestPc.channel);
    const offer = JSON.parse(hostPc.channel.sent.find(item => JSON.parse(item).type === 'split-offer')!);
    delete offer.job;
    guestPc.channel.receive(JSON.stringify({ ...offer, type, ...(type === 'split-end' ? { reason: 'complete' }
      : { frame: { ...activation(0, 'prefill', 0), bytes: undefined }, payload: btoa('x'.repeat(1152)) }) }));
    await flushRoomMessages();
    expect(guest.getSnapshot().splitJob.phase).toBe('error');
    expect(runRank1).not.toHaveBeenCalled();
    host.leave(); guest.leave();
  });

  it('stops both local stages when either device disconnects during an accepted job', async () => {
    const { host, guest, hostPc, guestPc } = await setupComputeRoomPair();
    const cancelled = vi.fn();
    const rank0 = splitExecutor('rank0', {
      runRank0: async ({ prompt, transport, signal }) => {
        expect(prompt).toBe('cancel me');
        await transport.sendActivation(activation(0, 'prefill', 0));
        await transport.receiveToken(signal);
        return { answer: 'must not be published', generatedTokens: 1 };
      }, cancel: cancelled,
    });
    const rank1 = splitExecutor('rank1', {
      runRank1: async ({ transport, signal }) => {
        await transport.receiveActivation(signal);
        return { generatedTokens: 0 };
      }, cancel: cancelled,
    });
    host.configureSplitExecutor(rank0); guest.configureSplitExecutor(rank1);
    await host.startSplitJob('cancel me');
    await exchangePackets(hostPc.channel, guestPc.channel);
    hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
    await guest.acceptSplitJob(guest.getSnapshot().splitJob.jobId!);
    await exchangePackets(hostPc.channel, guestPc.channel, 20);
    guest.leave();
    host.leave();
    expect(cancelled).toHaveBeenCalledTimes(2);
    expect(host.getSnapshot().splitJob.answer).toBeNull();
    expect(host.getSnapshot().splitJob.phase).not.toBe('complete');
    expect(guest.getSnapshot().phase).toBe('idle');
  });

  it('rechecks durable consent after acceptance and sends no activation after a second-tab withdrawal', async () => {
    const { host, guest, hostPc, guestPc, hostCompute } = await setupComputeRoomPair();
    const rank0 = splitExecutor('rank0', {
      runRank0: async ({ transport, signal }) => {
        await transport.sendActivation(activation(0, 'prefill', 0));
        await transport.receiveToken(signal);
        return { answer: 'must not be published', generatedTokens: 1 };
      },
    });
    const rank1 = splitExecutor('rank1', { runRank1: async ({ transport, signal }) => {
      await transport.receiveActivation(signal); return { generatedTokens: 0 };
    } });
    host.configureSplitExecutor(rank0); guest.configureSplitExecutor(rank1);
    await host.startSplitJob('withdrawing in another tab');
    await exchangePackets(hostPc.channel, guestPc.channel);
    hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
    await guest.acceptSplitJob(guest.getSnapshot().splitJob.jobId!);
    hostCompute.withdraw();
    await exchangePackets(hostPc.channel, guestPc.channel, 30);
    expect(hostPc.channel.sent.some(packet => packet.includes('split-activation'))).toBe(false);
    expect(host.getSnapshot().splitJob.phase).not.toBe('complete');
    expect(host.getSnapshot().splitJob.answer).toBeNull();
    expect(host.getSnapshot().splitJob.message).toContain('changed in another tab');
    expect(guest.getSnapshot().splitJob.phase).not.toBe('complete');
    host.leave(); guest.leave();
  });

  it.each(['rank0', 'rank1'] as const)('cancels a running job when %s withdraws between model steps', async withdrawing => {
    const { host, guest, hostPc, guestPc, hostCompute, guestCompute } = await setupComputeRoomPair();
    const cancelHost = vi.fn();
    const cancelGuest = vi.fn();
    const signals: AbortSignal[] = [];
    let atBarrier = false;
    let resume!: () => void;
    const barrier = new Promise<void>(resolve => { resume = resolve; });
    const rank0 = splitExecutor('rank0', {
      cancel: cancelHost,
      runRank0: async ({ transport, signal }) => {
        signals.push(signal);
        await transport.sendActivation(activation(0, 'prefill', 0));
        expect(await transport.receiveToken(signal)).toEqual({ sequence: 0, tokenId: 42 });
        if (withdrawing === 'rank0') {
          atBarrier = true;
          await barrier;
        }
        await transport.sendActivation(activation(1, 'decode', 1));
        return { answer: 'late answer', generatedTokens: 1 };
      },
    });
    const rank1 = splitExecutor('rank1', {
      cancel: cancelGuest,
      runRank1: async ({ transport, signal }) => {
        signals.push(signal);
        expect(await transport.receiveActivation(signal)).toMatchObject({ sequence: 0, returnToken: true });
        if (withdrawing === 'rank1') {
          atBarrier = true;
          await barrier;
        }
        await transport.sendToken({ sequence: 0, tokenId: 42 });
        await transport.receiveActivation(signal);
        return { generatedTokens: 1 };
      },
    });
    host.configureSplitExecutor(rank0);
    guest.configureSplitExecutor(rank1);
    await host.startSplitJob('withdraw during an accepted job');
    await exchangePackets(hostPc.channel, guestPc.channel);
    hostPc.channel.sent.length = 0;
    guestPc.channel.sent.length = 0;
    const jobId = guest.getSnapshot().splitJob.jobId!;
    await guest.acceptSplitJob(jobId);
    await exchangePackets(hostPc.channel, guestPc.channel);
    expect(atBarrier).toBe(true);
    expect([host, guest].map(room => room.getSnapshot().splitJob.phase)).toEqual(['running', 'running']);

    // exchangePackets starts reading at index zero. Drop already delivered frames
    // before resuming so a duplicate handshake cannot cancel the job for us.
    hostPc.channel.sent.length = 0;
    guestPc.channel.sent.length = 0;
    (withdrawing === 'rank0' ? hostCompute : guestCompute).withdraw();
    resume();
    await exchangePackets(hostPc.channel, guestPc.channel);
    const packets = [...hostPc.channel.sent, ...guestPc.channel.sent].map(packet => JSON.parse(packet));
    expect(packets).toContainEqual(expect.objectContaining({ type: 'split-end', jobId, reason: 'rejected' }));
    expect(packets.some(packet => ['split-activation', 'split-token'].includes(packet.type))).toBe(false);
    for (const room of [host, guest]) expect(room.getSnapshot().splitJob).toMatchObject({ jobId, phase: 'cancelled', answer: null });
    expect(signals.map(signal => signal.aborted)).toEqual([true, true]);
    expect(cancelHost).toHaveBeenCalledWith(jobId);
    expect(cancelGuest).toHaveBeenCalledWith(jobId);
    host.leave(); guest.leave();
  });

  it('fails and cancels an active job orderly when a malformed activation frame arrives', async () => {
    const { host, guest, hostPc, guestPc } = await setupComputeRoomPair();
    const rank0 = splitExecutor('rank0', { runRank0: async ({ signal }) => new Promise((_resolve, reject) => {
      signal.addEventListener('abort', () => reject(new Error('aborted')), { once: true });
    }) });
    const cancel = vi.fn();
    const rank1 = splitExecutor('rank1', {
      runRank1: async ({ transport, signal }) => {
        await transport.receiveActivation(signal);
        return { generatedTokens: 0 };
      }, cancel,
    });
    host.configureSplitExecutor(rank0); guest.configureSplitExecutor(rank1);
    await host.startSplitJob('malformed frame fixture');
    await exchangePackets(hostPc.channel, guestPc.channel);
    hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
    const jobId = guest.getSnapshot().splitJob.jobId!;
    await guest.acceptSplitJob(jobId);
    await exchangePackets(hostPc.channel, guestPc.channel, 20);
    hostPc.channel.sent.length = 0; guestPc.channel.sent.length = 0;
    const binding = host.getVerifiedComputeBinding()!;
    hostPc.channel.sent.push(JSON.stringify({
      v: 1, type: 'split-activation', roomId: binding.roomId, sessionId: binding.sessionId, jobId,
      binding: {
        groupId: binding.groupId, membershipEpoch: binding.membershipEpoch,
        initiatorDeviceKeyId: binding.local.deviceKeyId, responderDeviceKeyId: binding.peer.deviceKeyId,
        initiatorDtlsFingerprint: binding.localDtlsFingerprint, responderDtlsFingerprint: binding.remoteDtlsFingerprint,
      },
      frame: { sequence: 0, phase: 'prefill', positionStart: 0, positionCount: 9, finalPrefill: true,
        returnToken: true, dtype: 'bfloat16', hiddenSize: 576 },
      payload: 'AA==',
    }));
    await exchangePackets(hostPc.channel, guestPc.channel, 20);
    expect(guest.getSnapshot().splitJob.phase).toBe('error');
    expect(guest.getSnapshot().splitJob.message).toContain('malformed');
    expect(cancel).toHaveBeenCalled();
    expect(host.getSnapshot().splitJob.phase).toBe('error');
    host.leave(); guest.leave();
  });

  it('fails closed when two stale non-owner profiles reconnect without a live owner attestation', async () => {
    const fixture = await verifiedPair();
    // The actual owner has advanced to epoch 2 and revoked device 0, but both
    // non-owner browser profiles still hold the older, matching epoch-1 cache.
    const currentOwnerRoster = structuredClone(fixture.group);
    currentOwnerRoster.membershipEpoch = 2;
    currentOwnerRoster.members[0].revoked = true;
    expect(currentOwnerRoster.membershipEpoch).toBeGreaterThan(fixture.group.membershipEpoch);
    const hostPc = new FakePeerConnection(sdpFor(fpA));
    const guestPc = new FakePeerConnection(sdpFor(fpB), true);
    const host = rtc(hostPc); const guest = rtc(guestPc);
    host.configureVerifiedIdentity({
      service: fixture.makeService(), groupId: 'fixture-group', invitation: fixture.artifacts[0].invitation,
      grant: fixture.artifacts[0].grant, devicePrivateKey: fixture.devices[0].privateKey,
      peerDeviceKeyId: fixture.deviceIds[1], pinAssurance: 'out-of-band-confirmed',
    });
    guest.configureVerifiedIdentity({
      service: fixture.makeService(), groupId: 'fixture-group', invitation: fixture.artifacts[1].invitation,
      grant: fixture.artifacts[1].grant, devicePrivateKey: fixture.devices[1].privateKey,
      peerDeviceKeyId: fixture.deviceIds[0], pinAssurance: 'out-of-band-confirmed',
    });
    const offer = await host.host();
    const answer = await guest.join(offer);
    await host.acceptAnswer(answer); hostPc.channel.open();
    await exchangePackets(hostPc.channel, guestPc.channel);

    expect(host.getSnapshot()).toMatchObject({ trust: 'failed', peerAgent: null });
    expect(guest.getSnapshot()).toMatchObject({ trust: 'failed', peerAgent: null });
    expect(host.getSnapshot().message).toContain('owner-held device');
    expect(guest.getSnapshot().message).toContain('owner-held device');
    expect(host.getSnapshot().message).toContain('guest for presence only');
    expect(guest.getSnapshot().message).toContain('verified text stays disabled');
    expect(host.getVerifiedPeerBinding()).toBeNull();
    expect(guest.getVerifiedPeerBinding()).toBeNull();
  });

  it('does not leave a verified badge after an asynchronous device proof finishes following disconnect', async () => {
    const fixture = await verifiedPair();
    const service = fixture.makeService();
    let proofStarted!: () => void;
    let releaseProof!: () => void;
    const started = new Promise<void>(resolve => { proofStarted = resolve; });
    const gate = new Promise<void>(resolve => { releaseProof = resolve; });
    const verify = service.verifyPeer.bind(service);
    service.verifyPeer = async input => {
      const result = await verify(input);
      proofStarted();
      await gate;
      return result;
    };
    const hostPc = new FakePeerConnection(sdpFor(fpA));
    const guestPc = new FakePeerConnection(sdpFor(fpB), true);
    const host = rtc(hostPc); const guest = rtc(guestPc);
    host.configureVerifiedIdentity({ service, groupId: 'fixture-group', invitation: fixture.artifacts[0].invitation,
      grant: fixture.artifacts[0].grant, devicePrivateKey: fixture.devices[0].privateKey, peerDeviceKeyId: fixture.deviceIds[1], pinAssurance: 'founder-created' });
    guest.configureVerifiedIdentity({ service: fixture.makeService(), groupId: 'fixture-group', invitation: fixture.artifacts[1].invitation,
      grant: fixture.artifacts[1].grant, devicePrivateKey: fixture.devices[1].privateKey, peerDeviceKeyId: fixture.deviceIds[0], pinAssurance: 'out-of-band-confirmed' });
    const offer = await host.host();
    const answer = await guest.join(offer);
    await host.acceptAnswer(answer); hostPc.channel.open();
    let firstRead = 0; let secondRead = 0;
    for (let round = 0; round < 100; round++) {
      while (firstRead < hostPc.channel.sent.length) guestPc.channel.receive(hostPc.channel.sent[firstRead++]);
      while (secondRead < guestPc.channel.sent.length) hostPc.channel.receive(guestPc.channel.sent[secondRead++]);
      if (round > 0) {
        const startedAlready = await Promise.race([started.then(() => true), new Promise<boolean>(resolve => setTimeout(() => resolve(false), 0))]);
        if (startedAlready) break;
      }
      await new Promise(resolve => setTimeout(resolve, 0));
    }
    await Promise.race([started, new Promise((_, reject) => setTimeout(() => reject(new Error('device proof did not reach verifier')), 1_000))]);
    host.leave();
    releaseProof();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(host.getSnapshot()).toMatchObject({ phase: 'idle', trust: 'guest', peerAgent: null, peerScopes: [] });
    expect(host.getVerifiedPeerBinding()).toBeNull();
    guest.leave();
  });

  it('closes the channel on any message outside the minimal presence protocol', async () => {
    const pc = new FakePeerConnection(); const room = rtc(pc);
    await room.host(); pc.channel.open();
    pc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId: room.getSnapshot().roomId, url: 'https://example.test' }));
    await flushRoomMessages();
    expect(pc.channel.closed).toBe(true);
    expect(room.getSnapshot().peerPresent).toBe(false);
    room.leave();
  });

  it('accepts only the agora/forum location enum from a connected peer', async () => {
    const pc = new FakePeerConnection(); const room = rtc(pc);
    await room.host(); pc.channel.open();
    const roomId = room.getSnapshot().roomId;
    pc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId }));
    pc.channel.receive(JSON.stringify({ v: 1, type: 'location', location: 'home' }));
    await flushRoomMessages();
    expect(pc.channel.closed).toBe(true);
    expect(room.getSnapshot()).toMatchObject({ phase: 'disconnected', peerPresent: false, peerLocation: null });
  });
});

it('restricts passport delivery to the reviewed live device pair, separately from chat', async () => {
  const { host, guest, hostPc, guestPc, fixture } = await setupComputeRoomPair();
  const received = vi.fn(), chat = vi.fn();
  const dispose = guest.subscribePassports(received);
  guest.subscribeVerifiedText(chat);
  const proof = host.getVerifiedPeerBinding()!;
  const present = (issuer = 'independent') => host.presentPassport(proof, issuer, 'untrusted document');
  for (const pin of [fixture.claims[0].ownerKeyId, fixture.claims[0].issuerKeyId, ...fixture.deviceIds, ''])
    expect(() => present(pin)).toThrow();
  expect(() => host.presentPassport({...proof, remoteDtlsFingerprint:'changed'}, 'other', 'doc')).toThrow();
  present();
  const packet = JSON.parse(hostPc.channel.sent[hostPc.channel.sent.length - 1]);
  for (const change of [{recipient:'wrong'}, {sender:'wrong'}, {source:'x'.repeat(4097)}])
    guestPc.channel.receive(JSON.stringify({...packet,...change}));
  guestPc.channel.receive(JSON.stringify(packet));
  await flushRoomMessages();
  expect(received).toHaveBeenCalledExactlyOnceWith('untrusted document');
  expect(chat).not.toHaveBeenCalled();
  dispose();
  host.leave();
  expect(() => present()).toThrow();
  guest.leave();
});
