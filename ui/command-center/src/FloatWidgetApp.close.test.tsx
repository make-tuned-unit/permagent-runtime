/** @vitest-environment jsdom */
/** The widget's own behaviour: bar, close, reveal on the host's word only, and no work while hidden. */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { consumeFloatChat, consumeFloatClose, consumeFloatReady, consumeVoiceStart } from './lib/voiceHandoff';

const handlers = vi.hoisted(() => new Map<string, () => void>());
const gate = vi.hoisted(() => ({ promise: null as Promise<void> | null }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: () => void) => { if (gate.promise) await gate.promise; handlers.set(name, cb); return () => handlers.delete(name); },
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => { throw new Error('not tauri'); } }));
vi.mock('@react-three/fiber', () => ({
  Canvas: ({ children }: { children: unknown }) => <div>{children as never}</div>,
  useThree: () => ({ advance: () => undefined }),
}));
vi.mock('@react-three/drei', () => ({ useGLTF: () => ({ scene: {} }) }));
vi.mock('./components/world/forum/forumGltf', () => ({ extendForumLoader: () => undefined }));
vi.mock('./components/world/forum/heroRobot', () => ({
  agentKitUrl: () => 'x',
  buildHeroRobot: () => ({ object: { position: { y: 0 } }, limbs: [], mouth: { scale: { set: () => undefined } }, seatedBody: { visible: true } }),
  disposeHeroRobot: () => undefined, heroProportions: () => 1, setHeroEyeMaterial: () => undefined,
}));
vi.mock('./styles/useTheme', () => ({ useTheme: () => ({ reduceMotion: false, colors: { text: '#fff' } }) }));
vi.mock('./components/common/Glass', () => ({ Glass: ({ children }: { children: unknown }) => <div>{children as never}</div> }));

import FloatWidgetApp from './FloatWidgetApp';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
let rafRuns = 0;
const flush = async (ms = 0) => { await act(async () => { await vi.advanceTimersByTimeAsync(ms); }); };
const rootEl = () => container.querySelector('.float-root')!;
const emit = (name: string) => act(() => { handlers.get(name)?.(); });

beforeEach(async () => {
  vi.useFakeTimers();
  handlers.clear();
  rafRuns = 0;
  vi.stubGlobal('requestAnimationFrame', (cb: (t: number) => void) => setTimeout(() => { rafRuns++; cb(performance.now()); }, 16) as unknown as number);
  vi.stubGlobal('cancelAnimationFrame', (id: number) => clearTimeout(id));
  localStorage.clear();
  history.replaceState({}, '', '/?view=float&readyToken=tok1');
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root.render(<FloatWidgetApp />));
  await flush(50); // listeners registered
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  localStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  history.replaceState({}, '', '/');
});

describe('floating widget bar', () => {
  it('has chat, mic then a separate close at the right end, and no pin', () => {
    const labels = [...container.querySelectorAll('button')].map(b => b.getAttribute('aria-label'));
    expect(labels).toEqual(['Open the conversation in Permagent', 'Start voice', 'Close the floating avatar']);
    expect(container.innerHTML).not.toMatch(/[Pp]in /);
  });
  it('close sends a close request, once, and nothing else', () => {
    act(() => container.querySelector<HTMLButtonElement>('[aria-label="Close the floating avatar"]')!.click());
    expect(consumeFloatClose()).toBe(true);
    expect(consumeFloatClose()).toBe(false);
    expect(consumeFloatChat()).toBe(false);
    expect(consumeVoiceStart()).toBe(false);
  });
});

describe('reveal and pause', () => {
  it('does not announce ready until it can hear the host\'s enter and exit', async () => {
    act(() => root.unmount());
    let release!: () => void;
    gate.promise = new Promise<void>(r => { release = r; });
    handlers.clear();
    root = createRoot(container);
    act(() => root.render(<FloatWidgetApp />));
    await flush(3500); // first frame long since drawn
    expect(consumeFloatReady('tok1')).toBe(false);
    gate.promise = null; release();
    await flush(200);
    await flush(200);
    expect(consumeFloatReady('tok1')).toBe(true);
    expect(handlers.has('henry-float-enter')).toBe(true);
  });

  it('announces ready after its first frame but stays invisible until the host reveals it', async () => {
    expect(rootEl().getAttribute('data-shown')).toBe('false');
    await flush(3200);
    expect(consumeFloatReady('tok1')).toBe(true);
    expect(rootEl().getAttribute('data-shown')).toBe('false'); // ready is not reveal
    emit('henry-float-enter');
    expect(rootEl().getAttribute('data-shown')).toBe('true');
  });

  it('runs no frame loop and no feed polling once the host hides it, and resumes on enter', async () => {
    localStorage.setItem('permagent-voice-live', JSON.stringify({ state: 'playing', level: 0.5, mode: 'tap', at: Date.now() + 1e9 }));
    const reads = vi.spyOn(Storage.prototype, 'getItem');
    emit('henry-float-enter');
    await flush(1000);
    expect(rafRuns).toBeGreaterThan(5);
    expect(reads.mock.calls.filter(c => c[0] === 'permagent-voice-live').length).toBeGreaterThan(3);

    emit('henry-float-exit');
    expect(rootEl().getAttribute('data-exiting')).toBe('true');
    await flush(50); // let a pending frame drain
    const frames = rafRuns;
    reads.mockClear();
    await flush(2000);
    expect(rafRuns).toBe(frames);
    expect(reads.mock.calls.filter(c => c[0] === 'permagent-voice-live')).toHaveLength(0);

    emit('henry-float-enter');
    await flush(500);
    expect(rafRuns).toBeGreaterThan(frames);
    expect(reads.mock.calls.filter(c => c[0] === 'permagent-voice-live').length).toBeGreaterThan(0);
    reads.mockRestore();
  });

  it('polls slowly while idle and quickly while a conversation is live', async () => {
    const reads = vi.spyOn(Storage.prototype, 'getItem');
    emit('henry-float-enter');
    await flush(100);
    reads.mockClear();
    await flush(2000);
    const idle = reads.mock.calls.filter(c => c[0] === 'permagent-voice-live').length;
    expect(idle).toBeLessThanOrEqual(5);
    localStorage.setItem('permagent-voice-live', JSON.stringify({ state: 'ready', level: 0, mode: 'tap', at: Date.now() + 1e9 }));
    await flush(600);
    reads.mockClear();
    await flush(2000);
    expect(reads.mock.calls.filter(c => c[0] === 'permagent-voice-live').length).toBeGreaterThan(10);
    reads.mockRestore();
  });
});
