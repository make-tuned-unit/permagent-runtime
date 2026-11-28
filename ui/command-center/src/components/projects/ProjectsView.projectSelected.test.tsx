/**
 * @vitest-environment jsdom
 *
 * `project_selected` activity events must carry the id of the chat session
 * the selection led to, when there is one. Opening a project's board from
 * this surface starts no chat — no session exists yet — so `emitProjectSelected`
 * must still send `session_id: null` EXPLICITLY (never omit the key, and never
 * fabricate an id) alongside the canonical `project:<slug>` project id.
 *
 * Mirrors the mocking pattern in `ProjectsView.drilldown.test.tsx`: `../../lib/api`
 * is mocked so mounting touches no network, and `@tauri-apps/api/core` is
 * stubbed so the fire-and-forget emit is observable instead of throwing under
 * node (no real Tauri context).
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

vi.mock('../../lib/api', () => ({
  api: { readConfig: vi.fn(() => new Promise(() => {})) },
  apiFetch: vi.fn(),
  extractText: vi.fn(() => ''),
  extractSystemNotice: vi.fn(() => null),
  extractThinking: vi.fn(() => ''),
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));
vi.mock('../../lib/useGoalEvents', () => ({ useGoalEvents: () => {} }));
const invoke = vi.fn((_cmd: string, _payload?: Record<string, unknown>) => Promise.resolve());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));

import { ProjectsView } from './ProjectsView';
import { useCommandCenter } from '../../lib/store';
import { apiFetch } from '../../lib/api';
import { WorkspaceVisible } from '../../lib/workspaceVisibility';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const apiFetchMock = vi.mocked(apiFetch);

let storage: Record<string, string> = {};
vi.stubGlobal('localStorage', {
  getItem: (k: string) => (k in storage ? storage[k] : null),
  setItem: (k: string, v: string) => { storage[k] = v; },
  removeItem: (k: string) => { delete storage[k]; },
  clear: () => { storage = {}; },
});

const project = (id: string, slug: string, name: string) => ({
  id, slug, name, description: '', status: 'active',
  rootPath: null, siteUrl: null, repoUrl: null, tags: [],
  metadataJson: {}, createdAt: '', updatedAt: '', lastOpenedAt: '',
});

function serveProjects(list: ReturnType<typeof project>[]) {
  apiFetchMock.mockImplementation(((url: string) => {
    if (url === '/api/projects') return Promise.resolve(list);
    return Promise.resolve([]);
  }) as typeof apiFetch);
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  storage = {};
  invoke.mockReset().mockResolvedValue(undefined);
  apiFetchMock.mockReset();
  serveProjects([project('p1', 'permagent', 'Permagent')]);
  useCommandCenter.setState({ pendingProjectNavigation: null, currentProjectId: null, workspaces: [] });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  act(() => root.unmount());
  container.remove();
});

async function renderView() {
  await act(async () => { root.render(<ProjectsView />); });
  for (let i = 0; i < 4; i++) await act(async () => { await Promise.resolve(); });
}

function setInputValue(input: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), 'value')?.set?.call(input, value);
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

describe('project_selected — session id (or its explicit absence)', () => {
  it('does not load while its workspace is hidden, then refreshes as it becomes visible', async () => {
    useCommandCenter.setState({ pendingProjectNavigation: 'p1', currentProjectId: null });
    await act(async () => {
      root.render(<WorkspaceVisible.Provider value={false}><ProjectsView /></WorkspaceVisible.Provider>);
      await Promise.resolve();
    });
    expect(apiFetchMock.mock.calls.filter(([url]) => url === '/api/projects')).toHaveLength(0);
    expect(useCommandCenter.getState().pendingProjectNavigation).toBe('p1');
    await act(async () => {
      root.render(<WorkspaceVisible.Provider value><ProjectsView /></WorkspaceVisible.Provider>);
      await Promise.resolve();
    });
    expect(apiFetchMock.mock.calls.filter(([url]) => url === '/api/projects')).toHaveLength(1);
    expect(useCommandCenter.getState().pendingProjectNavigation).toBeNull();
    expect(useCommandCenter.getState().currentProjectId).toBe('p1');
  });

  it('creates a project from the empty state and opens its workspace from the returned id', async () => {
    serveProjects([]);
    const created = { ...project('garden-new', 'garden-new', 'Garden New'), description: '', rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {}, createdAt: '', updatedAt: '', lastOpenedAt: '' };
    apiFetchMock.mockImplementation(async (url, options) => {
      if (url === '/api/projects' && options?.method === 'POST') return created as never;
      if (url === '/api/projects') return [created] as never;
      return [] as never;
    });
    await renderView();
    await act(async () => { Array.from(container.querySelectorAll('button')).find(button => button.textContent?.trim() === 'New project')?.click(); });
    const name = container.querySelector<HTMLInputElement>('input[aria-label="Project name"]')!;
    expect(name).toBeTruthy();
    await act(async () => setInputValue(name, 'Garden New'));
    await act(async () => container.querySelector<HTMLFormElement>('form[aria-label="Create project"]')!.requestSubmit());
    const post = apiFetchMock.mock.calls.find(([url, options]) => url === '/api/projects' && options?.method === 'POST');
    expect(JSON.parse(String(post?.[1]?.body))).toEqual({ name: 'Garden New' });
    expect(useCommandCenter.getState().currentProjectId).toBe('garden-new');
  });

  it('retains the typed name after a create error and permits retry', async () => {
    serveProjects([]);
    const created = { ...project('garden-new', 'garden-new', 'Garden New'), description: '', rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {}, createdAt: '', updatedAt: '', lastOpenedAt: '' };
    apiFetchMock.mockImplementation(async (url, options) => {
      if (url === '/api/projects' && options?.method === 'POST') {
        if (apiFetchMock.mock.calls.filter(([path, opts]) => path === url && opts?.method === 'POST').length === 1) throw new Error('Project name already exists');
        return created as never;
      }
      if (url === '/api/projects') return [created] as never;
      return [] as never;
    });
    await renderView();
    await act(async () => { Array.from(container.querySelectorAll('button')).find(button => button.textContent?.trim() === 'New project')?.click(); });
    const name = container.querySelector<HTMLInputElement>('input[aria-label="Project name"]')!;
    await act(async () => setInputValue(name, 'Garden New'));
    const form = container.querySelector<HTMLFormElement>('form[aria-label="Create project"]')!;
    await act(async () => form.requestSubmit());
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('already exists');
    expect(name.value).toBe('Garden New');
    await act(async () => form.requestSubmit());
    expect(apiFetchMock.mock.calls.filter(([url, options]) => url === '/api/projects' && options?.method === 'POST')).toHaveLength(2);
    expect(useCommandCenter.getState().currentProjectId).toBe('garden-new');
  });

  it('ignores a second create submit while the first POST is pending', async () => {
    serveProjects([]);
    const created = { ...project('garden-new', 'garden-new', 'Garden New'), description: '', rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {}, createdAt: '', updatedAt: '', lastOpenedAt: '' };
    let resolveCreate!: (value: unknown) => void;
    apiFetchMock.mockImplementation((async (url, options) => {
      if (url === '/api/projects' && options?.method === 'POST') return new Promise<unknown>(resolve => { resolveCreate = resolve; });
      if (url === '/api/projects') return [created] as never;
      return [] as never;
    }) as typeof apiFetch);
    await renderView();
    await act(async () => { Array.from(container.querySelectorAll('button')).find(button => button.textContent?.trim() === 'New project')?.click(); });
    const name = container.querySelector<HTMLInputElement>('input[aria-label="Project name"]')!;
    await act(async () => setInputValue(name, 'Garden New'));
    const submit = container.querySelector<HTMLButtonElement>('form[aria-label="Create project"] button[type="submit"]')!;
    await act(async () => { submit.click(); submit.click(); });
    expect(apiFetchMock.mock.calls.filter(([url, options]) => url === '/api/projects' && options?.method === 'POST')).toHaveLength(1);
    await act(async () => resolveCreate(created));
    expect(useCommandCenter.getState().currentProjectId).toBe('garden-new');
  });

  it('leaves a newer shared project selected when creation finishes offscreen', async () => {
    const created = project('created', 'created', 'Created');
    let finish!: (value: unknown) => void;
    apiFetchMock.mockImplementation((async (url, options) => {
      if (url === '/api/projects' && options?.method === 'POST') {
        return new Promise<unknown>(resolve => { finish = resolve; });
      }
      return url === '/api/projects' ? [project('old', 'old', 'Old')] : [];
    }) as typeof apiFetch);
    const show = (visible: boolean) => act(async () => {
      root.render(<WorkspaceVisible.Provider value={visible}><ProjectsView /></WorkspaceVisible.Provider>);
    });
    await show(true);
    await act(async () => { Array.from(container.querySelectorAll('button')).find(b => b.textContent?.trim() === 'New project')!.click(); });
    const name = container.querySelector<HTMLInputElement>('input[aria-label="Project name"]')!;
    await act(async () => setInputValue(name, 'Created'));
    await act(async () => { container.querySelector<HTMLFormElement>('form[aria-label="Create project"]')!.requestSubmit(); });
    await show(false);
    await act(async () => useCommandCenter.getState().setCurrentProject('other-device-project'));
    expect(useCommandCenter.getState().currentProjectId).toBe('other-device-project');
    const callsBefore = apiFetchMock.mock.calls.filter(([url]) => url === '/api/projects').length;
    await act(async () => finish(created));
    expect(useCommandCenter.getState().currentProjectId).toBe('other-device-project');
    expect(apiFetchMock.mock.calls.filter(([url]) => url === '/api/projects')).toHaveLength(callsBefore);
  });

  it('opens a project in the browser without attempting the native activity signal', async () => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    await renderView();
    const card = container.querySelector('[aria-label="Open project Permagent"]') as HTMLElement;
    await act(async () => { card.click(); });
    expect(useCommandCenter.getState().currentProjectId).toBe('p1');
    expect(invoke.mock.calls.some(([cmd]) => cmd === 'emit_activity')).toBe(false);
  });

  it('contains a rejected native activity signal without undoing project navigation', async () => {
    invoke.mockImplementation(cmd => cmd === 'emit_activity'
      ? Promise.reject(new Error('native bridge unavailable')) : Promise.resolve());
    await renderView();
    const card = container.querySelector('[aria-label="Open project Permagent"]') as HTMLElement;
    await act(async () => { card.click(); });
    expect(useCommandCenter.getState().currentProjectId).toBe('p1');
    expect(invoke).toHaveBeenCalledWith('emit_activity', expect.any(Object));
  });

  it('opening a project board with no chat session sends session_id: null explicitly', async () => {
    await renderView();

    const card = container.querySelector('[aria-label="Open project Permagent"]') as HTMLElement;
    expect(card).toBeTruthy();
    await act(async () => { card.click(); });
    await act(async () => { await Promise.resolve(); });

    const call = invoke.mock.calls.find(([cmd]) => cmd === 'emit_activity');
    expect(call).toBeTruthy();
    const payload = call![1] as Record<string, unknown>;
    expect(payload.event_type).toBe('project_selected');
    // Explicit null — the key must be present, never omitted, and never a
    // fabricated id for a selection that started no chat.
    expect(payload).toHaveProperty('session_id', null);
    expect(payload.project_id).toBe('project:permagent');
  });

  it('a drill-in navigation (agent/voice) also sends session_id: null explicitly', async () => {
    useCommandCenter.setState({ pendingProjectNavigation: 'p1' });
    await renderView();

    const call = invoke.mock.calls.find(([cmd]) => cmd === 'emit_activity');
    expect(call).toBeTruthy();
    const payload = call![1] as Record<string, unknown>;
    expect(payload).toHaveProperty('session_id', null);
    expect(payload.project_id).toBe('project:permagent');
  });
});
