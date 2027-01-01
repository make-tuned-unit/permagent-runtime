/**
 * @vitest-environment jsdom
 *
 * Terminal + the backend's `pty_command_ended` event, wired together.
 *
 * Pins: a coding agent that ended is sent to the daemon once, with its own output
 * and folder, whoever started it and however many panels show its PTY, also when
 * none did at the time; only the first command of a PTY completes a Grow action;
 * and typed keys, which can be a password, go to the PTY and nowhere else.
 *
 * Mocks mirror Terminal.followUp.test.tsx. The backend stand-in keeps an ended
 * command until the first panel claims it, like take_pty_command_output in
 * terminal.rs.
 */
import type { ComponentProps } from 'react';
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { terms } = vi.hoisted(() => ({ terms: [] as Array<{ key: ((data: string) => void) | null }> }));

vi.mock('@xterm/xterm', () => {
  const disposable = () => ({ dispose: () => {} });
  class FakeXTerm {
    cols = 80;
    rows = 24;
    options: Record<string, unknown> = {};
    parser = { registerOscHandler: () => disposable() };
    unicode = { activeVersion: '6' };
    key: ((data: string) => void) | null = null;
    constructor() { terms.push(this); }
    open() {}
    loadAddon() {}
    write(_d: string) {}
    writeln(_d: string) {}
    refresh() {}
    clear() {}
    dispose() {}
    onData(handler: (data: string) => void) { this.key = handler; return disposable(); }
    onTitleChange() { return disposable(); }
    onResize() { return disposable(); }
  }
  return { Terminal: FakeXTerm };
});
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} } }));
vi.mock('@xterm/addon-web-links', () => ({ WebLinksAddon: class {} }));
vi.mock('@xterm/addon-unicode11', () => ({ Unicode11Addon: class {} }));

// ── Tauri API stand-in ───────────────────────────────────────────────────────
type Handler = (e: { payload: unknown }) => void;
const invocations: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
/** Everything the PTY printed. ASCII, so an index is a stream position. */
let stream = '';
let unclaimed: PtyCommandEndedPayload[] = [];
const invoke = async (cmd: string, args?: Record<string, unknown>) => {
  invocations.push({ cmd, args });
  if (cmd === 'spawn_pty_session') return { session_id: 'pty-1', cwd: '/work' };
  if (cmd === 'get_pty_output') return { data: stream, seq: stream.length, ended: unclaimed };
  if (cmd === 'take_pty_command_output') {
    const claimed = unclaimed.find((c) => c.number === args?.number);
    unclaimed = unclaimed.filter((c) => c !== claimed);
    return claimed ? stream.slice(claimed.start, claimed.end) : null;
  }
  return undefined;
};
const handlers = new Map<string, Set<Handler>>();
const listen = async (event: string, handler: Handler) => {
  const all = handlers.get(event) ?? new Set<Handler>();
  handlers.set(event, all.add(handler));
  return () => { all.delete(handler); };
};
vi.mock('@tauri-apps/api/core', () => ({ invoke: (c: string, a?: Record<string, unknown>) => invoke(c, a) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: (e: string, h: Handler) => listen(e, h) }));

import { api } from '../../lib/api';
import { useEventBus } from '../../lib/eventBus';
import type { PtyCommandEndedPayload } from './ptyStream';
import { Terminal } from './Terminal';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

class FakeResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver = FakeResizeObserver;

/** Long enough for buildCodingSessionPayload to call it a real session. */
const TRANSCRIPT = Array(10).fill('Refactored the parser and ran its tests.').join('\n');
const BEFORE = '% cat notes.txt\r\nbuy milk\r\n% claude\r\n';
/** A tab that Grow opened. It keeps these fields for as long as it exists. */
const LAUNCH = { initialCommand: 'claude', growthAction: { projectId: 'p1', actionId: 'a1' } };

const daemon = () => ({
  remember: vi.spyOn(api, 'codingSessionSummary').mockResolvedValue({ stored: true, summary: null }),
  completeAction: vi.spyOn(api, 'completeGrowthActionFromHarness').mockResolvedValue({
    implemented: true, verified: false, identity: { id: 'a1', status: 'implemented' }, reason: null,
  }),
});
let remember: ReturnType<typeof daemon>['remember'];
let completeAction: ReturnType<typeof daemon>['completeAction'];
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  vi.useFakeTimers();
  ({ remember, completeAction } = daemon());
  invocations.length = 0;
  terms.length = 0;
  stream = '';
  unclaimed = [];
  handlers.clear();
  useEventBus.getState().clearEvents();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

async function settle() {
  for (let i = 0; i < 12; i++) {
    await act(async () => { await vi.advanceTimersByTimeAsync(1); });
  }
}

/** Mounts these panels in place of the ones shown before. */
async function show(...panels: Array<Omit<ComponentProps<typeof Terminal>, 'isVisible'>>) {
  act(() => root.render(null));
  terms.length = 0;
  act(() => root.render(<>{panels.map((panel, i) => <Terminal key={i} {...panel} isVisible />)}</>));
  // The first mount also loads the mocked Tauri modules, which takes real time:
  // wait for the key handlers, which the setup registers last.
  for (let i = 0; i < 50 && !panels.every((_, n) => terms[n]?.key); i++) await settle();
  await settle();
}

async function emit(event: string, payload: unknown) {
  for (const handler of [...(handlers.get(event) ?? [])]) handler({ payload });
  await settle();
}

/** A command that printed all of the stream, in a folder the shell did not know. */
const commandEnded = (
  command: string, number: number, other: Partial<PtyCommandEndedPayload> = {},
): PtyCommandEndedPayload => ({
  session_id: 'pty-1', number, command, folder: '', exit_code: 0,
  start: 0, end: stream.length, duration_ms: 90_000, ...other,
});

const ended = (...command: Parameters<typeof commandEnded>) => {
  const payload = commandEnded(...command);
  if (payload.session_id === 'pty-1') unclaimed = [...unclaimed, payload];
  return emit('pty_command_ended', payload);
};

const asked = () => invocations.filter((i) => i.cmd === 'take_pty_command_output').length;

describe('Terminal coding sessions', () => {
  it('sends an agent that ended once, from its start position', async () => {
    await show({ sessionId: null, cwd: '/work' });
    stream = BEFORE + TRANSCRIPT;
    await ended('claude --continue', 3, { start: BEFORE.length });

    expect(remember.mock.calls).toEqual([
      [{ transcript: TRANSCRIPT, cwd: '/work', command: 'claude --continue', duration_secs: 90 }],
    ]);
    expect(completeAction).not.toHaveBeenCalled();
  });

  it('sends the folder the command ran in, not the one the panel shows', async () => {
    await show({ sessionId: 'pty-1', cwd: '/elsewhere' });
    stream = TRANSCRIPT;
    await ended('claude', 0, { folder: '/work/api' });

    expect(remember.mock.calls.map(([sent]) => sent.cwd)).toEqual(['/work/api']);
  });

  it('does nothing when another panel has the command', async () => {
    await show({ sessionId: 'pty-1', ...LAUNCH });
    stream = TRANSCRIPT;
    // Not among the unclaimed ones, so the backend answers null.
    await emit('pty_command_ended', commandEnded('claude', 0));

    expect(asked()).toBe(1);
    expect(remember).not.toHaveBeenCalled();
    expect(completeAction).not.toHaveBeenCalled();
  });

  it('completes the Grow action when no output is left, and sends nothing', async () => {
    await show({ sessionId: 'pty-1', ...LAUNCH });
    await ended('claude', 0);

    expect(asked()).toBe(1);
    expect(remember).not.toHaveBeenCalled();
    expect(completeAction.mock.calls).toEqual([['p1', 'a1']]);
  });

  it('sends it once when two panels show the PTY', async () => {
    await show({ sessionId: 'pty-1', ...LAUNCH }, { sessionId: 'pty-1', ...LAUNCH });
    stream = TRANSCRIPT;
    await ended('claude', 0);

    expect(asked()).toBe(2);
    expect(remember).toHaveBeenCalledTimes(1);
    expect(completeAction.mock.calls).toEqual([['p1', 'a1']]);
  });

  it('does not send it again after a re-attach', async () => {
    await show({ sessionId: null, ...LAUNCH });
    stream = TRANSCRIPT;
    await ended('claude', 0);
    expect(remember).toHaveBeenCalledTimes(1);
    expect(completeAction).toHaveBeenCalledTimes(1);

    await show({ sessionId: 'pty-1', ...LAUNCH });
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    await emit('pty_data', { session_id: 'pty-1', data: '\x1b]133;D;token;0\x07% ' });
    expect(remember).toHaveBeenCalledTimes(1);

    // Started by hand in the same tab: a session of its own, but not the launch.
    await ended('claude', 1);
    expect(remember).toHaveBeenCalledTimes(2);
    expect(completeAction).toHaveBeenCalledTimes(1);
  });

  it('sends an agent that still ran at the re-attach when it ends', async () => {
    await show({ sessionId: null, ...LAUNCH });
    stream = TRANSCRIPT;
    await show({ sessionId: 'pty-1', ...LAUNCH });
    expect(remember).not.toHaveBeenCalled();

    await ended('claude', 0);
    expect(remember).toHaveBeenCalledTimes(1);
    expect(completeAction).toHaveBeenCalledTimes(1);
  });

  it('sends an agent that ended while no panel showed its PTY when one comes back', async () => {
    await show({ sessionId: null, ...LAUNCH });
    await show();
    stream = BEFORE + TRANSCRIPT;
    await ended('claude', 0, { start: BEFORE.length });
    expect(remember).not.toHaveBeenCalled();

    await show({ sessionId: 'pty-1', ...LAUNCH });
    await show({ sessionId: 'pty-1', ...LAUNCH });
    expect(remember.mock.calls.map(([sent]) => sent.transcript)).toEqual([TRANSCRIPT]);
    expect(completeAction).toHaveBeenCalledTimes(1);
  });

  it('sends it once when two panels come back', async () => {
    await show({ sessionId: null, ...LAUNCH });
    await show();
    stream = TRANSCRIPT;
    await ended('claude', 0);

    await show({ sessionId: 'pty-1', ...LAUNCH }, { sessionId: 'pty-1', ...LAUNCH });
    expect(remember).toHaveBeenCalledTimes(1);
    expect(completeAction).toHaveBeenCalledTimes(1);
  });

  it('leaves other commands and other PTYs alone', async () => {
    await show({ sessionId: 'pty-1', ...LAUNCH });
    await ended('git status', 0);
    await ended('claude', 0, { session_id: 'pty-2' });
    // Now with `git status` in the replay.
    await show({ sessionId: 'pty-1', ...LAUNCH });

    expect(asked()).toBe(0);
    expect(completeAction).not.toHaveBeenCalled();
  });
});

describe('Terminal keys', () => {
  it('go to the PTY and nowhere else', async () => {
    const keys = 'sudo ls\rmade-up-S3cret\r';
    await show({ sessionId: 'pty-1' });
    for (const key of keys) terms[0].key!(key);
    await settle();

    const written = invocations.filter((i) => i.cmd === 'write_to_pty');
    expect(written.map((i) => i.args?.data).join('')).toBe(keys);
    const elsewhere = JSON.stringify([
      invocations.filter((i) => i.cmd !== 'write_to_pty'),
      useEventBus.getState().events,
    ]);
    expect(elsewhere).not.toContain('sudo ls');
    expect(elsewhere).not.toContain('S3cret');
  });
});
