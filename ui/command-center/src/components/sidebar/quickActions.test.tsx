/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useCommandCenter, type WorkspaceState } from '../../lib/store';
import { useAppNavigationRequests } from '../../lib/appNavigationRequests';
import { Sidebar } from './Sidebar';
import { findActions, quickActions } from './actionCatalog';

const workspaces: WorkspaceState[] = [{
  id: 'lab', name: 'Équipe', icon: 'world', sortOrder: 0, isDefault: true,
  layoutJson: { type: 'split', direction: 'horizontal', sizes: [50, 50], children: [
    { type: 'panel', tool: 'world', config: {} }, { type: 'panel', tool: 'projects', config: {} },
  ] },
}];
const store = useCommandCenter;
const original = store.getState();
let root: Root;
let host: HTMLDivElement;
const actions = () => quickActions(store.getState().workspaces, store.getState().currentProjectId, store.getState().chatWindowOpen);
const search = (query: string) => findActions(actions(), query)[0];

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  store.setState({ workspaces, currentProjectId: 'proj', activePanel: 'chat', activeWorkspaceId: null,
    switchWorkspace: id => store.setState({ activeWorkspaceId: id }), chatWindowOpen: false });
  useAppNavigationRequests.setState({ worldPlace: null, projectNotes: null, recordOpen: null });
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  store.setState(original, true);
  vi.restoreAllMocks();
});

it('finds custom and split workspaces by name or intent, and skips unavailable destinations', () => {
  expect(search('equipe').id).toBe('workspace.lab');
  expect(search('share a model').id).toBe('world.mesh');
  expect(search('wi-fi').id).toBe('world.mesh');
  expect(search('split inference').run()).toBe(true);
  expect(store.getState().activeWorkspaceId).toBe('lab');
  expect(useAppNavigationRequests.getState().worldPlace).toEqual({ placeId: 'mesh' });
  expect(search('current project notes').run()).toBe(true);
  expect(useAppNavigationRequests.getState().projectNotes).toEqual({ projectId: 'proj' });
  const stale = search('current project notes');
  store.setState({ currentProjectId: null, workspaces: [] });
  expect(stale.run()).toBe(false);
  expect(actions().some(a => a.id.startsWith('projects.') || a.id.startsWith('world.'))).toBe(false);
});

it('routes History separately and opens recording setup only', () => {
  expect(search('review spending').run()).toBe(true);
  expect(store.getState()).toMatchObject({ activePanel: 'history', pendingSettingsSection: 'spend' });
  expect(search('record meeting').run()).toBe(true);
  expect(useAppNavigationRequests.getState().recordOpen).toEqual({});
});

it('keeps the current draft and attachments and never sends the suggestion', () => {
  const file = new File(['content'], 'example.txt');
  store.getState().setChatDraft({ text: 'Keep this.', files: [file] });
  search('plan my day').run();
  search('plan my day').run();
  const state = store.getState();
  expect(state.chatDraft.text).toMatch(/^Keep this\.\n\nReview my calendar/);
  expect(state.chatDraft.text.match(/Review my calendar/g)).toHaveLength(1);
  expect(state.chatDraft.files).toEqual([file]);
  expect(state.chatMessages).toEqual([]);
  expect(state.chatDockOpen).toBe(true);
  store.setState({ chatWindowOpen: true });
  expect(actions().some(a => a.id.startsWith('draft.'))).toBe(false);
});

function key(element: EventTarget, key: string, options: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...options });
  act(() => { element.dispatchEvent(event); });
  return event.defaultPrevented;
}

it('respects the terminal chord, wraps, handles composition, and restores focus and the browser', () => {
  act(() => root.render(<Sidebar />));
  const trigger = host.querySelector<HTMLButtonElement>('button[aria-label^="Quick actions"]')!;
  act(() => trigger.focus());
  expect(key(window, 'k', { ctrlKey: true })).toBe(false);
  expect(key(window, 'K', { ctrlKey: true, shiftKey: true })).toBe(true);
  const input = document.querySelector<HTMLInputElement>('[role=combobox]')!;
  expect(document.activeElement).toBe(input);
  expect(store.getState().overlayBlockingBrowser).toBe(1);
  const selected = () => document.getElementById(input.getAttribute('aria-activedescendant')!)!;
  const first = selected();
  key(input, 'ArrowUp');
  expect(selected()).toBe([...document.querySelectorAll('[role=option]')].pop());
  key(input, 'ArrowDown');
  expect(selected()).toBe(first);
  key(input, 'Enter', { isComposing: true });
  expect(store.getState().chatDockOpen).toBe(false);
  key(input, 'Escape');
  expect(document.activeElement).toBe(trigger);
  expect(store.getState().overlayBlockingBrowser).toBe(0);
});

it('lets a touch or mouse user search a local list, recover from no results, and open the gate', () => {
  const onNavigate = vi.fn();
  act(() => root.render(<Sidebar onNavigate={onNavigate} />));
  act(() => host.querySelector<HTMLButtonElement>('button[aria-label^="Quick actions"]')!.click());
  const input = document.querySelector<HTMLInputElement>('[role=combobox]')!;
  const type = (value: string) => act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  type('unmatched nonsense');
  expect(input.hasAttribute('aria-activedescendant')).toBe(false);
  key(input, 'Enter');
  expect(onNavigate).not.toHaveBeenCalled();
  type('mesh');
  act(() => document.querySelector<HTMLButtonElement>('[role=option]')!.click());
  expect(useAppNavigationRequests.getState().worldPlace).toEqual({ placeId: 'mesh' });
  expect(onNavigate).toHaveBeenCalledOnce();
});

it('finds voice, computer use and intuition, and opens worker details without changing preferences', () => {
  expect(search('voice chat').id).toBe('chat');
  const show = vi.fn();
  expect(search('computer use').run(show)).toBe(true);
  expect(show).toHaveBeenLastCalledWith('Computer');
  expect(search('intuition').run(show)).toBe(true);
  expect(show).toHaveBeenLastCalledWith('Memory');
  expect(search('initiative').run()).toBe(true);
  expect(store.getState()).toMatchObject({ pendingAgentFocus: 'initiative', activePanel: 'settings' });
  expect(search('decision playbook').run()).toBe(true);
  expect(store.getState().pendingAgentFocus).toBe('playbook');
  expect(store.getState().chatMessages).toHaveLength(0);
});

it('opens only installed automation workspaces and drops stale requests', () => {
  const layoutJson = { type: 'panel', tool: 'automate', config: {} } as const;
  store.setState({ workspaces: [{ ...workspaces[0], layoutJson }] });
  const create = search('new automation');
  expect(create.run()).toBe(true);
  expect(useAppNavigationRequests.getState().automateArea).toEqual({ area: 'create' });
  useAppNavigationRequests.setState({ automateArea: null });
  store.setState({ workspaces: [] });
  expect(create.run()).toBe(false);
  expect(useAppNavigationRequests.getState().automateArea).toBeNull();
});
