/** @vitest-environment jsdom */
/** The in-app orb shows exactly when voice is live and no other surface shows a voice control. */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { useRef } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useCommandCenter } from '../../lib/store';
import { setFloatActive } from '../../lib/floatHenryState';
import { useVoiceSurface } from '../../lib/voiceSurfaces';
import { VoicePresence } from './VoicePresence';

vi.mock('../chat/ChatView', () => ({ ChatView: () => { const ref = useRef<HTMLDivElement>(null); useVoiceSurface(ref); return <div ref={ref} />; } }));
vi.mock('../../lib/chatWindow', () => ({ createChatWindow: vi.fn() }));
vi.mock('../../lib/speakReplies', () => ({ useSpeakReplies: () => false, setSpeakReplies: vi.fn() }));
import { ChatDock } from '../chat/ChatDock';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
const orb = () => container.querySelector('.voice-presence-orb');
const engine = (state: string, handsFree: boolean) => ({ state, handsFree, error: null, setHandsFree: async () => undefined, deactivate: () => undefined });
const set = (patch: Record<string, unknown>) => act(() => { useCommandCenter.setState(patch as never); });

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  useCommandCenter.setState({
    agentName: 'Henry', voiceEngine: null, voiceConversation: null, voicePresence: { phase: 'world_seated' },
    worldConversationActive: false, chatDockOpen: false, chatWindowOpen: false,
  } as never);
});
afterEach(() => {
  act(() => { setFloatActive(false); root.unmount(); });
  container.remove();
  useCommandCenter.setState({ voiceEngine: null, chatDockOpen: false, chatWindowOpen: false, voiceConversation: null } as never);
});

describe('voice presence orb vs other voice controls', () => {
  it('(a) tap-to-talk from the open dock: the composer mic is the control, no orb', async () => {
    act(() => root.render(<><ChatDock /><VoicePresence /></>));
    set({ chatDockOpen: true });
    set({ voiceEngine: engine('ready', false) });
    expect(orb()).toBeNull();
    set({ chatDockOpen: false });
    await act(async () => { await new Promise(r => setTimeout(r, 800)); }); // close animation
    expect(orb()).not.toBeNull(); // dock gone, voice still armed
  });
  it('(b) chat popped out, hands-free: only the chat window shows its orb', () => {
    act(() => root.render(<VoicePresence />));
    set({ voiceEngine: engine('recording', true), voiceConversation: { state: 'listening' }, chatWindowOpen: true });
    expect(orb()).toBeNull();
    set({ chatWindowOpen: false });
    expect(orb()).not.toBeNull();
  });
  it('(c) a workspace chat panel with the dock closed has its own orb: none here', () => {
    function Panel() { const ref = useRef<HTMLDivElement>(null); useVoiceSurface(ref); return <div ref={ref} />; }
    act(() => root.render(<><Panel /><VoicePresence /></>));
    set({ voiceEngine: engine('recording', true) });
    expect(orb()).toBeNull();
    act(() => root.render(<VoicePresence />)); // panel gone
    expect(orb()).not.toBeNull();
  });
  it('(d) World open, owner not seated, dock closed, widget hidden: the orb is the control', () => {
    act(() => root.render(<VoicePresence />));
    set({ voiceEngine: engine('recording', true) });
    expect(orb()).not.toBeNull();
    expect(orb()!.getAttribute('aria-label')).toMatch(/Tap to end/);
    act(() => setFloatActive(true)); // widget up: its own mic button
    expect(orb()).toBeNull();
    act(() => setFloatActive(false));
    set({ worldConversationActive: true }); // seated at the table
    expect(orb()).toBeNull();
  });
  it('a stuck "returning" phase (its timer cancelled by an unmount) never hides the only control', () => {
    act(() => root.render(<VoicePresence />));
    set({ voiceEngine: engine('recording', true), voicePresence: { phase: 'returning' } });
    expect(orb()).not.toBeNull();
  });
});
