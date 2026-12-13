import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  setModelRoute: vi.fn(),
  sendReply: vi.fn(),
  getConfig: vi.fn(),
  getProviders: vi.fn(),
  getSessionChatRoute: vi.fn(),
  uploadAttachments: vi.fn(),
  prepareImage: vi.fn(),
  getSession: vi.fn(),
  resolveCurrentChatSession: vi.fn(),
}));

vi.mock('./api', () => ({
  api: {
    setModelRoute: mocks.setModelRoute,
    sendReply: mocks.sendReply,
    getConfig: mocks.getConfig,
    getProviders: mocks.getProviders,
    getSessionChatRoute: mocks.getSessionChatRoute,
    uploadAttachments: mocks.uploadAttachments,
    getSession: mocks.getSession,
  },
  apiFetch: vi.fn(),
  extractText: vi.fn(() => ''),
  extractSystemNotice: vi.fn(() => null),
  extractThinking: vi.fn(() => ''),
  hasToolActivity: vi.fn(() => false),
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
}));
vi.mock('./imageIngest', async (orig) => ({
  ...(await orig<typeof import('./imageIngest')>()),
  prepareImageForVision: mocks.prepareImage,
}));
vi.mock('./voiceHomeSession', async (orig) => ({
  ...(await orig<typeof import('./voiceHomeSession')>()),
  resolveCurrentChatSession: mocks.resolveCurrentChatSession,
}));

import { useCommandCenter } from './store';

const realConnectSession = useCommandCenter.getState().connectSession;
const realDisconnectSession = useCommandCenter.getState().disconnectSession;
const realEnsureSession = useCommandCenter.getState().ensureSession;
const realLoadSessionMessages = useCommandCenter.getState().loadSessionMessages;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

const routeA = { provider: 'local', model: 'llama3', source: 'configured', notice: null };

beforeEach(() => {
  vi.clearAllMocks();
  mocks.getConfig.mockResolvedValue({ config: {}, resolved_routes: { chat: routeA } });
  mocks.getProviders.mockResolvedValue([]);
  mocks.sendReply.mockResolvedValue({ request_id: 'r1' });
  mocks.getSessionChatRoute.mockResolvedValue({ ...routeA, supports_image_input: true });
  mocks.uploadAttachments.mockResolvedValue({ attachments: [] });
  mocks.prepareImage.mockResolvedValue({ data: 'prepared', mime_type: 'image/jpeg' });
  mocks.getSession.mockResolvedValue({ id: 'session-B', conversation: [] });
  useCommandCenter.setState({
    chatResolvedRoute: routeA,
    chatSessionId: 'session-1',
    chatMessages: [],
    isStreaming: false,
    _activeRequestId: null,
    _streamingMessageId: null,
    connectSession: realConnectSession,
    disconnectSession: realDisconnectSession,
    loadSessionMessages: realLoadSessionMessages,
    ensureSession: realEnsureSession,
  });
});

it('does not let a stale initial hydration resolver replace a session selected while it waits', async () => {
  const resolvingA = deferred<string>();
  const connect = vi.fn();
  const load = vi.fn(async (_id: string) => {});
  useCommandCenter.setState({ chatSessionId: null, connectSession: connect, disconnectSession: vi.fn(), loadSessionMessages: load });
  mocks.resolveCurrentChatSession.mockReturnValue(resolvingA.promise);

  const hydration = useCommandCenter.getState().ensureSession();
  await useCommandCenter.getState().switchToSession('session-B');
  resolvingA.resolve('session-A');

  await expect(hydration).resolves.toBe('session-B');
  expect(useCommandCenter.getState().chatSessionId).toBe('session-B');
  expect(load).toHaveBeenCalledTimes(1);
  expect(load).toHaveBeenCalledWith('session-B');
  expect(connect).toHaveBeenCalledTimes(1);
  expect(connect).toHaveBeenCalledWith('session-B');
});

it('shares one same-session initial resolver between mount hydration and the first send', async () => {
  const resolvingA = deferred<string>();
  const connect = vi.fn();
  useCommandCenter.setState({ chatSessionId: null, connectSession: connect });
  mocks.resolveCurrentChatSession.mockReturnValue(resolvingA.promise);

  const hydration = useCommandCenter.getState().ensureSession();
  const sending = useCommandCenter.getState().sendMessage('first message');
  // This test replaces the production shared resolver with a mock; both store
  // callers await the same deferred identity, while the real resolver test
  // covers its single in-flight network request.
  expect(mocks.resolveCurrentChatSession).toHaveBeenCalledTimes(2);
  resolvingA.resolve('session-A');

  await expect(hydration).resolves.toBe('session-A');
  await expect(sending).resolves.toBe(true);
  expect(useCommandCenter.getState().chatSessionId).toBe('session-A');
  expect(mocks.sendReply).toHaveBeenCalledOnce();
  expect(connect).toHaveBeenCalledWith('session-A');
});

describe('chat route choice serialization', () => {
  it('returns to A when both newer choices B and C are refused', async () => {
    const b = deferred<void>();
    const c = deferred<void>();
    mocks.setModelRoute.mockReturnValueOnce(b.promise).mockReturnValueOnce(c.promise);

    const chooseB = useCommandCenter.getState().setChatRoute('cloud-b', 'model-b');
    const chooseC = useCommandCenter.getState().setChatRoute('cloud-c', 'model-c');
    expect(useCommandCenter.getState().chatResolvedRoute?.provider).toBe('cloud-c');
    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledTimes(1));
    expect(mocks.setModelRoute).toHaveBeenCalledTimes(1);
    b.reject(new Error('B refused'));
    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledTimes(2));
    expect(mocks.setModelRoute).toHaveBeenCalledTimes(2);
    c.reject(new Error('C refused'));

    await expect(Promise.all([chooseB, chooseC])).resolves.toEqual([false, false]);
    expect(useCommandCenter.getState().chatResolvedRoute).toEqual(routeA);
  });

  it('retains B as accepted if B succeeds before C is refused', async () => {
    const b = deferred<void>();
    const c = deferred<void>();
    mocks.setModelRoute.mockReturnValueOnce(b.promise).mockReturnValueOnce(c.promise);
    mocks.getConfig.mockResolvedValue({ config: {}, resolved_routes: { chat: { ...routeA, provider: 'cloud-b', model: 'model-b' } } });

    const chooseB = useCommandCenter.getState().setChatRoute('cloud-b', 'model-b');
    const chooseC = useCommandCenter.getState().setChatRoute('cloud-c', 'model-c');
    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledTimes(1));
    b.resolve();
    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledTimes(2));
    c.reject(new Error('C refused'));

    await expect(Promise.all([chooseB, chooseC])).resolves.toEqual([true, false]);
    expect(useCommandCenter.getState().chatResolvedRoute).toMatchObject({ provider: 'cloud-b', model: 'model-b' });
  });

  it('adopts the authoritative route from the successful post-write refresh', async () => {
    const phoneRoute = { provider: 'phone-choice', model: 'phone-model', source: 'session_model', notice: null };
    mocks.getConfig.mockResolvedValue({ config: {}, resolved_routes: { chat: phoneRoute } });

    await expect(useCommandCenter.getState().setChatRoute('desktop-choice', 'desktop-model')).resolves.toBe(true);
    expect(useCommandCenter.getState().chatResolvedRoute).toEqual(phoneRoute);
  });

  it('ignores a stale refresh when a newer picker choice is pending', async () => {
    const stale = deferred<{ config: object; resolved_routes: { chat: object } }>();
    const currentRoute = { provider: 'cloud-c', model: 'model-c', source: 'configured', notice: null };
    mocks.getConfig
      .mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce({ config: {}, resolved_routes: { chat: currentRoute } });
    mocks.setModelRoute.mockResolvedValue(undefined);

    const chooseB = useCommandCenter.getState().setChatRoute('cloud-b', 'model-b');
    await vi.waitFor(() => expect(mocks.getConfig).toHaveBeenCalledTimes(1));
    const chooseC = useCommandCenter.getState().setChatRoute('cloud-c', 'model-c');
    stale.resolve({
      config: {},
      resolved_routes: { chat: { provider: 'phone-old', model: 'old-model', source: 'session_model' } },
    });

    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledTimes(2));
    expect(useCommandCenter.getState().chatResolvedRoute).toMatchObject({ provider: 'cloud-c', model: 'model-c' });
    await expect(Promise.all([chooseB, chooseC])).resolves.toEqual([true, true]);
    expect(useCommandCenter.getState().chatResolvedRoute).toEqual(currentRoute);
  });

  it('does not publish an ordinary load that started during the write after its refresh wins', async () => {
    const internalProviders = deferred<unknown[]>();
    const ordinaryProviders = deferred<unknown[]>();
    const acceptedRoute = { provider: 'cloud-b', model: 'model-b', source: 'configured', notice: null };
    mocks.getConfig
      .mockResolvedValueOnce({ config: {}, resolved_routes: { chat: acceptedRoute } })
      .mockResolvedValueOnce({ config: {}, resolved_routes: { chat: routeA } });
    mocks.getProviders
      .mockReturnValueOnce(internalProviders.promise)
      .mockReturnValueOnce(ordinaryProviders.promise);

    const chooseB = useCommandCenter.getState().setChatRoute('cloud-b', 'model-b');
    await vi.waitFor(() => expect(mocks.getProviders).toHaveBeenCalledTimes(1));
    const backgroundLoad = useCommandCenter.getState().loadProviders();
    await vi.waitFor(() => expect(mocks.getProviders).toHaveBeenCalledTimes(2));

    internalProviders.resolve([]);
    await expect(chooseB).resolves.toBe(true);
    expect(useCommandCenter.getState().chatResolvedRoute).toEqual(acceptedRoute);
    ordinaryProviders.resolve([]);
    await backgroundLoad;
    expect(useCommandCenter.getState().chatResolvedRoute).toEqual(acceptedRoute);
  });

  it('aborts a send waiting on a refused cloud route before dispatch', async () => {
    const cloud = deferred<void>();
    mocks.setModelRoute.mockReturnValueOnce(cloud.promise);
    const chooseCloud = useCommandCenter.getState().setChatRoute('anthropic', 'claude-haiku-5-5');
    const sending = useCommandCenter.getState().sendMessage('keep this draft', undefined, { origin: 'typed' });
    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledTimes(1));
    cloud.reject(new Error('cloud route refused'));

    await expect(chooseCloud).resolves.toBe(false);
    await expect(sending).resolves.toMatchObject({ restoreDraft: true });
    expect(mocks.sendReply).not.toHaveBeenCalled();
    expect(useCommandCenter.getState().chatMessages).toEqual([]);
  });

  it('releases the image preparation reservation when a route write is refused', async () => {
    const imageRoute = { provider: 'openai', model: 'gpt-4o', source: 'session_model', supports_image_input: true };
    mocks.getSessionChatRoute.mockResolvedValue(imageRoute);
    useCommandCenter.setState({ chatResolvedRoute: imageRoute });
    let finishPreparation!: (value: { data: string; mime_type: string }) => void;
    mocks.prepareImage.mockReturnValueOnce(new Promise(resolve => { finishPreparation = resolve; }));
    const image = new File(['pixels'], 'screen.png', { type: 'image/png' });
    const sending = useCommandCenter.getState().sendMessage('keep this', [image], { origin: 'typed' });
    await vi.waitFor(() => expect(mocks.prepareImage).toHaveBeenCalledOnce());

    const routeWrite = deferred<void>();
    mocks.setModelRoute.mockReturnValueOnce(routeWrite.promise);
    const choosing = useCommandCenter.getState().setChatRoute('cloud', 'model');
    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledOnce());
    routeWrite.reject(new Error('route refused during image preparation'));
    await expect(choosing).resolves.toBe(false);
    finishPreparation({ data: 'prepared', mime_type: 'image/jpeg' });

    await expect(sending).resolves.toMatchObject({ restoreDraft: true });
    expect(mocks.sendReply).not.toHaveBeenCalled();
    await expect(useCommandCenter.getState().sendMessage('next send')).resolves.toBe(true);
    expect(mocks.sendReply).toHaveBeenCalledOnce();
  });

  it('does not let a no-session send that is creating A mutate a later selection B', async () => {
    let finishEnsure!: (id: string) => void;
    mocks.resolveCurrentChatSession.mockReturnValueOnce(new Promise<string>(resolve => { finishEnsure = resolve; }));
    const connectSession = vi.fn();
    const disconnectSession = vi.fn();
    useCommandCenter.setState({
      chatSessionId: null,
      chatMessages: [],
      connectSession,
      disconnectSession,
    } as never);

    const sending = useCommandCenter.getState().sendMessage('draft for A', undefined, { origin: 'typed' });
    expect(mocks.resolveCurrentChatSession).toHaveBeenCalledOnce();
    await useCommandCenter.getState().switchToSession('session-B');
    const messageForB = { id: 'b-message', role: 'user' as const, content: 'B transcript', timestamp: new Date().toISOString() };
    useCommandCenter.setState({ chatMessages: [messageForB] });
    finishEnsure('session-A');

    await expect(sending).resolves.toMatchObject({ restoreDraft: true });
    expect(useCommandCenter.getState().chatSessionId).toBe('session-B');
    expect(useCommandCenter.getState().chatMessages).toEqual([messageForB]);
    expect(mocks.sendReply).not.toHaveBeenCalled();
  });

  it('uses the app context captured before the send first yields', async () => {
    useCommandCenter.setState({
      workspaces: [{ id: 'origin', name: 'Origin', icon: 'o', sortOrder: 0, isDefault: true, layoutJson: { type: 'panel', tool: 'terminal', config: {} } }],
      activeWorkspaceId: 'origin',
      activePanel: 'terminal',
    } as never);
    const sending = useCommandCenter.getState().sendMessage('use my terminal context');
    useCommandCenter.setState({
      workspaces: [{ id: 'later', name: 'Later', icon: 'l', sortOrder: 0, isDefault: true, layoutJson: { type: 'panel', tool: 'world', config: {} } }],
      activeWorkspaceId: 'later',
      activePanel: 'chat',
    } as never);
    await expect(sending).resolves.toBe(true);
    expect(mocks.sendReply.mock.calls[0][3]).toEqual({ current_tab: 'terminal', active_panel: 'terminal' });
  });

  it('rejects a final image route read made stale by a route write that refuses', async () => {
    const imageRoute = { provider: 'openai', model: 'gpt-4o', source: 'session_model', supports_image_input: true };
    const staleRoute = deferred<typeof imageRoute>();
    mocks.getSessionChatRoute
      .mockResolvedValueOnce(imageRoute)
      .mockResolvedValueOnce(imageRoute)
      .mockReturnValueOnce(staleRoute.promise);
    useCommandCenter.setState({ chatResolvedRoute: imageRoute });
    const image = new File(['pixels'], 'screen.png', { type: 'image/png' });
    const sending = useCommandCenter.getState().sendMessage('keep this image', [image], { origin: 'typed' });
    await vi.waitFor(() => expect(mocks.getSessionChatRoute).toHaveBeenCalledTimes(3));

    const routeWrite = deferred<void>();
    mocks.setModelRoute.mockReturnValueOnce(routeWrite.promise);
    const choosing = useCommandCenter.getState().setChatRoute('cloud', 'model');
    await vi.waitFor(() => expect(mocks.setModelRoute).toHaveBeenCalledOnce());
    routeWrite.reject(new Error('route refused during final read'));
    await expect(choosing).resolves.toBe(false);
    staleRoute.resolve(imageRoute);

    await expect(sending).resolves.toMatchObject({ restoreDraft: true });
    expect(mocks.sendReply).not.toHaveBeenCalled();
    expect(useCommandCenter.getState().attachmentStatus).toBeNull();
  });

  it.each(['success', 'failure'] as const)('does not let a late reply POST %s claim selection B', async outcome => {
    const post = deferred<{ request_id: string }>();
    mocks.sendReply.mockReturnValueOnce(post.promise);
    useCommandCenter.setState({ connectSession: vi.fn(), disconnectSession: vi.fn() });
    const sending = useCommandCenter.getState().sendMessage('sent to A', undefined, { origin: 'typed' });
    await vi.waitFor(() => expect(mocks.sendReply).toHaveBeenCalledOnce());
    await useCommandCenter.getState().switchToSession('session-B');
    await expect(useCommandCenter.getState().sendMessage('B draft while A POST is unresolved'))
      .resolves.toMatchObject({ restoreDraft: true });
    const messageForB = { id: 'b-message', role: 'user' as const, content: 'B transcript', timestamp: new Date().toISOString() };
    useCommandCenter.setState({ chatMessages: [messageForB] });
    if (outcome === 'success') post.resolve({ request_id: 'request-A' });
    else post.reject(new Error('A post failed late'));

    const result = await sending;
    if (outcome === 'success') expect(result).toBe(true);
    else expect(result).toMatchObject({ restoreDraft: true });
    expect(useCommandCenter.getState()).toMatchObject({
      chatSessionId: 'session-B',
      chatMessages: [messageForB],
      isStreaming: false,
      _streamingMessageId: null,
      _activeRequestId: null,
    });
    await expect(useCommandCenter.getState().sendMessage('next B send')).resolves.toBe(true);
    expect(mocks.sendReply).toHaveBeenCalledTimes(2);
  });
});
