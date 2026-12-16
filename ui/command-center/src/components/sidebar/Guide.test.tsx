/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { apiFetchOptional, isNativeDesktop } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { QuickActions } from './QuickActions';
import { Guide } from './Guide';
import { quickActions } from './actionCatalog';
import { nextStep, workerStatus, type Snapshot } from './guideModel';

vi.mock('../../lib/api', async original => ({
  ...await original<typeof import('../../lib/api')>(),
  apiFetchOptional: vi.fn(), isNativeDesktop: vi.fn(() => true),
}));

const original = useCommandCenter.getState();
let root: Root;
let host: HTMLDivElement;
const choose = vi.fn();
const actions = quickActions([], null, false);
const get = vi.mocked(apiFetchOptional);
const button = (text: string) => [...document.querySelectorAll('button')].find(b => b.textContent?.trim() === text)!;
const click = async (text: string) => { await act(async () => { button(text).click(); }); };
const roster = { workers: [
  { id: 'initiative', gate: { config_key: 'initiative_enabled', enabled: false } },
  { id: 'playbook', gate: { config_key: 'playbook_enabled', enabled: true }, health_state: 'never_run' },
], capabilities: [{ key: 'desktop', enabled: true }] };
const home = { fleetKpis: { pendingDecisionCount: 3, stalledGoalCount: 2 } };
const learning = { learn_next: [{ id: 'settings.keys' }, { id: 'meeting_dictation' }] };
const data = { home, roster, learning } as Snapshot;

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  vi.mocked(isNativeDesktop).mockReturnValue(true);
  get.mockImplementation(async url => {
    if (url === '/api/agents/roster') return roster;
    if (url === '/api/onboarding/status') return learning;
    if (url === '/api/dashboard/insights') return home;
    if (url === '/api/desktop/readiness') return { supported: true, flag_enabled: false, accessibility_granted: false };
    throw new Error('Unexpected request');
  });
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  useCommandCenter.setState(original, true);
  vi.clearAllMocks();
  vi.useRealTimers();
});

it('ranks pending actions above learning and ignores unknown lessons and unavailable destinations', () => {
  const local = { waiting: false, voiceFailed: false };
  const inbox = { ...actions[0], id: 'decisions' };
  expect(nextStep([...actions, inbox], data, local)?.reason).toContain('3 decisions');
  expect(nextStep([...actions, inbox], data, { ...local, waiting: true })?.action.id).toBe('chat');
  expect(nextStep(actions, data, { ...local, route: 'disabled' })?.action.id).toBe('settings.models');
  expect(nextStep(actions, data, local)?.action.id).toBe('record');
  expect(workerStatus(data, 'initiative')).toBe('Off');
  expect(workerStatus(data, 'playbook')).toBe('On · no runs yet');
  expect(workerStatus({}, 'initiative')).toBe('Status unknown');
});

it('opens the guide on demand and preserves keyboard search and overlay ownership on return', async () => {
  await act(async () => { root.render(<QuickActions close={vi.fn()} />); });
  expect(get).not.toHaveBeenCalled();
  const input = document.querySelector('[role=combobox]')!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'computer use');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => { input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
  expect(button('Check this Mac')).toBeTruthy();
  expect(get).toHaveBeenCalledTimes(3);
  expect(useCommandCenter.getState().overlayBlockingBrowser).toBe(1);
  await click('Find actions');
  expect(document.activeElement).toBe(document.querySelector('[role=combobox]'));
  expect((document.activeElement as HTMLInputElement).value).toBe('computer use');
  expect(useCommandCenter.getState().chatMessages).toHaveLength(0);
});

it('checks local prerequisites only on request and never reads apps or performs actions', async () => {
  await act(async () => { root.render(<Guide initial="Computer" actions={actions} choose={choose} />); });
  expect(get.mock.calls.some(([url]) => url.includes('desktop'))).toBe(false);
  await click('Check this Mac');
  expect(host.textContent).toContain('Control switch · Off');
  expect(host.textContent).toContain('Accessibility · Missing');
  expect(host.textContent).toContain('Desktop extension · Enabled');
  expect(get.mock.calls.filter(([url]) => url.includes('desktop')).map(([u]) => u)).toEqual(['/api/desktop/readiness']);
  expect(get.mock.calls.every(([, init]) => init?.method === undefined)).toBe(true);
  expect(choose).not.toHaveBeenCalled();
  get.mockRejectedValueOnce(new Error('Offline'));
  await click('Check again');
  expect(host.textContent).toContain('Couldn’t verify this Mac');
  expect(host.textContent).not.toContain('Accessibility · Missing');
  vi.mocked(isNativeDesktop).mockReturnValue(false);
  await click('Memory');
  await click('Computer');
  expect(button('Check this Mac')).toBeUndefined();
});

it('keeps independent results, bounds stalled reads, aborts late responses and lets the user retry', async () => {
  vi.useFakeTimers();
  let finish!: (response: unknown) => void;
  get.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  await act(async () => { root.render(<Guide initial="Memory" actions={actions} choose={choose} />); });
  await act(async () => { await vi.advanceTimersByTimeAsync(6100); });
  expect(host.textContent).toContain('Couldn’t verify Home');
  expect(host.textContent).toContain('On · no runs yet');
  expect(get.mock.calls[0][1]?.signal?.aborted).toBe(true);
  await click('Refresh');
  await act(async () => { finish(null); });
  expect(host.textContent).not.toContain('Couldn’t verify');
  expect(get).toHaveBeenCalledTimes(6);
});
