import { acceptResponsibility, KEY_ID, verifyPassport, type PassportTarget } from './agentPassport';
import { loadVerifiedGroup, serviceForGroup } from './verifiedAgentEnrollment';

// A deployment pin supersedes personal trust. User pins must come from the
// separate settings form. A peer cannot enroll a new authority via a packet.
export const deploymentPin = (import.meta.env.VITE_PASSPORT_ISSUER as string | undefined)?.trim() || '';
const prefix = 'permagent.passport.v1.';
const pinKey = prefix + 'issuer';
const key = (groupId: string) => prefix + 'local.' + groupId;
const revoked = (pin: string, id: string) => prefix + 'revoked.' + pin + '.' + id;
const changed = prefix + 'changed';
export function watchPassports(callback: () => void) {
  const otherTab = (event: StorageEvent) => {
    if (!event.key || event.key.startsWith(prefix)) callback();
  };
  window.addEventListener(changed, callback);
  window.addEventListener('storage', otherTab);
  return () => {
    window.removeEventListener(changed, callback);
    window.removeEventListener('storage', otherTab);
  };
}
function notify() { window.dispatchEvent(new Event(changed)); }
// Stable snapshots for useSyncExternalStore. Only a well-formed public key
// fingerprint may leave storage. Never echo corrupt storage into the UI.
export function issuerSnapshot(): string {
  try {
    const value = deploymentPin || localStorage.getItem(pinKey) || '';
    return !value || KEY_ID.test(value) ? value : 'invalid';
  } catch { return 'unavailable'; }
}
export function passportPin(): string {
  const value = issuerSnapshot();
  return KEY_ID.test(value) ? value : '';
}
export function setPersonalIssuer(pin: string, expected?: string) {
  if (deploymentPin || (pin && !KEY_ID.test(pin))) throw Error('Check the issuer fingerprint.');
  // Storage events arrive asynchronously. A window can still be showing
  // the old pin after another window has updated it.
  if (expected !== undefined && (expected === 'unavailable' || issuerSnapshot() !== expected)) {
    notify();
    throw Error('The trusted issuer changed. Review the current fingerprint.');
  }
  if (pin) localStorage.setItem(pinKey, pin);
  else localStorage.removeItem(pinKey);
  notify();
}
export function forgetPassport(groupId: string) {
  localStorage.removeItem(key(groupId));
  notify();
}
export function savedPassport(groupId: string) {
  return localStorage.getItem(key(groupId));
}
export async function requestPassport(target: PassportTarget, challenge: string) {
  const pin = passportPin();
  const group = await loadVerifiedGroup(target.groupId);
  if (!group || group.localDeviceKeyId !== target.deviceKeyId || group.localAgentId !== target.agentId
    || group.groupId !== target.groupId) throw Error('Reopen the current enrollment.');
  if (!pin || [group.ownerKeyId, group.issuerKeyId, ...group.members.map(m => m.deviceKeyId)].includes(pin))
    throw Error('Choose an independent proofing desk in Persona.');
  await serviceForGroup(group);
  const result = await acceptResponsibility(challenge, pin, target, group.localDevicePublicJwk, group.localDevicePrivateKey);
  if (pin !== passportPin()) throw Error('Issuer changed. Start again.');
  return result;
}
export async function checkPassport(packet: string, target: PassportTarget) {
  const pin = passportPin();
  if (!pin) throw Error('Set a trusted passport issuer in Persona first.');
  const claims = await verifyPassport(packet, pin, target);
  if (passportPin() !== pin || claims.status === 'current' && claims.expiresAt <= Date.now())
    throw Error('Passport trust changed. Check again.');
  const tombstone = revoked(pin, claims.id);
  if (claims.status === 'revoked' && !localStorage.getItem(tombstone)) {
    localStorage.setItem(tombstone, '1');
    notify();
  }
  if (localStorage.getItem(tombstone)) throw Error('The issuer revoked this passport.');
  return claims;
}
export async function savePassport(source: string, target: PassportTarget, expectedDigest?: string) {
  const packet = JSON.stringify(JSON.parse(source));
  const claims = await checkPassport(packet, target);
  if (expectedDigest && claims.requestDigest !== expectedDigest) throw Error('This is not the request you signed.');
  localStorage.setItem(key(target.groupId), packet);
  notify();
  return claims;
}
