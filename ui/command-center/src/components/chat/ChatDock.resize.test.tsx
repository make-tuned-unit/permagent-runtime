/** @vitest-environment jsdom */
/**
 * The dock's width: how it is set, how it survives a restart, and — the part
 * that is easy to get wrong — how it reaches the native browser webview.
 *
 * The webview is a native child surface that composites ABOVE all DOM, so if
 * its bounds do not follow the dock's width it simply paints over the dock.
 * The census flagged the fixed 384px; making it draggable is only safe if the
 * bounds follow, and the last test here is the proof that they do.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setFloatActive } from '../../lib/floatHenryState';

const { storeState } = vi.hoisted(() => ({
  storeState: {
    agentName: 'Henry',
    chatDockOpen: true,
    chatWindowOpen: false,
    worldConversationActive: false,
    voiceConversation: null as { exit: () => void; state?: string } | null,
    closeChatDock: vi.fn(),
  },
}));

vi.mock('./ChatView', () => ({ ChatView: () => null }));
vi.mock('../../lib/chatWindow', () => ({ createChatWindow: vi.fn() }));
vi.mock('../../lib/speakReplies', () => ({
  useSpeakReplies: () => false,
  setSpeakReplies: vi.fn(),
}));
vi.mock('../../lib/store', () => ({
  useCommandCenter: Object.assign(
    (sel: (s: typeof storeState) => unknown) => sel(storeState),
    { getState: () => storeState },
  ),
}));

import {
  ChatDock,
  CHAT_DOCK_WIDTH,
  CHAT_DOCK_MIN_WIDTH,
  CHAT_DOCK_MAX_CEILING,
  clampDockWidth,
  dockMaxWidth,
  readDockWidth,
} from './ChatDock';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const WIDTH_KEY = 'permagent-chat-dock-width';

let container: HTMLDivElement;
let root: Root;

/** jsdom's window is 1024 wide; the walk that found the 560 cap was on a
 *  ~2560 CSS px window. Each test states the width it means. */
function setViewport(px: number) {
  Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: px });
}

beforeEach(() => {
  setViewport(2560);
  localStorage.clear();
  // Deterministic geometry: with Reduce Motion the dock opens at its full
  // width in the first commit instead of springing out over 320ms, so the
  // width assertions below measure the dock and not the animation.
  localStorage.setItem('permagent-reduce-motion', 'true');
  storeState.chatDockOpen = true;
  container = document.createElement('div');
  document.body.appendChild(container);
});

afterEach(() => {
  act(() => root?.unmount());
  act(() => setFloatActive(false));
  container.remove();
});

function render() {
  root = createRoot(container);
  act(() => { root.render(<ChatDock />); });
}

/** The panel that holds the header and the transcript — it keeps its full
 *  width through the open/close animation so the transcript never reflows. */
function panel(): HTMLElement {
  const el = container.querySelector('[role="separator"]')?.parentElement;
  if (!el) throw new Error('dock panel not found');
  return el as HTMLElement;
}

/** The dock's outer box — the flex sibling of <main>, and therefore the
 *  element whose width shrinks the content (and the browser pane) beside it. */
function dockBox(): HTMLElement {
  const el = container.firstElementChild;
  if (!el) throw new Error('dock not rendered');
  return el as HTMLElement;
}

function pointer(type: string, clientX: number): MouseEvent {
  const e = new MouseEvent(type, { bubbles: true, cancelable: true, clientX, button: 0 });
  Object.defineProperty(e, 'pointerId', { value: 1 });
  return e;
}

describe('chat dock width', () => {
  it('sets the ceiling from the window: half of it, never past 960, never under the floor', () => {
    expect(dockMaxWidth(2560)).toBe(CHAT_DOCK_MAX_CEILING);
    expect(dockMaxWidth(1440)).toBe(720);
    expect(dockMaxWidth(1024)).toBe(512);
    expect(dockMaxWidth(500)).toBe(CHAT_DOCK_MIN_WIDTH);
    // On the walk's 2560px window the old flat 560 cap is no longer the limit.
    expect(clampDockWidth(900)).toBe(900);
  });

  it('clamps to the readable range and rounds to whole pixels', () => {
    expect(clampDockWidth(400)).toBe(400);
    expect(clampDockWidth(10)).toBe(CHAT_DOCK_MIN_WIDTH);
    expect(clampDockWidth(9000)).toBe(CHAT_DOCK_MAX_CEILING);
    expect(clampDockWidth(9000, 600)).toBe(600);
    expect(clampDockWidth(383.6)).toBe(384);
    // A hand-edited or corrupt entry cannot wedge the dock off-screen.
    expect(clampDockWidth(Number.NaN)).toBe(CHAT_DOCK_WIDTH);
  });

  it('falls back to the default when nothing is stored, and clamps what is', () => {
    expect(readDockWidth()).toBe(CHAT_DOCK_WIDTH);
    localStorage.setItem(WIDTH_KEY, '480');
    expect(readDockWidth()).toBe(480);
    localStorage.setItem(WIDTH_KEY, '40');
    expect(readDockWidth()).toBe(CHAT_DOCK_MIN_WIDTH);
    localStorage.setItem(WIDTH_KEY, 'not a number');
    expect(readDockWidth()).toBe(CHAT_DOCK_WIDTH);
    // A width saved on a big display is re-clamped to the window it opens in.
    localStorage.setItem(WIDTH_KEY, '900');
    setViewport(1200);
    expect(readDockWidth()).toBe(600);
  });

  it('opens at the persisted width', () => {
    localStorage.setItem(WIDTH_KEY, '512');
    render();
    expect(panel().style.width).toBe('512px');
  });

  it('widens as the grab edge is dragged left, and persists on release', () => {
    render();
    const edge = container.querySelector('[role="separator"]') as HTMLElement;
    expect(panel().style.width).toBe(`${CHAT_DOCK_WIDTH}px`);

    act(() => { edge.dispatchEvent(pointer('pointerdown', 900)); });
    // Dragging LEFT (a smaller clientX) makes the right-hand dock wider.
    act(() => { edge.dispatchEvent(pointer('pointermove', 840)); });
    expect(panel().style.width).toBe(`${CHAT_DOCK_WIDTH + 60}px`);

    // Live, before release — nothing is committed to storage mid-gesture.
    expect(localStorage.getItem(WIDTH_KEY)).toBeNull();

    act(() => { edge.dispatchEvent(pointer('pointerup', 840)); });
    expect(localStorage.getItem(WIDTH_KEY)).toBe(String(CHAT_DOCK_WIDTH + 60));
  });

  it('resists dragging past either end of the range (rubber band) while the pointer holds it', () => {
    render();
    const edge = container.querySelector('[role="separator"]') as HTMLElement;
    act(() => { edge.dispatchEvent(pointer('pointerdown', 900)); });
    act(() => { edge.dispatchEvent(pointer('pointermove', -2000)); });
    const over = parseFloat(panel().style.width);
    // Motion rule 10: past the end it gives a little, never as far as the pointer went.
    expect(over).toBeGreaterThan(CHAT_DOCK_MAX_CEILING);
    expect(over).toBeLessThan(CHAT_DOCK_MAX_CEILING + 160);
    act(() => { edge.dispatchEvent(pointer('pointermove', 1600)); });
    const under = parseFloat(panel().style.width);
    expect(under).toBeLessThan(CHAT_DOCK_MIN_WIDTH);
    expect(under).toBeGreaterThanOrEqual(CHAT_DOCK_MIN_WIDTH - 160);
    act(() => { edge.dispatchEvent(pointer('pointerup', 1600)); });
  });

  // The release spring, with Reduce Motion OFF and a hand-driven requestAnimationFrame.
  describe('release spring (Reduce Motion off)', () => {
    let frames: Array<(t: number) => void>;
    let now: number;
    beforeEach(() => {
      localStorage.setItem('permagent-reduce-motion', 'false');
      frames = []; now = 0;
      vi.stubGlobal('requestAnimationFrame', (cb: (t: number) => void) => { frames.push(cb); return frames.length; });
      vi.stubGlobal('cancelAnimationFrame', () => {});
    });
    afterEach(() => { vi.unstubAllGlobals(); });
    const frame = () => act(() => { const cbs = frames; frames = []; now += 16; cbs.forEach(cb => cb(now)); });
    const run = (n: number) => { for (let i = 0; i < n; i += 1) frame(); };
    const at = (type: string, x: number, t: number) => {
      const e = pointer(type, x);
      Object.defineProperty(e, 'timeStamp', { value: t });
      return e;
    };
    function dragBelowMinAndRelease() {
      const edge = container.querySelector('[role="separator"]') as HTMLElement;
      act(() => { edge.dispatchEvent(at('pointerdown', 900, 0)); });
      act(() => { edge.dispatchEvent(at('pointermove', 1500, 100)); });
      act(() => { edge.dispatchEvent(at('pointermove', 1700, 116)); });
      act(() => { edge.dispatchEvent(at('pointerup', 1700, 120)); });
    }

    it('springs from the dragged-out width back to the minimum over several frames and then persists it', () => {
      render(); run(3);
      dragBelowMinAndRelease();
      const start = parseFloat(panel().style.width);
      expect(start).toBeLessThan(CHAT_DOCK_MIN_WIDTH);
      expect(start).toBeGreaterThanOrEqual(CHAT_DOCK_MIN_WIDTH - 160);
      expect(localStorage.getItem(WIDTH_KEY)).toBeNull();           // not committed mid-flight
      run(2);
      const mid = parseFloat(panel().style.width);
      expect(mid).not.toBe(start);                                    // it is moving, not snapped
      // It carries the release velocity (outward first), then comes back.
      run(40);
      expect(Math.abs(parseFloat(panel().style.width) - CHAT_DOCK_MIN_WIDTH)).toBeLessThan(Math.abs(start - CHAT_DOCK_MIN_WIDTH));
      run(240);
      expect(panel().style.width).toBe(`${CHAT_DOCK_MIN_WIDTH}px`);
      expect(localStorage.getItem(WIDTH_KEY)).toBe(String(CHAT_DOCK_MIN_WIDTH));
    });

    it('a fling never carries the dock further under the minimum than the rubber band allows', () => {
      render(); run(3);
      const edge = container.querySelector('[role="separator"]') as HTMLElement;
      act(() => { edge.dispatchEvent(at('pointerdown', 900, 0)); });
      act(() => { edge.dispatchEvent(at('pointermove', 1100, 8)); });
      act(() => { edge.dispatchEvent(at('pointermove', 1300, 9)); });  // 200 px in 1 ms
      act(() => { edge.dispatchEvent(at('pointerup', 1300, 10)); });
      let lowest = Infinity;
      for (let i = 0; i < 120; i += 1) { frame(); lowest = Math.min(lowest, parseFloat(panel().style.width)); }
      expect(lowest).toBeGreaterThanOrEqual(CHAT_DOCK_MIN_WIDTH - 160);
      expect(panel().style.width).toBe(`${CHAT_DOCK_MIN_WIDTH}px`);
    });

    it('the spring survives the resize edge unmounting (window drops under 1200 px mid-flight): it still lands inside the range and persists', () => {
      render(); run(3);
      dragBelowMinAndRelease();
      run(2);
      act(() => { setViewport(1100); window.dispatchEvent(new Event('resize')); });
      run(240);
      act(() => { setViewport(2560); window.dispatchEvent(new Event('resize')); });
      run(3);
      expect(parseFloat(panel().style.width)).toBeGreaterThanOrEqual(CHAT_DOCK_MIN_WIDTH);
      expect(localStorage.getItem(WIDTH_KEY)).toBe(String(CHAT_DOCK_MIN_WIDTH));
      expect(dockBox().style.transition).not.toBe('none');
    });

    it('the pointer still down when the window narrows (the edge unmounts): the gesture is finished, not stranded', () => {
      render(); run(3);
      const edge = container.querySelector('[role="separator"]') as HTMLElement;
      act(() => { edge.dispatchEvent(at('pointerdown', 900, 0)); });
      act(() => { edge.dispatchEvent(at('pointermove', 1700, 100)); });   // dragged under the minimum
      expect(parseFloat(panel().style.width)).toBeLessThan(CHAT_DOCK_MIN_WIDTH);
      act(() => { setViewport(1100); window.dispatchEvent(new Event('resize')); });
      run(240);
      act(() => { setViewport(2560); window.dispatchEvent(new Event('resize')); });
      run(3);
      expect(parseFloat(panel().style.width)).toBeGreaterThanOrEqual(CHAT_DOCK_MIN_WIDTH);
      expect(localStorage.getItem(WIDTH_KEY)).toBe(String(CHAT_DOCK_MIN_WIDTH));
      expect(dockBox().style.transition).not.toBe('none');
    });

    it('closing the dock mid-spring still ends in a clamped, persisted width', () => {
      render(); run(3);
      dragBelowMinAndRelease();
      run(2);
      storeState.chatDockOpen = false;
      act(() => { root.render(<ChatDock />); });
      run(240);
      storeState.chatDockOpen = true;
      act(() => { root.render(<ChatDock />); });
      run(10);
      expect(parseFloat(panel().style.width)).toBeGreaterThanOrEqual(CHAT_DOCK_MIN_WIDTH);
      expect(localStorage.getItem(WIDTH_KEY)).toBe(String(CHAT_DOCK_MIN_WIDTH));
    });
  });

  it('follows the window: shrinking it clamps the dock, growing it back restores the preference', () => {
    localStorage.setItem(WIDTH_KEY, '900');
    render();
    const edge = container.querySelector('[role="separator"]') as HTMLElement;
    expect(panel().style.width).toBe('900px');
    expect(edge.getAttribute('aria-valuemax')).toBe(String(CHAT_DOCK_MAX_CEILING));

    act(() => { setViewport(1200); window.dispatchEvent(new Event('resize')); });
    expect(panel().style.width).toBe('600px');
    expect(edge.getAttribute('aria-valuemax')).toBe('600');
    // The remembered preference is not overwritten by a transient window size.
    expect(localStorage.getItem(WIDTH_KEY)).toBe('900');

    act(() => { setViewport(2560); window.dispatchEvent(new Event('resize')); });
    expect(panel().style.width).toBe('900px');
  });

  it('double-click on the edge toggles between the default and the wide preset', () => {
    render();
    const edge = container.querySelector('[role="separator"]') as HTMLElement;
    const dbl = () => act(() => {
      edge.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
    });
    expect(panel().style.width).toBe(`${CHAT_DOCK_WIDTH}px`);
    dbl();
    expect(panel().style.width).toBe(`${CHAT_DOCK_MAX_CEILING}px`);
    expect(localStorage.getItem(WIDTH_KEY)).toBe(String(CHAT_DOCK_MAX_CEILING));
    dbl();
    expect(panel().style.width).toBe(`${CHAT_DOCK_WIDTH}px`);
    expect(localStorage.getItem(WIDTH_KEY)).toBe(String(CHAT_DOCK_WIDTH));
  });

  it('has a findable grab edge: a 12px hit area and a grip that is visible at rest', () => {
    render();
    const edge = container.querySelector('[role="separator"]') as HTMLElement;
    expect(edge.style.width).toBe('12px');
    const grip = edge.querySelector('[data-dock-grip]') as HTMLElement;
    expect(grip.style.background).not.toBe('transparent');
    expect(grip.style.background).not.toBe('');
    const seam = edge.querySelector('[data-dock-seam]') as HTMLElement;
    expect(seam.style.width).toBe('2px');
    expect(seam.style.background).toBe('transparent');
    act(() => { edge.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })); });
    expect(seam.style.background).not.toBe('transparent');
  });

  it('gives keyboard focus its own look, distinct from hover (R2)', () => {
    render();
    const edge = container.querySelector('[role="separator"]') as HTMLElement;
    const seam = edge.querySelector('[data-dock-seam]') as HTMLElement;
    act(() => { edge.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })); });
    const hoverLook = seam.style.background;
    expect(seam.dataset.focusVisible).toBeUndefined();
    act(() => { edge.dispatchEvent(new MouseEvent('mouseout', { bubbles: true })); });
    act(() => { edge.focus(); });
    expect(seam.dataset.focusVisible).toBe('true');
    expect(seam.style.background).not.toBe(hoverLook);
    expect(seam.style.width).toBe('3px');
    act(() => { edge.blur(); });
    expect(seam.dataset.focusVisible).toBeUndefined();
    expect(seam.style.width).toBe('2px');
  });

  it('resizes from the keyboard too — a mouse-only resize is not a resize', () => {
    render();
    const edge = container.querySelector('[role="separator"]') as HTMLElement;
    expect(edge.getAttribute('aria-valuenow')).toBe(String(CHAT_DOCK_WIDTH));
    act(() => {
      edge.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
    });
    expect(Number(panel().style.width.replace('px', ''))).toBeGreaterThan(CHAT_DOCK_WIDTH);
    expect(localStorage.getItem(WIDTH_KEY)).toBe(panel().style.width.replace('px', ''));
  });
});

describe('closing chat while voice is active', () => {
  it('keeps voice on the visible companion and clearly labels ending the last voice surface', () => {
    const exit = vi.fn();
    storeState.voiceConversation = { exit };
    storeState.chatWindowOpen = false;
    act(() => setFloatActive(true));
    render();
    let close = container.querySelector<HTMLButtonElement>('[aria-label="Close chat"]')!;
    expect(close.textContent).toContain('Close');
    expect(close.textContent).not.toContain('end voice');
    act(() => close.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(exit).not.toHaveBeenCalled();

    act(() => setFloatActive(false));
    close = container.querySelector<HTMLButtonElement>('[aria-label="Close chat and end voice"]')!;
    expect(close.textContent).toContain('Close & end voice');
    act(() => close.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(exit).toHaveBeenCalledOnce();
    storeState.voiceConversation = null;
  });
});

/**
 * The propagation proof.
 *
 * The dock's width is deliberately NOT published to the store, and the native
 * webview follows it anyway, because the dock is a flex sibling of <main>
 * (App.tsx) — widening it narrows <main>, which narrows the browser pane's
 * container, which fires the ResizeObserver that Browser.tsx hangs on that
 * container. So the contract to hold is a NEGATIVE one plus a positive one:
 * syncBounds must take no dock-width term (subtracting one would shrink the
 * webview by a second dock width — the comment at Browser.tsx says exactly
 * this), and it must observe the container it measures.
 */
describe('a resized dock reaches the native webview', () => {
  // `import.meta.url` is an http URL under the jsdom environment, so the
  // project root is the anchor here.
  const src = (rel: string) => readFileSync(resolve(process.cwd(), 'src', rel), 'utf8');
  const browser = src('components/browser/Browser.tsx');

  it('does not take the dock width as an input to the bounds', () => {
    expect(browser).not.toMatch(/CHAT_DOCK_WIDTH|chatDockWidth/);
  });

  it('measures the container and re-measures whenever the container resizes', () => {
    expect(browser).toMatch(/const rect = containerRef\.current\.getBoundingClientRect\(\)/);
    expect(browser).toMatch(/new ResizeObserver\(\(\) => syncBounds\(\)\)/);
    expect(browser).toMatch(/observer\.observe\(containerRef\.current\)/);
  });

  it('sets the width on the element that is the flex sibling of <main>', () => {
    // The width lives in an inline style on the dock's outer box, so the flex
    // row re-lays-out on every change — which is the whole mechanism above.
    // The inner panel carries the same width so the transcript inside it never
    // reflows while the outer one animates.
    render();
    expect(dockBox().style.width).toBe(`${CHAT_DOCK_WIDTH}px`);
    expect(panel().style.width).toBe(`${CHAT_DOCK_WIDTH}px`);
    const app = src('App.tsx');
    expect(app).toMatch(/<main[\s\S]{0,400}<\/main>\s*\n\s*<ChatLauncher \/>\s*\n\s*<ChatDock \/>/);
  });
});

describe('closing the dock with voice running while another chat surface is open', () => {
  const closeButton = (label: string) => container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
  afterEach(() => { storeState.voiceConversation = null; storeState.chatWindowOpen = false; });

  it('ends a FAULTED voice session (label says so) even though the chat window is open', () => {
    const exit = vi.fn();
    storeState.chatWindowOpen = true;
    storeState.voiceConversation = { state: 'error', exit };
    root = createRoot(container);
    act(() => root.render(<ChatDock />));
    const btn = closeButton('Close chat and end voice');
    expect(btn, 'label must announce that voice ends').toBeTruthy();
    act(() => btn!.click());
    expect(exit).toHaveBeenCalledTimes(1);
  });

  it('leaves a HEALTHY session running when the chat window is the other surface', () => {
    const exit = vi.fn();
    storeState.chatWindowOpen = true;
    storeState.voiceConversation = { state: 'ready', exit };
    root = createRoot(container);
    act(() => root.render(<ChatDock />));
    const btn = closeButton('Close chat');
    expect(btn).toBeTruthy();
    act(() => btn!.click());
    expect(exit).not.toHaveBeenCalled();
  });
});
