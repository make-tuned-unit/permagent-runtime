/**
 * @vitest-environment jsdom
 *
 * Send for actions that passed the evidence check: one goal now; for a
 * two-step action, the tracking first and the change once it has arrived.
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));
vi.mock('../../lib/api', () => ({ apiFetch, getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));

import { ActionCard } from './ActionCard';
import type { GrowthAction } from './growTypes';
import { getThemedColors } from '../../styles/tokens';
import type { Project } from '../projects/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const colors = getThemedColors();
const project = {
  id: 'p1', slug: 'p1', name: 'GrocerySaver', description: '', status: 'active',
  rootPath: '/repo', siteUrl: null, repoUrl: null, tags: [], metadataJson: {},
  createdAt: '2026-08-01T00:00:00Z', updatedAt: '2026-08-01T00:00:00Z',
  lastOpenedAt: '2026-08-01T00:00:00Z',
} as Project;

function action(over: Record<string, unknown> = {}, phase?: string): GrowthAction {
  return {
    title: 'Add search to the home page',
    evidenceStatus: 'verified',
    actionMode: 'implementation',
    evidence: '25 pageviews',
    recommendation: 'Put search on the home page.',
    steps: [],
    artifactKind: 'prompt',
    artifact: 'Add a search box.',
    category: 'conversion',
    impact: 'high',
    confidence: 'medium',
    identity: {
      id: 'a1', status: phase ? 'in_progress' : 'suggested', targetMetric: null, targetDir: null,
      verifiedBy: null, verifiedAt: null, outcomes: [],
      ...(phase ? { tracking: { twoStep: {
        phase, events: ['search_performed'], step1Prompt: 'Add tracking.', changePrompt: 'Add a search box.',
      } } } : {}),
    },
    ...over,
  } as unknown as GrowthAction;
}

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  apiFetch.mockReset();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); });

async function render(a: GrowthAction) {
  await act(async () => {
    root.render(<ActionCard project={project} action={a} colors={colors} lane="actions" onChanged={() => {}} />);
  });
}
function send(): HTMLButtonElement {
  return container.querySelector('[data-testid="action-send-goal"]') as HTMLButtonElement;
}

describe('Send on gated actions', () => {
  it('a verified analyst action shows Send and posts it with no step', async () => {
    apiFetch.mockResolvedValue({ goal: { goalId: 'g1', goalState: 'ready', created: true }, started: 1, step: 1 });
    await render(action());
    expect(send().textContent).toBe('Send');
    await act(async () => { send().click(); });
    expect(apiFetch).toHaveBeenCalledWith('/api/projects/p1/growth-actions/a1/send', { method: 'POST' });
  });

  it('an unverified analyst action has no Send', async () => {
    await render(action({ evidenceStatus: 'unverified', actionMode: 'unknown' }));
    expect(send()).toBeNull();
  });

  it('a card the Council did not debate is still sendable and says so', async () => {
    await render(action({ council: { status: 'not_debated', reason: 'Not debated by the Council: the Council is off.', dissent: [], seats: 0 } }));
    expect(container.textContent).toContain('Not debated');
    expect(send().disabled).toBe(false);
  });

  it('a two-step action with its before-reading frozen sends the change', async () => {
    apiFetch.mockResolvedValue({ goal: { goalId: 'g2', goalState: 'ready', created: true }, started: 1, step: 2 });
    await render(action({}, 'baseline_ready'));
    expect(send().textContent).toBe('Send the change');
    await act(async () => { send().click(); });
    expect(apiFetch).toHaveBeenCalledWith('/api/projects/p1/growth-actions/a1/send?step=2', { method: 'POST' });
    expect(container.querySelector('[data-testid="action-sent-goal"]')?.textContent).toContain('for the change');
  });

  it('while the tracking is still arriving Send is shown but disabled', async () => {
    await render(action({}, 'accruing'));
    expect(send().disabled).toBe(true);
  });

  it('step 1 of a two-step action says the change is offered once the events arrive', async () => {
    apiFetch.mockResolvedValue({ goal: { goalId: 'g3', goalState: 'ready', created: true }, started: 1, step: 1 });
    await render(action({}, 'instrumenting'));
    expect(send().textContent).toBe('Send tracking first');
    await act(async () => { send().click(); });
    expect(container.querySelector('[data-testid="action-sent-goal"]')?.textContent)
      .toContain('The change is offered once the tracking events have arrived.');
  });
});
