import { describe, expect, it } from 'vitest';
import {
  deviceChallengePayload,
  deviceComputeConsentPayload,
  createMembershipArtifacts,
  exportPublicJwk,
  fingerprintPublicJwk,
  generateDeviceKeyPair,
  issuerGrantPayload,
  ownerInvitationPayload,
  signGroupPayload,
  verifyMembershipArtifacts,
  VerifiedAgentGroupService,
  type AgentGroupClaims,
  type IssuerGrant,
  type OwnerInvitation,
  type PinnedGroup,
} from './verifiedAgentGroup';

const keyPair = () => crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
const keyId = async (key: CryptoKey) => fingerprintPublicJwk(await exportPublicJwk(key));
const fpA = 'sha-256 AA:AA';
const fpB = 'sha-256 BB:BB';

describe('verified agent group proof (offline WebCrypto slice)', () => {
  it('creates non-extractable device keys and verifies imported owner/issuer enrollment artifacts', async () => {
    const device = await generateDeviceKeyPair();
    expect(device.privateKey.extractable).toBe(false);
    const deviceJwk = await exportPublicJwk(device.publicKey);
    expect(await fingerprintPublicJwk(deviceJwk)).toMatch(/^sha256:/);
    const owner = await keyPair();
    const issuer = await keyPair();
    const ownerKeyId = await keyId(owner.publicKey);
    const issuerKeyId = await keyId(issuer.publicKey);
    const deviceKeyId = await keyId(device.publicKey);
    const claims: AgentGroupClaims = {
      agentId: 'agent-import', ownerKeyId, issuerKeyId,
      deviceKeyId, groupId: 'group-import', membershipEpoch: 4,
      expiresAt: 10_000, scopes: ['presence'],
    };
    const artifacts = await createMembershipArtifacts({
      claims, ownerPrivateKey: owner.privateKey, issuerPrivateKey: issuer.privateKey,
    });
    expect(await verifyMembershipArtifacts({
      ...artifacts, ownerPublicJwk: await exportPublicJwk(owner.publicKey),
      issuerPublicJwk: await exportPublicJwk(issuer.publicKey), now: 5000,
    })).toMatchObject({ ok: true });
    expect(await verifyMembershipArtifacts({
      ...artifacts, ownerPublicJwk: await exportPublicJwk(issuer.publicKey),
      issuerPublicJwk: await exportPublicJwk(issuer.publicKey), now: 5000,
    })).toEqual({ ok: false, reason: 'claims_mismatch' });
  });

  it('verifies two independently owner-approved agents and binds compute to their live session', async () => {
    const issuer = await keyPair();
    const owners = [await keyPair(), await keyPair()];
    const devices = [await keyPair(), await keyPair()];
    const ownerIds = await Promise.all(owners.map((k) => keyId(k.publicKey)));
    const deviceIds = await Promise.all(devices.map((k) => keyId(k.publicKey)));
    const issuerId = await keyId(issuer.publicKey);
    const groups: PinnedGroup[] = [{
      groupId: 'group-test', membershipEpoch: 7,
      members: [
        { agentId: 'agent-a', ownerKeyId: ownerIds[0], deviceKeyId: deviceIds[0], scopes: ['presence', 'compute'], revoked: false },
        { agentId: 'agent-b', ownerKeyId: ownerIds[1], deviceKeyId: deviceIds[1], scopes: ['presence'], revoked: false },
      ],
    }];
    const issuerPins = new Map([[issuerId, issuer.publicKey]]);
    const service = new VerifiedAgentGroupService(
      issuerPins,
      new Map([[ownerIds[0], owners[0].publicKey], [ownerIds[1], owners[1].publicKey]]),
      new Map([[deviceIds[0], devices[0].publicKey], [deviceIds[1], devices[1].publicKey]]),
      new Map(groups.map((g) => [g.groupId, g])),
    );

    for (let i = 0; i < 2; i++) {
      const claims: AgentGroupClaims = {
        agentId: `agent-${i ? 'b' : 'a'}`, ownerKeyId: ownerIds[i], issuerKeyId: issuerId,
        deviceKeyId: deviceIds[i], groupId: 'group-test', membershipEpoch: 7,
        expiresAt: 50_000, scopes: i === 0 ? ['presence', 'compute'] : ['presence'],
      };
      const ownerSignature = await signGroupPayload(owners[i].privateKey, ownerInvitationPayload(claims));
      const invitation: OwnerInvitation = { ...claims, ownerSignature };
      const issuerSignature = await signGroupPayload(issuer.privateKey, issuerGrantPayload(claims, ownerSignature));
      const grant: IssuerGrant = { ...claims, invitationSignature: ownerSignature, issuerSignature };
      const challenge = service.createChallenge({
        audience: 'permagent-room-v1', roomId: 'room-123', groupId: claims.groupId, deviceKeyId: claims.deviceKeyId,
        sessionId: `session-${i}`, localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 1000,
      });
      const signature = await signGroupPayload(devices[i].privateKey, deviceChallengePayload(claims, challenge));
      const computeConsent = i === 0 ? {
        challengeId: challenge.challengeId,
        membershipEpoch: claims.membershipEpoch,
        expiresAt: 40_000,
        signature: await signGroupPayload(devices[i].privateKey, deviceComputeConsentPayload(claims, challenge, 40_000)),
      } : undefined;
      const result = await service.verifyPeer({
        challengeId: challenge.challengeId, expectedAudience: 'permagent-room-v1',
        expectedRoomId: 'room-123', expectedGroupId: claims.groupId, expectedSessionId: `session-${i}`,
        expectedLocalDtlsFingerprint: fpA, expectedRemoteDtlsFingerprint: fpB,
        invitation, grant, deviceProof: { challengeId: challenge.challengeId, challenge, signature, ...(computeConsent ? { computeConsent } : {}) }, now: 2000,
      });
      expect(result.ok).toBe(true);
      if (result.ok) {
        expect(result.presence).toMatchObject({
          agentId: claims.agentId, ownerKeyId: claims.ownerKeyId, issuerKeyId: issuerId,
          deviceKeyId: claims.deviceKeyId, groupId: 'group-test', membershipEpoch: 7,
          assurance: { ownerKeyControl: 'verified', deviceKeyControl: 'verified', hardwareAttested: false },
        });
        expect(service.isComputeAuthorized(result.presence, {
          audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-123', sessionId: `session-${i}`,
          localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 3000,
        })).toBe(i === 0);
        expect(result.presence.computeConsentExpiresAt).toBe(i === 0 ? 40_000 : null);
        expect(service.isComputeAuthorized(result.presence, {
          audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-123', sessionId: `session-${i}`,
          localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 40_000,
        })).toBe(false);
        expect(service.isComputeAuthorized(result.presence, {
          audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-other', sessionId: `session-${i}`,
          localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 3000,
        })).toBe(false);
        expect(service.isPresenceAuthorized(result.presence, {
          audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-123',
          sessionId: `session-${i}`, localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 3000,
        })).toBe(true);
        expect(service.isComputeAuthorized({ ...result.presence }, {
          audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-123',
          sessionId: `session-${i}`, localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 3000,
        })).toBe(false);
        expect(service.isComputeAuthorized({ ...result.presence, expiresAt: 99_999 }, {
          audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-123',
          sessionId: `session-${i}`, localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 3000,
        })).toBe(false);
        if (i === 0) {
          issuerPins.delete(issuerId);
          expect(service.isPresenceAuthorized(result.presence, {
            audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-123',
            sessionId: `session-${i}`, localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 3000,
          })).toBe(false);
          issuerPins.set(issuerId, issuer.publicKey);
        }
      }
    }

    const noOptInClaims: AgentGroupClaims = {
      agentId: 'agent-a', ownerKeyId: ownerIds[0], issuerKeyId: issuerId,
      deviceKeyId: deviceIds[0], groupId: 'group-test', membershipEpoch: 7,
      expiresAt: 50_000, scopes: ['presence', 'compute'],
    };
    const ownerSignature = await signGroupPayload(owners[0].privateKey, ownerInvitationPayload(noOptInClaims));
    const invitation: OwnerInvitation = { ...noOptInClaims, ownerSignature };
    const issuerSignature = await signGroupPayload(issuer.privateKey, issuerGrantPayload(noOptInClaims, ownerSignature));
    const grant: IssuerGrant = { ...noOptInClaims, invitationSignature: ownerSignature, issuerSignature };
    const challenge = service.createChallenge({ audience: 'permagent-room-v1', roomId: 'room-no-opt-in', groupId: 'group-test',
      deviceKeyId: deviceIds[0], sessionId: 'session-no-opt-in', localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 1000 });
    const signature = await signGroupPayload(devices[0].privateKey, deviceChallengePayload(noOptInClaims, challenge));
    const noOptIn = await service.verifyPeer({ challengeId: challenge.challengeId, expectedAudience: 'permagent-room-v1',
      expectedRoomId: 'room-no-opt-in', expectedGroupId: 'group-test', expectedSessionId: 'session-no-opt-in',
      expectedLocalDtlsFingerprint: fpA, expectedRemoteDtlsFingerprint: fpB,
      invitation, grant, deviceProof: { challengeId: challenge.challengeId, challenge, signature }, now: 2000 });
    expect(noOptIn.ok).toBe(true);
    if (noOptIn.ok) expect(service.isComputeAuthorized(noOptIn.presence, {
      audience: 'permagent-room-v1', groupId: 'group-test', roomId: 'room-no-opt-in', sessionId: 'session-no-opt-in',
      localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now: 3000,
    })).toBe(false);
  });

  it('rejects stale, revoked, wrong-room, wrong-peer, expired, and replayed evidence', async () => {
    const issuer = await keyPair();
    const owner = await keyPair();
    const device = await keyPair();
    const issuerId = await keyId(issuer.publicKey);
    const ownerId = await keyId(owner.publicKey);
    const deviceId = await keyId(device.publicKey);
    const group: PinnedGroup = { groupId: 'g', membershipEpoch: 2, members: [
      { agentId: 'a', ownerKeyId: ownerId, deviceKeyId: deviceId, scopes: ['presence', 'compute'], revoked: false },
    ] };
    const service = new VerifiedAgentGroupService(new Map([[issuerId, issuer.publicKey]]),
      new Map([[ownerId, owner.publicKey]]), new Map([[deviceId, device.publicKey]]), new Map([['g', group]]), 100);
    const claims: AgentGroupClaims = {
      agentId: 'a', ownerKeyId: ownerId, issuerKeyId: issuerId, deviceKeyId: deviceId, groupId: 'g',
      membershipEpoch: 1, expiresAt: 1000, scopes: ['presence', 'compute'],
    };
    const ownerSignature = await signGroupPayload(owner.privateKey, ownerInvitationPayload(claims));
    const invitation = { ...claims, ownerSignature };
    const issuerSignature = await signGroupPayload(issuer.privateKey, issuerGrantPayload(claims, ownerSignature));
    const grant = { ...claims, invitationSignature: ownerSignature, issuerSignature };
    const challenges = new Map<string, ReturnType<VerifiedAgentGroupService['createChallenge']>>();
    const issue = (now: number) => {
      const challenge = service.createChallenge({ audience: 'aud', roomId: 'r', groupId: 'g', deviceKeyId: deviceId,
        sessionId: 's', localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB, now });
      challenges.set(challenge.challengeId, challenge);
      return challenge;
    };
    const attempt = async (challengeId: string, now: number, room = 'r', remote = fpB) => {
      const ch = challenges.get(challengeId)!;
      const signature = await signGroupPayload(device.privateKey, deviceChallengePayload(claims, ch));
      return service.verifyPeer({ challengeId, expectedAudience: 'aud', expectedRoomId: room, expectedGroupId: 'g', expectedSessionId: 's',
        expectedLocalDtlsFingerprint: fpA, expectedRemoteDtlsFingerprint: remote,
      invitation, grant, deviceProof: { challengeId, challenge: ch, signature }, now });
    };

    const stale = issue(10);
    expect(await attempt(stale.challengeId, 20)).toEqual({ ok: false, reason: 'stale_membership' });
    expect(await service.verifyPeer({ challengeId: stale.challengeId, expectedAudience: 'aud', expectedRoomId: 'r', expectedGroupId: 'g',
      expectedSessionId: 's', expectedLocalDtlsFingerprint: fpA, expectedRemoteDtlsFingerprint: fpB,
      invitation, grant, deviceProof: { challengeId: stale.challengeId, challenge: stale, signature: '' }, now: 20 }))
      .toEqual({ ok: false, reason: 'challenge_replayed' });

    const wrongRoom = issue(30);
    expect(await attempt(wrongRoom.challengeId, 40, 'other')).toEqual({ ok: false, reason: 'wrong_room' });
    const wrongPeer = issue(50);
    expect(await attempt(wrongPeer.challengeId, 60, 'r', 'sha-256 CC:CC')).toEqual({ ok: false, reason: 'wrong_fingerprint' });
    const expired = issue(100);
    expect(await attempt(expired.challengeId, 200)).toEqual({ ok: false, reason: 'challenge_expired' });

    group.members[0].revoked = true;
    group.membershipEpoch = 1;
    const revoked = issue(300);
    expect(await attempt(revoked.challengeId, 310)).toEqual({ ok: false, reason: 'member_revoked' });
  });

  it('rechecks membership after asynchronous signature verification before minting presence', async () => {
    const issuer = await keyPair();
    const owner = await keyPair();
    const device = await keyPair();
    const issuerId = await keyId(issuer.publicKey);
    const ownerId = await keyId(owner.publicKey);
    const deviceId = await keyId(device.publicKey);
    const group: PinnedGroup = { groupId: 'g-race', membershipEpoch: 3, members: [
      { agentId: 'a', ownerKeyId: ownerId, deviceKeyId: deviceId, scopes: ['presence', 'compute'], revoked: false },
    ] };
    const ownerPins = new Map([[ownerId, owner.publicKey]]);
    const service = new VerifiedAgentGroupService(new Map([[issuerId, issuer.publicKey]]),
      ownerPins, new Map([[deviceId, device.publicKey]]), new Map([['g-race', group]]));
    const claims: AgentGroupClaims = {
      agentId: 'a', ownerKeyId: ownerId, issuerKeyId: issuerId, deviceKeyId: deviceId, groupId: 'g-race',
      membershipEpoch: 3, expiresAt: Date.now() + 60_000, scopes: ['presence', 'compute'],
    };
    const ownerSignature = await signGroupPayload(owner.privateKey, ownerInvitationPayload(claims));
    const invitation = { ...claims, ownerSignature };
    const issuerSignature = await signGroupPayload(issuer.privateKey, issuerGrantPayload(claims, ownerSignature));
    const grant = { ...claims, invitationSignature: ownerSignature, issuerSignature };
    const challenge = service.createChallenge({ audience: 'aud', roomId: 'r', groupId: 'g-race', deviceKeyId: deviceId,
      sessionId: 's', localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB });
    const deviceSignature = await signGroupPayload(device.privateKey, deviceChallengePayload(claims, challenge));
    const pending = service.verifyPeer({ challengeId: challenge.challengeId, expectedAudience: 'aud',
      expectedRoomId: 'r', expectedGroupId: 'g-race', expectedSessionId: 's',
      expectedLocalDtlsFingerprint: fpA, expectedRemoteDtlsFingerprint: fpB,
      invitation, grant, deviceProof: { challengeId: challenge.challengeId, challenge, signature: deviceSignature } });
    group.members[0].revoked = true;
    const result = await pending;
    expect(result).toEqual({ ok: false, reason: 'member_revoked' });

    group.members[0].revoked = false;
    const second = service.createChallenge({ audience: 'aud', roomId: 'r', groupId: 'g-race', deviceKeyId: deviceId,
      sessionId: 's2', localDtlsFingerprint: fpA, remoteDtlsFingerprint: fpB });
    const secondSignature = await signGroupPayload(device.privateKey, deviceChallengePayload(claims, second));
    const pendingAfterPinRemoval = service.verifyPeer({ challengeId: second.challengeId, expectedAudience: 'aud',
      expectedRoomId: 'r', expectedGroupId: 'g-race', expectedSessionId: 's2',
      expectedLocalDtlsFingerprint: fpA, expectedRemoteDtlsFingerprint: fpB,
      invitation, grant, deviceProof: { challengeId: second.challengeId, challenge: second, signature: secondSignature } });
    ownerPins.delete(ownerId);
    expect(await pendingAfterPinRemoval).toEqual({ ok: false, reason: 'owner_untrusted' });
  });
});
