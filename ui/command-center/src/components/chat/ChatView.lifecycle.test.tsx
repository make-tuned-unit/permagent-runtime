/** @vitest-environment jsdom */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  ensureSession: vi.fn(),
  loadSessionMessages: vi.fn(),
  connectSession: vi.fn(),
  disconnectSession: vi.fn(),
  setAgentName: vi.fn(),
  getIdentity: vi.fn(),
  loadProviders: vi.fn(),
  loadSessions: vi.fn(),
  switchToSession: vi.fn(),
  selectionEpoch: 0,
}));

vi.mock('../../lib/store', () => {
  const state = {
    ensureSession: mocks.ensureSession,
    loadSessionMessages: mocks.loadSessionMessages,
    connectSession: mocks.connectSession,
    disconnectSession: mocks.disconnectSession,
    setAgentName: mocks.setAgentName,
    loadProviders: mocks.loadProviders,
    providers: [],
    providersError: false,
    currentModel: null,
    configRev: 0,
    chatMessages: [],
    chatHistoryLoaded: true,
    isStreaming: false,
    sessionLoadError: null,
    daemonAuthError: null,
    voiceConversation: null,
    identityRev: 0,
    agentName: 'Henry',
    sessions: [],
    loadSessions: mocks.loadSessions,
    switchToSession: mocks.switchToSession,
    chatSessionId: null,
    getChatSessionSelectionEpoch: () => mocks.selectionEpoch,
  };
  const useCommandCenter = Object.assign(
    (selector: (value: typeof state) => unknown) => selector(state),
    { getState: () => state },
  );
  return { useCommandCenter };
});
vi.mock('../../lib/api', () => ({
  api: { getIdentity: mocks.getIdentity, createSession: vi.fn() },
}));
vi.mock('./MessageList', () => ({ MessageList: () => null }));
vi.mock('./ChatInput', () => ({ ChatInput: () => null }));
vi.mock('./SkillPromptBanner', () => ({ SkillPromptBanner: () => null }));
vi.mock('./RoleRoutingPrompt', () => ({ RoleRoutingPrompt: () => null }));
vi.mock('./ModelPicker', () => ({ ModelPicker: () => null }));
vi.mock('./ChatPendingDecisions', () => ({ ChatPendingDecisions: () => null }));

import { ChatView } from './ChatView';
import { useCommandCenter } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

beforeEach(() => {
  Object.values(mocks).filter((value): value is ReturnType<typeof vi.fn> => typeof value === 'function')
    .forEach(mock => mock.mockReset());
  mocks.selectionEpoch = 0;
  mocks.getIdentity.mockRejectedValue(new Error('offline'));
  mocks.loadProviders.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

it('does not load history or open SSE after unmount while session creation is pending', async () => {
  const pendingSession = deferred<string>();
  mocks.ensureSession.mockReturnValue(pendingSession.promise);

  await act(async () => root.render(<ChatView />));
  act(() => root.unmount());
  await act(async () => pendingSession.resolve('session-1'));

  expect(mocks.disconnectSession).toHaveBeenCalledTimes(1);
  expect(mocks.loadSessionMessages).not.toHaveBeenCalled();
  expect(mocks.connectSession).not.toHaveBeenCalled();
});

it('does not load or connect a stale resolver result after selection changes to B', async () => {
  const pendingSession = deferred<string>();
  mocks.ensureSession.mockReturnValue(pendingSession.promise);
  await act(async () => root.render(<ChatView />));
  useCommandCenter.getState().chatSessionId = 'session-B';
  await act(async () => pendingSession.resolve('session-A'));
  expect(mocks.loadSessionMessages).not.toHaveBeenCalled();
  expect(mocks.connectSession).not.toHaveBeenCalled();
});

it('does not connect A when selection changes to B during history loading', async () => {
  const pendingSession = deferred<string>();
  const pendingHistory = deferred<void>();
  mocks.ensureSession.mockReturnValue(pendingSession.promise);
  mocks.loadSessionMessages.mockReturnValue(pendingHistory.promise);
  await act(async () => root.render(<ChatView />));
  useCommandCenter.getState().chatSessionId = 'session-A';
  await act(async () => pendingSession.resolve('session-A'));
  expect(mocks.loadSessionMessages).toHaveBeenCalledWith('session-A');
  useCommandCenter.getState().chatSessionId = 'session-B';
  await act(async () => pendingHistory.resolve());
  expect(mocks.connectSession).not.toHaveBeenCalled();
});

it('does not repeat B history loading or connection after a pending mount resolver returns B', async () => {
  const pendingSession = deferred<string>();
  mocks.ensureSession.mockReturnValue(pendingSession.promise);
  await act(async () => root.render(<ChatView />));
  // Model the explicit session picker completing its own load/connect while
  // the mount-time resolver is still pending.
  mocks.selectionEpoch += 1;
  useCommandCenter.getState().chatSessionId = 'session-B';
  mocks.loadSessionMessages('session-B');
  mocks.connectSession('session-B');
  await act(async () => pendingSession.resolve('session-B'));
  expect(mocks.loadSessionMessages).toHaveBeenCalledTimes(1);
  expect(mocks.loadSessionMessages).toHaveBeenCalledWith('session-B');
  expect(mocks.connectSession).toHaveBeenCalledTimes(1);
  expect(mocks.connectSession).toHaveBeenCalledWith('session-B');
});

it('renders the shared session picker in the docked chat header', async () => {
  mocks.ensureSession.mockResolvedValue(undefined);

  await act(async () => root.render(<ChatView />));

  expect(container.querySelector('[data-testid="session-picker"]')).not.toBeNull();
  expect(container.querySelector('[aria-label="Choose chat session"]')?.textContent).toContain('Henry');
});
