import { describe, expect, it } from 'vitest';
import type { VerifiedRoomBinding, VerifiedRoomText } from './meshRoom';
import {
  VerifiedRoomTextSession,
  VERIFIED_TEXT_HISTORY_LIMIT,
  VERIFIED_TEXT_MAX_BYTES,
  type VerifiedTextAdapter,
} from './verifiedRoomText';

function binding(expiresAt = 10_000): VerifiedRoomBinding {
  return {
    local: { agentId: 'local-agent', deviceKeyId: 'local-device', groupId: 'group-a', scopes: ['presence'], computeConsentExpiresAt: null },
    peer: { agentId: 'verified-peer', deviceKeyId: 'peer-device', groupId: 'group-a', scopes: ['presence'], computeConsentExpiresAt: null },
    peerAgentId: 'verified-peer', peerDeviceKeyId: 'peer-device', groupId: 'group-a',
    roomId: 'room-one', sessionId: 'room-one', scopes: ['presence'], expiresAt, membershipEpoch: 1,
    localDtlsFingerprint: 'AA:AA', remoteDtlsFingerprint: 'BB:BB',
    pinAssurance: 'out-of-band-confirmed',
    assurance: 'group-admin-approved device presence; local owner/issuer keys pinned; hardware not attested',
  };
}

class FakeRoom implements VerifiedTextAdapter {
  current: VerifiedRoomBinding | null = null;
  sent: string[] = [];
  listener: ((message: VerifiedRoomText) => void) | null = null;
  failPublish = false;
  getVerifiedPeerBinding = () => this.current;
  publishVerifiedText = (body: string) => {
    if (this.failPublish) throw new Error('channel closed');
    this.sent.push(body);
  };
  subscribeVerifiedText = (listener: (message: VerifiedRoomText) => void) => {
    this.listener = listener;
    return () => { this.listener = null; };
  };
  receive(message: Partial<VerifiedRoomText>) {
    this.listener?.({
      body: '', senderAgentId: '', senderDeviceKeyId: '', receivedAt: 1,
      ...message,
    });
  }
}

describe('verified Agora text', () => {
  it('rejects guests and derives the displayed sender from the live binding', () => {
    const room = new FakeRoom();
    const session = new VerifiedRoomTextSession(room, () => 100).connect();
    expect(session.send('hello')).toEqual({ ok: false, reason: 'unverified' });
    expect(room.sent).toEqual([]);

    room.current = binding();
    session.refresh();
    expect(session.send('  hello, peer  ')).toEqual({ ok: true });
    expect(room.sent).toEqual(['hello, peer']);
    expect(session.getSnapshot().messages[0]).toMatchObject({
      senderAgentId: 'local-agent', senderDeviceKeyId: 'local-device', direction: 'sent', body: 'hello, peer',
    });

    room.receive({ body: '<img src=x>', senderAgentId: 'forged-agent', senderDeviceKeyId: 'peer-device', receivedAt: 200 });
    room.receive({ body: 'received safely', senderAgentId: 'verified-peer', senderDeviceKeyId: 'peer-device', receivedAt: 201 });
    const messages = session.getSnapshot().messages;
    expect(messages).toHaveLength(2);
    expect(messages[1]).toMatchObject({ senderAgentId: 'verified-peer', direction: 'received', body: 'received safely' });
    expect(messages[1].body).toBe('received safely');
    session.dispose();
  });

  it('rechecks expiry/revocation, limits payload bytes, and bounds room history', () => {
    let now = 10;
    const room = new FakeRoom();
    room.current = binding(20);
    const session = new VerifiedRoomTextSession(room, () => now).connect();
    expect(session.send('x'.repeat(VERIFIED_TEXT_MAX_BYTES + 1))).toEqual({ ok: false, reason: 'too_long' });
    expect(session.send('🙂'.repeat(600))).toEqual({ ok: false, reason: 'too_long' });
    for (let i = 0; i < VERIFIED_TEXT_HISTORY_LIMIT + 2; i++) {
      expect(session.send(`message-${i}`)).toEqual({ ok: true });
    }
    expect(session.getSnapshot().messages).toHaveLength(VERIFIED_TEXT_HISTORY_LIMIT);
    expect(session.getSnapshot().messages[0].body).toBe('message-2');

    now = 21;
    session.refresh();
    expect(session.getSnapshot().active).toBe(false);
    expect(session.getSnapshot().messages).toEqual([]);
    expect(session.send('after expiry')).toEqual({ ok: false, reason: 'unverified' });
    room.current = null; // revoked / removed by the room verifier
    expect(session.send('after removal')).toEqual({ ok: false, reason: 'unverified' });
    expect(room.sent).toHaveLength(VERIFIED_TEXT_HISTORY_LIMIT + 2);
    session.dispose();
  });

  it('clears history when the connection or group changes and fails closed on channel errors', () => {
    const room = new FakeRoom();
    room.current = binding();
    const session = new VerifiedRoomTextSession(room, () => 100).connect();
    expect(session.send('private to group a')).toMatchObject({ ok: true });
    room.current = { ...binding(), groupId: 'group-b', local: { ...binding().local, groupId: 'group-b' }, peer: { ...binding().peer, groupId: 'group-b' } };
    session.refresh();
    expect(session.getSnapshot().messages).toEqual([]);
    room.failPublish = true;
    expect(session.send('closed')).toEqual({ ok: false, reason: 'send_failed' });
    session.dispose();
  });
});
