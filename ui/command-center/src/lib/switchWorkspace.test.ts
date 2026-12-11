/**
 * switchWorkspace — emission-hygiene tests.
 *
 * The regression this locks down: re-selecting the already-active workspace
 * (a re-click on the current tab, or a daemon-driven AppNavigate to the view
 * the user is already on) must be a full no-op — no re-emitted `*_opened`
 * engagement event, no re-persist of the active id. A genuine switch still
 * emits exactly one open event for instrumented surfaces and none for surfaces
 * that carry their own instrumentation. `./api` is mocked (the chatStop
 * pattern) so no network is touched; `./emitActivity` is mocked to observe
 * emissions.
 */

import { describe, expect, it, vi, beforeEach } from 'vitest';

const { emitActivity, setActiveWorkspace } = vi.hoisted(() => ({
  emitActivity: vi.fn(),
  setActiveWorkspace: vi.fn((_workspaceId: string) => Promise.resolve()),
}));

vi.mock('./emitActivity', () => ({ emitActivity }));
vi.mock('./api', () => ({
  api: { setActiveWorkspace },
  apiFetch: vi.fn(),
  extractText: vi.fn(() => ''),
  extractSystemNotice: vi.fn(() => null),
  extractThinking: vi.fn(() => ''),
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
}));

// Imported AFTER the mocks are registered (vi.mock is hoisted above imports).
import { useCommandCenter, type ToolType, type WorkspaceState } from './store';

const flushWorkspaceSave = () => new Promise<void>(resolve => setTimeout(resolve, 0));

function workspace(id: string, tool: ToolType): WorkspaceState {
  return {
    id,
    name: id,
    icon: 'o',
    sortOrder: 0,
    layoutJson: { type: 'panel', tool, config: {} },
    isDefault: false,
  };
}

beforeEach(() => {
  emitActivity.mockClear();
  setActiveWorkspace.mockClear();
  useCommandCenter.setState({
    workspaces: [workspace('ws-world', 'world'), workspace('ws-projects', 'projects'), workspace('ws-grow', 'grow'), workspace('ws-term', 'terminal')],
    activeWorkspaceId: 'ws-world',
  });
});

describe('switchWorkspace', () => {
  it('re-selecting the active workspace emits nothing and does not re-persist', () => {
    useCommandCenter.getState().switchWorkspace('ws-world');
    expect(emitActivity).not.toHaveBeenCalled();
    expect(setActiveWorkspace).not.toHaveBeenCalled();
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('ws-world');
  });

  it('a genuine switch emits exactly one open event for the target surface', async () => {
    useCommandCenter.getState().switchWorkspace('ws-grow');
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('ws-grow');
    await flushWorkspaceSave();
    expect(setActiveWorkspace).toHaveBeenCalledWith('ws-grow');
    expect(emitActivity).toHaveBeenCalledTimes(1);
    expect(emitActivity).toHaveBeenCalledWith('grow_opened', 'grow');
  });

  it('switching to a self-instrumented surface (terminal) switches without emitting an open event', async () => {
    useCommandCenter.getState().switchWorkspace('ws-term');
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('ws-term');
    await flushWorkspaceSave();
    expect(setActiveWorkspace).toHaveBeenCalledWith('ws-term');
    expect(emitActivity).not.toHaveBeenCalled();
  });

  it('switch away then back emits again — both are real navigations', () => {
    useCommandCenter.getState().switchWorkspace('ws-grow');
    useCommandCenter.getState().switchWorkspace('ws-world');
    expect(emitActivity).toHaveBeenCalledTimes(2);
    expect(emitActivity).toHaveBeenNthCalledWith(1, 'grow_opened', 'grow');
    expect(emitActivity).toHaveBeenNthCalledWith(2, 'world_view_opened', 'world');
  });

  it('persists rapid switches in click order while applying the latest selection immediately', async () => {
    let resolveProjects!: () => void;
    let resolveGrow!: () => void;
    setActiveWorkspace
      .mockImplementationOnce(() => new Promise<void>(resolve => { resolveProjects = resolve; }))
      .mockImplementationOnce(() => new Promise<void>(resolve => { resolveGrow = resolve; }));

    useCommandCenter.getState().switchWorkspace('ws-projects');
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('ws-projects');
    await flushWorkspaceSave();
    expect(setActiveWorkspace.mock.calls.map(([id]) => id)).toEqual(['ws-projects']);

    useCommandCenter.getState().switchWorkspace('ws-grow');
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('ws-grow');
    await flushWorkspaceSave();
    expect(setActiveWorkspace.mock.calls.map(([id]) => id)).toEqual(['ws-projects']);

    resolveProjects();
    await flushWorkspaceSave();
    await flushWorkspaceSave();
    expect(setActiveWorkspace.mock.calls.map(([id]) => id)).toEqual(['ws-projects', 'ws-grow']);
    resolveGrow();
    await flushWorkspaceSave();
    await flushWorkspaceSave();
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('ws-grow');
    expect(useCommandCenter.getState().workspaceSaveFailure).toBeNull();
  });

  it('does not surface an obsolete active-save failure over the newer selection', async () => {
    let rejectProjects!: (reason: Error) => void;
    setActiveWorkspace
      .mockImplementationOnce(() => new Promise<void>((_resolve, reject) => { rejectProjects = reject; }))
      .mockImplementationOnce(() => Promise.resolve());
    useCommandCenter.getState().switchWorkspace('ws-projects');
    await flushWorkspaceSave();
    useCommandCenter.getState().switchWorkspace('ws-grow');
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('ws-grow');
    rejectProjects(new Error('Projects persistence failed'));
    await flushWorkspaceSave();
    await flushWorkspaceSave();
    expect(setActiveWorkspace.mock.calls.map(([id]) => id)).toEqual(['ws-projects', 'ws-grow']);
    expect(useCommandCenter.getState().workspaceSaveFailure).toBeNull();
  });

  it('an active-workspace save does not clear a layout-save failure', async () => {
    const layoutFailure = { kind: 'layout' as const, workspaceId: 'ws-world', message: 'Layout save failed' };
    useCommandCenter.setState({ workspaceSaveFailure: layoutFailure });
    useCommandCenter.getState().switchWorkspace('ws-grow');
    await flushWorkspaceSave();
    await flushWorkspaceSave();
    expect(useCommandCenter.getState().workspaceSaveFailure).toBe(layoutFailure);
  });

  it('retries the currently selected workspace through the serialized save queue', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      setActiveWorkspace.mockRejectedValueOnce(new Error('offline'));
      useCommandCenter.getState().switchWorkspace('ws-projects');
      await flushWorkspaceSave();
      expect(useCommandCenter.getState().workspaceSaveFailure).toMatchObject({ kind: 'active', workspaceId: 'ws-projects' });
      setActiveWorkspace.mockResolvedValueOnce(undefined);
      await useCommandCenter.getState().retryWorkspaceSave();
      expect(setActiveWorkspace.mock.calls.map(([id]) => id)).toEqual(['ws-projects', 'ws-projects']);
      expect(useCommandCenter.getState().workspaceSaveFailure).toBeNull();
    } finally {
      log.mockRestore();
    }
  });
});
