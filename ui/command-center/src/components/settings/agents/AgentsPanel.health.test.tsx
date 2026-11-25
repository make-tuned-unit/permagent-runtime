/**
 * @vitest-environment jsdom
 *
 * Agent health on Settings → Agents: every row says, in one plain line, whether
 * the agent is actually working. One fixture row per derived state.
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

vi.mock('../../../lib/api', () => ({
  apiFetch: vi.fn(),
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
  api: {
    readConfig: vi.fn(async () => null),
    upsertConfig: vi.fn(async () => ({})),
    getLibrarianSchedule: vi.fn(async () => null),
    getLibrarianStatus: vi.fn(async () => ({ entities_awaiting_context: 0 })),
    getOllamaStatus: vi.fn(async () => ({ reachable: false, installed: [], running: [] })),
    runLibrarianNow: vi.fn(async () => ({})),
  },
}));

vi.mock('../../../lib/store', () => {
  const state = () => ({
    pendingAgentFocus: null,
    clearPendingAgentFocus: () => {},
    focusWorldAgent: () => true,
    openAgentSettings: () => {},
  });
  return {
    useCommandCenter: Object.assign(
      (selector: (s: Record<string, unknown>) => unknown) => selector(state()),
      { getState: state },
    ),
  };
});

import { AgentsPanel } from './AgentsPanel';
import { apiFetch } from '../../../lib/api';
import type { WorkReview } from '../../../lib/agentsApi';
import { healthRoster } from './agentHealthFixture';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const apiFetchMock = vi.mocked(apiFetch);

const NOW = Date.parse('2026-11-24T12:00:00Z');
const HEALTH_ROSTER = healthRoster(NOW);

const EMPTY_WORK: WorkReview = {
  activity: { attribution: 'actor_exact_match', status: 'ok', items: [], truncated: false },
  goals: { status: 'ok', items: [], truncated: false },
  spend: { status: 'ok', items: [], truncated: false },
  scheduled_jobs: { status: 'ok', items: [], truncated: false },
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(NOW);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  apiFetchMock.mockReset();
  apiFetchMock.mockImplementation(async (endpoint: string) => {
    if (endpoint === '/api/agents/roster') return HEALTH_ROSTER as never;
    if (/^\/api\/agents\/[^/?]+\/work/.test(endpoint)) return EMPTY_WORK as never;
    throw new Error(`unexpected fetch ${endpoint}`);
  });
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

async function mount() {
  await act(async () => { root.render(<AgentsPanel goto={vi.fn()} />); });
  await act(async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); });
}

const line = (id: string) => container.querySelector(`[data-testid="health-line-${id}"]`);

describe('agent health on the roster', () => {
  it('shows one plain status line per derived state', async () => {
    await mount();
    expect(line('growth_measurement')?.textContent).toBe('Last worked 2 days ago');
    expect(line('forecaster')?.textContent).toBe('Late — last worked 21 days ago');
    expect(line('council')?.textContent).toBe('Stopped 6 days ago — refused: over budget');
    expect(line('librarian')?.textContent).toBe('Off');
    expect(line('scheduler')?.textContent).toBe('Paused since Nov 12 after 3 failures');
    expect(line('concierge')?.textContent).toBe('Never run');
  });

  it('tags each line with its state so the tone can be asserted', async () => {
    await mount();
    expect(line('council')?.getAttribute('data-health-state')).toBe('failing');
    expect(line('growth_measurement')?.getAttribute('data-health-state')).toBe('healthy');
    expect(line('concierge')?.getAttribute('data-health-state')).toBe('never_run');
  });

  it('shows no health line for a daemon that sends none, rather than inventing one', async () => {
    await mount();
    expect(container.querySelector('[data-testid="worker-row-watcher"]')).toBeTruthy();
    expect(line('watcher')).toBeNull();
  });

  it('does not say "Always on" beside "Off" for an agent switched off outside a gate', async () => {
    await mount();
    expect(container.querySelector('[data-testid="gate-chip-librarian"]')?.textContent).toBe('off');
    expect(container.querySelector('[data-testid="gate-chip-growth_measurement"]')?.textContent).toBe('Always on');
  });

  it('lists the pipelines with the same line', async () => {
    await mount();
    expect(line('transcription')?.textContent).toBe('Never run');
    expect(line('briefings')?.textContent).toBe('Stopped 30 days ago — briefings are piling up unread');
  });

  it('never prints a raw error: only the daemon\'s plain label reaches the page', async () => {
    await mount();
    expect(container.textContent).not.toContain('over_budget');
  });
});
