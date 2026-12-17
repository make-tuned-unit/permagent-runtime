/** @vitest-environment jsdom */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { VoicePresence } from './VoicePresence';
import { useCommandCenter } from '../../lib/store';
import { setWorldPanelOpen } from '../../lib/floatHenryState';

const worldTok = Symbol('world');

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement, root: Root;
const controls = { setHandsFree: vi.fn(async () => {}), deactivate: vi.fn(), interrupt: vi.fn() };
const setEngine = (state: string) => useCommandCenter.setState({ voiceEngine: { state, handsFree: true, error: null, ...controls } as never });
const presence = (e: Parameters<ReturnType<typeof useCommandCenter.getState>['dispatchVoicePresence']>[0]) =>
  act(() => { useCommandCenter.getState().dispatchVoicePresence(e); });
const goAway = () => { act(() => setWorldPanelOpen(worldTok, false)); presence({ type: 'depart', direction: 'right', fadeOnly: false, now: 1 }); presence({ type: 'departed' }); };

beforeEach(() => {
  Object.values(controls).forEach(fn => fn.mockClear());
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
  act(() => { setWorldPanelOpen(worldTok, true); root.render(<VoicePresence />); }); // seated in World
});
afterEach(() => {
  act(() => { root.unmount(); setWorldPanelOpen(worldTok, false); }); host.remove();
  useCommandCenter.setState({ voiceEngine: null, voiceConversation: null, worldConversationActive: false, chatDockOpen: false });
  useCommandCenter.getState().dispatchVoicePresence({ type: 'reset' });
});

it('shows while voice is live and Henry is away; switching tabs never ends voice, tap does', () => {
  act(() => setEngine('playing'));
  expect(host.querySelector('button')).toBeNull();
  goAway();
  const orb = host.querySelector('button')!;
  expect(orb.getAttribute('aria-label')).toContain('Speaking');
  // Tab round trip is presence only: the engine is never deactivated.
  presence({ type: 'return', now: 2 }); presence({ type: 'returned' }); goAway();
  expect(controls.deactivate).not.toHaveBeenCalled();
  act(() => { host.querySelector('button')!.click(); });
  expect(controls.deactivate).toHaveBeenCalledTimes(1);
});

it('is hidden while the dock orb is showing', () => {
  act(() => setEngine('ready'));
  goAway();
  expect(host.querySelector('button')).not.toBeNull();
  act(() => useCommandCenter.setState({ voiceConversation: {} as never, chatDockOpen: true }));
  expect(host.querySelector('button')).toBeNull();
});
