/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { webcrypto } from 'node:crypto';
import { RoomPassports } from './AgentPassport';
import { PassportIssuer } from '../../settings/PassportIssuer';
import { checkPassport, passportPin, savePassport, savedPassport, setPersonalIssuer } from '../../../services/passportWallet';
import { passportPayload, point, STATUS_WINDOW, type PassportClaims } from '../../../services/agentPassport';
import { exportPublicJwk, fingerprintPublicJwk, generateDeviceKeyPair, signGroupPayload } from '../../../services/verifiedAgentGroup';
import type { MeshRoomController, VerifiedRoomBinding } from './meshRoom';

let root: Root, host: HTMLDivElement;
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
beforeEach(() => {
  vi.stubGlobal('crypto', webcrypto);
  localStorage.clear();
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  localStorage.clear();
  vi.unstubAllGlobals();
});

async function fixture() {
  const keys = await generateDeviceKeyPair();
  const jwk = await exportPublicJwk(keys.publicKey);
  const pin = await fingerprintPublicJwk(jwk);
  const groupId = crypto.randomUUID();
  const local = { agentId: 'Henry', deviceKeyId: 'sha256:' + 'a'.repeat(43), groupId };
  const peer = { agentId: 'Sparrow', deviceKeyId: 'sha256:' + 'b'.repeat(43), groupId };
  const now = Date.now();
  const id = crypto.randomUUID();
  async function sign(target: typeof local, status: PassportClaims['status'] = 'current') {
    const claims = passportPayload({ type:'permagent-attended-passport-v1', id, ...target, issuerKeyId:pin,
      requestDigest:'0'.repeat(64), checkedAt:now, issuedAt:now, expiresAt:now + STATUS_WINDOW, status });
    return JSON.stringify({ issuer:point(jwk), claims, signature:await signGroupPayload(keys.privateKey,claims) });
  }
  return { pin, local, peer, sign, proof:{ local, peer, groupId } as VerifiedRoomBinding };
}

it('requires an explicit issuer confirmation, clears it on edits and persists no document on trust alone', async () => {
  const { pin, local } = await fixture();
  await act(async () => root.render(<PassportIssuer />));
  const trust = [...host.querySelectorAll('button')].find(b=>b.textContent?.includes('Trust on'))!;
  const toggle = host.querySelector<HTMLButtonElement>('[role=switch]')!;
  const change = (value: string) => act(() => {
    const field = host.querySelector('input')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value')!.set!.call(field,value);
    field.dispatchEvent(new Event('input',{bubbles:true}));
  });
  change(pin);
  expect(trust.disabled).toBe(true);
  act(() => toggle.click());
  expect(trust.disabled).toBe(false);
  change(pin.slice(0,-1));
  change(pin);
  expect(trust.disabled).toBe(true);
  act(() => toggle.click());
  act(() => trust.click());
  expect(passportPin()).toBe(pin);
  expect(savedPassport(local.groupId)).toBeNull();
});
it('never trusts a presented issuer by default and remembers issuer revocation over replay', async () => {
  const { pin, local, sign } = await fixture();
  const packet = await sign(local);
  await expect(checkPassport(packet,local)).rejects.toThrow('trusted');
  setPersonalIssuer(pin);
  await expect(savePassport(packet,local,'other')).rejects.toThrow('request');
  expect(savedPassport(local.groupId)).toBeNull();
  await savePassport(packet,local);
  await expect(checkPassport(await sign(local,'revoked'),local)).rejects.toThrow('revoked');
  await expect(checkPassport(savedPassport(local.groupId)!,local)).rejects.toThrow('revoked');
});
it('shows only the verified peer, withdraws on loss of trust, and shares only after a click', async () => {
  const { pin, local, peer, sign, proof } = await fixture();
  const ownPacket = await sign(local), peerPacket = await sign(peer);
  const presentPassport = vi.fn();
  let receive: ((s:string)=>void) | undefined;
  const room = { subscribePassports(listener:(s:string)=>void) { receive=listener; return () => { receive=undefined; }; },
    passportSession:()=>true, presentPassport } as unknown as MeshRoomController;
  const wait = async () => { await new Promise(resolve=>setTimeout(resolve,30)); };
  const until = async (text: string) => {
    for (let i=0; i<40 && !host.textContent?.includes(text); i++) await act(wait);
    expect(host.textContent).toContain(text);
  };
  setPersonalIssuer(pin);
  await savePassport(ownPacket,local);
  await act(async () => root.render(<RoomPassports proof={proof} room={room}/>));
  await until('Present my passport');
  expect(presentPassport).not.toHaveBeenCalled();
  await act(async () => { receive!(ownPacket); });
  await until('another agent');
  await act(async () => { receive!(peerPacket); });
  await until('Peer passport · Owner checked in person');
  await act(async () => { host.querySelector<HTMLButtonElement>('.agora-proof > button')!.click(); });
  await until('Receipt is unconfirmed');
  expect(presentPassport).toHaveBeenCalledExactlyOnceWith(proof,pin,ownPacket);
  act(() => setPersonalIssuer(''));
  expect(host.textContent).not.toContain('Owner checked');
  expect(host.textContent).not.toContain('Present my passport');
  act(() => root.render(null));
  expect(receive).toBeUndefined();
});
