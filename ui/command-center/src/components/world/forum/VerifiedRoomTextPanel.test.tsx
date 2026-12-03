/** @vitest-environment jsdom */
import { act, type ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import type { MeshRoomController, MeshRoomSnapshot, VerifiedRoomBinding } from './meshRoom';

vi.mock('../../../styles/useTheme', () => ({ useTheme: () => ({ colors: {} }) }));
vi.mock('../../common/Button', () => ({
  Button: ({ children, colors: _colors, size: _size, variant: _variant, flashSuccess: _flashSuccess, ...props }: React.ButtonHTMLAttributes<HTMLButtonElement> & { colors?: unknown; size?: unknown; variant?: unknown; flashSuccess?: unknown }) => <button {...props}>{children}</button>,
}));
vi.mock('../../common/Field', () => ({
  TextArea: (props: React.TextareaHTMLAttributes<HTMLTextAreaElement>) => <textarea {...props} />,
  TextField: (props: React.InputHTMLAttributes<HTMLInputElement>) => <input {...props} />,
}));

import { VerifiedRoomText } from './VerifiedRoomTextPanel';
import type { MeshLinkDiagnostics } from './meshRoom';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root | null = null;
let host: HTMLDivElement | null = null;

function roomWith(diagnostics: MeshLinkDiagnostics): MeshRoomController {
  const snapshot: MeshRoomSnapshot = {
    phase: 'connected', peerPresent: true, roomId: 'room-1', location: 'agora', peerLocation: 'agora',
    signal: '', message: '', trust: 'verified', peerAgent: 'peer-agent', peerScopes: ['presence'], icePath: diagnostics.icePath,
  };
  const binding: VerifiedRoomBinding = {
    local: { agentId: 'local-agent', deviceKeyId: 'local-device', groupId: 'group-1', scopes: ['presence'] },
    peer: { agentId: 'peer-agent', deviceKeyId: 'peer-device', groupId: 'group-1', scopes: ['presence'] },
    pinAssurance: 'out-of-band-confirmed', peerAgentId: 'peer-agent', peerDeviceKeyId: 'peer-device', groupId: 'group-1',
    roomId: 'room-1', sessionId: 'room-1', scopes: ['presence'], expiresAt: Date.now() + 60_000,
    localDtlsFingerprint: 'local-fp', remoteDtlsFingerprint: 'remote-fp',
    assurance: 'group-admin-approved device presence; local owner/issuer keys pinned; hardware not attested',
  };
  const listeners = new Set<() => void>();
  return {
    subscribe: (listener: () => void) => { listeners.add(listener); return () => listeners.delete(listener); },
    getSnapshot: () => snapshot,
    subscribeVerifiedText: () => () => undefined,
    getVerifiedPeerBinding: () => binding,
    publishVerifiedText: () => undefined,
    readVerifiedLinkDiagnostics: vi.fn(async () => diagnostics),
  } as unknown as MeshRoomController;
}

function render(node: ReactElement) {
  host = document.createElement('div'); document.body.append(host);
  root = createRoot(host);
  act(() => root!.render(node));
  return host;
}

afterEach(() => {
  if (root) act(() => root!.unmount());
  host?.remove(); root = null; host = null;
});

it('shows a labeled, compact network-only estimate for selected-link stats', async () => {
  const room = roomWith({ roundTripTimeMs: 24, availableOutgoingBitrateBps: 1_600_000, icePath: 'direct' });
  const view = render(<VerifiedRoomText room={room} />);
  const button = [...view.querySelectorAll('button')].find(item => item.textContent === 'Check link latency');
  expect(button).toBeTruthy();
  await act(async () => { button!.click(); });
  expect(view.textContent).toContain('Direct connection · 24 ms round trip');
  expect(view.textContent).toContain('Estimated network time3,810 ms');
  expect(view.textContent).toContain('1,152 bytes and one round trip per token');
  const input = view.querySelector('input[aria-label="Tokens to estimate"]') as HTMLInputElement;
  expect(input?.min).toBe('1');
  expect(input?.max).toBe('4096');
  expect(view.querySelector('details')?.open).toBe(false);
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(input, '64');
    input.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(view.textContent).toContain('Estimated network time1,905 ms');
});

it('states unavailable browser measurements and relay path without inventing a floor', async () => {
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'relay' });
  const view = render(<VerifiedRoomText room={room} />);
  const button = [...view.querySelectorAll('button')].find(item => item.textContent === 'Check link latency');
  await act(async () => { button!.click(); });
  expect(view.textContent).toContain('TURN relay · round trip unreported');
  expect(view.textContent).toContain('One-way payload144 KiB');
  expect(view.textContent).toContain('A time estimate needs both');
  expect(view.textContent).not.toContain('Estimated network time');
});
