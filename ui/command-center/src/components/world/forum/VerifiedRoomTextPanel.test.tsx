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
  TextArea: ({ label, ...props }: React.TextareaHTMLAttributes<HTMLTextAreaElement> & { label?: string }) => <label>{label}<textarea {...props} /></label>,
  TextField: (props: React.InputHTMLAttributes<HTMLInputElement>) => <input {...props} />,
}));

import { VerifiedRoomText } from './VerifiedRoomTextPanel';
import type { MeshLinkDiagnostics } from './meshRoom';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root | null = null;
let host: HTMLDivElement | null = null;

function roomWith(diagnostics: MeshLinkDiagnostics, splitOptions: {
  availability?: { available: boolean; reason: string; role?: 'rank0' | 'rank1' };
  phase?: 'unavailable' | 'idle' | 'offered';
} = {}): MeshRoomController {
  const snapshot: MeshRoomSnapshot = {
    phase: 'connected', peerPresent: true, roomId: 'room-1', location: 'agora', peerLocation: 'agora',
    signal: '', message: '', trust: 'verified', peerAgent: 'peer-agent', peerScopes: ['presence'], icePath: diagnostics.icePath,
    splitJob: {
      phase: splitOptions.phase ?? 'unavailable', jobId: splitOptions.phase === 'offered' ? 'job-1' : null,
      role: splitOptions.phase === 'offered' ? 'rank1' : null, peerAgentId: 'peer-agent', answer: null, message: '',
    },
  };
  const binding: VerifiedRoomBinding = {
    local: { agentId: 'local-agent', deviceKeyId: 'local-device', groupId: 'group-1', scopes: ['presence'], computeConsentExpiresAt: null },
    peer: { agentId: 'peer-agent', deviceKeyId: 'peer-device', groupId: 'group-1', scopes: ['presence'], computeConsentExpiresAt: null },
    pinAssurance: 'out-of-band-confirmed', peerAgentId: 'peer-agent', peerDeviceKeyId: 'peer-device', groupId: 'group-1',
    roomId: 'room-1', sessionId: 'room-1', scopes: ['presence'], expiresAt: Date.now() + 60_000, membershipEpoch: 1,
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
    getSplitAvailability: vi.fn(async () => splitOptions.availability ?? { available: false, reason: 'No local split runner is connected on this device.' }),
    startSplitJob: vi.fn(async () => undefined),
    acceptSplitJob: vi.fn(async () => undefined),
    rejectSplitJob: vi.fn(),
    cancelSplitJob: vi.fn(),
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

it('shows the optional shared model details collapsed and only enables typed prompts when the pinned rank 0 runner is ready', async () => {
  const unavailable = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'unknown' });
  const first = render(<VerifiedRoomText room={unavailable} />);
  await act(async () => { await Promise.resolve(); });
  expect(first.textContent).toContain('Shared model · SmolLM2 135M');
  expect(first.textContent).toContain('No local split runner');
  expect(first.querySelectorAll('textarea')).toHaveLength(1); // verified text composer only
  expect([...first.querySelectorAll('button')].some(button => button.textContent === 'Send to peer')).toBe(false);
  expect(first.querySelector('details')?.open).toBe(false);

  act(() => root!.unmount()); root = null; host?.remove(); host = null;
  const ready = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'unknown' }, {
    availability: { available: true, role: 'rank0', reason: 'rank0 stage is ready' }, phase: 'idle',
  });
  const second = render(<VerifiedRoomText room={ready} />);
  await act(async () => { await Promise.resolve(); });
  const textareas = second.querySelectorAll('textarea');
  expect(textareas).toHaveLength(2);
  expect(second.textContent).toContain('Prompt to share');
  const textarea = textareas[1] as HTMLTextAreaElement;
  expect(textarea).toBeTruthy();
  expect([...second.querySelectorAll('button')].some(button => button.textContent === 'Send to peer')).toBe(true);
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'synthetic prompt only');
    textarea.dispatchEvent(new Event('change', { bubbles: true }));
  });
  const send = [...second.querySelectorAll('button')].find(button => button.textContent === 'Send to peer')!;
  await act(async () => { send.closest('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
  expect(ready.startSplitJob).toHaveBeenCalledWith('synthetic prompt only');
});

it('presents an incoming split request with explicit accept and decline controls', async () => {
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'unknown' }, { phase: 'offered' });
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  expect(view.textContent).toContain('the initiating Mac keeps its prompt');
  const accept = [...view.querySelectorAll('button')].find(button => button.textContent === 'Accept and process prompt')!;
  await act(async () => { accept.click(); await Promise.resolve(); });
  expect(room.acceptSplitJob).toHaveBeenCalledWith('job-1');
  const decline = [...view.querySelectorAll('button')].find(button => button.textContent === 'Decline')!;
  act(() => decline.click());
  expect(room.rejectSplitJob).toHaveBeenCalledWith('job-1');
});
