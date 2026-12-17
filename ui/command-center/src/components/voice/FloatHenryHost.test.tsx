/** @vitest-environment jsdom */
/**
 * The host opens, hides and shows the native widget from the owner's open
 * state alone. Focus, blur, visibility, voice state, presence and World must
 * never change what is on screen.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requestFloatClose, requestFloatReady } from '../../lib/voiceHandoff';

const calls: string[] = [];
let windowExists = false;
const created: string[] = [];

vi.mock('@tauri-apps/api/webviewWindow', () => {
  class WebviewWindow {
    label: string;
    constructor(label: string, opts: { url?: string }) {
      this.label = label;
      if (!opts.url) return; // a handle from getByLabel, not a new window
      created.push(label);
      calls.push('create');
      windowExists = true;
      const token = new URL(opts.url ?? 'x:/?', 'http://x/').searchParams.get('readyToken');
      // The widget announces readiness once its first frame is drawn.
      setTimeout(() => { if (token) requestFloatReady(token); }, 5);
    }
    static async getByLabel() { return windowExists ? new WebviewWindow('henry-float', {}) : null; }
    async once(e: string, cb: () => void) { if (e === 'tauri://created') setTimeout(cb, 0); return () => undefined; }
    async show() { calls.push('show'); }
    async hide() { calls.push('hide'); }
    async close() { calls.push('close'); windowExists = false; }
  }
  return { WebviewWindow };
});
vi.mock('@tauri-apps/api/event', () => ({ emit: async (name: string) => { calls.push(`emit:${name}`); } }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: async () => undefined }));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    outerPosition: async () => ({ x: 0, y: 0 }), outerSize: async () => ({ width: 1600, height: 1000 }),
    scaleFactor: async () => 2, show: async () => undefined, unminimize: async () => undefined, setFocus: async () => undefined,
  }),
  availableMonitors: async () => [], currentMonitor: async () => null,
}));

const store = vi.hoisted(() => ({
  state: { agentName: 'Henry', voiceEngine: null as unknown, voicePresence: { phase: 'world_seated' } as unknown, voiceConversation: null, openChatDock: vi.fn() },
}));
vi.mock('../../lib/store', () => ({
  useCommandCenter: Object.assign((sel: (s: typeof store.state) => unknown) => sel(store.state), { getState: () => store.state }),
}));

import { FloatHenryHost } from './FloatHenryHost';
import { getFloatOpen, setFloatOpen } from '../../lib/floatHenry';
import { isFloatActive, setWorldInstanceVisible } from '../../lib/floatHenryState';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
// Plain wait outside act(): updates from the host's own timers (the command
// poll) then flush as they do in the app, not at the end of an act scope.
const settle = async (ms = 400) => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = false;
  await new Promise(r => setTimeout(r, ms));
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
};
const natives = () => calls.filter(c => c === 'create' || c === 'show' || c === 'hide' || c === 'close');

beforeEach(() => {
  calls.length = 0; created.length = 0; windowExists = false;
  localStorage.clear();
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  act(() => root.unmount());
  await settle(600); // the unmount's own hide finishes before the next test
  container.remove();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
});

describe('FloatHenryHost', () => {
  it('does nothing while the owner has Henry closed, whatever else happens', async () => {
    act(() => root.render(<FloatHenryHost />));
    await settle();
    store.state.voiceEngine = { handsFree: true, state: 'recording' };
    store.state.voicePresence = { phase: 'away' };
    act(() => { window.dispatchEvent(new Event('blur')); document.dispatchEvent(new Event('visibilitychange')); });
    await settle();
    expect(natives()).toEqual([]);
    expect(isFloatActive()).toBe(false);
  });

  it('opens once for the owner and then ignores focus, blur, voice and presence changes', async () => {
    act(() => root.render(<FloatHenryHost />));
    await settle();
    act(() => setFloatOpen(true));
    await settle();
    expect(natives()).toEqual(['create']);
    expect(isFloatActive()).toBe(true);
    for (const phase of ['away', 'returning', 'world_seated']) {
      store.state.voicePresence = { phase };
      store.state.voiceEngine = phase === 'away' ? { handsFree: true, state: 'playing' } : null;
      act(() => { window.dispatchEvent(new Event('blur')); window.dispatchEvent(new Event('focus')); document.dispatchEvent(new Event('visibilitychange')); });
      await settle(50);
    }
    expect(natives()).toEqual(['create']);
    expect(isFloatActive()).toBe(true);
  });

  it('hides (never destroys) on close, and shows the same window on reopen', async () => {
    act(() => root.render(<FloatHenryHost />));
    await settle();
    act(() => setFloatOpen(true)); await settle();
    act(() => setFloatOpen(false)); await settle(500);
    expect(natives()).toEqual(['create', 'hide']);
    expect(calls).toContain('emit:henry-float-exit');
    expect(isFloatActive()).toBe(false);
    act(() => setFloatOpen(true)); await settle();
    expect(natives()).toEqual(['create', 'hide', 'show']);
    expect(calls).toContain('emit:henry-float-enter');
    expect(created).toHaveLength(1);
    expect(isFloatActive()).toBe(true);
  });

  it('ends in the last choice after rapid toggles with a single window', async () => {
    act(() => root.render(<FloatHenryHost />));
    await settle();
    act(() => { for (const v of [true, false, true, false, true]) setFloatOpen(v); });
    await settle(1500);
    expect(created).toHaveLength(1);
    expect(getFloatOpen()).toBe(true);
    expect(natives().filter(c => c === 'close')).toEqual([]);
    expect(isFloatActive()).toBe(true);
    const last = natives().filter(c => c === 'show' || c === 'hide' || c === 'create').pop();
    expect(last === 'create' || last === 'show').toBe(true);
  });

  it('fades away while World is on screen and returns when the owner leaves, without a rebuild', async () => {
    act(() => root.render(<FloatHenryHost />));
    await settle();
    act(() => setFloatOpen(true)); await settle();
    const token = Symbol('world');
    act(() => setWorldInstanceVisible(token, true)); await settle(500);
    expect(natives()).toEqual(['create', 'hide']);
    expect(calls).toContain('emit:henry-float-exit');
    expect(getFloatOpen()).toBe(true); // the owner's choice is untouched
    act(() => setWorldInstanceVisible(token, false)); await settle();
    expect(natives()).toEqual(['create', 'hide', 'show']);
    expect(created).toHaveLength(1);
    expect(isFloatActive()).toBe(true);
  });

  it('does not open from World leaving while the owner has it closed', async () => {
    act(() => root.render(<FloatHenryHost />));
    const token = Symbol('world');
    act(() => setWorldInstanceVisible(token, true)); await settle();
    act(() => setWorldInstanceVisible(token, false)); await settle();
    expect(natives()).toEqual([]);
  });

  it('closes when the widget asks to be closed, and stays closed', async () => {
    act(() => root.render(<FloatHenryHost />));
    await settle();
    act(() => setFloatOpen(true)); await settle();
    requestFloatClose();
    await settle(1000);
    expect(getFloatOpen()).toBe(false);
    expect(natives()).toEqual(['create', 'hide']);
    expect(isFloatActive()).toBe(false);
  });

  it('opens on launch when the owner left it open, using the migrated pinned mode', async () => {
    localStorage.setItem('permagent.floatHenry.mode', 'pinned');
    act(() => root.render(<FloatHenryHost />));
    await settle();
    expect(natives()).toEqual(['create']);
  });
});
