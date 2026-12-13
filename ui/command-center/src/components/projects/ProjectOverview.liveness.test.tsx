/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, createElement, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const apiFetch = vi.hoisted(() => vi.fn());
vi.mock('../../lib/api', async () => {
  const actual = await vi.importActual<Record<string, unknown>>('../../lib/api');
  return {
    ...actual,
    apiFetch,
    api: { ...(actual.api as Record<string, unknown>), getIdentity: () => Promise.resolve({ display_name: 'Test', first_name: 'Test', traits: [], tone: '' }) },
  };
});
vi.mock('../../lib/useGoalEvents', () => ({ useGoalEvents: () => {} }));
vi.mock('./Panel', () => ({ Panel: ({ title, action, children }: { title: string; action?: ReactNode; children: ReactNode }) => createElement('section', null, createElement('header', null, createElement('h2', null, title), action), children) }));
vi.mock('./GuardPanel', () => ({ GuardPanel: () => null }));
vi.mock('./ActivityPanel', () => ({ ActivityPanel: () => null }));
vi.mock('./CardDetailModal', () => ({ CardDetailModal: () => null }));

import { ProjectOverview } from './ProjectOverview';
import { useCommandCenter } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const project = {
  id: 'p1', slug: 'project', name: 'Test project', description: '', status: 'active',
  rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {},
  createdAt: '', updatedAt: '', lastOpenedAt: '',
};

describe('ProjectOverview card liveness', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    apiFetch.mockReset();
    apiFetch.mockImplementation((path: string) => Promise.resolve(path.endsWith('/columns')
      ? [{ id: 'c1', projectId: 'p1', name: 'To do', position: 0, columnKind: 'todo', stateBinding: 'ready', wipLimit: null }]
      : []));
    useCommandCenter.setState({ projectsRev: 0 });
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it('refreshes the overview after a generic card change without remounting', async () => {
    await act(async () => { root.render(createElement(ProjectOverview, { project })); });
    expect(container.textContent).toContain('View board (0)');

    apiFetch.mockImplementation((path: string) => Promise.resolve(path.endsWith('/columns')
      ? [{ id: 'c1', projectId: 'p1', name: 'To do', position: 0, columnKind: 'todo', stateBinding: 'ready', wipLimit: null }]
      : [{ id: 'task-1', projectId: 'p1', cardType: 'task', title: 'New task from chat', description: '', columnId: 'c1', position: 0, createdBy: 'agent', assignedTo: null, metadataJson: {}, createdAt: '', updatedAt: '', archivedAt: null }]));

    await act(async () => { useCommandCenter.getState().bumpProjects(); });
    await vi.waitFor(() => expect(container.textContent).toContain('New task from chat'));
    expect(container.textContent).toContain('View board (1)');
  });

  it('does not let a slow initial board response overwrite a newer revision', async () => {
    let resolveOldColumns!: (value: unknown) => void;
    let resolveOldCards!: (value: unknown) => void;
    const oldColumns = new Promise(resolve => { resolveOldColumns = resolve; });
    const oldCards = new Promise(resolve => { resolveOldCards = resolve; });
    const columns = [{ id: 'c1', projectId: 'p1', name: 'To do', position: 0, columnKind: 'todo', stateBinding: 'ready', wipLimit: null }];
    const newestCard = { id: 'new', projectId: 'p1', cardType: 'task', title: 'Newest task', description: '', columnId: 'c1', position: 0, createdBy: 'agent', assignedTo: null, metadataJson: {}, createdAt: '', updatedAt: '', archivedAt: null };
    apiFetch
      .mockImplementationOnce(() => oldColumns)
      .mockImplementationOnce(() => oldCards)
      .mockResolvedValueOnce(columns)
      .mockResolvedValueOnce([newestCard]);

    await act(async () => { root.render(createElement(ProjectOverview, { project })); });
    await act(async () => { useCommandCenter.getState().bumpProjects(); });
    await vi.waitFor(() => expect(container.textContent).toContain('Newest task'));

    await act(async () => {
      resolveOldColumns([]);
      resolveOldCards([]);
      await Promise.resolve();
    });
    expect(container.textContent).toContain('Newest task');
    expect(container.textContent).toContain('View board (1)');
  });
});
