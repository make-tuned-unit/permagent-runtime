import { afterEach, describe, expect, it, vi } from 'vitest';
import { MESH_SIGNAL_PROTOCOL, MeshRoomController, MESH_SIGNAL_TTL_MS, turnIceConfiguration } from './meshRoom';
import {
  createMembershipArtifacts, createOwnerRosterAttestation, exportPublicJwk, fingerprintPublicJwk, generateDeviceKeyPair,
  VerifiedAgentGroupService, type AgentGroupClaims, type PinnedGroup,
  type VerificationChallenge,
} from '../../../services/verifiedAgentGroup';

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
async function verifiedPair() {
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
    groupId: 'fixture-group', membershipEpoch: 1, expiresAt: Date.now() + 50_000, scopes: ['presence'],
  }));
  const artifacts = await Promise.all(claims.map(item => createMembershipArtifacts({
    claims: item, ownerPrivateKey: owner.privateKey, issuerPrivateKey: issuer.privateKey,
  })));
  const group: PinnedGroup = { groupId: 'fixture-group', membershipEpoch: 1, members: claims.map(item => ({
    agentId: item.agentId, ownerKeyId, deviceKeyId: item.deviceKeyId, scopes: ['presence'], revoked: false,
  })) };
  const makeService = () => new VerifiedAgentGroupService(
    new Map([[issuerKeyId, issuer.publicKey]]), new Map([[ownerKeyId, owner.publicKey]]),
    new Map(devices.map((device, index) => [deviceIds[index], device.publicKey])), new Map([[group.groupId, structuredClone(group)]]),
  );
  return { owner, devices, deviceIds, claims, artifacts, group, makeService };
}

async function exchangePackets(first: FakeChannel, second: FakeChannel, rounds = 40) {
  let firstRead = 0; let secondRead = 0;
  for (let round = 0; round < rounds; round++) {
    while (firstRead < first.sent.length) second.receive(first.sent[firstRead++]);
    while (secondRead < second.sent.length) first.receive(second.sent[secondRead++]);
    await new Promise(resolve => setTimeout(resolve, 0));
  }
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
    expect(room.getSnapshot()).toMatchObject({ phase: 'connected', peerPresent: true });
    pc.channel.close();
    expect(room.getSnapshot()).toMatchObject({ phase: 'disconnected', peerPresent: false });
  });

  it('clears a proven occupant and requires a fresh room after peer connection disconnects', async () => {
    const pc = new FakePeerConnection(); const next = new FakePeerConnection();
    const pcs = [pc, next]; const room = new MeshRoomController(() => pcs.shift() as unknown as RTCPeerConnection, () => 10_000);
    await room.host(); pc.channel.open();
    pc.channel.receive(JSON.stringify({ v: 1, type: 'hello', roomId: room.getSnapshot().roomId }));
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
    expect(host.getSnapshot()).toMatchObject({ peerPresent: true, location: 'agora', peerLocation: 'agora', signal: '' });
    expect(guest.getSnapshot()).toMatchObject({ peerPresent: true, location: 'agora', peerLocation: 'agora', signal: '' });

    host.setLocation('forum');
    guestPc.channel.receive(hostPc.channel.sent[hostPc.channel.sent.length - 1]);
    expect(host.getSnapshot()).toMatchObject({ location: 'forum', peerLocation: 'agora' });
    expect(guest.getSnapshot()).toMatchObject({ location: 'agora', peerLocation: 'forum' });

    guest.setLocation('forum');
    hostPc.channel.receive(guestPc.channel.sent[guestPc.channel.sent.length - 1]);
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
    expect(received).toEqual(['fixture-agent-0:hello over verified room']);

    host.leave(); guest.leave();
    expect(host.getSnapshot()).toMatchObject({ phase: 'idle', trust: 'guest', peerAgent: null, peerScopes: [] });
    expect(host.getVerifiedPeerBinding()).toBeNull();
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
    expect(pc.channel.closed).toBe(true);
    expect(room.getSnapshot()).toMatchObject({ phase: 'disconnected', peerPresent: false, peerLocation: null });
  });
});
