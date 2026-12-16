/**
 * Offline research slice for owner-approved, issuer-backed agent group proofs.
 * This module has no network, persistence, compute listener, or hardware
 * attestation. Trust roots and membership state must be supplied locally.
 */

export type VerifiedScope = 'presence' | 'compute';

export interface AgentGroupClaims {
  agentId: string;
  ownerKeyId: string;
  issuerKeyId: string;
  deviceKeyId: string;
  groupId: string;
  membershipEpoch: number;
  expiresAt: number;
  scopes: VerifiedScope[];
}

export interface OwnerInvitation extends AgentGroupClaims {
  ownerSignature: string;
}

export interface IssuerGrant extends AgentGroupClaims {
  invitationSignature: string;
  issuerSignature: string;
}

export interface VerificationChallenge {
  challengeId: string;
  nonce: string;
  audience: string;
  roomId: string;
  groupId: string;
  deviceKeyId: string;
  sessionId: string;
  localDtlsFingerprint: string;
  remoteDtlsFingerprint: string;
  expiresAt: number;
}

export interface DeviceProof {
  challengeId: string;
  /** The received challenge is included for portable diagnostics; verifier still checks its local issued copy. */
  challenge: VerificationChallenge;
  signature: string;
  computeConsent?: DeviceComputeConsentProof;
}

export interface DeviceComputeConsentProof {
  challengeId: string;
  membershipEpoch: number;
  expiresAt: number;
  signature: string;
}

export interface VerifiedPeerEvidence {
  challenge: VerificationChallenge;
  invitation: OwnerInvitation;
  grant: IssuerGrant;
  deviceProof: DeviceProof;
  ownerRosterAttestation?: OwnerRosterAttestation;
}

export interface OwnerRosterAttestation {
  challenge: VerificationChallenge;
  groupId: string;
  membershipEpoch: number;
  rosterDigest: string;
  signature: string;
}

export interface VerifiedAgentPresence extends AgentGroupClaims {
  boundAudience: string;
  boundRoomId: string;
  boundSessionId: string;
  localDtlsFingerprint: string;
  remoteDtlsFingerprint: string;
  evidence: VerifiedPeerEvidence;
  proofOfPossession: string;
  /** Local device opt-in signed for this room; eligibility alone is not participation. */
  computeConsentExpiresAt: number | null;
  assurance: {
    ownerKeyControl: 'verified';
    deviceKeyControl: 'verified';
    hardwareAttested: false;
  };
}

export type VerificationFailure =
  | 'challenge_unknown' | 'challenge_expired' | 'challenge_replayed'
  | 'wrong_audience' | 'wrong_room' | 'wrong_session' | 'wrong_fingerprint' | 'wrong_device'
  | 'issuer_untrusted' | 'owner_untrusted' | 'device_untrusted'
  | 'signature_invalid' | 'grant_expired' | 'group_mismatch'
  | 'stale_membership' | 'member_revoked' | 'scope_not_granted';

export type VerificationResult =
  | { ok: true; presence: VerifiedAgentPresence }
  | { ok: false; reason: VerificationFailure };

export interface PinnedGroupMember {
  agentId: string;
  ownerKeyId: string;
  deviceKeyId: string;
  scopes: VerifiedScope[];
  revoked: boolean;
}

export interface PinnedGroup {
  groupId: string;
  membershipEpoch: number;
  members: PinnedGroupMember[];
}

function canonicalRoster(group: PinnedGroup) {
  return {
    groupId: group.groupId,
    membershipEpoch: group.membershipEpoch,
    members: group.members.map(member => ({
      agentId: member.agentId,
      ownerKeyId: member.ownerKeyId,
      deviceKeyId: member.deviceKeyId,
      scopes: [...member.scopes].sort(),
      revoked: member.revoked,
    })).sort((a, b) => a.deviceKeyId.localeCompare(b.deviceKeyId)),
  };
}

async function rosterDigest(group: PinnedGroup): Promise<string> {
  const bytes = await crypto.subtle.digest('SHA-256', canonical(canonicalRoster(group)));
  return b64(new Uint8Array(bytes));
}

const ownerRosterPayload = (challenge: VerificationChallenge, group: PinnedGroup, digest: string) => ({
  type: 'permagent-owner-live-roster-v1',
  challengeId: challenge.challengeId,
  nonce: challenge.nonce,
  audience: challenge.audience,
  roomId: challenge.roomId,
  groupId: group.groupId,
  deviceKeyId: challenge.deviceKeyId,
  sessionId: challenge.sessionId,
  localDtlsFingerprint: challenge.localDtlsFingerprint,
  remoteDtlsFingerprint: challenge.remoteDtlsFingerprint,
  challengeExpiresAt: challenge.expiresAt,
  membershipEpoch: group.membershipEpoch,
  rosterDigest: digest,
});

export async function createOwnerRosterAttestation(
  ownerPrivateKey: CryptoKey,
  challenge: VerificationChallenge,
  group: PinnedGroup,
): Promise<OwnerRosterAttestation> {
  if (challenge.groupId !== group.groupId) throw new TypeError('Owner roster does not match the challenged group.');
  const digest = await rosterDigest(group);
  return {
    challenge,
    groupId: group.groupId,
    membershipEpoch: group.membershipEpoch,
    rosterDigest: digest,
    signature: await signGroupPayload(ownerPrivateKey, ownerRosterPayload(challenge, group, digest)),
  };
}

const enc = new TextEncoder();
const b64 = (bytes: Uint8Array): string => {
  let s = '';
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
};
const unb64 = (s: string): Uint8Array => {
  const raw = atob(s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - s.length % 4) % 4));
  return Uint8Array.from(raw, (c) => c.charCodeAt(0));
};
const canonical = (value: Record<string, unknown>): ArrayBuffer => enc.encode(JSON.stringify(value)).buffer as ArrayBuffer;
const claimFields = (c: AgentGroupClaims) => ({
  agentId: c.agentId,
  ownerKeyId: c.ownerKeyId,
  issuerKeyId: c.issuerKeyId,
  deviceKeyId: c.deviceKeyId,
  groupId: c.groupId,
  membershipEpoch: c.membershipEpoch,
  expiresAt: c.expiresAt,
  scopes: [...c.scopes].sort(),
});
export const ownerInvitationPayload = (c: AgentGroupClaims) => ({ type: 'permagent-owner-invitation-v1', ...claimFields(c) });
export const issuerGrantPayload = (c: AgentGroupClaims, invitationSignature: string) => ({
  type: 'permagent-issuer-grant-v1', ...claimFields(c), invitationSignature,
});
export const deviceChallengePayload = (c: AgentGroupClaims, ch: VerificationChallenge) => ({
  type: 'permagent-device-proof-v1',
  ...claimFields(c),
  challengeId: ch.challengeId,
  nonce: ch.nonce,
  audience: ch.audience,
  roomId: ch.roomId,
  groupId: ch.groupId,
  deviceKeyId: ch.deviceKeyId,
  sessionId: ch.sessionId,
  localDtlsFingerprint: ch.localDtlsFingerprint,
  remoteDtlsFingerprint: ch.remoteDtlsFingerprint,
  challengeExpiresAt: ch.expiresAt,
});
export const deviceComputeConsentPayload = (c: AgentGroupClaims, ch: VerificationChallenge, expiresAt: number) => ({
  ...deviceChallengePayload(c, ch),
  type: 'permagent-device-compute-consent-v1',
  participationExpiresAt: expiresAt,
});

async function verify(key: CryptoKey, payload: Record<string, unknown>, sig: string): Promise<boolean> {
  try {
    return crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, key, unb64(sig).buffer as ArrayBuffer, canonical(payload));
  } catch {
    return false;
  }
}

export async function signGroupPayload(key: CryptoKey, payload: Record<string, unknown>): Promise<string> {
  return b64(new Uint8Array(await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key, canonical(payload))));
}

/** Generate a browser device key: private key is non-extractable; public key can be pinned out of band. */
export async function generateDeviceKeyPair(): Promise<CryptoKeyPair> {
  return crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
}

export async function exportPublicJwk(key: CryptoKey): Promise<JsonWebKey> {
  return crypto.subtle.exportKey('jwk', key);
}

export async function importPinnedPublicJwk(jwk: JsonWebKey): Promise<CryptoKey> {
  if (jwk.kty !== 'EC' || jwk.crv !== 'P-256' || !jwk.x || !jwk.y || jwk.d) {
    throw new TypeError('Expected a public P-256 EC JWK');
  }
  return crypto.subtle.importKey('jwk', jwk, { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify']);
}

export async function fingerprintPublicJwk(jwk: JsonWebKey): Promise<string> {
  const publicOnly = { crv: jwk.crv, kty: jwk.kty, x: jwk.x, y: jwk.y };
  if (publicOnly.kty !== 'EC' || publicOnly.crv !== 'P-256' || !publicOnly.x || !publicOnly.y || jwk.d) {
    throw new TypeError('Expected a public P-256 EC JWK');
  }
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', canonical(publicOnly)));
  return `sha256:${b64(digest)}`;
}

export interface MembershipArtifacts {
  invitation: OwnerInvitation;
  grant: IssuerGrant;
}

/** Owner-approved invitation + independent issuer acknowledgment, both signed locally. */
export async function createMembershipArtifacts(input: {
  claims: AgentGroupClaims; ownerPrivateKey: CryptoKey; issuerPrivateKey: CryptoKey;
}): Promise<MembershipArtifacts> {
  const ownerSignature = await signGroupPayload(input.ownerPrivateKey, ownerInvitationPayload(input.claims));
  const invitation: OwnerInvitation = { ...input.claims, ownerSignature };
  const issuerSignature = await signGroupPayload(input.issuerPrivateKey, issuerGrantPayload(input.claims, ownerSignature));
  const grant: IssuerGrant = {
    ...input.claims, invitationSignature: ownerSignature, issuerSignature,
  };
  return { invitation, grant };
}

export type MembershipArtifactResult =
  | { ok: true; artifacts: MembershipArtifacts }
  | { ok: false; reason: 'owner_signature_invalid' | 'issuer_signature_invalid' | 'claims_mismatch' | 'expired' };

/** Validate imported enrollment artifacts against independently pinned public keys. */
export async function verifyMembershipArtifacts(input: {
  invitation: OwnerInvitation; grant: IssuerGrant;
  ownerPublicJwk: JsonWebKey; issuerPublicJwk: JsonWebKey; now?: number;
}): Promise<MembershipArtifactResult> {
  const now = input.now ?? Date.now();
  const inv = input.invitation;
  const grant = input.grant;
  if (inv.expiresAt <= now || grant.expiresAt <= now) return { ok: false, reason: 'expired' };
  if (!validClaims(inv, now) || !validClaims(grant, now)) return { ok: false, reason: 'claims_mismatch' };
  if (JSON.stringify(claimFields(inv)) !== JSON.stringify(claimFields(grant))
    || grant.issuerKeyId !== inv.issuerKeyId) return { ok: false, reason: 'claims_mismatch' };
  let owner: CryptoKey;
  let issuer: CryptoKey;
  try {
    [owner, issuer] = await Promise.all([
      importPinnedPublicJwk(input.ownerPublicJwk), importPinnedPublicJwk(input.issuerPublicJwk),
    ]);
  } catch {
    return { ok: false, reason: 'claims_mismatch' };
  }
  const [ownerId, issuerId] = await Promise.all([fingerprintPublicJwk(input.ownerPublicJwk), fingerprintPublicJwk(input.issuerPublicJwk)]);
  if (ownerId !== inv.ownerKeyId || issuerId !== inv.issuerKeyId) return { ok: false, reason: 'claims_mismatch' };
  if (!(await verify(owner, ownerInvitationPayload(inv), inv.ownerSignature))) {
    return { ok: false, reason: 'owner_signature_invalid' };
  }
  if (grant.invitationSignature !== inv.ownerSignature
    || !(await verify(issuer, issuerGrantPayload(grant, grant.invitationSignature), grant.issuerSignature))) {
    return { ok: false, reason: 'issuer_signature_invalid' };
  }
  return { ok: true, artifacts: { invitation: inv, grant } };
}

export class VerifiedAgentGroupService {
  private readonly challenges = new Map<string, VerificationChallenge>();
  private readonly consumed = new Map<string, number>();
  private readonly minted = new WeakMap<object, {
    ownerKey: CryptoKey; issuerKey: CryptoKey; deviceKey: CryptoKey;
    agentId: string; groupId: string; ownerKeyId: string; issuerKeyId: string; deviceKeyId: string;
    membershipEpoch: number; expiresAt: number; scopes: string; proof: string;
    audience: string; roomId: string; sessionId: string; localFingerprint: string; remoteFingerprint: string;
    computeConsentExpiresAt: number | null;
  }>();

  constructor(
    private readonly pinnedIssuers: Map<string, CryptoKey>,
    private readonly pinnedOwners: Map<string, CryptoKey>,
    private readonly pinnedDevices: Map<string, CryptoKey>,
    private readonly groups: Map<string, PinnedGroup>,
    private readonly challengeTtlMs = 60_000,
  ) {}

  /** Refresh local pins/rosters while retaining unchanged CryptoKey identities for in-flight proofs. */
  refreshFrom(source: VerifiedAgentGroupService): void {
    const refreshPins = (target: Map<string, CryptoKey>, incoming: Map<string, CryptoKey>) => {
      for (const id of target.keys()) if (!incoming.has(id)) target.delete(id);
      for (const [id, key] of incoming) if (!target.has(id)) target.set(id, key);
    };
    refreshPins(this.pinnedIssuers, source.pinnedIssuers);
    refreshPins(this.pinnedOwners, source.pinnedOwners);
    refreshPins(this.pinnedDevices, source.pinnedDevices);
    for (const groupId of this.groups.keys()) if (!source.groups.has(groupId)) this.groups.delete(groupId);
    for (const [groupId, group] of source.groups) this.groups.set(groupId, structuredClone(group));
  }

  createChallenge(input: {
    audience: string; roomId: string; groupId: string; deviceKeyId: string; sessionId: string;
    localDtlsFingerprint: string; remoteDtlsFingerprint: string; now?: number;
  }): VerificationChallenge {
    const now = input.now ?? Date.now();
    this.prune(now);
    if (this.challenges.size + this.consumed.size >= 4096) throw new Error('Challenge capacity reached; retry after active challenges expire');
    if (!Number.isFinite(now) || !Number.isFinite(this.challengeTtlMs) || this.challengeTtlMs <= 0 || this.challengeTtlMs > 300_000) {
      throw new TypeError('Invalid challenge time-to-live');
    }
    if (![input.audience, input.roomId, input.groupId, input.deviceKeyId, input.sessionId,
      input.localDtlsFingerprint, input.remoteDtlsFingerprint].every((v) => typeof v === 'string' && v.trim().length > 0)) {
      throw new TypeError('Challenge context fields must be non-empty strings');
    }
    const random = new Uint8Array(32);
    crypto.getRandomValues(random);
    const id = new Uint8Array(16);
    crypto.getRandomValues(id);
    const challenge: VerificationChallenge = {
      challengeId: b64(id), nonce: b64(random), audience: input.audience,
      roomId: input.roomId, groupId: input.groupId, deviceKeyId: input.deviceKeyId, sessionId: input.sessionId,
      localDtlsFingerprint: input.localDtlsFingerprint,
      remoteDtlsFingerprint: input.remoteDtlsFingerprint,
      expiresAt: now + this.challengeTtlMs,
    };
    this.challenges.set(challenge.challengeId, challenge);
    return challenge;
  }

  async verifyOwnerRosterAttestation(
    attestation: OwnerRosterAttestation | undefined,
    expectedChallenge: VerificationChallenge,
  ): Promise<{ ok: true } | { ok: false; reason: 'owner_attestation_missing' | 'owner_attestation_invalid' | 'stale_membership' }> {
    if (!attestation) return { ok: false, reason: 'owner_attestation_missing' };
    if (!sameChallenge(attestation.challenge, expectedChallenge)
      || attestation.groupId !== expectedChallenge.groupId
      || !Number.isSafeInteger(attestation.membershipEpoch)
      || typeof attestation.rosterDigest !== 'string' || !attestation.rosterDigest) {
      return { ok: false, reason: 'owner_attestation_invalid' };
    }
    const group = this.groups.get(attestation.groupId);
    if (!group) return { ok: false, reason: 'owner_attestation_invalid' };
    if (attestation.membershipEpoch !== group.membershipEpoch) return { ok: false, reason: 'stale_membership' };
    const currentDigest = await rosterDigest(group);
    if (attestation.rosterDigest !== currentDigest) {
      return { ok: false, reason: 'stale_membership' };
    }
    const challengedMember = group.members.find(member => member.deviceKeyId === expectedChallenge.deviceKeyId);
    if (!challengedMember || challengedMember.revoked) return { ok: false, reason: 'owner_attestation_invalid' };
    const owner = this.pinnedOwners.get(challengedMember.ownerKeyId);
    if (!owner || !await verify(owner, ownerRosterPayload(expectedChallenge, group, currentDigest), attestation.signature)) {
      return { ok: false, reason: 'owner_attestation_invalid' };
    }
    // The local roster can be updated while the owner signature is checked.
    const current = this.groups.get(attestation.groupId);
    if (!current || current.membershipEpoch !== attestation.membershipEpoch
      || await rosterDigest(current) !== currentDigest) {
      return { ok: false, reason: 'stale_membership' };
    }
    return { ok: true };
  }

  async verifyDeviceComputeConsent(
    proof: DeviceComputeConsentProof | undefined,
    claims: AgentGroupClaims,
    challenge: VerificationChallenge,
    deviceKey: CryptoKey,
    now = Date.now(),
  ): Promise<boolean> {
    return !!proof && proof.challengeId === challenge.challengeId
      && proof.membershipEpoch === claims.membershipEpoch
      && Number.isFinite(proof.expiresAt) && proof.expiresAt > now && proof.expiresAt <= claims.expiresAt
      && await verify(deviceKey, deviceComputeConsentPayload(claims, challenge, proof.expiresAt), proof.signature);
  }

  async verifyPeer(input: {
    challengeId: string; expectedAudience: string; expectedRoomId: string; expectedSessionId: string;
    expectedGroupId: string;
    expectedLocalDtlsFingerprint: string; expectedRemoteDtlsFingerprint: string;
    invitation: OwnerInvitation; grant: IssuerGrant; deviceProof: DeviceProof; now?: number;
  }): Promise<VerificationResult> {
    const fail = (reason: VerificationFailure): VerificationResult => ({ ok: false, reason });
    const now = input.now ?? Date.now();
    if (!Number.isFinite(now)) return fail('challenge_expired');
    if (!input.invitation || !input.grant || !input.deviceProof
      || typeof input.invitation !== 'object' || typeof input.grant !== 'object' || typeof input.deviceProof !== 'object') {
      return fail('signature_invalid');
    }
    const ch = this.challenges.get(input.challengeId);
    if (!ch) {
      const expiry = this.consumed.get(input.challengeId);
      if (expiry !== undefined && expiry > now) return fail('challenge_replayed');
      this.consumed.delete(input.challengeId);
      return fail('challenge_unknown');
    }
    // Consume before checking anything: failed attempts cannot reuse a nonce.
    this.challenges.delete(input.challengeId);
    this.consumed.set(input.challengeId, ch.expiresAt);
    if (now >= ch.expiresAt) return fail('challenge_expired');
    if (ch.audience !== input.expectedAudience) return fail('wrong_audience');
    if (ch.roomId !== input.expectedRoomId) return fail('wrong_room');
    if (ch.groupId !== input.expectedGroupId) return fail('group_mismatch');
    if (ch.sessionId !== input.expectedSessionId) return fail('wrong_session');
    if (ch.localDtlsFingerprint !== input.expectedLocalDtlsFingerprint
      || ch.remoteDtlsFingerprint !== input.expectedRemoteDtlsFingerprint) return fail('wrong_fingerprint');
    const inv = input.invitation;
    const grant = input.grant;
    if (!validClaims(inv, now) || !validClaims(grant, now)) return fail('signature_invalid');
    if (input.deviceProof.challengeId !== ch.challengeId
      || !sameChallenge(input.deviceProof.challenge, ch)) return fail('signature_invalid');
    if (ch.deviceKeyId !== inv.deviceKeyId || ch.deviceKeyId !== grant.deviceKeyId) return fail('wrong_device');
    const issuer = this.pinnedIssuers.get(inv.issuerKeyId);
    if (!issuer || grant.issuerKeyId !== inv.issuerKeyId) return fail('issuer_untrusted');
    const owner = this.pinnedOwners.get(inv.ownerKeyId);
    if (!owner) return fail('owner_untrusted');
    const device = this.pinnedDevices.get(inv.deviceKeyId);
    if (!device) return fail('device_untrusted');
    try {
      const [ownerJwk, issuerJwk, deviceJwk] = await Promise.all([
        exportPublicJwk(owner), exportPublicJwk(issuer), exportPublicJwk(device),
      ]);
      const [ownerId, issuerId, deviceId] = await Promise.all([
        fingerprintPublicJwk(ownerJwk), fingerprintPublicJwk(issuerJwk), fingerprintPublicJwk(deviceJwk),
      ]);
      if (ownerId !== inv.ownerKeyId) return fail('owner_untrusted');
      if (issuerId !== inv.issuerKeyId) return fail('issuer_untrusted');
      if (deviceId !== inv.deviceKeyId) return fail('device_untrusted');
    } catch {
      return fail('signature_invalid');
    }
    const claims = claimFields(inv);
    if (!(await verify(owner, ownerInvitationPayload(inv), inv.ownerSignature))) return fail('signature_invalid');
    if (JSON.stringify(claimFields(grant)) !== JSON.stringify(claims)
      || !(await verify(issuer, issuerGrantPayload(grant, grant.invitationSignature), grant.issuerSignature))
      || grant.invitationSignature !== inv.ownerSignature) return fail('signature_invalid');
    if (inv.expiresAt <= now || grant.expiresAt <= now) return fail('grant_expired');
    const group = this.groups.get(inv.groupId);
    if (!group || group.groupId !== inv.groupId) return fail('group_mismatch');
    if (inv.groupId !== ch.groupId || grant.groupId !== ch.groupId) return fail('group_mismatch');
    if (inv.membershipEpoch !== group.membershipEpoch) return fail('stale_membership');
    const matchingMembers = group.members.filter((m) => m.deviceKeyId === inv.deviceKeyId);
    if (matchingMembers.length > 1) return fail('group_mismatch');
    const member = matchingMembers[0];
    if (!member || member.revoked) return fail('member_revoked');
    if (member.agentId !== inv.agentId || member.ownerKeyId !== inv.ownerKeyId) return fail('group_mismatch');
    if (!inv.scopes.every((scope) => member.scopes.includes(scope))) return fail('scope_not_granted');
    if (!(await verify(device, deviceChallengePayload(inv, ch), input.deviceProof.signature))) return fail('signature_invalid');
    let computeConsentExpiresAt: number | null = null;
    if (input.deviceProof.computeConsent) {
      const consentValid = await this.verifyDeviceComputeConsent(input.deviceProof.computeConsent, inv, ch, device, now);
      if (!consentValid) return fail('signature_invalid');
      computeConsentExpiresAt = input.deviceProof.computeConsent.expiresAt;
    }
    // Membership and pins may have changed while the WebCrypto operations were
    // pending. Recheck after the last await before minting the result.
    if (this.pinnedOwners.get(inv.ownerKeyId) !== owner) return fail('owner_untrusted');
    if (this.pinnedIssuers.get(inv.issuerKeyId) !== issuer) return fail('issuer_untrusted');
    if (this.pinnedDevices.get(inv.deviceKeyId) !== device) return fail('device_untrusted');
    const currentGroup = this.groups.get(inv.groupId);
    if (!currentGroup || currentGroup.groupId !== inv.groupId) return fail('group_mismatch');
    if (currentGroup.membershipEpoch !== inv.membershipEpoch) return fail('stale_membership');
    const matchingCurrentMembers = currentGroup.members.filter((m) => m.deviceKeyId === inv.deviceKeyId);
    if (matchingCurrentMembers.length > 1) return fail('group_mismatch');
    const currentMember = matchingCurrentMembers[0];
    if (!currentMember || currentMember.revoked) return fail('member_revoked');
    if (currentMember.agentId !== inv.agentId || currentMember.ownerKeyId !== inv.ownerKeyId) return fail('group_mismatch');
    if (!inv.scopes.every((scope) => currentMember.scopes.includes(scope))) return fail('scope_not_granted');
    const presence: VerifiedAgentPresence = Object.freeze({
      ...claims,
      scopes: Object.freeze([...inv.scopes]) as unknown as VerifiedScope[],
      boundAudience: ch.audience,
      boundRoomId: ch.roomId,
      boundSessionId: ch.sessionId,
      localDtlsFingerprint: ch.localDtlsFingerprint,
      remoteDtlsFingerprint: ch.remoteDtlsFingerprint,
      proofOfPossession: input.deviceProof.signature,
      computeConsentExpiresAt,
      evidence: Object.freeze({
        challenge: Object.freeze({ ...ch }),
        invitation: Object.freeze({ ...inv, scopes: Object.freeze([...inv.scopes]) as unknown as VerifiedScope[] }),
        grant: Object.freeze({ ...grant, scopes: Object.freeze([...grant.scopes]) as unknown as VerifiedScope[] }),
        deviceProof: Object.freeze({ ...input.deviceProof, challenge: Object.freeze({ ...ch }) }),
      }),
      assurance: Object.freeze({ ownerKeyControl: 'verified', deviceKeyControl: 'verified', hardwareAttested: false }),
    });
    this.minted.set(presence, {
      ownerKey: owner, issuerKey: issuer, deviceKey: device,
      agentId: presence.agentId, groupId: presence.groupId, ownerKeyId: presence.ownerKeyId,
      issuerKeyId: presence.issuerKeyId, deviceKeyId: presence.deviceKeyId,
      membershipEpoch: presence.membershipEpoch, expiresAt: presence.expiresAt,
      scopes: [...presence.scopes].sort().join(','), proof: presence.proofOfPossession,
      audience: presence.boundAudience, roomId: presence.boundRoomId, sessionId: presence.boundSessionId,
      localFingerprint: presence.localDtlsFingerprint, remoteFingerprint: presence.remoteDtlsFingerprint,
      computeConsentExpiresAt: presence.computeConsentExpiresAt,
    });
    return {
      ok: true,
      presence,
    };
  }

  /** Recheck a previously verified grant against the live pins and roster.
   * Roster membership on its own is never proof of device possession. */
  isMembershipCurrent(claims: AgentGroupClaims, now: number): boolean {
    if (!Number.isFinite(now) || !validClaims(claims, now)
      || !this.pinnedOwners.has(claims.ownerKeyId) || !this.pinnedIssuers.has(claims.issuerKeyId)
      || !this.pinnedDevices.has(claims.deviceKeyId)) return false;
    const group = this.groups.get(claims.groupId);
    if (!group || group.groupId !== claims.groupId || group.membershipEpoch !== claims.membershipEpoch) return false;
    const members = group.members.filter(m => m.deviceKeyId === claims.deviceKeyId);
    const member = members[0];
    return members.length === 1 && !member.revoked && member.agentId === claims.agentId
      && member.ownerKeyId === claims.ownerKeyId && claims.scopes.every(scope => member.scopes.includes(scope));
  }

  /** Check the local half of the existing signed exchange too. A stored
   * device key may no longer belong to the selected membership. */
  async verifyLocalResponse(invitation: OwnerInvitation, grant: IssuerGrant,
    challenge: VerificationChallenge, signature: string, now: number): Promise<boolean> {
    const owner = this.pinnedOwners.get(invitation.ownerKeyId);
    const issuer = this.pinnedIssuers.get(invitation.issuerKeyId);
    const device = this.pinnedDevices.get(invitation.deviceKeyId);
    if (!owner || !issuer || !device || !this.isMembershipCurrent(invitation, now)
      || !validClaims(grant, now) || grant.invitationSignature !== invitation.ownerSignature
      || JSON.stringify(claimFields(grant)) !== JSON.stringify(claimFields(invitation))
      || challenge.deviceKeyId !== invitation.deviceKeyId || challenge.groupId !== invitation.groupId) return false;
    const verified = await Promise.all([
      verify(owner, ownerInvitationPayload(invitation), invitation.ownerSignature),
      verify(issuer, issuerGrantPayload(grant, grant.invitationSignature), grant.issuerSignature),
      verify(device, deviceChallengePayload(invitation, challenge), signature),
    ]);
    return verified.every(Boolean) && this.pinnedOwners.get(invitation.ownerKeyId) === owner
      && this.pinnedIssuers.get(invitation.issuerKeyId) === issuer
      && this.pinnedDevices.get(invitation.deviceKeyId) === device;
  }

  isPresenceAuthorized(presence: VerifiedAgentPresence, input: {
    audience: string; groupId: string; roomId: string; sessionId: string;
    localDtlsFingerprint: string; remoteDtlsFingerprint: string; now?: number;
  }): boolean {
    const now = input.now ?? Date.now();
    const snapshot = this.minted.get(presence);
    if (!snapshot || !Number.isFinite(now) || presence.expiresAt <= now) return false;
    if (presence.agentId !== snapshot.agentId || presence.groupId !== snapshot.groupId
      || presence.ownerKeyId !== snapshot.ownerKeyId || presence.issuerKeyId !== snapshot.issuerKeyId
      || presence.deviceKeyId !== snapshot.deviceKeyId || presence.membershipEpoch !== snapshot.membershipEpoch
      || presence.expiresAt !== snapshot.expiresAt || [...presence.scopes].sort().join(',') !== snapshot.scopes
      || presence.proofOfPossession !== snapshot.proof) return false;
    if (presence.computeConsentExpiresAt !== snapshot.computeConsentExpiresAt) return false;
    if (this.pinnedOwners.get(snapshot.ownerKeyId) !== snapshot.ownerKey
      || this.pinnedIssuers.get(snapshot.issuerKeyId) !== snapshot.issuerKey
      || this.pinnedDevices.get(snapshot.deviceKeyId) !== snapshot.deviceKey) return false;
    if (input.audience !== snapshot.audience || input.groupId !== snapshot.groupId
      || input.roomId !== snapshot.roomId || input.sessionId !== snapshot.sessionId
      || input.localDtlsFingerprint !== snapshot.localFingerprint
      || input.remoteDtlsFingerprint !== snapshot.remoteFingerprint) return false;
    return this.isMembershipCurrent(presence, now);
  }

  isComputeAuthorized(presence: VerifiedAgentPresence, input: {
    audience: string; groupId: string; roomId: string; sessionId: string;
    localDtlsFingerprint: string; remoteDtlsFingerprint: string; now?: number;
  }): boolean {
    const now = input.now ?? Date.now();
    return this.isPresenceAuthorized(presence, input)
      && Number.isFinite(now)
      && presence.scopes.includes('compute')
      && presence.computeConsentExpiresAt !== null && presence.computeConsentExpiresAt > now
      && this.groups.get(presence.groupId)?.members
        .find((m) => m.deviceKeyId === presence.deviceKeyId)?.scopes.includes('compute') === true;
  }

  private prune(now: number): void {
    for (const [id, challenge] of this.challenges) if (challenge.expiresAt <= now) this.challenges.delete(id);
    for (const [id, expiry] of this.consumed) if (expiry <= now) this.consumed.delete(id);
  }
}

function validClaims(c: AgentGroupClaims, now: number): boolean {
  return [c.agentId, c.ownerKeyId, c.issuerKeyId, c.deviceKeyId, c.groupId]
    .every((v) => typeof v === 'string' && v.trim().length > 0)
    && new Set([c.ownerKeyId, c.issuerKeyId, c.deviceKeyId]).size === 3
    && Number.isSafeInteger(c.membershipEpoch) && c.membershipEpoch >= 0
    && Number.isFinite(c.expiresAt) && c.expiresAt > now
    && Array.isArray(c.scopes) && c.scopes.length > 0
    && c.scopes.includes('presence')
    && c.scopes.every((s) => s === 'presence' || s === 'compute')
    && new Set(c.scopes).size === c.scopes.length;
}

function sameChallenge(a: VerificationChallenge | null | undefined, b: VerificationChallenge): boolean {
  if (!a || typeof a !== 'object') return false;
  return a.challengeId === b.challengeId && a.nonce === b.nonce && a.audience === b.audience
    && a.roomId === b.roomId && a.groupId === b.groupId && a.deviceKeyId === b.deviceKeyId
    && a.sessionId === b.sessionId && a.localDtlsFingerprint === b.localDtlsFingerprint
    && a.remoteDtlsFingerprint === b.remoteDtlsFingerprint && a.expiresAt === b.expiresAt;
}
