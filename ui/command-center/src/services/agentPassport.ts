/**
 * Shared by the offline proofing desk and the app. The verifier pin comes
 * from the deployment, never from an enrollment, room or presented document.
 * All times are Unix milliseconds. No name, photo or ID number for the human.
 */
import { fingerprintPublicJwk, importPinnedPublicJwk, signGroupPayload } from './verifiedAgentGroup.ts';

export const CHALLENGE_WINDOW = 5 * 60_000;
export const STATUS_WINDOW = 24 * 60 * 60_000;
export const PROOF_WINDOW = 90 * STATUS_WINDOW;
export const PASSPORT_LIMIT = 4096;
export const KEY_ID = /^sha256:[A-Za-z0-9_-]{43}$/;
const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/;
const commitment = 'i-accept-responsibility-for-this-agent-v1';
type Point = { x: string; y: string };
export type PassportTarget = { groupId: string; agentId: string; deviceKeyId: string };
type Challenge = { issuer: Point; nonce: string; createdAt: number; signature: string };
type Request = { challenge: Challenge; groupId: string; agentId: string; device: Point; acceptance: string; signature: string };
export type PassportClaims = PassportTarget & {
  type: 'permagent-attended-passport-v1';
  id: string;
  issuerKeyId: string;
  requestDigest: string;
  checkedAt: number;
  issuedAt: number;
  expiresAt: number;
  status: 'current' | 'revoked';
};

function requireValid(ok: unknown, reason = 'Invalid passport format.'): asserts ok {
  if (!ok) throw new Error(reason);
}
function shape(value: unknown, keys: string) {
  requireValid(value && typeof value === 'object' && !Array.isArray(value)
    && Object.keys(value).sort().join(',') === keys.split(' ').sort().join(','));
}
function parse(source: string) {
  requireValid(typeof source === 'string' && source.length <= PASSPORT_LIMIT);
  try { return JSON.parse(source); } catch { throw new Error('Paste the complete JSON from the proofing desk.'); }
}
export function point(key: JsonWebKey): Point {
  requireValid(key.kty === 'EC' && key.crv === 'P-256' && !key.d && key.x && key.y);
  return { x: key.x, y: key.y };
}
function jwk(p: Point) {
  shape(p, 'x y');
  const coord = (s: string) => typeof s === 'string' && /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/.test(s);
  requireValid(coord(p.x) && coord(p.y));
  return { kty: 'EC', crv: 'P-256', x: p.x, y: p.y };
}
export async function digest(text: string) {
  const bytes = new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text)));
  return Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
}
async function check(key: JsonWebKey, payload: Record<string, unknown>, signature: string) {
  requireValid(typeof signature === 'string' && /^[A-Za-z0-9_-]{85}[AQgw]$/.test(signature));
  const bytes = Uint8Array.from(atob(signature.replace(/-/g, '+').replace(/_/g, '/') + '=='), c => c.charCodeAt(0));
  requireValid(await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, await importPinnedPublicJwk(key),
    bytes, new TextEncoder().encode(JSON.stringify(payload))), 'Signature check failed.');
}

export async function issueChallenge(issuer: Point, key: CryptoKey, createdAt = Date.now()) {
  const nonce = crypto.randomUUID();
  const signature = await signGroupPayload(key, { type: 'permagent-proofing-challenge-v1', nonce, createdAt });
  return { issuer, nonce, createdAt, signature };
}
async function validateChallenge(c: Challenge, pin: string, now: number) {
  shape(c, 'issuer nonce createdAt signature');
  const key = jwk(c.issuer);
  requireValid(KEY_ID.test(pin) && await fingerprintPublicJwk(key) === pin, 'This proofing desk is not trusted.');
  requireValid(typeof c.nonce === 'string' && uuid.test(c.nonce) && Number.isSafeInteger(c.createdAt)
    && c.createdAt <= now && c.createdAt + CHALLENGE_WINDOW > now, 'Request a fresh five-minute challenge.');
  await check(key, { type: 'permagent-proofing-challenge-v1', nonce: c.nonce, createdAt: c.createdAt }, c.signature);
}
function subject(target: PassportTarget) {
  const { agentId, deviceKeyId, groupId } = target;
  requireValid(typeof agentId === 'string' && agentId.length > 0 && agentId.length <= 128
    && agentId.trim() === agentId && !/[\p{Cc}\p{Cf}\p{Cs}\p{Zl}\p{Zp}]/u.test(agentId)
    && typeof groupId === 'string' && uuid.test(groupId)
    && typeof deviceKeyId === 'string' && KEY_ID.test(deviceKeyId), 'Check the enrolled agent name, group and device.');
  return { groupId, agentId, deviceKeyId };
}
function requestBody(c: Challenge, issuerKeyId: string, target: PassportTarget) {
  requireValid(target.deviceKeyId !== issuerKeyId, 'The device cannot act as its own proofing desk.');
  return { type: 'permagent-passport-request-v1', acceptance: commitment, issuerKeyId, nonce: c.nonce,
    createdAt: c.createdAt, ...subject(target) };
}
export async function acceptResponsibility(challengeText: string, pin: string, target: PassportTarget,
  devicePublic: JsonWebKey, deviceKey: CryptoKey, now = Date.now()) {
  const challenge: Challenge = parse(challengeText);
  await validateChallenge(challenge, pin, now);
  requireValid(await fingerprintPublicJwk(devicePublic) === target.deviceKeyId);
  const body = requestBody(challenge, pin, target);
  const signature = await signGroupPayload(deviceKey, body);
  await check(devicePublic, body, signature);
  const request: Request = { challenge, groupId: target.groupId, agentId: target.agentId,
    device: point(devicePublic), acceptance: commitment, signature };
  return { request: JSON.stringify(request), requestDigest: await digest(JSON.stringify(body)) };
}
export async function inspectRequest(source: string, pin: string, now = Date.now()) {
  const r: Request = parse(source);
  shape(r, 'challenge groupId agentId device acceptance signature');
  requireValid(r.acceptance === commitment);
  await validateChallenge(r.challenge, pin, now);
  const device = jwk(r.device);
  const target = subject({ groupId: r.groupId, agentId: r.agentId, deviceKeyId: await fingerprintPublicJwk(device) });
  const body = requestBody(r.challenge, pin, target);
  await check(device, body, r.signature);
  return { target, nonce: r.challenge.nonce, requestDigest: await digest(JSON.stringify(body)) };
}

// Project the wire object before signature verification. Key ordering in the
// pasted JSON is immaterial and extra claims cannot reach a badge or export.
export function passportPayload(c: PassportClaims) {
  return { type: c.type, id: c.id, issuerKeyId: c.issuerKeyId, ...subject(c), requestDigest: c.requestDigest,
    checkedAt: c.checkedAt, issuedAt: c.issuedAt, expiresAt: c.expiresAt, status: c.status };
}
export async function verifyPassport(source: string, pin: string, target: PassportTarget, now = Date.now()) {
  const packet = parse(source);
  shape(packet, 'issuer claims signature');
  const issuer = jwk(packet.issuer);
  const c: PassportClaims = packet.claims;
  shape(c, 'type id issuerKeyId groupId agentId deviceKeyId requestDigest checkedAt issuedAt expiresAt status');
  requireValid(KEY_ID.test(pin) && c.issuerKeyId === pin && pin !== target.deviceKeyId
    && await fingerprintPublicJwk(issuer) === pin, 'Unknown passport issuer.');
  requireValid(c.type === 'permagent-attended-passport-v1' && typeof c.id === 'string' && uuid.test(c.id)
    && typeof c.requestDigest === 'string' && /^[a-f0-9]{64}$/.test(c.requestDigest)
    && (c.status === 'current' || c.status === 'revoked'));
  requireValid(c.agentId === target.agentId && c.deviceKeyId === target.deviceKeyId
    && c.groupId === target.groupId, 'This passport belongs to another agent, device or group.');
  const claims = passportPayload(c);
  await check(issuer, claims, packet.signature);
  requireValid([c.checkedAt, c.issuedAt, c.expiresAt].every(Number.isSafeInteger)
    && c.checkedAt > 0 && c.checkedAt <= c.issuedAt && c.issuedAt <= now
    && c.expiresAt > c.issuedAt && c.expiresAt <= c.issuedAt + STATUS_WINDOW
    && c.expiresAt <= c.checkedAt + PROOF_WINDOW && c.expiresAt <= 8.64e15, 'Invalid passport dates.');
  // A signed withdrawal stays effective even after its original status window.
  requireValid(c.status === 'revoked' || c.expiresAt > now, 'Passport status expired. Request a signed refresh.');
  return claims;
}
