/** @vitest-environment jsdom */
/**
 * The host opens, hides and shows the native widget from the owner's open
 * state alone. Focus, blur, visibility, voice state, presence and World must
 * never change what is on screen.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requestFloatChat, requestFloatClose, requestFloatReady } from '../../lib/voiceHandoff';
import { useCommandCenter } from '../../lib/store';
import { toast } from '../../lib/notifications';

const calls: string[] = [];
let windowExists = false;
let failCreate = false;
let readyDelay = 5;
let lookupDelay = 0;
let ignoreFailures = 0;
let unignoreDelay = 0;
const created: string[] = [];

vi.mock('@tauri-apps/api/webviewWindow', () => {
  class WebviewWindow {
    label: string;
    constructor(label: string, opts: { url?: string }) {
      this.label = label;
      if (!opts.url) return; // a handle from getByLabel, not a new window
      if (failCreate) { calls.push('create-fail'); return; }
      created.push(label);
      calls.push('create');
      windowExists = true;
      const token = new URL(opts.url ?? 'x:/?', 'http://x/').searchParams.get('readyToken');
      // The widget announces readiness once its first frame is drawn.
      setTimeout(() => { if (token) requestFloatReady(token); }, readyDelay);
    }
    static async getByLabel() { if (lookupDelay) await new Promise(r => setTimeout(r, lookupDelay)); return windowExists ? new WebviewWindow('henry-float', {}) : null; }
    async once(e: string, cb: (ev?: { payload: string }) => void) {
      if (e === 'tauri://created' && !failCreate) setTimeout(cb, 0);
      if (e === 'tauri://error' && failCreate) setTimeout(() => cb({ payload: 'boom' }), 0);
      return () => undefined;
    }
    async setIgnoreCursorEvents(v: boolean) {
      calls.push(`ignore:${v}`);
      if (!v && unignoreDelay) await new Promise(r => setTimeout(r, unignoreDelay));
      if (!v && ignoreFailures > 0) { ignoreFailures--; throw new Error('denied'); }
    }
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

vi.mock('../../lib/notifications', () => ({ toast: vi.fn() }));

import { FloatHenryHost } from './FloatHenryHost';
import { getFloatOpen, setFloatOpen } from '../../lib/floatHenry';
import { isFloatActive, setWorldPanelOpen } from '../../lib/floatHenryState';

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

const loadWorkspaces = () => act(() => { useCommandCenter.setState({ workspacesLoaded: true } as never); });
const setHidden = (hidden: boolean) => {
  Object.defineProperty(document, 'hidden', { configurable: true, value: hidden });
  Object.defineProperty(document, 'visibilityState', { configurable: true, value: hidden ? 'hidden' : 'visible' });
};
// Each event in its own act() so a handler's state update really re-renders.
// jsdom does not route a dispatched event to `window.onblur` / `document.onvisibilitychange`
// style handler properties, so those are invoked directly as a browser would.
const fire = (target: Window | Document, type: string) => act(() => {
  target.dispatchEvent(new Event(type));
  (target as unknown as Record<string, ((e: Event) => void) | null>)['on' + type]?.(new Event(type));
});
const fireEach = async () => {
  fire(window, 'blur');
  await settle(60);
  setHidden(true); fire(document, 'visibilitychange');
  await settle(60);
  setHidden(false); fire(document, 'visibilitychange');
  await settle(60);
  fire(window, 'focus');
  await settle(60);
};
const voice = (live: boolean) => act(() => {
  useCommandCenter.setState({
    voiceEngine: live ? { handsFree: true, state: 'recording' } : null,
    voiceConversation: live ? { state: 'listening', exit: () => undefined } : null,
  } as never);
});
const presence = (phase: string) => act(() => { useCommandCenter.setState({ voicePresence: { phase } } as never); });
const worldToken = Symbol('world');

beforeEach(() => {
  calls.length = 0; created.length = 0; windowExists = false; failCreate = false; readyDelay = 5; lookupDelay = 0; ignoreFailures = 0; unignoreDelay = 0;
  vi.mocked(toast).mockClear();
  localStorage.clear();
  setHidden(false);
  useCommandCenter.setState({ workspacesLoaded: false, voiceEngine: null, voiceConversation: null, chatDockOpen: false, workspaces: [], activeWorkspaceId: null, voicePresence: { phase: 'world_seated' }, agentName: 'Henry' } as never);
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  act(() => setWorldPanelOpen(worldToken, false));
  act(() => root.unmount());
  await settle(600); // the unmount's own hide finishes before the next test
  container.remove();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
});

const mount = async () => { act(() => root.render(<FloatHenryHost />)); loadWorkspaces(); await settle(500); };

describe('FloatHenryHost', () => {
  it('holds the first open until workspaces have loaded', async () => {
    setFloatOpen(true);
    act(() => root.render(<FloatHenryHost />));
    await settle(700);
    expect(natives()).toEqual([]);
    loadWorkspaces();
    await settle(700);
    expect(natives()).toEqual(['create']);
  });

  it('never creates the widget when launch lands in World with Henry left open', async () => {
    setFloatOpen(true);
    act(() => setWorldPanelOpen(worldToken, true));
    await mount();
    await settle(300);
    expect(natives()).toEqual([]);
    expect(calls).not.toContain('emit:henry-float-enter');
  });

  it('does nothing while the owner has Henry closed, whatever else happens', async () => {
    await mount();
    voice(true); presence('away');
    await fireEach();
    voice(false); presence('returning');
    await fireEach();
    expect(natives()).toEqual([]);
    expect(isFloatActive()).toBe(false);
  });

  it('opens once for the owner, then ignores focus, blur, page visibility, voice and presence', async () => {
    await mount();
    act(() => setFloatOpen(true));
    await settle();
    expect(natives()).toEqual(['create']);
    expect(calls).toContain('emit:henry-float-enter');
    expect(isFloatActive()).toBe(true);
    for (const phase of ['away', 'returning', 'world_seated']) {
      presence(phase);
      voice(phase === 'away');
      await fireEach();
    }
    expect(natives()).toEqual(['create']);
    expect(calls.filter(c => c.startsWith('emit'))).toEqual(['emit:henry-float-enter']);
    expect(isFloatActive()).toBe(true);
  });

  it('stays hidden over World through focus, blur, page visibility, voice and presence changes', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    act(() => setWorldPanelOpen(worldToken, true)); await settle(500);
    expect(natives()).toEqual(['create', 'hide']);
    voice(true); presence('away');
    await fireEach();
    expect(natives()).toEqual(['create', 'hide']);
    expect(isFloatActive()).toBe(false);
  });

  it('hides (never destroys) on close, and shows the same window on reopen', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    act(() => setFloatOpen(false)); await settle(500);
    expect(natives()).toEqual(['create', 'hide']);
    expect(calls).toContain('emit:henry-float-exit');
    expect(isFloatActive()).toBe(false);
    act(() => setFloatOpen(true)); await settle();
    expect(natives()).toEqual(['create', 'hide', 'show']);
    expect(created).toHaveLength(1);
    expect(isFloatActive()).toBe(true);
  });

  it('keeps the window when the owner reopens in the middle of the fade', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    act(() => setFloatOpen(false)); await settle(60);
    act(() => setFloatOpen(true)); await settle(600);
    expect(natives()).not.toContain('hide');
    expect(natives()).not.toContain('close');
    expect(created).toHaveLength(1);
    expect(calls[calls.length - 1] === 'show' || calls[calls.length - 1] === 'emit:henry-float-enter').toBe(true);
    expect(isFloatActive()).toBe(true);
  });

  it('ends in the last choice after rapid toggles with a single window', async () => {
    await mount();
    act(() => { for (const v of [true, false, true, false, true]) setFloatOpen(v); });
    await settle(1500);
    expect(created).toHaveLength(1);
    expect(getFloatOpen()).toBe(true);
    expect(natives()).not.toContain('close');
    expect(isFloatActive()).toBe(true);
    const last = natives().pop();
    expect(last === 'create' || last === 'show').toBe(true);
  });

  it('can be called off during the first open: never revealed, hidden unseen', async () => {
    readyDelay = 600;
    await mount();
    act(() => setFloatOpen(true));
    await settle(100);
    act(() => setFloatOpen(false));
    await settle(1500);
    expect(calls).not.toContain('emit:henry-float-enter');
    expect(natives()[0]).toBe('create');
    expect(natives().slice(1).every(c => c === 'hide') && natives().length > 1).toBe(true);
    expect(isFloatActive()).toBe(false);
  });

  it('fades away while World is on screen and returns when the owner leaves, without a rebuild', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    act(() => setWorldPanelOpen(worldToken, true)); await settle(500);
    expect(natives()).toEqual(['create', 'hide']);
    expect(calls).toContain('emit:henry-float-exit');
    expect(getFloatOpen()).toBe(true); // the owner's choice is untouched
    act(() => setWorldPanelOpen(worldToken, false)); await settle();
    expect(natives()).toEqual(['create', 'hide', 'show']);
    expect(created).toHaveLength(1);
    expect(isFloatActive()).toBe(true);
  });

  it('does not open from World leaving while the owner has it closed', async () => {
    await mount();
    act(() => setWorldPanelOpen(worldToken, true)); await settle();
    act(() => setWorldPanelOpen(worldToken, false)); await settle();
    expect(natives()).toEqual([]);
  });

  it('closes when the widget asks to be closed, and stays closed', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    requestFloatClose();
    await settle(1000);
    expect(getFloatOpen()).toBe(false);
    expect(natives()).toEqual(['create', 'hide']);
    expect(isFloatActive()).toBe(false);
  });

  it('a failed open stays closed, un-presses the control and tells the owner', async () => {
    failCreate = true;
    await mount();
    act(() => setFloatOpen(true)); await settle(600);
    expect(getFloatOpen()).toBe(false);
    expect(toast).toHaveBeenCalledTimes(1);
    expect(natives()).toEqual([]);
    expect(isFloatActive()).toBe(false);
  });

  it('opens on launch when the owner left it open, using the migrated pinned mode', async () => {
    localStorage.setItem('permagent.floatHenry.mode', 'pinned');
    await mount();
    expect(natives()).toEqual(['create']);
  });

  it('keeps the transparent window click-through until revealed', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    const ignore = calls.filter(c => c.startsWith('ignore:'));
    expect(ignore).toEqual(['ignore:true', 'ignore:false']);
    expect(calls.indexOf('ignore:true')).toBeLessThan(calls.indexOf('ignore:false'));
    expect(calls.indexOf('ignore:false')).toBeLessThan(calls.indexOf('emit:henry-float-enter'));
  });

  it('re-reveals a widget that reloaded and announces ready again, only while wanted and visible', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    const enters = () => calls.filter(c => c === 'emit:henry-float-enter').length;
    expect(enters()).toBe(1);
    requestFloatReady('after-reload'); // the reloaded webview's fresh ready
    await settle(700);
    expect(enters()).toBe(2);
    // Hidden by World: a stray ready must not reveal it.
    act(() => setWorldPanelOpen(worldToken, true)); await settle(500);
    requestFloatReady('stray');
    await settle(700);
    expect(enters()).toBe(2);
  });

  it('does not reveal on reopen when the owner changed their mind during the lookup', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    act(() => setFloatOpen(false)); await settle(500);
    calls.length = 0;
    lookupDelay = 120;
    act(() => setFloatOpen(true));
    await settle(30);
    act(() => setFloatOpen(false));
    await settle(900);
    expect(calls).not.toContain('emit:henry-float-enter');
    expect(natives()).not.toContain('show');
    expect(isFloatActive()).toBe(false);
  });

  it('polls for widget commands only while the widget exists', async () => {
    await mount();
    requestFloatChat();
    await settle(700);
    expect(localStorage.getItem('permagent-float-chat')).not.toBeNull(); // no widget, nobody listening
    act(() => setFloatOpen(true)); await settle(700);
    expect(localStorage.getItem('permagent-float-chat')).toBeNull(); // consumed once it exists
  });

  it('drops a chat request made just before World hides it', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    requestFloatChat();
    act(() => setWorldPanelOpen(worldToken, true));
    await settle(700);
    act(() => setWorldPanelOpen(worldToken, false)); await settle(700);
    expect(localStorage.getItem('permagent-float-chat')).toBeNull();
    expect(useCommandCenter.getState().chatDockOpen).toBe(false);
  });

  it('holds the first open until World reports when launch lands in World, even if it reports late', async () => {
    localStorage.setItem('permagent-open-on-launch', 'world');
    setFloatOpen(true);
    act(() => root.render(<FloatHenryHost />));
    loadWorkspaces();
    await settle(1400); // past the normal settle
    expect(natives()).toEqual([]);
    act(() => setWorldPanelOpen(worldToken, true)); // World reports late
    await settle(600);
    expect(natives()).toEqual([]);
    expect(calls).not.toContain('emit:henry-float-enter');
  });

  it('falls back after a bounded wait when World never reports', async () => {
    localStorage.setItem('permagent-open-on-launch', 'world');
    setFloatOpen(true);
    act(() => root.render(<FloatHenryHost />));
    loadWorkspaces();
    await settle(3600);
    expect(natives()).toEqual(['create']);
  });

  const ws = (id: string, tool: string, isDefault = false) => ({ id, isDefault, sortOrder: isDefault ? 0 : 1, layoutJson: { type: 'panel', tool } });
  it('decides the launch hold from where it will land: Home, not the stored World workspace', async () => {
    useCommandCenter.setState({ workspaces: [ws('home', 'dashboard', true), ws('w', 'world')], activeWorkspaceId: 'w' } as never);
    setFloatOpen(true);
    act(() => root.render(<FloatHenryHost />));
    loadWorkspaces();
    await settle(900); // normal settle only, not the 3 s World hold
    expect(natives()).toEqual(['create']);
  });

  it('holds for World when Home itself is a World workspace', async () => {
    useCommandCenter.setState({ workspaces: [ws('home', 'world', true), ws('d', 'dashboard')], activeWorkspaceId: 'd' } as never);
    setFloatOpen(true);
    act(() => root.render(<FloatHenryHost />));
    loadWorkspaces();
    await settle(1200);
    expect(natives()).toEqual([]);
  });

  it('holds for World when the preference is "last" and the stored workspace is World, but not when it is not', async () => {
    localStorage.setItem('permagent-open-on-launch', 'last');
    useCommandCenter.setState({ workspaces: [ws('home', 'dashboard', true), ws('w', 'world')], activeWorkspaceId: 'w' } as never);
    setFloatOpen(true);
    act(() => root.render(<FloatHenryHost />));
    loadWorkspaces();
    await settle(1200);
    expect(natives()).toEqual([]);
    act(() => root.unmount());
    await settle(300);
    root = createRoot(container);
    useCommandCenter.setState({ workspacesLoaded: false, activeWorkspaceId: 'home' } as never);
    act(() => root.render(<FloatHenryHost />));
    loadWorkspaces();
    await settle(900);
    expect(natives()).toContain('create');
  });

  it('settles as soon as World has reported, so leaving World early shows Henry without waiting out the hold', async () => {
    localStorage.setItem('permagent-open-on-launch', 'world');
    setFloatOpen(true);
    act(() => root.render(<FloatHenryHost />));
    loadWorkspaces();
    await settle(500);
    act(() => setWorldPanelOpen(worldToken, true));
    await settle(300);
    act(() => setWorldPanelOpen(worldToken, false));
    await settle(900); // well inside the 3 s hold
    expect(natives()).toEqual(['create']);
  });

  it('retries a failed clickable-switch once and then reveals', async () => {
    ignoreFailures = 1;
    await mount();
    act(() => setFloatOpen(true)); await settle();
    expect(calls.filter(c => c === 'ignore:false')).toHaveLength(2);
    expect(calls).toContain('emit:henry-float-enter');
    expect(getFloatOpen()).toBe(true);
  });

  it('never reveals a click-through window: two failures stay closed and tell the owner', async () => {
    ignoreFailures = 2;
    useCommandCenter.setState({ agentName: 'Aria' } as never);
    await mount();
    act(() => setFloatOpen(true)); await settle(800);
    expect(calls).not.toContain('emit:henry-float-enter');
    expect(getFloatOpen()).toBe(false);
    expect(toast).toHaveBeenCalledTimes(1);
    expect(toast).toHaveBeenCalledWith('Aria could not open on your desktop', expect.any(String), undefined, expect.objectContaining({ tone: 'danger', force: true }));
    expect(isFloatActive()).toBe(false);
  });

  it('falls back to a neutral label in the failed-open toast when agentName is blank', async () => {
    ignoreFailures = 2;
    useCommandCenter.setState({ agentName: '   ' } as never);
    await mount();
    act(() => setFloatOpen(true)); await settle(800);
    expect(toast).toHaveBeenCalledWith('The assistant could not open on your desktop', expect.any(String), undefined, expect.objectContaining({ tone: 'danger', force: true }));
  });

  it('answers a reloaded widget through the queue and never reveals after a close', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    const enters = () => calls.filter(c => c === 'emit:henry-float-enter').length;
    act(() => { requestFloatReady('reload'); setFloatOpen(false); });
    await settle(900);
    expect(enters()).toBe(1);
  });

  it('a close that lands during a slow answered reveal is ordered after it: enter, exit, hide', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    calls.length = 0;
    unignoreDelay = 250;
    requestFloatReady('after-reload');
    for (let i = 0; i < 80 && !calls.includes('ignore:false'); i++) await settle(10);
    expect(calls).toContain('ignore:false');
    act(() => setFloatOpen(false));
    await settle(1500);
    expect(calls.filter(c => c.startsWith('emit:') || c === 'hide')).toEqual(['emit:henry-float-enter', 'emit:henry-float-exit', 'hide']);
    expect(isFloatActive()).toBe(false);
    expect(getFloatOpen()).toBe(false);
  });

  it('a failed answered reveal takes the failed-open path: un-pressed, toast, window hidden', async () => {
    await mount();
    act(() => setFloatOpen(true)); await settle();
    calls.length = 0;
    ignoreFailures = 2;
    requestFloatReady('after-reload');
    await settle(1500);
    expect(calls).not.toContain('emit:henry-float-enter');
    expect(getFloatOpen()).toBe(false);
    expect(toast).toHaveBeenCalledTimes(1);
    expect(natives()).toContain('hide');
    expect(isFloatActive()).toBe(false);
  });
});
