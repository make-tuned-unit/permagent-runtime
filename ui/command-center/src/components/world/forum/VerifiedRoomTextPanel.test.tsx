/** @vitest-environment jsdom */
import { act, StrictMode, type ReactElement } from 'react';
import { createHash, webcrypto } from 'node:crypto';
import { recentReplies } from './roomHandoff';
import { useCommandCenter } from '../../../lib/store';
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
    recheckSplitResult: vi.fn(async () => true),
    getSplitProgress: vi.fn(() => ({ promptPositions: 0, tokenExchanges: 0, remainingMs: 30_000 })),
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
  useCommandCenter.setState({ chatSessionId: null, chatMessages: [], _streamingMessageId: null, isStreaming: false });
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('shows a labeled, compact network-only estimate for selected-link stats', async () => {
  const room = roomWith({ roundTripTimeMs: 24, availableOutgoingBitrateBps: 1_600_000, icePath: 'direct' });
  const view = render(<VerifiedRoomText room={room} />);
  const button = [...view.querySelectorAll('button')].find(item => item.textContent === 'Check link latency');
  expect(button).toBeTruthy();
  await act(async () => { button!.click(); });
  expect(view.textContent).toContain('Direct connection · 24 ms round trip');
  expect(view.textContent).toContain('Estimated network time1,989.1 ms');
  expect(view.textContent).toContain('Network to first token1,007 ms');
  const input = view.querySelector('.verified-link-token-count input') as HTMLInputElement;
  expect(input?.min).toBe('1');
  expect(input?.max).toBe('512');
  expect(view.querySelector('details')?.open).toBe(false);
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(input, '64');
    input.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(view.textContent).toContain('Estimated network time1,497.6 ms');
  const output = view.querySelectorAll('.verified-link-token-count input')[1] as HTMLInputElement;
  expect(output.max).toBe('64');
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(output, '1');
    output.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(view.textContent).toContain('Estimated network time515.5 ms');
  expect(view.textContent).not.toContain('Each later token');
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(output, '65');
    output.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(view.textContent).toContain('Use 1–512 prompt tokens');
  expect(view.textContent).not.toContain('Estimated network time');
});

it('states unavailable browser measurements and relay path without inventing a floor', async () => {
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'relay' });
  const view = render(<VerifiedRoomText room={room} />);
  const button = [...view.querySelectorAll('button')].find(item => item.textContent === 'Check link latency');
  await act(async () => { button!.click(); });
  expect(view.textContent).toContain('TURN relay · round trip unreported');
  expect(view.textContent).toContain('Encoded activations238.5 KiB');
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
  const short = [...second.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find(button => button.textContent === '16')!;
  act(() => short.click());
  expect(short.getAttribute('aria-checked')).toBe('true');
  await act(async () => { send.closest('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
  expect(ready.startSplitJob).toHaveBeenCalledWith('synthetic prompt only', 16);
});

it('removes the composer at compute expiry even when verified text remains active', async () => {
  vi.useFakeTimers();
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'unknown' });
  vi.mocked(room.getSplitAvailability).mockResolvedValue({ available: true, role: 'rank0', reason: 'Ready', expiresAt: Date.now() + 2_000 });
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  expect(view.textContent).toContain('Prompt to share');
  await act(async () => { await vi.advanceTimersByTimeAsync(2_001); });
  expect(view.textContent).toContain('Compute permission expired');
  expect(view.textContent).not.toContain('Prompt to share');
  expect(view.textContent).toContain('Send text');
});

it('samples only live job counters, shows limits and supports cancelling a running job', async () => {
  vi.useFakeTimers();
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'direct' });
  Object.assign(room.getSnapshot().splitJob, { phase: 'running', role: 'rank0', jobId: 'active', outputLimit: 16 });
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  expect(view.querySelector('.mesh-stage-map')?.textContent).toContain('Direct');
  expect([...view.querySelectorAll('.mesh-stage bdi')].map(node => node.textContent)).toEqual(['This Mac', 'peer-agent']);
  vi.mocked(room.getSplitProgress).mockReturnValue({ promptPositions: 29, tokenExchanges: 5, remainingMs: 12_300 });
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
  expect(room.getSplitProgress).toHaveBeenCalledTimes(3);
  expect(room.getSplitAvailability).not.toHaveBeenCalled();
  expect(view.querySelector('progress')?.value).toBe(5);
  expect(view.querySelector('progress')?.max).toBe(16);
  expect(view.textContent).toContain('29 input tokens');
  expect(view.textContent).toContain('13s left');
  act(() => [...view.querySelectorAll('button')].find(b => b.textContent === 'Cancel split job')!.click());
  expect(room.cancelSplitJob).toHaveBeenCalledTimes(1);
  act(() => root!.unmount()); root = null;
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
  expect(room.getSplitProgress).toHaveBeenCalledTimes(3);
});

it.each(['rank0', 'rank1'] as const)('shows a local %s receipt only while that pair remains eligible', async role => {
  vi.useFakeTimers();
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'direct' });
  vi.mocked(room.getSplitAvailability).mockResolvedValue({ available: true, role, reason: 'Ready', expiresAt: Date.now() + 2_000 });
  const requester = role === 'rank0';
  Object.assign(room.getSnapshot().splitJob, {
    phase: 'complete', role, jobId: 'private-job-handle', outputLimit: 16, resultExpiresAt: Date.now() + 2_000,
    answer: requester ? 'The public response' : null,
    receipt: {
      requesterAgentId: requester ? 'local-agent' : 'peer-agent',
      contributorAgentId: requester ? 'peer-agent' : 'local-agent',
      promptPositions: 4, tokenExchanges: 2, activationBytes: 5 * 1_152,
    },
  });
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  const receipt = view.querySelector('[aria-label="Local split receipt"]')!;
  expect([...receipt.querySelectorAll('bdi')].map(node => node.textContent)).toEqual(
    requester ? ['local-agent', 'peer-agent'] : ['peer-agent', 'local-agent'],
  );
  expect(receipt.textContent).toContain(requester ? 'This Mac · Reads prompt' : 'This Mac · Picks tokens');
  expect(receipt.textContent).toContain('4 input tokens');
  expect(receipt.textContent).toContain('2 / 16 token steps');
  expect(receipt.textContent).toContain(requester ? '5.6 KiB of activations sent' : '5.6 KiB of activations received');
  expect(receipt.textContent).toContain('Device keys verified · Compute opt-ins checked · Request accepted');
  expect(receipt.textContent).toContain('Hardware and remote execution are unverified');
  expect(receipt.textContent).not.toContain('Local stage ready');
  expect(receipt.querySelector('progress')).toBeNull();
  expect(view.innerHTML).not.toContain('private-job-handle');
  if (requester) expect(view.textContent).toContain('The public response');
  await act(async () => { await vi.advanceTimersByTimeAsync(2_001); });
  expect(view.querySelector('[aria-label="Local split receipt"]')).toBeNull();
  expect(view.textContent).not.toContain('The public response');
  expect(view.textContent).not.toContain('Model response');
  expect(view.textContent).toContain('Compute permission expired');
  expect(room.getSplitProgress).not.toHaveBeenCalled();
});

it('presents an incoming split request with explicit accept and decline controls', async () => {
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'unknown' }, { phase: 'offered' });
  room.getSnapshot().splitJob.outputLimit = 32;
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  expect(view.textContent).toContain('the initiating Mac keeps its prompt');
  expect(view.textContent).toContain('32 output tokens');
  expect(view.textContent).toContain('30s left');
  expect([...view.querySelectorAll('.mesh-stage bdi')].map(node => node.textContent)).toEqual(['peer-agent', 'This Mac']);
  expect(room.getSplitAvailability).not.toHaveBeenCalled();
  const accept = [...view.querySelectorAll('button')].find(button => button.textContent === 'Accept and process prompt')!;
  await act(async () => { accept.click(); await Promise.resolve(); });
  expect(room.acceptSplitJob).toHaveBeenCalledWith('job-1');
  const decline = [...view.querySelectorAll('button')].find(button => button.textContent === 'Decline')!;
  act(() => decline.click());
  expect(room.rejectSplitJob).toHaveBeenCalledWith('job-1');
});

it('emits only the direction and opaque turn identifiers once per accepted message', async () => {
  const room = roomWith({ roundTripTimeMs: 24, availableOutgoingBitrateBps: null, icePath: 'direct' });
  let receive!: Parameters<typeof room.subscribeVerifiedText>[0];
  room.subscribeVerifiedText = listener => { receive = listener; return () => {}; };
  const turn = vi.fn();
  const view = render(<VerifiedRoomText room={room} onTurn={turn}/>);
  const packet = { senderAgentId: 'peer-agent', senderDeviceKeyId: 'peer-device', body: 'Private note', receivedAt: Date.now() };
  await act(async () => receive({ ...packet, senderDeviceKeyId: 'another-device' }));
  expect(turn).not.toHaveBeenCalled();
  await act(async () => receive(packet));
  expect(turn).toHaveBeenCalledWith('received', expect.any(String), 'room-1');
  const input = view.querySelector('textarea')!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, 'Private reply');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  act(() => { view.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
  expect(turn).toHaveBeenLastCalledWith('sent', expect.any(String), 'room-1');
  expect(turn).toHaveBeenCalledTimes(2);
  expect(JSON.stringify(turn.mock.calls)).not.toContain('Private');
});

it('keeps one receiver through StrictMode remounts and releases it on exit', async () => {
  const room = roomWith({roundTripTimeMs:null,availableOutgoingBitrateBps:null,icePath:'unknown'});
  const receivers = new Set<Parameters<typeof room.subscribeVerifiedText>[0]>();
  room.subscribeVerifiedText = callback => {
    receivers.add(callback);
    return () => receivers.delete(callback);
  };
  const onTurn = vi.fn();
  const view = render(<StrictMode><VerifiedRoomText room={room} onTurn={onTurn}/></StrictMode>);
  expect(receivers.size).toBe(1);
  await act(async () => {
    receivers.forEach(receive => receive({ senderAgentId:'peer-agent', senderDeviceKeyId:'peer-device',
      body:'Only once', receivedAt:Date.now() }));
  });
  expect(view.querySelectorAll('li[data-direction=received]')).toHaveLength(1);
  expect(onTurn).toHaveBeenCalledTimes(1);
  act(() => root!.render(null));
  expect(receivers.size).toBe(0);
});

function handoffRoom(text = 'Here is the agent response.') {
  vi.stubGlobal('crypto', webcrypto);
  const room = roomWith({ roundTripTimeMs: null, availableOutgoingBitrateBps: null, icePath: 'unknown' });
  room.publishVerifiedText = vi.fn();
  const timestamp = new Date().toISOString();
  useCommandCenter.setState({ chatSessionId: 'current-chat', _streamingMessageId: 'streaming', chatMessages: [
    { id: 'question', role: 'user', content: 'Private question', timestamp },
    { id: 'system', role: 'system', content: 'Private system notice', timestamp },
    { id: 'answer', role: 'assistant', content: text, timestamp, thinking: 'Private reasoning',
      images: [{ mimeType: 'image/png', data: 'private attachment' }] },
    { id: 'streaming', role: 'assistant', content: 'Private unfinished answer', timestamp },
  ] });
  return room;
}

function clickHandoff(view: HTMLElement, label: string) {
  const button = Array.from(view.querySelectorAll<HTMLButtonElement>('.agent-handoff button'))
    .find(item => item.textContent?.startsWith(label));
  if (!button) throw new Error('Missing handoff control ' + label);
  act(() => button.click());
}

it('only shares exactly reviewed plain text and keeps a private metadata-only SHA-256 receipt', async () => {
  const answer = '<img src=x> Plan a test → “check”';
  const room = handoffRoom(answer);
  const digest = vi.spyOn(webcrypto.subtle, 'digest');
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  expect(view.textContent).not.toContain(answer);
  clickHandoff(view, 'Share an agent reply');
  expect(view.textContent).not.toMatch(/Private question|Private reasoning|Private unfinished|private attachment|Private system/);
  clickHandoff(view, 'Shared chat');
  expect(view.querySelector('pre')?.textContent).toBe(answer);
  expect(view.querySelector('img')).toBeNull();
  expect(view.textContent).toContain('peer-device');
  expect(room.publishVerifiedText).not.toHaveBeenCalled();
  clickHandoff(view, 'Approve and send');
  await act(async () => { await digest.mock.results[0].value; });
  expect(room.publishVerifiedText).toHaveBeenCalledExactlyOnceWith(answer);
  expect(room.startSplitJob).not.toHaveBeenCalled();
  expect(view.querySelectorAll('li[data-direction="sent"]')).toHaveLength(1);
  const receipt = view.querySelector('.agent-handoff-receipt')!;
  expect(receipt.textContent).toContain('Outgoing to peer-agent');
  expect(receipt.textContent).toContain('peer-device');
  expect(receipt.textContent).toContain('Shared chat');
  expect(receipt.textContent).toContain(createHash('sha256').update(answer).digest('hex'));
  expect(receipt.querySelector('time')?.dateTime).toBeTruthy();
  expect(receipt.textContent).not.toContain(answer);
});

it('supports an edited excerpt of an oversized answer and the final text must be reviewed again', async () => {
  const room = handoffRoom('😀'.repeat(501));
  const digest = vi.spyOn(webcrypto.subtle, 'digest');
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  clickHandoff(view, 'Share an agent reply');
  clickHandoff(view, 'Shared chat');
  expect(view.textContent).toContain('Shorten this text');
  expect(view.textContent).not.toContain('Approve and send');
  const input = view.querySelector('.agent-handoff textarea')!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, '  Safe excerpt  ');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  clickHandoff(view, 'Review text');
  expect(view.querySelector('pre')?.textContent).toBe('Safe excerpt');
  expect(room.publishVerifiedText).not.toHaveBeenCalled();
  clickHandoff(view, 'Approve and send');
  await act(async () => { await digest.mock.results[0].value; });
  expect(room.publishVerifiedText).toHaveBeenCalledExactlyOnceWith('Safe excerpt');
  expect(view.querySelector('.agent-handoff-receipt')?.textContent).toContain('Shared chat · edited');
});

it.each(['connection', 'rekey at publish', 'revision', 'chat', 'expiry'])(
  'invalidates approval on a change of %s and issues no receipt', async change => {
    const room = handoffRoom();
    const view = render(<VerifiedRoomText room={room} />);
    await act(async () => { await Promise.resolve(); });
    clickHandoff(view, 'Share an agent reply');
    clickHandoff(view, 'Shared chat');
    const binding = room.getVerifiedPeerBinding()!;
    if (change === 'connection') binding.remoteDtlsFingerprint = 'different';
    if (change === 'revision') binding.membershipEpoch++;
    if (change === 'expiry') binding.expiresAt = 0;
    if (change === 'chat') useCommandCenter.setState({ chatSessionId: 'different' });
    if (change === 'rekey at publish') {
      let calls = 0;
      room.getVerifiedPeerBinding = () => ++calls === 1 ? binding : {
        ...binding, peerDeviceKeyId: 'replacement', peer: { ...binding.peer, deviceKeyId: 'replacement' },
      };
    }
    clickHandoff(view, 'Approve and send');
    expect(room.publishVerifiedText).not.toHaveBeenCalled();
    expect(view.querySelector('.agent-handoff-receipt')).toBeNull();
    expect(view.textContent).not.toContain('Approve and send');
  },
);

function completedHandoffRoom() {
  const room = handoffRoom();
  vi.mocked(room.getSplitAvailability).mockResolvedValue({
    available: true, role: 'rank0', reason: 'Ready', expiresAt: Date.now() + 60_000,
  });
  Object.assign(room.getSnapshot().splitJob, {
    phase: 'complete', role: 'rank0', jobId: 'local-job', answer: 'Actual model output', resultExpiresAt: Date.now() + 2_000,
  });
  return room;
}

it('offers a locally completed shared-model result without exposing prompts or sending on cancel', async () => {
  const room = completedHandoffRoom();
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  clickHandoff(view, 'Share an agent reply');
  clickHandoff(view, 'Shared model');
  expect(view.querySelector('pre')?.textContent).toBe('Actual model output');
  clickHandoff(view, 'Cancel');
  expect(room.publishVerifiedText).not.toHaveBeenCalled();
  expect(view.querySelector('pre')).toBeNull();
});

it.each(['choose', 'review', 'edit', 'chat'])('removes expired split copies in %s without discarding an unrelated preview', async stage => {
  vi.useFakeTimers();
  const room = completedHandoffRoom();
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  clickHandoff(view, 'Share an agent reply');
  if (stage !== 'choose') clickHandoff(view, stage === 'chat' ? 'Shared chat' : 'Shared model');
  if (stage === 'edit' || stage === 'chat') clickHandoff(view, 'Edit text');
  expect(view.textContent).toContain('Actual model output');
  await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
  expect(view.textContent).not.toContain('Actual model output');
  expect(view.querySelector('.agent-handoff pre')).toBeNull();
  expect(recentReplies(room).map(r => r.source)).toEqual(['Shared chat']);
  if (stage === 'choose') expect(view.querySelector('.agent-handoff')?.textContent).toContain('Shared chat');
  const editor = view.querySelector<HTMLTextAreaElement>('.agent-handoff textarea');
  if (stage === 'chat') expect(editor?.value).toBe('Here is the agent response.');
  else expect(editor).toBeNull();
  expect(room.publishVerifiedText).not.toHaveBeenCalled();
});

it.each(['reject', 'cancel', 'approve'])('checks durable permission again before handoff and handles %s', async outcome => {
  const room = completedHandoffRoom();
  let finish!: (checked: boolean) => void;
  vi.mocked(room.recheckSplitResult).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  clickHandoff(view, 'Share an agent reply');
  clickHandoff(view, 'Shared model');
  clickHandoff(view, 'Approve and send');
  clickHandoff(view, 'Approve and send');
  expect(room.recheckSplitResult).toHaveBeenCalledExactlyOnceWith('local-job');
  expect(room.publishVerifiedText).not.toHaveBeenCalled();
  if (outcome === 'cancel') clickHandoff(view, 'Cancel');
  await act(async () => { finish(outcome !== 'reject'); });
  if (outcome === 'approve') expect(room.publishVerifiedText).toHaveBeenCalledExactlyOnceWith('Actual model output');
  else expect(room.publishVerifiedText).not.toHaveBeenCalled();
});

it('withholds the answer and sharing option while the runner check is pending or unavailable', async () => {
  const room = completedHandoffRoom();
  let finish!: () => void;
  vi.mocked(room.getSplitAvailability).mockImplementation(() => new Promise(resolve => {
    finish = () => resolve({ available: false, reason: 'Recheck failed' });
  }));
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  clickHandoff(view, 'Share an agent reply');
  expect(view.textContent).not.toContain('Actual model output');
  await act(async () => { finish(); });
  expect(view.textContent).toContain('Recheck failed');
  expect(view.textContent).not.toContain('Actual model output');
});

it('shares only the marked answer of a tool-assisted turn and waits out unidentifiable streams', () => {
  const room = handoffRoom();
  const prefix = 'Private progress before tool use. ';
  useCommandCenter.setState({ chatMessages: [{
    id: 'aggregate', role: 'assistant', timestamp: new Date().toISOString(),
    content: prefix + 'Final report', liveAnswerStart: prefix.length,
  }] });
  expect(recentReplies(room).map(r => r.text)).toEqual(['Final report']);
  useCommandCenter.setState({ isStreaming: true, _streamingMessageId: null });
  expect(recentReplies(room)).toEqual([]);
});

it('shows only measured gaps and a clear empty completion until the result expires', async () => {
  vi.useFakeTimers();
  const room = completedHandoffRoom();
  Object.assign(room.getSnapshot().splitJob, {
    phase: 'complete', role: 'rank0', answer: '', timing: {
      promptPositions: 22, generatedTokens: 0, activationPacketBytes: 2048,
      firstTokenMs: null, medianGapMs: null, p95GapMs: null, totalMs: 171,
    },
  });
  const view = render(<VerifiedRoomText room={room} />);
  await act(async () => { await Promise.resolve(); });
  expect(view.textContent).toContain('stopped without returning text');
  expect(view.textContent).toContain('Activation messages sent2 KiB');
  expect(view.textContent).not.toContain('Median gap');
  await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
  expect(view.textContent).not.toContain('stopped without returning text');
  expect(view.textContent).not.toContain('Activation messages sent');
  expect(view.textContent).not.toContain('Run details');
});
