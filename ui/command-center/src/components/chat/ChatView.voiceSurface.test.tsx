/**
 * @vitest-environment jsdom
 *
 * The real ChatView registers as a voice surface, and only while it has a real
 * layout box (a hidden workspace tab shows no controls). No ChatView mock.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  ensureSession: vi.fn(), loadSessionMessages: vi.fn(), connectSession: vi.fn(), disconnectSession: vi.fn(),
  setAgentName: vi.fn(), getIdentity: vi.fn(), loadProviders: vi.fn(),
}));
vi.mock('../../lib/store', () => {
  const state = {
    ensureSession: mocks.ensureSession, loadSessionMessages: mocks.loadSessionMessages, connectSession: mocks.connectSession,
    disconnectSession: mocks.disconnectSession, setAgentName: mocks.setAgentName, loadProviders: mocks.loadProviders,
    providers: [], providersError: false, currentModel: null, configRev: 0, chatMessages: [], chatHistoryLoaded: true,
    isStreaming: false, sessionLoadError: null, daemonAuthError: null, identityRev: 0, agentName: 'Henry', sessions: [],
    chatSessionId: null, pendingChatFiles: null, takeChatFiles: () => null, getChatSessionSelectionEpoch: () => 0,
    voiceConversation: null, chatWindowOpen: false,
  };
  const useCommandCenter = Object.assign((selector: (value: typeof state) => unknown) => selector(state), { getState: () => state });
  return { useCommandCenter };
});
vi.mock('../../lib/api', () => ({ api: { getIdentity: mocks.getIdentity, createSession: vi.fn() } }));
vi.mock('./MessageList', () => ({ MessageList: () => null }));
vi.mock('./ChatInput', () => ({ ChatInput: () => null }));
vi.mock('./SkillPromptBanner', () => ({ SkillPromptBanner: () => null }));
vi.mock('./RoleRoutingPrompt', () => ({ RoleRoutingPrompt: () => null }));
vi.mock('./ModelPicker', () => ({ ModelPicker: () => null }));
vi.mock('./SessionPicker', () => ({ SessionPicker: () => null }));
vi.mock('./DiscussNotice', () => ({ DiscussNotice: () => null }));

type Obs = { cb: ResizeObserverCallback; els: Set<Element> };
const observers = new Set<Obs>();
class FakeRO {
  o: Obs;
  constructor(cb: ResizeObserverCallback) { this.o = { cb, els: new Set() }; observers.add(this.o); }
  observe(el: Element) { this.o.els.add(el); }
  unobserve(el: Element) { this.o.els.delete(el); }
  disconnect() { this.o.els.clear(); observers.delete(this.o); }
}
const resize = (w: number, h: number) => act(() => {
  for (const o of observers) if (o.els.size) o.cb([{ contentRect: { width: w, height: h } } as unknown as ResizeObserverEntry], {} as ResizeObserver);
});

import { ChatView } from './ChatView';
import { hasVoiceSurface } from '../../lib/voiceSurfaces';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('ResizeObserver', FakeRO);
  mocks.getIdentity.mockRejectedValue(new Error('offline'));
  mocks.loadProviders.mockResolvedValue(undefined);
  mocks.ensureSession.mockResolvedValue(null);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

it('registers only while the real ChatView has a layout box, and releases on hide and unmount', () => {
  act(() => { root.render(<ChatView />); });
  expect(hasVoiceSurface()).toBe(false); // mounted but no box yet (hidden tab)
  resize(480, 700);
  expect(hasVoiceSurface()).toBe(true);
  resize(0, 0); // its workspace tab is hidden
  expect(hasVoiceSurface()).toBe(false);
  resize(480, 700);
  expect(hasVoiceSurface()).toBe(true);
  act(() => root.unmount());
  expect(hasVoiceSurface()).toBe(false);
  root = createRoot(container);
});
