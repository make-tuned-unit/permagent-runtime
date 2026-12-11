import { beforeEach, describe, expect, it, vi } from 'vitest';

const { setActiveWorkspace } = vi.hoisted(() => ({ setActiveWorkspace: vi.fn() }));
vi.mock('./api', () => ({
  api: { setActiveWorkspace },
  apiFetch: vi.fn(),
  extractText: vi.fn(() => ''),
  extractSystemNotice: vi.fn(() => null),
  extractThinking: vi.fn(() => ''),
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
}));

import { BrowserNavigationDispatcher, canStartBrowserNavigation, isCurrentBrowserNavigation } from './browserNavigationRequest';
import { useCommandCenter } from './store';

function payload(request_id: string, deadline_unix_ms: number) {
  return { url: 'https://www.costcotireappointments.ca/', request_id, deadline_unix_ms };
}

beforeEach(() => {
  setActiveWorkspace.mockReset().mockResolvedValue(undefined);
  useCommandCenter.setState({
    workspaces: [{
      id: 'build-workspace', name: 'Build', icon: 'terminal', sortOrder: 0,
      layoutJson: { type: 'panel', tool: 'build', config: {} }, isDefault: false,
    }],
    activeWorkspaceId: 'finance-workspace',
    activePanel: 'chat',
    buildBrowserHidden: true,
    pendingBrowserUrl: null,
    pendingBrowserNavigationRequestId: null,
    pendingBrowserNavigationDeadlineUnixMs: null,
  });
});

describe('browser navigation dispatch', () => {
  it('does not activate a tab when the Browser mounts after the shared deadline', async () => {
    const open = vi.fn(() => true);
    const isPending = vi.fn(async () => true);
    const dispatcher = new BrowserNavigationDispatcher({
      now: () => 2_000,
      isPending,
      open,
      reject: vi.fn(async () => {}),
    });

    await expect(dispatcher.dispatch(payload('expired', 1_999))).resolves.toBe('expired');
    expect(isPending).not.toHaveBeenCalled();
    expect(open).not.toHaveBeenCalled();
  });

  it('rechecks daemon request identity when a delayed request reaches Browser', async () => {
    const open = vi.fn(() => true);
    const dispatcher = new BrowserNavigationDispatcher({
      now: () => 1_500,
      isPending: vi.fn(async () => false),
      open,
      reject: vi.fn(async () => {}),
    });

    await expect(dispatcher.dispatch(payload('timed-out-on-server', 2_000))).resolves.toBe('expired');
    expect(open).not.toHaveBeenCalled();
  });

  it('activates Build and shows Browser for a live request', async () => {
    const dispatcher = new BrowserNavigationDispatcher({
      now: () => 1_500,
      isPending: vi.fn(async () => true),
      open: (url, requestId, deadline) => useCommandCenter.getState().openInBrowser(url, requestId, deadline),
      reject: vi.fn(async () => {}),
    });

    await expect(dispatcher.dispatch(payload('live', 2_000))).resolves.toBe('opened');
    const state = useCommandCenter.getState();
    expect(state.activeWorkspaceId).toBe('build-workspace');
    expect(state.buildBrowserHidden).toBe(false);
    expect(state.pendingBrowserUrl).toBe('https://www.costcotireappointments.ca/');
    expect(state.pendingBrowserNavigationRequestId).toBe('live');
    expect(state.pendingBrowserNavigationDeadlineUnixMs).toBe(2_000);
  });

  it('drops A if B supersedes it while A is waiting for its server claim', async () => {
    let resolveA!: (pending: boolean) => void;
    const open = vi.fn(() => true);
    const reject = vi.fn(async () => {});
    const dispatcher = new BrowserNavigationDispatcher({
      now: () => 1_500,
      isPending: (id) => id === 'A'
        ? new Promise<boolean>((resolve) => { resolveA = resolve; })
        : Promise.resolve(true),
      open,
      reject,
    });

    const a = dispatcher.dispatch(payload('A', 2_000));
    await expect(dispatcher.dispatch(payload('B', 2_000))).resolves.toBe('opened');
    resolveA(true);
    await expect(a).resolves.toBe('superseded');
    expect(open).toHaveBeenCalledTimes(1);
    expect(open).toHaveBeenCalledWith('https://www.costcotireappointments.ca/', 'B', 2_000);
    expect(reject).toHaveBeenCalledWith('A', 'A newer browser navigation replaced this request.');
  });

  it('does not let a late expired event supersede a newer live request', async () => {
    const open = vi.fn(() => true);
    const dispatcher = new BrowserNavigationDispatcher({
      now: () => 1_500,
      isPending: vi.fn(async () => true),
      open,
      reject: vi.fn(async () => {}),
    });

    await expect(dispatcher.dispatch(payload('B', 2_000))).resolves.toBe('opened');
    await expect(dispatcher.dispatch(payload('late-A', 1_499))).resolves.toBe('expired');
    expect(dispatcher.isCurrent({ url: 'https://example.test/', requestId: 'B', deadlineUnixMs: 2_000 })).toBe(true);
    expect(open).toHaveBeenCalledTimes(1);
  });

  it('requires matching request id and deadline at the Browser side-effect boundary', () => {
    expect(isCurrentBrowserNavigation('A', 2_000, 'A', 2_000, 1_999)).toBe(true);
    expect(isCurrentBrowserNavigation('A', 2_000, 'A', 2_000, 2_000)).toBe(false);
    expect(isCurrentBrowserNavigation('A', 2_000, 'B', 2_000, 1_999)).toBe(false);
  });

  it('never reaches native tab creation when the Browser mounts after expiry', async () => {
    const createTab = vi.fn();
    const allowed = await canStartBrowserNavigation(
      'expired',
      1_000,
      () => 1_001,
      () => true,
      vi.fn(async () => true),
    );
    if (allowed) createTab();
    expect(allowed).toBe(false);
    expect(createTab).not.toHaveBeenCalled();
  });

  it('checks the server request slot again before creating a native tab', async () => {
    const createTab = vi.fn();
    const isPending = vi.fn(async () => false);
    const allowed = await canStartBrowserNavigation(
      'expired-on-daemon',
      2_000,
      () => 1_500,
      () => true,
      isPending,
    );
    if (allowed) createTab();
    expect(isPending).toHaveBeenCalledWith('expired-on-daemon');
    expect(allowed).toBe(false);
    expect(createTab).not.toHaveBeenCalled();
  });
});
