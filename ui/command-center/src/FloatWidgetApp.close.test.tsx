/** @vitest-environment jsdom */
/** The widget's own bar: chat, close, mic. Close asks the main window to hide it. */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { consumeFloatChat, consumeFloatClose, consumeVoiceStart } from './lib/voiceHandoff';

vi.mock('@react-three/fiber', () => ({ Canvas: () => null, useThree: () => ({ advance: () => undefined }) }));
vi.mock('@react-three/drei', () => ({ useGLTF: () => ({ scene: {} }) }));
vi.mock('./components/world/forum/forumGltf', () => ({ extendForumLoader: () => undefined }));
vi.mock('./components/world/forum/heroRobot', () => ({
  agentKitUrl: () => 'x', buildHeroRobot: () => ({}), disposeHeroRobot: () => undefined, heroProportions: () => 1, setHeroEyeMaterial: () => undefined,
}));
vi.mock('./styles/useTheme', () => ({ useTheme: () => ({ reduceMotion: true, colors: { text: '#fff' } }) }));
vi.mock('./components/common/Glass', () => ({ Glass: ({ children }: { children: unknown }) => <div>{children as never}</div> }));

import FloatWidgetApp from './FloatWidgetApp';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  localStorage.clear();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root.render(<FloatWidgetApp />));
});
afterEach(() => { act(() => root.unmount()); container.remove(); localStorage.clear(); });

describe('floating widget bar', () => {
  it('has chat, close and mic, and no pin', () => {
    const labels = [...container.querySelectorAll('button')].map(b => b.getAttribute('aria-label'));
    expect(labels).toEqual(['Open the conversation in Permagent', 'Close the floating avatar', 'Start voice']);
    expect(container.innerHTML).not.toMatch(/[Pp]in /);
  });
  it('close sends a close request, once, and nothing else', () => {
    act(() => container.querySelector<HTMLButtonElement>('[aria-label="Close the floating avatar"]')!.click());
    expect(consumeFloatClose()).toBe(true);
    expect(consumeFloatClose()).toBe(false);
    expect(consumeFloatChat()).toBe(false);
    expect(consumeVoiceStart()).toBe(false);
  });
  it('stays invisible until the first frame, then falls back to the silhouette so it is never empty', () => {
    vi.useFakeTimers();
    try {
      act(() => root.unmount());
      root = createRoot(container);
      act(() => root.render(<FloatWidgetApp />));
      const el = () => container.querySelector('.float-root')!;
      expect(el().getAttribute('data-revealed')).toBe('false');
      act(() => { vi.advanceTimersByTime(3100); });
      expect(el().getAttribute('data-revealed')).toBe('true');
    } finally { vi.useRealTimers(); }
  });
});
