/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useCommandCenter, type ToolType, type WorkspaceState } from '../../lib/store';
import { useAppNavigationRequests } from '../../lib/appNavigationRequests';
import { QuickActions } from './QuickActions';
import { WorkspaceSearch } from './WorkspaceSearch';
import { availableSources, openHit, searchWork, type Group } from './workSearch';

const reads = vi.hoisted(() => ({
  fetch: vi.fn(), searchPeople: vi.fn(), searchBrain: vi.fn(), listMeetings: vi.fn(), getSkills: vi.fn(),
}));
vi.mock('../../lib/api', async original => ({
  ...await original<typeof import('../../lib/api')>(), api: reads, apiFetch: reads.fetch,
}));

const store = useCommandCenter;
const original = store.getState();
const navigation = useAppNavigationRequests.getState();
const onOpened = vi.fn();
const workspace = (tool: ToolType): WorkspaceState => ({
  id: tool, name: tool, icon: 'world', isDefault: false, sortOrder: 0,
  layoutJson: { type: 'panel', tool, config: {} },
});
let root: Root;
let host: HTMLDivElement;
beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  store.setState({ workspaces: [workspace('projects'), workspace('people'), workspace('automate'), workspace('memory')],
    chatWindowOpen: false, chatSessionId: 'current', voiceEngine: null, isStreaming: false,
    switchWorkspace: id => store.setState({ activeWorkspaceId: id }), switchToSession: vi.fn() });
  reads.fetch.mockImplementation(async path => {
    if (path === '/api/projects') return [{ id: 'p', name: 'Café', description: 'Local library' }];
    if (path === '/schedule/list') return { jobs: [{ id: 'j', display_name: 'Cafe review', paused: true }] };
    throw new Error('unexpected path');
  });
  reads.searchPeople.mockResolvedValue([{ entity_uuid: 'person', display_name: 'Cafe team' }]);
  reads.listMeetings.mockResolvedValue({ meetings: [{ id: 'm', title: 'Cafe launch', noteId: 'notes' }] });
  reads.getSkills.mockResolvedValue([{ id: 'skill', name: 'Cafe guide' }]);
  reads.searchBrain.mockImplementation(async ({ q, source }) => ({ query: q, results: source === 'chat' ? [
    { source, id: 'a', session_id: 'conversation', preview: 'Cafe menu' },
    { source, id: 'b', session_id: 'conversation', preview: 'Duplicate chat' },
  ] : [{ source, id: 'spectral:1', preview: 'Cafe order' }] }));
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  store.setState(original, true);
  useAppNavigationRequests.setState(navigation, true);
  vi.useRealTimers();
  vi.resetAllMocks();
});
const button = (text: string) => [...document.querySelectorAll('button')].find(b => b.textContent?.trim() === text)!;
const render = () => act(async () => { root.render(<WorkspaceSearch initialQuery="cafe" onOpened={onOpened} />); });
const submit = () => act(async () => { button('Search').click(); });
const type = (value: string) => act(() => {
  const input = document.querySelector('input')!;
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
  input.dispatchEvent(new Event('input', { bubbles: true }));
});
const hit = (source: string) => document.querySelector<HTMLButtonElement>('[data-search-result="' + source + '"]')!;

it('brings the local action query into search, waits for submission and opens the requested meeting', async () => {
  const close = vi.fn();
  await act(async () => { root.render(<QuickActions close={close} onNavigate={onOpened} />); });
  type('cafe');
  await act(async () => { button('Search work').click(); await import('./WorkspaceSearch'); });
  const input = document.querySelector<HTMLInputElement>('input[type=search]')!;
  expect(input.value).toBe('cafe');
  expect(Object.values(reads).every(read => read.mock.calls.length === 0)).toBe(true);
  await submit();
  expect(document.querySelectorAll('[data-search-result]')).toHaveLength(7);
  expect(document.body.textContent).not.toContain('Duplicate chat');
  expect(hit('Automations').textContent).toContain('Paused');
  expect(hit('Projects').textContent).toContain('Café');
  act(() => { input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })); });
  expect(document.activeElement).toBe(document.querySelector('[data-search-result]'));
  act(() => hit('Meetings').click());
  expect(store.getState().activeMeeting).toEqual({ meetingId: 'm', title: 'Cafe launch', noteId: 'notes' });
  expect(onOpened).toHaveBeenCalledOnce();
  expect(close).toHaveBeenCalledOnce();
  expect(useAppNavigationRequests.getState().recordOpen).toBeNull();
});

it('cancels the previous search and discards late hits when typing or closing', async () => {
  let finish!: (list: unknown[]) => void;
  reads.searchPeople.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  await render();
  act(() => { host.querySelector<HTMLSelectElement>('select')!.value = 'People'; });
  act(() => { host.querySelector('select')!.dispatchEvent(new Event('change', { bubbles: true })); });
  await submit();
  expect(reads.fetch).not.toHaveBeenCalled();
  expect(reads.searchBrain).not.toHaveBeenCalled();
  const signal = reads.searchPeople.mock.calls[0][2] as AbortSignal;
  type('team');
  expect(signal.aborted).toBe(true);
  await submit();
  await act(async () => finish([{ entity_uuid: 'wrong', display_name: 'Old query' }]));
  expect(host.textContent).toContain('Cafe team');
  expect(host.textContent).not.toContain('Old query');
  reads.searchPeople.mockReturnValueOnce(new Promise(() => {}));
  await submit();
  act(() => root.render(null));
  expect(reads.searchPeople.mock.calls[2][2].aborted).toBe(true);
});

it('retains healthy sources on timeout, retries the failed source alone and never renders transport errors', async () => {
  vi.useFakeTimers();
  reads.getSkills.mockReturnValueOnce(new Promise(() => {}));
  await render();
  await submit();
  expect(hit('Chat')).toBeTruthy();
  await act(async () => { await vi.advanceTimersByTimeAsync(6001); });
  expect(host.textContent).toContain('Couldn’t check Skills');
  expect(reads.getSkills.mock.calls[0][0].aborted).toBe(true);
  reads.getSkills.mockRejectedValueOnce(new Error('sensitive debug info'));
  await act(async () => button('Retry').click());
  expect(host.textContent).not.toContain('sensitive');
  await act(async () => button('Retry').click());
  expect(hit('Skills')).toBeTruthy();
  expect(hit('Chat')).toBeTruthy();
  expect(reads.listMeetings).toHaveBeenCalledOnce();
  expect(host.textContent).not.toContain('Couldn’t check');
});

it('limits simultaneous reads, skips unavailable tools and rejects mismatched brain results', async () => {
  const controller = new AbortController();
  expect(availableSources([], true)).toEqual(['Meetings', 'Skills']);
  reads.searchPeople.mockReturnValueOnce(new Promise(() => {}));
  reads.getSkills.mockReturnValueOnce(new Promise(() => {}));
  const groups: Group[] = [];
  const waiting = searchWork('cafe', ['People', 'Skills', 'Meetings'], controller.signal, g => groups.push(g));
  await Promise.resolve();
  expect(reads.listMeetings).not.toHaveBeenCalled();
  controller.abort();
  await waiting;
  expect(groups).toEqual([]);
  expect(reads.listMeetings).not.toHaveBeenCalled();
  reads.searchBrain.mockResolvedValueOnce({ query: 'other', results: [] });
  await searchWork('cafe', ['Chat'], new AbortController().signal, g => groups.push(g));
  expect(groups).toEqual([{ source: 'Chat', hits: [], failed: true }]);
});

it('routes only to the selected record and rechecks layout availability', () => {
  const target = { id: 'x', title: 'A snippet' };
  expect(openHit('Projects', target)).toBeNull();
  expect(useAppNavigationRequests.getState().projectLens).toEqual({ lens: 'overview', projectId: 'x' });
  expect(openHit('People', target)).toBeNull();
  expect(store.getState().pendingPersonNavigation?.entity_uuid).toBe('x');
  expect(openHit('Automations', target)).toBeNull();
  expect(useAppNavigationRequests.getState().automateArea).toEqual({ area: 'automations', jobId: 'x' });
  expect(openHit('Skills', target)).toBeNull();
  expect(store.getState()).toMatchObject({ selectedSkillId: 'x', activePanel: 'skills' });
  expect(openHit('Memory', target)).toBeNull();
  expect(store.getState().pendingBrainMemory).toMatchObject({ id: 'x', preview: { text: target.title } });
  store.setState({ workspaces: [], pendingBrainMemory: null });
  expect(openHit('Memory', target)).toContain('no longer available');
  expect(store.getState().pendingBrainMemory).toBeNull();
});

it('keeps chat and voice sessions intact until switching is safe', () => {
  const target = { id: 'chat', title: 'A snippet' };
  store.setState({ isStreaming: true });
  expect(openHit('Chat', target)).toContain('finish');
  store.setState({ isStreaming: false, voiceEngine: { state: 'recording' } as never });
  expect(openHit('Chat', target)).toContain('voice chat');
  store.setState({ voiceEngine: null, chatWindowOpen: true });
  expect(openHit('Chat', target)).toContain('no longer available');
  expect(store.getState().switchToSession).not.toHaveBeenCalled();
  store.setState({ chatWindowOpen: false });
  expect(openHit('Chat', target)).toBeNull();
  expect(store.getState().switchToSession).toHaveBeenCalledWith('chat');
  expect(store.getState().chatDockOpen).toBe(true);
});

it('expands a source on demand and keeps the per-source cap visible', async () => {
  reads.getSkills.mockResolvedValue(Array.from({ length: 27 }, (_, i) => ({ id: String(i), name: 'Cafe ' + i })));
  await render();
  await submit();
  expect(host.querySelectorAll('[data-search-result="Skills"]')).toHaveLength(5);
  await act(async () => button('More in Skills').click());
  expect(host.querySelector('select')?.value).toBe('Skills');
  expect(host.querySelectorAll('[data-search-result]')).toHaveLength(20);
  expect(host.textContent).toContain('First 20 matches');
  expect(reads.listMeetings).toHaveBeenCalledOnce();
});
