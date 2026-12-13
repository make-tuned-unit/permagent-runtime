/**
 * Local, opt-in verified-group enrollment for the Agora room.
 *
 * This store deliberately has no server/cloud fallback. Private signing keys
 * are nonextractable CryptoKeys stored in IndexedDB. Enrollment exports carry
 * public keys and signed membership artifacts only; importing requires the
 * operator to compare the owner and issuer fingerprints out of band.
 */
import {
  exportPublicJwk,
  fingerprintPublicJwk,
  generateDeviceKeyPair,
  importPinnedPublicJwk,
  createMembershipArtifacts,
  createOwnerRosterAttestation,
  deviceComputeConsentPayload,
  signGroupPayload,
  verifyMembershipArtifacts,
  VerifiedAgentGroupService,
  type AgentGroupClaims,
  type IssuerGrant,
  type OwnerInvitation,
  type PinnedGroup,
  type PinnedGroupMember,
  type VerifiedScope,
  type VerificationChallenge,
  type DeviceComputeConsentProof,
} from './verifiedAgentGroup';

const DB_NAME = 'permagent-verified-groups-v1';
const DB_VERSION = 1;
const GROUPS = 'groups';
const PENDING = 'pending-device-keys';
const MAX_ENROLLMENT_PACKAGE_CHARS = 256_000;
const MEMBERSHIP_TTL_MS = 365 * 24 * 60 * 60 * 1000;
const liveGroupMaps = new Map<string, Map<string, PinnedGroup>>();

export interface StoredMember extends PinnedGroupMember {
  devicePublicJwk: JsonWebKey;
  invitation: OwnerInvitation;
  grant: IssuerGrant;
}

export interface VerifiedGroupRecord {
  version: 1;
  groupId: string;
  membershipEpoch: number;
  ownerKeyId: string;
  ownerPublicJwk: JsonWebKey;
  /** Present only on the device that created/administers this group. */
  ownerPrivateKey: CryptoKey | null;
  issuerKeyId: string;
  issuerPublicJwk: JsonWebKey;
  /** Present only on the device that created/administers this group. */
  issuerPrivateKey: CryptoKey | null;
  members: StoredMember[];
  localAgentId: string;
  localDeviceKeyId: string;
  localDevicePublicJwk: JsonWebKey;
  localDevicePrivateKey: CryptoKey;
  invitation: OwnerInvitation;
  grant: IssuerGrant;
  localScopes: VerifiedScope[];
  /** Human opt-in local to this browser profile; old epoch consent is ignored. */
  localComputeParticipation?: { membershipEpoch: number; expiresAt: number } | null;
  pinAssurance: 'founder-created' | 'out-of-band-confirmed';
  createdAt: number;
  updatedAt: number;
}

export interface GroupSetupPackage {
  protocol: 'permagent-group-setup-v1';
  groupId: string;
  membershipEpoch: number;
  ownerKeyId: string;
  ownerPublicJwk: JsonWebKey;
  ownerFingerprint: string;
  issuerKeyId: string;
  issuerPublicJwk: JsonWebKey;
  issuerFingerprint: string;
  members: StoredMember[];
  ownerInvitation: OwnerInvitation;
  issuerGrant: IssuerGrant;
}

export interface DeviceEnrollmentRequest {
  protocol: 'permagent-device-enrollment-v1';
  requestId: string;
  groupId: string;
  membershipEpoch: number;
  agentId: string;
  deviceKeyId: string;
  devicePublicJwk: JsonWebKey;
  ownerFingerprint: string;
  issuerFingerprint: string;
  createdAt: number;
}

export interface MemberEnrollmentPackage extends Omit<GroupSetupPackage, 'protocol'> {
  protocol: 'permagent-group-member-v1';
  requestId: string;
  invitation: OwnerInvitation;
  grant: IssuerGrant;
  deviceKeyId: string;
}

interface PendingDeviceKey {
  requestId: string;
  groupId: string;
  membershipEpoch: number;
  agentId: string;
  deviceKeyId: string;
  devicePublicJwk: JsonWebKey;
  devicePrivateKey: CryptoKey;
  ownerFingerprint: string;
  issuerFingerprint: string;
  createdAt: number;
}

function openDb(): Promise<IDBDatabase> {
  if (typeof indexedDB === 'undefined') return Promise.reject(new Error('Persistent browser storage is unavailable.'));
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DB_NAME, DB_VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(GROUPS)) db.createObjectStore(GROUPS, { keyPath: 'groupId' });
      if (!db.objectStoreNames.contains(PENDING)) db.createObjectStore(PENDING, { keyPath: 'requestId' });
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error('Could not open verified-group storage.'));
  });
}

function idbRequest<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error('IndexedDB request failed.'));
  });
}

function parsePackage<T>(source: string, label: string): T {
  if (typeof source !== 'string' || source.length === 0 || source.length > MAX_ENROLLMENT_PACKAGE_CHARS) {
    throw new Error(`${label} is empty or too large.`);
  }
  try { return JSON.parse(source) as T; }
  catch { throw new Error(`${label} is not valid JSON.`); }
}

async function storeValue(storeName: string, value: unknown): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(storeName, 'readwrite');
    await idbRequest(tx.objectStore(storeName).put(value));
    await new Promise<void>((resolve, reject) => {
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error ?? new Error('Could not commit verified-group storage.'));
      tx.onabort = () => reject(tx.error ?? new Error('Verified-group storage write was cancelled.'));
    });
  } finally { db.close(); }
}

async function loadValue<T>(storeName: string, key: string): Promise<T | null> {
  const db = await openDb();
  try {
    const tx = db.transaction(storeName, 'readonly');
    return (await idbRequest(tx.objectStore(storeName).get(key)) as T | undefined) ?? null;
  } finally { db.close(); }
}

async function removeValue(storeName: string, key: string): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(storeName, 'readwrite');
    await idbRequest(tx.objectStore(storeName).delete(key));
    await new Promise<void>((resolve, reject) => {
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error ?? new Error('Could not commit verified-group storage.'));
      tx.onabort = () => reject(tx.error ?? new Error('Verified-group storage write was cancelled.'));
    });
  } finally { db.close(); }
}

/** Atomically prevents an old owner tab or delayed package from rolling back a group epoch. */
async function storeGroupAtEpoch(record: VerifiedGroupRecord, expectedEpoch: number | null): Promise<void> {
  const db = await openDb();
  try {
    await new Promise<void>((resolve, reject) => {
      const tx = db.transaction(GROUPS, 'readwrite');
      const store = tx.objectStore(GROUPS);
      const get = store.get(record.groupId);
      get.onsuccess = () => {
        const current = get.result as VerifiedGroupRecord | undefined;
        if (expectedEpoch !== null && current?.membershipEpoch !== expectedEpoch) {
          tx.abort();
          reject(new Error('This group changed in another tab. Reload its current membership before continuing.'));
          return;
        }
        if (current && current.membershipEpoch > record.membershipEpoch) {
          tx.abort();
          reject(new Error('This package is older than the locally stored group membership. Ask the group administrator for a current package.'));
          return;
        }
        if (current && current.localDeviceKeyId !== record.localDeviceKeyId) {
          tx.abort();
          reject(new Error('This package conflicts with an existing membership for the same group.'));
          return;
        }
        store.put(record);
      };
      get.onerror = () => reject(get.error ?? new Error('Could not check the current group epoch.'));
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error ?? new Error('Could not commit the group membership.'));
      tx.onabort = () => reject(tx.error ?? new Error('The group membership update was cancelled.'));
    });
  } finally { db.close(); }
  const live = liveGroupMaps.get(record.groupId);
  if (live) live.set(record.groupId, pinnedGroup(record));
}

function pinnedGroup(record: VerifiedGroupRecord): PinnedGroup {
  return {
    groupId: record.groupId, membershipEpoch: record.membershipEpoch,
    members: record.members.map(({ devicePublicJwk: _jwk, invitation: _invitation, grant: _grant, ...member }) => ({
      ...member, scopes: [...member.scopes],
    })),
  };
}

async function verifyMembership(
  invitation: OwnerInvitation,
  grant: IssuerGrant,
  ownerKey: CryptoKey,
  issuerKey: CryptoKey,
  now: number,
): Promise<void> {
  const result = await verifyMembershipArtifacts({
    invitation, grant, ownerPublicJwk: await exportPublicJwk(ownerKey),
    issuerPublicJwk: await exportPublicJwk(issuerKey), now,
  });
  if (!result.ok) throw new Error(`Membership proof failed: ${result.reason.replace(/_/g, ' ')}.`);
}

function memberFrom(
  claims: AgentGroupClaims,
  devicePublicJwk: JsonWebKey,
  invitation: OwnerInvitation,
  grant: IssuerGrant,
): StoredMember {
  return {
    agentId: claims.agentId,
    ownerKeyId: claims.ownerKeyId,
    deviceKeyId: claims.deviceKeyId,
    scopes: [...claims.scopes],
    revoked: false,
    devicePublicJwk,
    invitation,
    grant,
  };
}

function setupPackage(record: VerifiedGroupRecord): GroupSetupPackage {
  return {
    protocol: 'permagent-group-setup-v1',
    groupId: record.groupId,
    membershipEpoch: record.membershipEpoch,
    ownerKeyId: record.ownerKeyId,
    ownerPublicJwk: record.ownerPublicJwk,
    ownerFingerprint: '',
    issuerKeyId: record.issuerKeyId,
    issuerPublicJwk: record.issuerPublicJwk,
    issuerFingerprint: '',
    members: record.members,
    ownerInvitation: record.invitation,
    issuerGrant: record.grant,
  };
}

export async function createVerifiedGroup(agentId: string, now = Date.now()): Promise<VerifiedGroupRecord> {
  const normalizedAgent = agentId.trim();
  if (!normalizedAgent || normalizedAgent.length > 128) throw new Error('Enter an agent name or ID up to 128 characters.');
  const [ownerPair, issuerPair, devicePair] = await Promise.all([
    generateDeviceKeyPair(), generateDeviceKeyPair(), generateDeviceKeyPair(),
  ]);
  const [ownerPublicJwk, issuerPublicJwk, localDevicePublicJwk] = await Promise.all([
    exportPublicJwk(ownerPair.publicKey), exportPublicJwk(issuerPair.publicKey), exportPublicJwk(devicePair.publicKey),
  ]);
  const [ownerKeyId, issuerKeyId, localDeviceKeyId] = await Promise.all([
    fingerprintPublicJwk(ownerPublicJwk), fingerprintPublicJwk(issuerPublicJwk), fingerprintPublicJwk(localDevicePublicJwk),
  ]);
  const groupId = crypto.randomUUID();
  const claims: AgentGroupClaims = {
    agentId: normalizedAgent,
    ownerKeyId,
    issuerKeyId,
    deviceKeyId: localDeviceKeyId,
    groupId,
    membershipEpoch: 1,
    expiresAt: now + MEMBERSHIP_TTL_MS,
    scopes: ['presence'],
  };
  const { invitation, grant } = await createMembershipArtifacts({
    claims, ownerPrivateKey: ownerPair.privateKey, issuerPrivateKey: issuerPair.privateKey,
  });
  const record: VerifiedGroupRecord = {
    version: 1,
    groupId,
    membershipEpoch: 1,
    ownerKeyId,
    ownerPublicJwk,
    ownerPrivateKey: ownerPair.privateKey,
    issuerKeyId,
    issuerPublicJwk,
    issuerPrivateKey: issuerPair.privateKey,
    members: [memberFrom(claims, localDevicePublicJwk, invitation, grant)],
    localAgentId: normalizedAgent,
    localDeviceKeyId,
    localDevicePublicJwk,
    localDevicePrivateKey: devicePair.privateKey,
    invitation,
    grant,
    localScopes: ['presence'],
    localComputeParticipation: null,
    pinAssurance: 'founder-created',
    createdAt: now,
    updatedAt: now,
  };
  await storeGroupAtEpoch(record, null);
  return record;
}

export async function exportGroupSetup(record: VerifiedGroupRecord): Promise<string> {
  const packet = setupPackage(record);
  packet.ownerFingerprint = await fingerprintPublicJwk(record.ownerPublicJwk);
  packet.issuerFingerprint = await fingerprintPublicJwk(record.issuerPublicJwk);
  return JSON.stringify(packet);
}

export async function createDeviceEnrollmentRequest(
  setupText: string,
  agentId: string,
  expectedOwnerFingerprint: string,
  expectedIssuerFingerprint: string,
  now = Date.now(),
): Promise<string> {
  const setup = parsePackage<GroupSetupPackage>(setupText, 'Group setup');
  if (setup.protocol !== 'permagent-group-setup-v1') throw new Error('This is not a verified-group setup package.');
  const [ownerFingerprint, issuerFingerprint] = await Promise.all([
    fingerprintPublicJwk(setup.ownerPublicJwk), fingerprintPublicJwk(setup.issuerPublicJwk),
  ]);
  if (ownerFingerprint !== setup.ownerFingerprint || issuerFingerprint !== setup.issuerFingerprint
    || ownerFingerprint !== expectedOwnerFingerprint.trim() || issuerFingerprint !== expectedIssuerFingerprint.trim()) {
    throw new Error('Owner or issuer fingerprint does not match the value you confirmed out of band.');
  }
  if (setup.ownerKeyId !== ownerFingerprint || setup.issuerKeyId !== issuerFingerprint) throw new Error('The group key identifiers do not match the pinned public keys.');
  const owner = await importPinnedPublicJwk(setup.ownerPublicJwk);
  const issuer = await importPinnedPublicJwk(setup.issuerPublicJwk);
  await verifyMembership(setup.ownerInvitation, setup.issuerGrant, owner, issuer, now);
  const foundingMember = setup.members.find(member => member.deviceKeyId === setup.ownerInvitation.deviceKeyId && !member.revoked);
  if (setup.ownerInvitation.groupId !== setup.groupId || setup.ownerInvitation.membershipEpoch !== setup.membershipEpoch
    || !foundingMember || foundingMember.agentId !== setup.ownerInvitation.agentId
    || JSON.stringify([...foundingMember.scopes].sort()) !== JSON.stringify([...setup.ownerInvitation.scopes].sort())) {
    throw new Error('The group setup does not match its signed owner membership.');
  }
  if (new Set(setup.members.map(member => member.deviceKeyId)).size !== setup.members.length) throw new Error('The group setup contains duplicate device entries.');
  const agent = agentId.trim();
  if (!agent || agent.length > 128) throw new Error('Enter an agent name or ID up to 128 characters.');
  const pair = await generateDeviceKeyPair();
  const devicePublicJwk = await exportPublicJwk(pair.publicKey);
  const deviceKeyId = await fingerprintPublicJwk(devicePublicJwk);
  const requestId = crypto.randomUUID();
  await storeValue(PENDING, {
    requestId, groupId: setup.groupId, membershipEpoch: setup.membershipEpoch, agentId: agent, deviceKeyId,
    devicePublicJwk, devicePrivateKey: pair.privateKey, ownerFingerprint, issuerFingerprint, createdAt: now,
  } satisfies PendingDeviceKey);
  const request: DeviceEnrollmentRequest = {
    protocol: 'permagent-device-enrollment-v1', requestId,
    groupId: setup.groupId, membershipEpoch: setup.membershipEpoch, agentId: agent, deviceKeyId, devicePublicJwk,
    ownerFingerprint, issuerFingerprint, createdAt: now,
  };
  return JSON.stringify(request);
}

export async function approveDeviceEnrollment(
  record: VerifiedGroupRecord,
  requestText: string,
  now = Date.now(),
  computeEligible = false,
): Promise<{ record: VerifiedGroupRecord; packageText: string }> {
  if (!record.ownerPrivateKey || !record.issuerPrivateKey) throw new Error('Only this group’s owner device can approve enrollment requests.');
  const request = parsePackage<DeviceEnrollmentRequest>(requestText, 'Device request');
  if (request.protocol !== 'permagent-device-enrollment-v1' || request.groupId !== record.groupId) throw new Error('This enrollment request belongs to a different group.');
  if (!Number.isSafeInteger(request.membershipEpoch) || request.membershipEpoch !== record.membershipEpoch) {
    throw new Error('This request was created for an older group epoch. Ask the device to import the latest group setup and make a new request.');
  }
  if (request.ownerFingerprint !== await fingerprintPublicJwk(record.ownerPublicJwk)
    || request.issuerFingerprint !== await fingerprintPublicJwk(record.issuerPublicJwk)) throw new Error('This request names different owner or issuer keys.');
  if (!request.agentId.trim() || request.agentId.length > 128) throw new Error('The device request has an invalid agent name or ID.');
  if (!Number.isSafeInteger(record.membershipEpoch) || record.membershipEpoch < 1) throw new Error('The stored group epoch is invalid.');
  const deviceKeyId = await fingerprintPublicJwk(request.devicePublicJwk);
  if (deviceKeyId !== request.deviceKeyId || request.devicePublicJwk.d) throw new Error('The device public key does not match its fingerprint.');
  if (record.members.some(member => member.deviceKeyId === deviceKeyId)) throw new Error('This device is already in the group.');
  const approvedScopes: VerifiedScope[] = computeEligible ? ['presence', 'compute'] : ['presence'];

  const membershipEpoch = record.membershipEpoch + 1;
  const expiresAt = now + MEMBERSHIP_TTL_MS;
  const refreshedMembers: StoredMember[] = [];
  let localInvitation: OwnerInvitation | null = null;
  let localGrant: IssuerGrant | null = null;
  for (const existing of record.members) {
    if (existing.revoked) continue;
    const claims: AgentGroupClaims = {
      ...existing.invitation,
      membershipEpoch,
      expiresAt,
      scopes: existing.scopes,
    };
    const artifacts = await createMembershipArtifacts({
      claims,
      ownerPrivateKey: record.ownerPrivateKey,
      issuerPrivateKey: record.issuerPrivateKey,
    });
    refreshedMembers.push({ ...existing, invitation: artifacts.invitation, grant: artifacts.grant });
    if (existing.deviceKeyId === record.localDeviceKeyId) {
      localInvitation = artifacts.invitation;
      localGrant = artifacts.grant;
    }
  }
  if (!localInvitation || !localGrant) throw new Error('The group owner device is missing from its own trusted roster.');
  const claims: AgentGroupClaims = {
    agentId: request.agentId,
    ownerKeyId: record.ownerKeyId,
    issuerKeyId: record.issuerKeyId,
    groupId: record.groupId,
    membershipEpoch,
    expiresAt,
    deviceKeyId,
    scopes: approvedScopes,
  };
  const { invitation, grant } = await createMembershipArtifacts({
    claims, ownerPrivateKey: record.ownerPrivateKey, issuerPrivateKey: record.issuerPrivateKey,
  });
  const members = [
    ...refreshedMembers.map(member => ({ ...member, scopes: [...member.scopes] })),
    memberFrom(claims, request.devicePublicJwk, invitation, grant),
  ];
  const updated: VerifiedGroupRecord = {
    ...record,
    membershipEpoch,
    members,
    localComputeParticipation: null,
    invitation: localInvitation,
    grant: localGrant,
    updatedAt: now,
  };
  await storeGroupAtEpoch(updated, record.membershipEpoch);
  const packet: MemberEnrollmentPackage = {
    ...setupPackage(updated),
    protocol: 'permagent-group-member-v1',
    requestId: request.requestId,
    invitation,
    grant,
    deviceKeyId,
  };
  packet.ownerFingerprint = await fingerprintPublicJwk(updated.ownerPublicJwk);
  packet.issuerFingerprint = await fingerprintPublicJwk(updated.issuerPublicJwk);
  return { record: updated, packageText: JSON.stringify(packet) };
}

/** Owner grants/withdraws compute eligibility; all members get fresh signed epoch claims. */
export async function setDeviceComputeScope(
  record: VerifiedGroupRecord,
  deviceKeyId: string,
  enabled: boolean,
  now = Date.now(),
): Promise<VerifiedGroupRecord> {
  if (!record.ownerPrivateKey || !record.issuerPrivateKey) throw new Error('Only this group’s owner device can change compute eligibility.');
  if (!record.members.some(member => member.deviceKeyId === deviceKeyId && !member.revoked)) {
    throw new Error('That device is not an active member of this group.');
  }
  const current = record.members.find(member => member.deviceKeyId === deviceKeyId)!;
  const currentEligibility = current.scopes.includes('compute');
  if (currentEligibility === enabled) return record;
  const membershipEpoch = record.membershipEpoch + 1;
  const expiresAt = now + MEMBERSHIP_TTL_MS;
  const members: StoredMember[] = [];
  let localArtifacts: { invitation: OwnerInvitation; grant: IssuerGrant } | null = null;
  for (const member of record.members) {
    if (member.revoked) continue;
    const scopes: VerifiedScope[] = member.deviceKeyId === deviceKeyId
      ? enabled ? ['presence', 'compute'] : ['presence']
      : [...member.scopes];
    const claims: AgentGroupClaims = {
      ...member.invitation, membershipEpoch, expiresAt, scopes,
    };
    const artifacts = await createMembershipArtifacts({
      claims, ownerPrivateKey: record.ownerPrivateKey, issuerPrivateKey: record.issuerPrivateKey,
    });
    members.push({ ...member, scopes, invitation: artifacts.invitation, grant: artifacts.grant });
    if (member.deviceKeyId === record.localDeviceKeyId) localArtifacts = artifacts;
  }
  if (!localArtifacts) throw new Error('The owner device is missing from its own trusted roster.');
  const localMember = members.find(member => member.deviceKeyId === record.localDeviceKeyId)!;
  const updated: VerifiedGroupRecord = {
    ...record,
    membershipEpoch,
    members,
    invitation: localArtifacts.invitation,
    grant: localArtifacts.grant,
    localScopes: [...localMember.scopes],
    localComputeParticipation: null,
    updatedAt: now,
  };
  await storeGroupAtEpoch(updated, record.membershipEpoch);
  return updated;
}

/** Device-owner consent is local, expires within 24 hours, and is reset by every membership epoch change. */
export async function setLocalComputeParticipation(
  groupId: string,
  enabled: boolean,
  now = Date.now(),
): Promise<VerifiedGroupRecord> {
  const record = await loadVerifiedGroup(groupId);
  if (!record) throw new Error('This group is not stored in this browser profile.');
  const localMember = record.members.find(member => member.deviceKeyId === record.localDeviceKeyId && !member.revoked);
  if (enabled && (!localMember || !localMember.scopes.includes('compute'))) {
    throw new Error('The group owner has not granted compute eligibility to this device.');
  }
  const consent = enabled ? {
    membershipEpoch: record.membershipEpoch,
    expiresAt: Math.min(now + 24 * 60 * 60 * 1000, record.invitation.expiresAt),
  } : null;
  if (enabled && (!Number.isFinite(now) || consent!.expiresAt <= now)) throw new Error('The membership has expired; import a current owner-signed update first.');
  const updated = { ...record, localComputeParticipation: consent, updatedAt: now };
  await storeGroupAtEpoch(updated, record.membershipEpoch);
  return updated;
}

/** Return a one-room device signature only when the local human opted in and eligibility is current. */
export async function createCurrentDeviceComputeConsent(
  groupId: string,
  challenge: VerificationChallenge,
  now = Date.now(),
): Promise<DeviceComputeConsentProof | undefined> {
  const record = await loadVerifiedGroup(groupId);
  if (!record || challenge.groupId !== groupId || challenge.deviceKeyId !== record.localDeviceKeyId) return undefined;
  const member = record.members.find(item => item.deviceKeyId === record.localDeviceKeyId && !item.revoked);
  const consent = record.localComputeParticipation;
  if (!member?.scopes.includes('compute') || !consent
    || consent.membershipEpoch !== record.membershipEpoch
    || !Number.isFinite(now) || consent.expiresAt <= now) return undefined;
  const expiresAt = Math.min(consent.expiresAt, record.invitation.expiresAt);
  return {
    challengeId: challenge.challengeId,
    membershipEpoch: record.membershipEpoch,
    expiresAt,
    signature: await signGroupPayload(record.localDevicePrivateKey,
      deviceComputeConsentPayload(record.invitation, challenge, expiresAt)),
  };
}

/** Remove a device and advance the signed membership epoch for every remaining device. */
export async function revokeDeviceEnrollment(
  record: VerifiedGroupRecord,
  deviceKeyId: string,
  now = Date.now(),
): Promise<VerifiedGroupRecord> {
  if (!record.ownerPrivateKey || !record.issuerPrivateKey) throw new Error('Only this group’s administrator device can remove a member.');
  if (deviceKeyId === record.localDeviceKeyId) throw new Error('The local administrator device cannot remove itself.');
  if (!record.members.some(member => member.deviceKeyId === deviceKeyId)) throw new Error('That device is not in the current group roster.');
  const membershipEpoch = record.membershipEpoch + 1;
  const expiresAt = now + MEMBERSHIP_TTL_MS;
  const members: StoredMember[] = [];
  let localArtifacts: { invitation: OwnerInvitation; grant: IssuerGrant } | null = null;
  for (const member of record.members) {
    if (member.deviceKeyId === deviceKeyId) continue;
    const claims: AgentGroupClaims = {
      ...member.invitation, membershipEpoch, expiresAt, scopes: [...member.scopes],
    };
    const artifacts = await createMembershipArtifacts({
      claims, ownerPrivateKey: record.ownerPrivateKey, issuerPrivateKey: record.issuerPrivateKey,
    });
    members.push({ ...member, invitation: artifacts.invitation, grant: artifacts.grant });
    if (member.deviceKeyId === record.localDeviceKeyId) localArtifacts = artifacts;
  }
  if (!localArtifacts) throw new Error('The administrator device is missing from the active group roster.');
  const updated: VerifiedGroupRecord = {
    ...record, membershipEpoch, members,
    invitation: localArtifacts.invitation, grant: localArtifacts.grant, updatedAt: now,
    localComputeParticipation: null,
  };
  await storeGroupAtEpoch(updated, record.membershipEpoch);
  return updated;
}

export async function exportMemberUpdate(record: VerifiedGroupRecord, deviceKeyId: string): Promise<string> {
  const member = record.members.find(item => item.deviceKeyId === deviceKeyId && !item.revoked);
  if (!member) throw new Error('That device is not an active member of this group.');
  const packet: MemberEnrollmentPackage = {
    ...setupPackage(record), protocol: 'permagent-group-member-v1', requestId: crypto.randomUUID(),
    invitation: member.invitation, grant: member.grant, deviceKeyId,
  };
  packet.ownerFingerprint = await fingerprintPublicJwk(record.ownerPublicJwk);
  packet.issuerFingerprint = await fingerprintPublicJwk(record.issuerPublicJwk);
  return JSON.stringify(packet);
}

export async function importMemberEnrollment(
  packageText: string,
  expectedOwnerFingerprint: string,
  expectedIssuerFingerprint: string,
  now = Date.now(),
): Promise<VerifiedGroupRecord> {
  const packet = parsePackage<MemberEnrollmentPackage>(packageText, 'Member package');
  if (packet.protocol !== 'permagent-group-member-v1') throw new Error('This is not a verified-group member package.');
  const [ownerFingerprint, issuerFingerprint] = await Promise.all([
    fingerprintPublicJwk(packet.ownerPublicJwk), fingerprintPublicJwk(packet.issuerPublicJwk),
  ]);
  if (ownerFingerprint !== packet.ownerFingerprint || issuerFingerprint !== packet.issuerFingerprint
    || ownerFingerprint !== expectedOwnerFingerprint.trim() || issuerFingerprint !== expectedIssuerFingerprint.trim()) {
    throw new Error('Owner or issuer fingerprint does not match the value you confirmed out of band.');
  }
  if (packet.ownerKeyId !== ownerFingerprint || packet.issuerKeyId !== issuerFingerprint) throw new Error('The group key identifiers do not match the pinned public keys.');
  const pending = await loadValue<PendingDeviceKey>(PENDING, packet.requestId);
  const existing = await loadVerifiedGroup(packet.groupId);
  const existingDevice = existing?.localDeviceKeyId === packet.deviceKeyId ? existing : null;
  if ((!pending && !existingDevice) || (pending && (pending.groupId !== packet.groupId || pending.deviceKeyId !== packet.deviceKeyId))) {
    throw new Error('This package does not match a pending device key or this device’s current membership.');
  }
  if (pending && packet.invitation.agentId !== pending.agentId) throw new Error('The approved package changes the requested agent identity.');
  if (existingDevice && packet.membershipEpoch <= existingDevice.membershipEpoch) throw new Error('This group update is not newer than the membership already stored on this device.');
  const pinnedOwnerFingerprint = pending?.ownerFingerprint ?? existingDevice?.ownerKeyId;
  const pinnedIssuerFingerprint = pending?.issuerFingerprint ?? existingDevice?.issuerKeyId;
  if (pinnedOwnerFingerprint !== expectedOwnerFingerprint.trim() || pinnedIssuerFingerprint !== expectedIssuerFingerprint.trim()
    || pinnedOwnerFingerprint !== packet.ownerFingerprint || pinnedIssuerFingerprint !== packet.issuerFingerprint) {
    throw new Error('The final package does not match the owner and issuer fingerprints confirmed for this pending request.');
  }
  const localDevicePublicJwk = pending?.devicePublicJwk ?? existingDevice!.localDevicePublicJwk;
  const localDevicePrivateKey = pending?.devicePrivateKey ?? existingDevice!.localDevicePrivateKey;
  const localAgentId = pending?.agentId ?? existingDevice!.localAgentId;
  const createdAt = pending?.createdAt ?? existingDevice!.createdAt;
  if (await fingerprintPublicJwk(localDevicePublicJwk) !== packet.deviceKeyId) throw new Error('The local device key does not match the approved membership.');
  const owner = await importPinnedPublicJwk(packet.ownerPublicJwk);
  const issuer = await importPinnedPublicJwk(packet.issuerPublicJwk);
  await verifyMembership(packet.invitation, packet.grant, owner, issuer, now);
  if (packet.invitation.deviceKeyId !== packet.deviceKeyId
    || packet.invitation.agentId !== localAgentId
    || packet.invitation.groupId !== packet.groupId
    || packet.invitation.membershipEpoch !== packet.membershipEpoch
    || !packet.invitation.scopes.includes('presence')) throw new Error('The signed grant does not match the pending device and current group.');
  if (new Set(packet.members.map(member => member.deviceKeyId)).size !== packet.members.length) throw new Error('The group package contains duplicate device entries.');
  const localMember = packet.members.find(member => member.deviceKeyId === packet.deviceKeyId);
  if (!localMember || localMember.revoked || !localMember.scopes.includes('presence')) throw new Error('The group roster does not admit this device for presence.');
  for (const member of packet.members) {
    if (await fingerprintPublicJwk(member.devicePublicJwk) !== member.deviceKeyId) throw new Error('The group package contains a device key fingerprint mismatch.');
    if (member.invitation.groupId !== packet.groupId || member.invitation.membershipEpoch !== packet.membershipEpoch
      || member.invitation.deviceKeyId !== member.deviceKeyId || member.invitation.agentId !== member.agentId
      || member.invitation.ownerKeyId !== packet.ownerKeyId || member.invitation.issuerKeyId !== packet.issuerKeyId) {
      throw new Error('A signed group member does not match the group roster.');
    }
    if (JSON.stringify([...member.invitation.scopes].sort()) !== JSON.stringify([...member.scopes].sort())) {
      throw new Error('A group member’s displayed scopes do not match its signed grant.');
    }
    if (!member.revoked) await verifyMembership(member.invitation, member.grant, owner, issuer, now);
  }
  const record: VerifiedGroupRecord = {
    version: 1,
    groupId: packet.groupId,
    membershipEpoch: packet.membershipEpoch,
    ownerKeyId: packet.ownerKeyId,
    ownerPublicJwk: packet.ownerPublicJwk,
    ownerPrivateKey: null,
    issuerKeyId: packet.issuerKeyId,
    issuerPublicJwk: packet.issuerPublicJwk,
    issuerPrivateKey: null,
    members: packet.members,
    localAgentId,
    localDeviceKeyId: packet.deviceKeyId,
    localDevicePublicJwk,
    localDevicePrivateKey,
    invitation: packet.invitation,
    grant: packet.grant,
    localScopes: packet.invitation.scopes,
    localComputeParticipation: null,
    pinAssurance: existingDevice?.pinAssurance ?? 'out-of-band-confirmed',
    createdAt,
    updatedAt: now,
  };
  await storeGroupAtEpoch(record, existingDevice?.membershipEpoch ?? null);
  if (pending) await removeValue(PENDING, packet.requestId);
  return record;
}

export async function loadVerifiedGroup(groupId: string): Promise<VerifiedGroupRecord | null> {
  return loadValue<VerifiedGroupRecord>(GROUPS, groupId);
}

/** Reopen the durable roster so consent changes in another window apply to the next stage step. */
export async function readCurrentComputeAuthorization(groupId: string, peerDeviceKeyId: string, now = Date.now()) {
  const record = await loadVerifiedGroup(groupId);
  const consent = record?.localComputeParticipation;
  if (!record || !consent || consent.membershipEpoch !== record.membershipEpoch
      || !Number.isFinite(now) || !Number.isFinite(consent.expiresAt) || consent.expiresAt <= now
      || record.localDeviceKeyId === peerDeviceKeyId) return null;
  const grantsCompute = (deviceKeyId: string) => record.members.some(member =>
    member.deviceKeyId === deviceKeyId && !member.revoked && member.scopes.includes('compute')
    && member.invitation.membershipEpoch === record.membershipEpoch && member.invitation.expiresAt > now);
  return {
    groupId: record.groupId, membershipEpoch: record.membershipEpoch,
    localDeviceKeyId: record.localDeviceKeyId, localComputeEligible: grantsCompute(record.localDeviceKeyId),
    peerDeviceKeyId, peerComputeEligible: grantsCompute(peerDeviceKeyId),
    localComputeConsentExpiresAt: consent.expiresAt,
  };
}

export async function loadVerifiedGroups(): Promise<VerifiedGroupRecord[]> {
  const db = await openDb();
  try {
    const tx = db.transaction(GROUPS, 'readonly');
    return await idbRequest(tx.objectStore(GROUPS).getAll()) as VerifiedGroupRecord[];
  } finally { db.close(); }
}

export async function deleteVerifiedGroup(groupId: string): Promise<void> {
  const db = await openDb();
  try {
    await new Promise<void>((resolve, reject) => {
      const tx = db.transaction([GROUPS, PENDING], 'readwrite');
      tx.objectStore(GROUPS).delete(groupId);
      const pendingStore = tx.objectStore(PENDING);
      const getAll = pendingStore.getAll();
      getAll.onsuccess = () => {
        for (const pending of getAll.result as PendingDeviceKey[]) {
          if (pending.groupId === groupId) pendingStore.delete(pending.requestId);
        }
      };
      getAll.onerror = () => reject(getAll.error ?? new Error('Could not clear pending group device keys.'));
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error ?? new Error('Could not delete the local verified group.'));
      tx.onabort = () => reject(tx.error ?? new Error('Deleting the local group was cancelled.'));
    });
  } finally { db.close(); }
  const live = liveGroupMaps.get(groupId);
  live?.delete(groupId);
}

export async function serviceForGroup(record: VerifiedGroupRecord): Promise<VerifiedAgentGroupService> {
  if (record.version !== 1 || !record.groupId || record.membershipEpoch < 1) throw new Error('Stored verified-group data is invalid.');
  if (await fingerprintPublicJwk(record.ownerPublicJwk) !== record.ownerKeyId
    || await fingerprintPublicJwk(record.issuerPublicJwk) !== record.issuerKeyId) {
    throw new Error('Stored owner or issuer key does not match its pinned fingerprint. Re-import a trusted group package.');
  }
  const [ownerKey, issuerKey] = await Promise.all([
    importPinnedPublicJwk(record.ownerPublicJwk), importPinnedPublicJwk(record.issuerPublicJwk),
  ]);
  for (const member of record.members) {
    if (await fingerprintPublicJwk(member.devicePublicJwk) !== member.deviceKeyId) throw new Error('Stored device key does not match its pinned fingerprint.');
    if (member.invitation.groupId !== record.groupId || member.invitation.membershipEpoch !== record.membershipEpoch
      || member.invitation.deviceKeyId !== member.deviceKeyId || member.invitation.agentId !== member.agentId
      || member.invitation.ownerKeyId !== record.ownerKeyId || member.invitation.issuerKeyId !== record.issuerKeyId) {
      throw new Error('Stored signed member does not match the current group roster.');
    }
    if (!member.revoked) await verifyMembership(member.invitation, member.grant, ownerKey, issuerKey, Date.now());
  }
  if (!record.members.some(m => m.deviceKeyId === record.localDeviceKeyId && !m.revoked
    && m.agentId === record.localAgentId && m.scopes.includes('presence'))) {
    throw new Error('This device is not an active presence member of the stored group.');
  }
  const [issuer, owner, ...devices] = await Promise.all([
    importPinnedPublicJwk(record.issuerPublicJwk),
    importPinnedPublicJwk(record.ownerPublicJwk),
    ...record.members.map(member => importPinnedPublicJwk(member.devicePublicJwk)),
  ]);
  const devicePins = new Map<string, CryptoKey>();
  record.members.forEach((member, index) => devicePins.set(member.deviceKeyId, devices[index]));
  let groups = liveGroupMaps.get(record.groupId);
  if (!groups) {
    groups = new Map();
    liveGroupMaps.set(record.groupId, groups);
  }
  groups.set(record.groupId, pinnedGroup(record));
  return new VerifiedAgentGroupService(
    new Map([[record.issuerKeyId, issuer]]),
    new Map([[record.ownerKeyId, owner]]),
    devicePins,
    groups,
  );
}

/** Read the owner's current durable roster at challenge time, not a cached UI snapshot. */
export async function createCurrentOwnerRosterAttestation(groupId: string, challenge: VerificationChallenge) {
  const record = (await loadVerifiedGroups()).find(group => group.groupId === groupId);
  if (!record?.ownerPrivateKey) throw new Error('The owner-held device is unavailable. Ask the group owner to join or import a current signed member update.');
  const service = await serviceForGroup(record);
  const group = pinnedGroup(record);
  const attestation = await createOwnerRosterAttestation(record.ownerPrivateKey, challenge, group);
  return { service, invitation: record.invitation, grant: record.grant, attestation };
}

export function storedTrustAssurance(record: VerifiedGroupRecord): string {
  const pin = record.pinAssurance === 'out-of-band-confirmed'
    ? 'You confirmed the owner and issuer fingerprints through a separate channel.'
    : 'This browser holds the founding owner and issuer keys.';
  return `${pin} Membership revision ${record.membershipEpoch}. Verification proves control of the enrolled device key. Hardware attestation is unavailable.`;
}
