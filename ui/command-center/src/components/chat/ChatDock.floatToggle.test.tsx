/** @vitest-environment jsdom */
/** The dock header's open/close control for Henry's floating avatar. */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { getFloatOpen, setFloatOpen } from '../../lib/floatHenry';
import { setWorldPanelOpen } from '../../lib/floatHenryState';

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
vi.mock('../../lib/speakReplies', () => ({ useSpeakReplies: () => false, setSpeakReplies: vi.fn() }));
vi.mock('../../lib/store', () => ({
  useCommandCenter: Object.assign(
    (sel: (s: typeof storeState) => unknown) => sel(storeState),
    { getState: () => storeState },
  ),
}));

import { ChatDock } from './ChatDock';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const control = (label: string) => container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);

beforeEach(() => {
  localStorage.clear();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root.render(<ChatDock />));
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  localStorage.clear();
});

describe('chat dock Henry toggle', () => {
  it('starts closed with one constant label and aria-pressed=false', () => {
    const b = control('Henry on desktop')!;
    expect(b).toBeTruthy();
    expect(b.getAttribute('aria-pressed')).toBe('false');
    expect(getFloatOpen()).toBe(false);
  });

  it('opens and closes the avatar on click, flipping label and pressed state', () => {
    act(() => control('Henry on desktop')!.click());
    expect(getFloatOpen()).toBe(true);
    const hide = control('Henry on desktop')!;
    expect(hide.getAttribute('aria-pressed')).toBe('true');
    act(() => hide.click());
    expect(getFloatOpen()).toBe(false);
    expect(control('Henry on desktop')!.getAttribute('aria-pressed')).toBe('false');
  });

  it('keeps the name constant and puts the state in the tooltip', () => {
    const b = control('Henry on desktop')!;
    act(() => b.focus());
    expect(document.body.textContent).toContain('Show Henry on your desktop');
    act(() => b.blur());
    act(() => b.click());
    act(() => control('Henry on desktop')!.focus());
    expect(document.body.textContent).toContain('Hide Henry');
    expect(container.querySelector('button[aria-label^="Hide"],button[aria-label^="Show"]')).toBeNull();
  });

  it('is a real button, reachable by keyboard focus', () => {
    const b = control('Henry on desktop')!;
    expect(b.tagName).toBe('BUTTON');
    expect(b.tabIndex).toBeGreaterThanOrEqual(0);
    b.focus();
    expect(document.activeElement).toBe(b);
  });

  it('follows a change made elsewhere (World header, Settings, the widget)', () => {
    act(() => setFloatOpen(true));
    expect(control('Henry on desktop')!.getAttribute('aria-pressed')).toBe('true');
  });

  it('keeps the pressed state as the owner\'s choice while World hides the avatar', () => {
    act(() => setFloatOpen(true));
    const token = Symbol('world');
    act(() => setWorldPanelOpen(token, true));
    const b = control('Henry on desktop')!;
    expect(b.getAttribute('aria-pressed')).toBe('true');
    act(() => { b.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })); b.focus(); });
    expect(document.body.textContent).toContain('Henry is in World right now');
    act(() => setWorldPanelOpen(token, false));
  });
});
