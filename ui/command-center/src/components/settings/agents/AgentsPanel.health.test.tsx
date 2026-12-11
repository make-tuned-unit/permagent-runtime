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
    getCouncilMembers: vi.fn(async () => ({ seats: [], exclude: [] })),
    putCouncilMembers: vi.fn(async () => ({ seats: [], exclude: [] })),
    getOllamaStatus: vi.fn(async () => ({ reachable: false, installed: [], running: [] })),
    runLibrarianNow: vi.fn(async () => ({})),
  },
}));

const store = vi.hoisted(() => ({
  pendingAgentFocus: null as string | null,
  openGoalDetail: vi.fn(),
  openDecisionInbox: vi.fn(() => false),
}));

vi.mock('../../../lib/store', () => {
  const state = () => ({
    pendingAgentFocus: store.pendingAgentFocus,
    clearPendingAgentFocus: () => { store.pendingAgentFocus = null; },
    focusWorldAgent: () => true,
    openAgentSettings: () => {},
    openGoalDetail: store.openGoalDetail,
    openDecisionInbox: store.openDecisionInbox,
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
import { getThemedColors } from '../../../styles/tokens';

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
let workFixture: WorkReview = EMPTY_WORK;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(NOW);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  store.pendingAgentFocus = null;
  store.openGoalDetail.mockReset();
  store.openDecisionInbox.mockReset().mockReturnValue(false);
  workFixture = EMPTY_WORK;
  apiFetchMock.mockReset();
  apiFetchMock.mockImplementation(async (endpoint: string) => {
    if (endpoint === '/api/agents/roster') return HEALTH_ROSTER as never;
    if (/^\/api\/agents\/[^/?]+\/work/.test(endpoint)) return workFixture as never;
    const detail = endpoint.match(/^\/api\/agents\/([^/?]+)(?:\?kind=worker)?$/);
    if (detail) {
      const w = HEALTH_ROSTER.workers.find(x => x.id === detail[1]);
      if (w) return { kind: 'worker', ...w } as never;
    }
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
    expect(line('financier')?.textContent).toBe('Off — not set up');
    expect(line('onboarding_coach')?.textContent).toBe('Last offered a hint 2 days ago');
    expect(line('scheduler')?.textContent).toBe('Paused since Nov 12 after 3 failures');
    expect(line('concierge')).toBeNull();
  });

  it('tags each line with its state so the tone can be asserted', async () => {
    await mount();
    expect(line('council')?.getAttribute('data-health-state')).toBe('failing');
    expect(line('growth_measurement')?.getAttribute('data-health-state')).toBe('healthy');
    expect(line('concierge')).toBeNull();
  });

  it('opens only resolvable goal references and routes decision references to Home review', async () => {
    workFixture = {
      ...EMPTY_WORK,
      activity: {
        attribution: 'actor_exact_match', status: 'ok', truncated: false,
        items: [
          { id: 'goal-ref', ts: 'today', kind: 'goal_state_changed', actor: 'council', title: 'Goal advanced', detail: null, ref_kind: 'goal', ref_id: 'g-activity', goal_project_id: 'p-activity' },
          { id: 'unresolved-goal-ref', ts: 'today', kind: 'goal_state_changed', actor: 'council', title: 'Goal reference incomplete', detail: null, ref_kind: 'goal', ref_id: 'g-missing-project', goal_project_id: null },
          { id: 'decision-ref', ts: 'today', kind: 'decision_answered', actor: 'council', title: 'Decision answered', detail: null, ref_kind: 'decision', ref_id: 'd-activity', goal_project_id: null },
        ],
      },
      goals: {
        status: 'ok', truncated: false,
        items: [{ id: 'g-9', title: 'Ship the review panel', project_id: 'p-9', state: 'review', updated_at: 'today', review_decisions: { status: 'ok', items: [], truncated: false } }],
      },
    };
    await mount();
    await act(async () => { (container.querySelector('[data-testid="worker-row-council"]') as HTMLElement).click(); });
    await act(async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); });

    expect(container.textContent).toContain('Pending review');
    expect(container.querySelector('[data-testid="work-activity-goal-goal-ref"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="work-activity-goal-unresolved-goal-ref"]')).toBeNull();
    await act(async () => {
      (container.querySelector('[data-testid="work-activity-goal-goal-ref"]') as HTMLButtonElement).click();
    });
    expect(store.openGoalDetail).toHaveBeenCalledWith('p-activity', 'g-activity');

    await act(async () => {
      (container.querySelector('[data-testid="work-goal-open-g-9"]') as HTMLButtonElement).click();
    });
    expect(store.openGoalDetail).toHaveBeenCalledWith('p-9', 'g-9');

    await act(async () => {
      (container.querySelector('[data-testid="work-activity-decision-decision-ref"]') as HTMLButtonElement).click();
    });
    expect(store.openDecisionInbox).toHaveBeenCalledOnce();
    expect(container.textContent).toContain('Decision Review is on Home, and no workspace holds Home.');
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
    expect(line('transcription')?.textContent).toBe('No result yet');
    expect(line('meeting_transcription')?.textContent).toBe('Not working since 3 days ago — could not transcribe');
    expect(line('briefings')?.textContent).toBe('Not working since 30 days ago — briefings are piling up unread');
  });

  it('never prints a raw error: only the daemon\'s plain label reaches the page', async () => {
    await mount();
    expect(container.textContent).not.toContain('over_budget');
  });

  // B1: the notice's link can be a pipeline id. It used to render "The roster
  // the daemon returned has no agent named briefings".
  it('a notice link to a pipeline lands on its row, not on the unknown-agent warning', async () => {
    store.pendingAgentFocus = 'briefings';
    await mount();
    expect(container.textContent).not.toContain('has no agent named');
    const row = container.querySelector('[data-testid="pipeline-row-briefings"]');
    expect(row).toBeTruthy();
    expect(row?.getAttribute('aria-current') ?? row?.getAttribute('aria-selected')).toBeTruthy();
  });

  it('a link to a worker still opens its detail page, and a truly unknown id still warns', async () => {
    store.pendingAgentFocus = 'playbook';
    await mount();
    expect(container.querySelector('[data-testid="health-block-playbook"]')).toBeTruthy();
  });

  it('a link to an id that is neither worker, persona nor pipeline still warns', async () => {
    store.pendingAgentFocus = 'no_such_agent';
    await mount();
    expect(container.textContent).toContain('no agent named no_such_agent');
  });

  // H4: the page the notice opens says what stopped and why.
  it('the detail page shows the health line and its facts', async () => {
    store.pendingAgentFocus = 'playbook';
    await mount();
    const block = container.querySelector('[data-testid="health-block-playbook"]');
    expect(block?.textContent).toContain('Stopped 6 days ago — its model is missing');
    expect(block?.textContent).toContain('Expected: daily');
    expect(block?.textContent).toContain('Failing since');
  });

  // H5: colour only for problems, and the shared cyan `ok` tone is not used.
  it('colours a problem line with the danger ink and a healthy line with the neutral ink', async () => {
    await mount();
    const colors = getThemedColors();
    const ink = (id: string) => (line(id) as HTMLElement).style.color;
    const asRgb = (hex: string) => {
      const n = hex.replace('#', '');
      return `rgb(${parseInt(n.slice(0, 2), 16)}, ${parseInt(n.slice(2, 4), 16)}, ${parseInt(n.slice(4, 6), 16)})`;
    };
    expect(ink('council')).toBe(asRgb(colors.dangerOnGlass));
    expect(ink('growth_measurement')).toBe(asRgb(colors.textMutedOnGlass));
    expect(ink('growth_measurement')).not.toBe(asRgb(colors.cyan));
  });

  it('hides the "Idle" live pill beside a red "Stopped" line', async () => {
    await mount();
    expect(container.querySelector('[data-testid="live-status-council"]')).toBeNull();
    expect(container.querySelector('[data-testid="live-status-growth_measurement"]')).toBeTruthy();
  });
});
