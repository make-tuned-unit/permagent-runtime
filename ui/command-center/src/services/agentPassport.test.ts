import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, expect, it } from 'vitest';
import { acceptResponsibility, CHALLENGE_WINDOW, inspectRequest, verifyPassport, STATUS_WINDOW } from './agentPassport';
import { exportPublicJwk, fingerprintPublicJwk, generateDeviceKeyPair } from './verifiedAgentGroup';

const temp = mkdtempSync(join(tmpdir(), 'passport-test-'));
afterAll(() => rmSync(temp, { recursive: true, force: true }));
function desk(args: string[], input = '', home = 'issuer') {
  return execFileSync(process.execPath, ['--experimental-transform-types', 'scripts/passport-desk.mjs', ...args], {
    env: { ...process.env, PASSPORT_DESK_HOME: join(temp, home) },
    input, encoding: 'utf8', stdio: 'pipe',
  }).trim();
}
const pin = JSON.parse(desk(['init'])).pin;
async function fixture() {
  const { publicKey, privateKey } = await generateDeviceKeyPair();
  const device = await exportPublicJwk(publicKey);
  const target = { groupId: crypto.randomUUID(), deviceKeyId: await fingerprintPublicJwk(device), agentId: 'Strix' };
  const challenge = desk(['challenge']);
  const approval = await acceptResponsibility(challenge, pin, target, device, privateKey);
  const account = crypto.randomUUID();
  const args = ['issue', account, approval.requestDigest, '--witnessed-in-person'];
  return { ...approval, device, privateKey, target, challenge, account, args };
}
it('round trips the real offline desk, keeps the owner private and never consumes a challenge twice', async () => {
  const { request, requestDigest, account, args, target } = await fixture();
  expect(JSON.parse(desk(['inspect'], request))).toMatchObject({ requestDigest, ...target });
  expect(() => desk(args.slice(0,3), request)).toThrow();
  expect(() => desk(['issue', account, 'wrong', args[3]], request)).toThrow();
  const packet = desk(args, request);
  expect(packet).not.toContain(account);
  expect(packet).not.toContain('acceptance');
  const claims = await verifyPassport(packet, pin, target);
  expect(claims).toMatchObject({ requestDigest, ...target, status: 'current' });
  expect(() => desk(args, request)).toThrow('Challenge already used');
  expect(JSON.parse(desk(['lookup',claims.id])).account).toBe(account);
  expect(await verifyPassport(desk(['refresh',claims.id]), pin, target)).toMatchObject({ id: claims.id });
  const notice = desk(['revoke',claims.id]);
  expect(await verifyPassport(notice, pin, target, Date.now() + STATUS_WINDOW)).toMatchObject({ status:'revoked' });
  expect(await verifyPassport(desk(['refresh',claims.id]), pin, target)).toMatchObject({ status:'revoked' });
  expect(JSON.parse(desk(['lookup',claims.id])).history.map((e: {action:string})=>e.action))
    .toEqual(['issue','refresh','revoke','refresh']);
}, 30000);
it('rejects stale, substituted and unsigned requests and an untrusted desk', async () => {
  const { request, target, challenge, device, privateKey } = await fixture();
  const rogue = JSON.parse(desk(['init'],'','other')).pin;
  await expect(acceptResponsibility(challenge, rogue, target, device, privateKey)).rejects.toThrow('trusted');
  await expect(inspectRequest(request, pin, Date.now() + CHALLENGE_WINDOW)).rejects.toThrow('fresh');
  await expect(inspectRequest(request.replace('Strix','Henry'),pin)).rejects.toThrow('Signature');
  await expect(inspectRequest(request.replace('i-accept','decline'),pin)).rejects.toThrow();
  await expect(acceptResponsibility(challenge, pin, target, device, (await generateDeviceKeyPair()).privateKey)).rejects.toThrow();
});
it('denies passport transfer, expired status, altered claims, unsolicited fields and untrusted keys', async () => {
  const { request, target, args } = await fixture();
  const packet = desk(args, request);
  const { claims } = JSON.parse(packet);
  for (const change of [{ agentId:'Henry' }, { groupId:crypto.randomUUID() }, { deviceKeyId:pin }]) {
    await expect(verifyPassport(packet,pin,{...target,...change})).rejects.toThrow();
  }
  await expect(verifyPassport(packet,'',target)).rejects.toThrow();
  await expect(verifyPassport(packet,pin,target,claims.expiresAt)).rejects.toThrow('expired');
  await expect(verifyPassport(packet,pin,target,claims.issuedAt-1)).rejects.toThrow();
  await expect(verifyPassport(packet.replace('current','revoked'),pin,target)).rejects.toThrow('Signature');
  await expect(verifyPassport(packet.replace('"claims":','"photo":true,"claims":'),pin,target)).rejects.toThrow();
  await expect(verifyPassport('x'.repeat(4097),pin,target)).rejects.toThrow();
});

it('keeps an issuer-private inventory and suspends all passports for one compromised account', async () => {
  const first = await fixture(), second = await fixture(), other = await fixture();
  const issue = (f:typeof first, account:string) => JSON.parse(desk(['issue',account,f.requestDigest,'--witnessed-in-person'], f.request)).claims.id;
  const firstId = issue(first,first.account), secondId = issue(second,first.account), otherId = issue(other,other.account);
  expect(JSON.parse(desk(['inventory',first.account])).passports).toHaveLength(2);
  expect(() => desk(['freeze',first.account])).toThrow('withdraw-all');
  const frozen = JSON.parse(desk(['freeze',first.account,'--withdraw-all']));
  expect(frozen.frozen).toBe(true);
  for (const id of [firstId,secondId]) expect(JSON.parse(desk(['refresh',id])).claims.status).toBe('revoked');
  expect(JSON.parse(desk(['refresh',otherId])).claims.status).toBe('current');
  const later = await fixture();
  expect(() => issue(later,first.account)).toThrow('Account frozen');
}, 30000);
