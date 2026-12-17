/** @vitest-environment jsdom */
/** A live microphone always has a visible control: widget, dock orb, World, or the in-app orb. */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { useCommandCenter } from '../../lib/store';
import { setFloatActive, setWorldPanelOpen } from '../../lib/floatHenryState';
import { VoicePresence } from './VoicePresence';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
const orb = () => container.querySelector('.voice-presence-orb');
const live = () => act(() => {
  useCommandCenter.setState({
    voiceEngine: { handsFree: true, state: 'recording', setHandsFree: async () => undefined, deactivate: () => undefined },
    voicePresence: { phase: 'world_seated' }, worldConversationActive: false, voiceConversation: null, chatDockOpen: false,
  } as never);
});
const world = Symbol('world');

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root.render(<VoicePresence />));
});
afterEach(() => {
  act(() => { setFloatActive(false); setWorldPanelOpen(world, false); useCommandCenter.setState({ voiceEngine: null } as never); });
  act(() => root.unmount());
  container.remove();
});

describe('live voice with the avatar widget closed', () => {
  it('shows the in-app orb once the widget is closed, so voice can still be ended', () => {
    act(() => setFloatActive(true)); // voice started from the widget's mic
    live();
    expect(orb()).toBeNull(); // the widget's own mic button is the control
    act(() => setFloatActive(false)); // owner presses X
    expect(orb()).not.toBeNull();
    expect(orb()!.getAttribute('aria-label')).toMatch(/Tap to end/);
  });
  it('stays out of the way when World or the dock already shows voice', () => {
    live();
    expect(orb()).not.toBeNull();
    act(() => setWorldPanelOpen(world, true));
    expect(orb()).toBeNull();
    act(() => setWorldPanelOpen(world, false));
    act(() => useCommandCenter.setState({ voiceConversation: {}, chatDockOpen: true, chatWindowOpen: false } as never));
    expect(orb()).toBeNull();
  });
});
