/** @vitest-environment jsdom
 *
 * End-to-end wiring for the dagK/ux-automate lane's page-level items:
 *  - A2: the schedule reads in English; the raw cron shows on hover/focus.
 *  - A5: the sticky section jump bar is mounted and lists the real sections.
 *  - A6: the job-health strip is mounted and reads /api/job-health.
 *  - Benchmark research §4: "next run" on the row, and an unacknowledged
 *    failure is a persistent, clickable alert that opens the failing run.
 *
 * These are wiring tests — the per-rule logic (lastFailure, summarizeHealth,
 * cron parsing) is pinned in scheduleHealth.test.ts / jobHealthModel.test.ts
 * / schedule-format.test.ts. This only proves AutomateView actually calls
 * them and renders what they return, which `AutomateView.tsx` failed to do
 * for A5/A6 until this pass (JobHealthStrip/SectionNav were built but never
 * mounted — tsc even flagged them as unused).
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const scheduleEventHarness = vi.hoisted(() => ({ callback: null as (() => void) | null }));
vi.mock('../../lib/api', async importOriginal => ({
  ...await importOriginal<typeof import('../../lib/api')>(), apiFetch: vi.fn(),
}));
vi.mock('../../lib/useScheduleEvents', () => ({ useScheduleEvents: (callback: () => void) => { scheduleEventHarness.callback = callback; } }));

import { AutomateView } from './AutomateView';
import { apiFetch } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { WorkspaceVisible } from '../../lib/workspaceVisibility';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const okJob = {
  id: 'digest-mailer', source: 'x', cron: '0 9 * * 1-5', last_run: '2026-09-24T09:00:00Z',
  currently_running: false, paused: false, current_session_id: null, process_start_time: null,
  worker_persona: null, display_name: 'Digest mailer', description: null, starter_id: null,
  starter_version: null, user_customized: null, version: null, embedded_version: null,
  last_status: 'ok', next_run: '2026-09-29T09:00:00Z',
};

const failingJob = {
  ...okJob,
  id: 'flight-monitor', display_name: 'Flight monitor', last_status: 'error',
  last_error: 'invalid config: Unknown extension: bravesearch', next_run: null,
};

// QA 2026-09-25: this exact combination — running right now, with no
// completed run on record yet — read as "RUNNING NOW" / "Never run yet ·
// 12 runs" on the same card.
const runningJob = {
  ...okJob,
  id: 'downloads-sweep', display_name: 'Downloads sweep', last_run: null,
  currently_running: true, process_start_time: new Date(Date.now() - 6 * 60_000).toISOString(),
  last_status: null, next_run: null, run_count: 12,
};

let jobsFixture: unknown[] = [okJob];
let healthFixture: unknown = { jobs: [{ id: 'digest-mailer', label: 'Digest mailer', cadence: 'weekdays', outcome: 'ok' }] };
let healthResponses: Array<unknown | Promise<unknown>> = [];
let sourceResponses: Record<string, Array<unknown | Promise<unknown>>> = {};
let postedFailureBatches: Array<Array<{ id: string; failure_id: string }>> = [];
let acknowledgeHandler: (failures: Array<{ id: string; failure_id: string }>, batch: number) => unknown | Promise<unknown> = async () => ({});
let healthGetCount = 0;

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  localStorage.clear();
  jobsFixture = [okJob];
  healthFixture = { jobs: [{ id: 'digest-mailer', label: 'Digest mailer', cadence: 'weekdays', outcome: 'ok' }] };
  healthResponses = [];
  sourceResponses = {};
  postedFailureBatches = [];
  acknowledgeHandler = async () => ({});
  healthGetCount = 0;
  scheduleEventHarness.callback = null;
  useCommandCenter.setState({ loadSkills: async () => {}, loadProposals: async () => {}, skills: [], proposals: [] } as never);
  vi.mocked(apiFetch).mockReset().mockImplementation((async (url: string, options?: RequestInit) => {
    const queued = sourceResponses[url];
    if (queued?.length) return await queued.shift();
    if (url === '/schedule/list') return { jobs: jobsFixture };
    if (url === '/api/job-health') {
      healthGetCount += 1;
      return await (healthResponses.shift() ?? healthFixture);
    }
    if (url === '/api/job-health/acknowledge') {
      const body = JSON.parse(String(options?.body ?? '{}')) as { failures: Array<{ id: string; failure_id: string }> };
      postedFailureBatches.push(body.failures);
      return await acknowledgeHandler(body.failures, postedFailureBatches.length);
    }
    if (url.startsWith('/schedule/sessions_recent')) {
      return { sessions: { 'flight-monitor': [{ id: 'run-1', name: 'run', createdAt: '2026-09-20T06:00:00Z', workingDir: '/x', scheduleId: 'flight-monitor', messageCount: 3, totalTokens: null, inputTokens: null, outputTokens: null }] } };
    }
    if (url === '/config/extensions') return { extensions: [], warnings: [] };
    if (url === '/api/runs') return { runs: [] };
    if (url === '/schedule/digest-mailer/inspect') {
      return {
        sessionId: null, processStartTime: null, runningDurationSeconds: null,
        recipe: { title: 'Digest mailer', description: 'x', extensions: ['gmail', 'developer'], instructionsPreview: 'Read mail…',
          modelRoute: { provider: 'ollama', model: 'digest-local', inheritsProvider: false, inheritsModel: false } },
        nextRuns: ['2026-09-29T09:00:00Z', '2026-09-30T09:00:00Z', '2026-10-01T09:00:00Z'],
      };
    }
    return {};
  }) as never);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); localStorage.clear(); scheduleEventHarness.callback = null; });

async function settle() {
  for (let i = 0; i < 6; i++) await act(async () => { await Promise.resolve(); });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

it('reviews an approved draft and explicitly schedules it once', async () => {
  const draft = { scheduleId: 'initiative-42', title: 'Review repeated command', task: 'Perform the recurring task represented by this observed command: "wc -l ./fixture-notes.txt". Verify the working directory, arguments, and scope before acting. If any are unclear, report what needs clarification. Summarize the result.' };
  sourceResponses['/api/decisions/automation-drafts'] = [[draft], []];
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  const review = [...container.querySelectorAll('button')].find(button => button.textContent?.includes('Review and schedule'))!;
  expect(review).toBeTruthy();
  expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url === '/schedule/create')).toBe(false);
  await act(async () => { review.click(); });
  const dialog = document.querySelector('[role="dialog"]')!;
  expect(dialog.querySelector('textarea')?.value).toBe(draft.task);
  expect(dialog.querySelector('input[name="cron"]:checked')).toBeNull();
  const submit = [...dialog.querySelectorAll('button')].find(button => button.textContent?.includes('Create automation'))!;
  await act(async () => { submit.click(); });
  await settle();
  expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url === '/schedule/create')).toBe(false);
  await act(async () => { dialog.querySelector<HTMLInputElement>('input[name="cron"]')!.click(); });
  await act(async () => { submit.click(); });
  await settle();
  const writes = vi.mocked(apiFetch).mock.calls.filter(([url]) => url === '/schedule/create');
  expect(writes).toHaveLength(1);
  expect(JSON.parse(String(writes[0][1]?.body))).toMatchObject({ id: draft.scheduleId, recipe: { prompt: draft.task } });
  expect(container.textContent).not.toContain('Review and schedule');
});

it('A6: mounts the job-health strip and reads it from /api/job-health', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  const strip = container.querySelector('[data-testid="job-health-strip"]');
  expect(strip).toBeTruthy();
  expect(strip!.getAttribute('data-state')).toBe('ok');
  expect(strip!.textContent).toContain('No current job-health problems reported');
});

it('A6: blank setup with paused starters and a healthy audit check does not claim jobs are running', async () => {
  jobsFixture = Array.from({ length: 5 }, (_, index) => ({
    ...okJob, id: `starter-${index}`, display_name: `Starter ${index}`,
    paused: true, requires_approval: true, last_run: null, last_status: null, next_run: null,
  }));
  healthFixture = {
    all_green: true,
    jobs: [
      ...jobsFixture.map((job: any) => ({ id: job.id, label: job.display_name, cadence: 'daily', outcome: 'off' })),
      { id: 'decision_audit_chain', label: 'Decision audit chain', cadence: 'built-in', outcome: 'ok' },
    ],
  };
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  const strip = container.querySelector('[data-testid="job-health-strip"]')!;
  expect(strip.getAttribute('data-state')).toBe('paused');
  expect(strip.textContent).toContain('5 schedules paused — 5 need review before enabling');
  expect(strip.textContent).not.toMatch(/everything is running|jobs healthy/i);
  expect(container.textContent).toContain('Review Needed');
});

it('A6: a daemon that will not answer /api/job-health reads "unknown", not green', async () => {
  healthFixture = { error: 'connection refused' };
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  const strip = container.querySelector('[data-testid="job-health-strip"]')!;
  expect(strip.getAttribute('data-state')).toBe('unknown');
});

it('keeps a hidden Automate workspace quiet, then catches up once per schedule source when shown', async () => {
  vi.useFakeTimers();
  try {
    await act(async () => { root.render(<WorkspaceVisible.Provider value={false}><AutomateView /></WorkspaceVisible.Provider>); });
    await settle();
    scheduleEventHarness.callback?.();
    await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
    const sourceCalls = (source: string) => vi.mocked(apiFetch).mock.calls.filter(([url]) => url === source).length;
    expect(sourceCalls('/schedule/list')).toBe(0);
    expect(sourceCalls('/schedule/sessions_recent?limit=5')).toBe(0);
    expect(sourceCalls('/api/job-health')).toBe(0);
    expect(sourceCalls('/api/runs')).toBe(0);

    await act(async () => { root.render(<WorkspaceVisible.Provider value={true}><AutomateView /></WorkspaceVisible.Provider>); });
    await settle();
    expect(sourceCalls('/schedule/list')).toBe(1);
    expect(sourceCalls('/schedule/sessions_recent?limit=5')).toBe(1);
    expect(sourceCalls('/api/job-health')).toBe(1);
    expect(sourceCalls('/api/runs')).toBe(1);
  } finally {
    vi.useRealTimers();
  }
});

it('invalidates every in-flight schedule read on hide before catching up once on show', async () => {
  const oldJobs = deferred<{ jobs: unknown[] }>();
  const oldHistory = deferred<{ sessions: Record<string, unknown[]> }>();
  const oldHealth = deferred<unknown>();
  const oldRuns = deferred<{ runs: unknown[] }>();
  sourceResponses = {
    '/schedule/list': [oldJobs.promise],
    '/schedule/sessions_recent?limit=5': [oldHistory.promise],
    '/api/runs': [oldRuns.promise],
  };
  healthResponses = [oldHealth.promise, healthFixture];
  await act(async () => { root.render(<WorkspaceVisible.Provider value={true}><AutomateView /></WorkspaceVisible.Provider>); });
  await settle();
  expect(vi.mocked(apiFetch).mock.calls.filter(([url]) => url === '/api/job-health')).toHaveLength(1);

  await act(async () => { root.render(<WorkspaceVisible.Provider value={false}><AutomateView /></WorkspaceVisible.Provider>); });
  await act(async () => {
    oldJobs.resolve({ jobs: [{ ...okJob, id: 'late', display_name: 'Late result' }] });
    oldHistory.resolve({ sessions: {} });
    oldHealth.resolve({ all_green: false, jobs: [{ id: 'late', label: 'Late', cadence: 'daily', outcome: 'failed' }] });
    oldRuns.resolve({ runs: [] });
    await Promise.resolve();
  });
  await settle();
  expect(container.textContent).not.toContain('Late result');

  await act(async () => { root.render(<WorkspaceVisible.Provider value={true}><AutomateView /></WorkspaceVisible.Provider>); });
  await settle();
  const callsFor = (source: string) => vi.mocked(apiFetch).mock.calls.filter(([url]) => url === source).length;
  expect(callsFor('/schedule/list')).toBe(2);
  expect(callsFor('/schedule/sessions_recent?limit=5')).toBe(2);
  expect(callsFor('/api/job-health')).toBe(2);
  expect(callsFor('/api/runs')).toBe(2);
  expect(container.textContent).toContain('Digest mailer');
  expect(container.textContent).not.toContain('Late result');
});

it('clears more than 100 snapshot incidents in bounded chunks, reports partial success, and does not retry', async () => {
  const count = 101;
  const incidents = Array.from({ length: count }, (_, index) => {
    const id = `failed-${index}`;
    const failure_id = index.toString(16).padStart(64, '0');
    return { id, failure_id, label: id, cadence: 'daily', outcome: 'failed' as const, failure_streak: 1 };
  });
  jobsFixture = incidents.map(incident => ({ ...failingJob, id: incident.id, display_name: incident.label }));
  healthFixture = { all_green: false, jobs: incidents };
  healthResponses = [healthFixture, {
    all_green: false,
    jobs: incidents,
    acknowledged_failures: incidents.slice(0, 100).map(({ id, failure_id }) => ({ id, failure_id })),
  }];
  acknowledgeHandler = async (_batch, number) => {
    if (number === 2) throw new Error('409: one failure changed');
    return {};
  };

  await act(async () => { root.render(<AutomateView />); });
  await settle();
  expect(container.querySelectorAll('[data-testid="job-health-problem"]')).toHaveLength(count);
  const clear = container.querySelector('[data-testid="clear-stale-failures"]') as HTMLButtonElement;
  await act(async () => { clear.click(); await Promise.resolve(); });
  await settle();

  expect(postedFailureBatches.map(batch => batch.length)).toEqual([100, 1]);
  expect(healthGetCount).toBe(2); // initial read plus one post-batch refresh
  expect(container.textContent).toContain('Acknowledged 100 of 101 failures. 1 could not be acknowledged');
  expect(container.querySelectorAll('[data-testid="job-health-problem"]')).toHaveLength(1);
});

it('ignores an older health poll that resolves after a clear click and its final refresh', async () => {
  jobsFixture = [failingJob];
  const failureId = 'f'.repeat(64);
  const failingDigest = { all_green: false, jobs: [{ id: 'flight-monitor', label: 'Flight monitor', cadence: 'daily', outcome: 'failed', last_run: failingJob.last_run, failure_id: failureId }] };
  const delayedOldRead = deferred<unknown>();
  healthResponses = [failingDigest, delayedOldRead.promise, {
    ...failingDigest, acknowledged_failures: [{ id: 'flight-monitor', failure_id: failureId }],
  }];
  await act(async () => { root.render(<AutomateView />); });
  await settle();

  await act(async () => { scheduleEventHarness.callback?.(); });
  await settle();
  expect(healthGetCount).toBe(2);
  await act(async () => { (container.querySelector('[data-testid="clear-stale-failures"]') as HTMLButtonElement).click(); await Promise.resolve(); });
  await settle();
  expect(container.querySelector('[data-testid="job-health-strip"]')?.getAttribute('data-state')).toBe('acknowledged');

  await act(async () => { delayedOldRead.resolve(failingDigest); await Promise.resolve(); });
  await settle();
  expect(container.querySelector('[data-testid="job-health-strip"]')?.getAttribute('data-state')).toBe('acknowledged');
  expect(healthGetCount).toBe(3);
});

it('does not issue a refresh or update the strip when an acknowledgement request finishes after unmount', async () => {
  jobsFixture = [failingJob];
  const failureId = 'e'.repeat(64);
  healthFixture = { all_green: false, jobs: [{ id: 'flight-monitor', label: 'Flight monitor', cadence: 'daily', outcome: 'failed', failure_id: failureId }] };
  const delayedPost = deferred<unknown>();
  acknowledgeHandler = () => delayedPost.promise;
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  await act(async () => { (container.querySelector('[data-testid="clear-stale-failures"]') as HTMLButtonElement).click(); await Promise.resolve(); });
  expect(postedFailureBatches).toHaveLength(1);

  act(() => root.unmount());
  root = createRoot(container);
  await act(async () => { delayedPost.resolve({}); await Promise.resolve(); });
  await settle();
  expect(healthGetCount).toBe(1);
  expect(container.querySelector('[data-testid="job-health-strip"]')).toBeNull();
});

it('selects actual views without losing their collections or issuing writes', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  const nav = container.querySelector('[role="tablist"][aria-label="Automate views"]')!;
  expect(nav).toBeTruthy();
  for (const name of ['automations', 'activity', 'skills']) {
    const button = nav.querySelector(`[aria-controls="automate-view-${name}"]`)!;
    await act(async () => button.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(button.getAttribute('aria-selected')).toBe('true');
    for (const other of ['automations', 'activity', 'skills']) {
      expect((container.querySelector(`#automate-view-${other}`) as HTMLElement).hidden).toBe(other !== name);
    }
  }
  expect(container.querySelector('#automate-view-skills')!.textContent).toContain('Learned');
  expect(container.querySelector('#automate-view-skills')!.textContent).toContain('Installed');
  expect(vi.mocked(apiFetch).mock.calls.every(([, opts]) => !opts?.method || opts.method === 'GET')).toBe(true);
  expect(container.textContent).not.toContain('all resting');
});

it('requests the skills library only when it is first shown', async () => {
  const loadSkills = vi.fn(async () => {});
  const loadProposals = vi.fn(async () => {});
  useCommandCenter.setState({ loadSkills, loadProposals });
  await act(async () => { root.render(<AutomateView />); });
  const choose = async (section: string) => act(async () => {
    container.querySelector<HTMLButtonElement>(`[aria-controls="automate-view-${section}"]`)!.click();
  });
  const extensions = () => vi.mocked(apiFetch).mock.calls.filter(([url]) => url === '/config/extensions');
  await choose('activity');
  expect(extensions()).toHaveLength(0);
  expect(loadSkills).not.toHaveBeenCalled();
  expect(loadProposals).not.toHaveBeenCalled();
  await choose('skills');
  expect(container.textContent).toContain('No extensions enabled.');
  await choose('activity');
  await choose('skills');
  expect(extensions()).toHaveLength(1);
  expect(loadSkills).toHaveBeenCalledOnce();
  expect(loadProposals).toHaveBeenCalledOnce();
});

it('filters the available history before limiting results and clears the filter when closed', async () => {
  const sessions = Object.fromEntries(Array.from({ length: 12 }, (_, i) => [
    i === 0 ? 'spring-garden' : 'project-' + i,
    [{ id: 'run-' + i, name: 'weekly', createdAt: new Date(1000 * i).toISOString(), messageCount: 1 }],
  ]));
  sourceResponses = { '/schedule/sessions_recent?limit=5': [{ sessions }] };
  await act(async () => { root.render(<AutomateView />); });
  const activity = container.querySelector<HTMLElement>('#automate-view-activity')!;
  expect(activity.children).toHaveLength(0);
  act(() => container.querySelector<HTMLButtonElement>('[aria-controls="automate-view-activity"]')!.click());
  const rows = () => activity.querySelectorAll('button.pa-btn--row');
  expect(rows()).toHaveLength(10);
  expect(activity.textContent).not.toMatch(/garden/i);
  const toggle = container.querySelector<HTMLButtonElement>('button[aria-controls="automate-filter"]')!;
  act(() => toggle.click());
  const input = container.querySelector<HTMLInputElement>('#automate-filter')!;
  const enter = (value: string) => act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  enter('garden');
  expect(rows()).toHaveLength(1);
  expect(activity.textContent).toMatch(/garden/i);
  expect(activity.textContent).not.toContain('✓');
  enter('winter');
  expect(activity.textContent).toContain('No recent runs match');
  act(() => toggle.click());
  expect(rows()).toHaveLength(10);
});

it('keeps failed runs reviewable without labelling them successful or announcing deleted schedules', async () => {
  jobsFixture = [runningJob];
  await act(async () => { root.render(<AutomateView />); });
  jobsFixture = [{ ...runningJob, currently_running: false, last_status: 'error' }];
  await act(async () => { scheduleEventHarness.callback?.(); });
  expect(container.textContent).toContain('Downloads sweep · Run ended');
  expect(container.textContent).toContain('Review result');
  expect(container.textContent).not.toContain('completed.');
  act(() => container.querySelector<HTMLButtonElement>('[aria-label="Dismiss this notice"]')!.click());
  jobsFixture = [runningJob];
  await act(async () => { scheduleEventHarness.callback?.(); });
  jobsFixture = [];
  await act(async () => { scheduleEventHarness.callback?.(); });
  expect(container.textContent).not.toContain('Run ended');
  expect(container.textContent).toContain('No scheduled tasks');
});

it('A2: shows the schedule in English, with the raw cron on hover/focus, nowhere printed inline', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  expect(container.textContent).toContain('Weekdays at 9:00 AM');
  expect(container.textContent).not.toContain('0 9 * * 1-5');
  const scheduleEl = [...container.querySelectorAll('span[tabindex="0"]')].find(el => el.textContent === 'Weekdays at 9:00 AM') as HTMLElement;
  expect(scheduleEl).toBeTruthy();
  act(() => { scheduleEl.focus(); });
  const tip = document.querySelector('[role="tooltip"]');
  expect(tip).toBeTruthy();
  expect(tip!.textContent).toContain('0 9 * * 1-5');
});

it('benchmark §4: shows "Next <day time>" on a healthy row', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  expect(container.textContent).toContain('Next Tue');
});

it('benchmark §4: an unacknowledged failure is a persistent alert that opens the failing run in one click', async () => {
  jobsFixture = [failingJob];
  healthFixture = { jobs: [{ id: 'flight-monitor', label: 'Flight monitor', cadence: 'hourly', outcome: 'failed', failure_streak: 1 }] };
  await act(async () => { root.render(<AutomateView />); });
  await settle();

  const alertChip = [...container.querySelectorAll('button')].find(b => b.textContent?.includes('Needs attention'))!;
  expect(alertChip).toBeTruthy();
  const card = container.querySelector('[aria-label*="open the failing run"]');
  expect(card).toBeTruthy();

  act(() => { card!.dispatchEvent(new MouseEvent('click', { bubbles: true })); });
  await settle();
  // Opens the run's own detail (RunDetail — "Open conversation" is unique to
  // it), not the schedule detail panel.
  expect(container.textContent).toContain('Open conversation');

  // Acknowledged: closing back to the list, the card no longer offers to
  // re-open the run on click — it reads as an ordinary row again.
  const closeBtn = [...container.querySelectorAll('button')].find(b => b.getAttribute('aria-label') === 'Close')!;
  act(() => { closeBtn.dispatchEvent(new MouseEvent('click', { bubbles: true })); });
  expect(container.querySelector('[aria-label*="open the failing run"]')).toBeNull();
  expect(container.querySelector('[aria-label="Open details for Flight monitor"]')).toBeTruthy();
});

it('R5/R7: a running job has no card of its own — the roster row is its one entry, and opens a detail panel that never says "Never"', async () => {
  jobsFixture = [runningJob];
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  expect(container.textContent).not.toContain('Never run yet');
  // No separate "Running Now" section/heading — the roster is the one place
  // a running schedule appears above the fold.
  expect(container.textContent).not.toContain('Running Now');
  expect(container.querySelector('[role="tablist"][aria-label="Automate views"]')!.textContent).not.toContain('Running');

  // The roster row IS the running job's one entry point (no card exists for
  // it — Automations excludes a currently-running job on purpose).
  const row = container.querySelector('[aria-label="Open details for Downloads sweep"]')!;
  expect(row).toBeTruthy();
  act(() => { row.dispatchEvent(new MouseEvent('click', { bubbles: true })); });
  await settle();
  expect(container.textContent).toContain('Started');
  expect(container.textContent).not.toContain('Never');
});

it('A7: the detail panel consumes /schedule/{id}/inspect — next runs and what it can use', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  const card = container.querySelector('[aria-label="Open details for Digest mailer"]')!;
  act(() => { card.dispatchEvent(new MouseEvent('click', { bubbles: true })); });
  await settle();
  const nextRuns = container.querySelector('[data-testid="automation-next-runs"]')!;
  expect(nextRuns.textContent).toContain('Next 3 runs');
  expect(nextRuns.textContent).toMatch(/Tue|Wed|Thu/);
  const canUse = container.querySelector('[data-testid="automation-can-use"]')!;
  expect(canUse.textContent).toContain('Can use:');
  expect(canUse.textContent).toContain('gmail, developer');
  expect(container.textContent).toContain('ollama / digest-local');
  expect(container.textContent).toContain('Recipe settings');
});

it('does not call a held one-time job scheduled or active', async () => {
  jobsFixture = [{ ...okJob, cron: '', at: okJob.last_run, next_run: null, held: true }];
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  expect(container.querySelector('[data-testid="automation-state-chip"]')!.textContent).toBe('Not scheduled');
  const card = container.querySelector('[aria-label="Open details for Digest mailer"]')!;
  act(() => { card.dispatchEvent(new MouseEvent('click', { bubbles: true })); });
  await settle();
  const fields = [...container.querySelectorAll('div')].map(field => field.textContent);
  expect(fields).toContain('StatusNot scheduled');
  expect(fields).not.toContain('StatusActive');
});

it('R5: "Agents at work" never says "all resting" while a schedule the daemon says is running is on screen', async () => {
  jobsFixture = [runningJob];
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  expect(container.textContent).not.toContain('all resting');
  expect(container.textContent).toContain('1 active');
});

it('labels the new automation fields and conditional schedule controls without creating a job', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  const create = [...container.querySelectorAll('button')].find(b => b.textContent?.includes('+ Create'))!;
  act(() => create.click());
  const dialog = document.querySelector('[role="dialog"]')!;
  for (const [text, tag] of [
    ['What should we call this?', 'INPUT'], ['What should the agent do?', 'TEXTAREA'],
    ['Timezone (optional)', 'INPUT'], ['Retries on failure', 'INPUT'],
  ]) {
    const label = [...dialog.querySelectorAll('label')].find(l => l.textContent === text)!;
    expect(label.control?.tagName, text).toBe(tag);
    expect(label.control?.id).toBe(label.htmlFor);
  }
  const choose = (text: string) => {
    act(() => [...dialog.querySelectorAll('button')].find(b => b.textContent === text)!.click());
  };
  choose('One-time');
  expect(dialog.querySelector('input[type="datetime-local"]')?.getAttribute('aria-label')).toBe('Run date and time');
  expect(dialog.textContent).toContain("Uses this device's local time");
  expect(dialog.textContent).not.toContain('Timezone (optional)');
  choose('Interval');
  expect(dialog.querySelector('input[min="1"]')?.getAttribute('aria-label')).toBe('Interval amount');
  expect(dialog.querySelector('select')?.getAttribute('aria-label')).toBe('Interval unit');
  choose('Recurring');
  const presets = dialog.querySelectorAll<HTMLInputElement>('input[type="radio"]');
  const custom = presets[presets.length - 1];
  act(() => custom.click());
  expect(dialog.querySelector('input[placeholder="0 9 * * 1-5"]')?.getAttribute('aria-label')).toBe('Custom cron expression');
  expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url === '/schedule/create')).toBe(false);
});

it('one-time creation uses device-local datetime and does not carry a previously selected cron timezone', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  act(() => [...container.querySelectorAll('button')].find(button => button.textContent?.includes('+ Create'))!.click());
  const dialog = document.querySelector('[role="dialog"]')!;
  const set = (element: HTMLInputElement | HTMLTextAreaElement, value: string) => {
    const prototype = element.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    act(() => {
      Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(element, value);
      element.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };
  const field = (label: string) => [...dialog.querySelectorAll('label')].find(element => element.textContent === label)!.control as HTMLInputElement;
  set(field('What should we call this?'), 'Synthetic one-time QA');
  set(field('What should the agent do?'), 'A mocked test only.');
  set(field('Timezone (optional)'), '+05:30');
  act(() => [...dialog.querySelectorAll('button')].find(button => button.textContent === 'One-time')!.click());
  const datetime = dialog.querySelector<HTMLInputElement>('input[type="datetime-local"]')!;
  set(datetime, '2030-10-08T09:30');
  expect(document.getElementById(datetime.getAttribute('aria-describedby')!)?.textContent).toContain("Uses this device's local time");
  await act(async () => { dialog.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
  await settle();
  const create = vi.mocked(apiFetch).mock.calls.find(([url]) => url === '/schedule/create');
  expect(create).toBeTruthy();
  const payload = JSON.parse(String(create![1]!.body));
  expect(payload.at).toBe(new Date('2030-10-08T09:30').toISOString());
  expect(payload).not.toHaveProperty('tz');
  expect(payload).not.toHaveProperty('cron');
});

it('offers editable examples, previews the rate and blocks an unsafe interval before posting', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  act(() => [...container.querySelectorAll('button')].find(button => button.textContent?.includes('+ Create'))!.click());
  const dialog = document.querySelector('[role="dialog"]')!;
  const choose = (text: string) => act(() => [...dialog.querySelectorAll('button')].find(b => b.textContent === text)!.click());
  choose('Interval');
  choose('Morning priorities');
  expect(dialog.querySelector('textarea')?.value).toContain('open commitments');
  expect(dialog.querySelector('[aria-label="Start from an example"]')).toBeNull();
  expect(dialog.textContent).toContain('24 runs per day');
  const unit = dialog.querySelector('select')!;
  act(() => {
    unit.value = 'minutes';
    unit.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(dialog.textContent).toContain('between 15 minutes and 365 days');
  await act(async () => { dialog.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
  expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url === '/schedule/create')).toBe(false);
});

it('consumes navigation only when visible, preserves an edited draft and never creates on navigation', async () => {
  const { requestAutomateArea, useAppNavigationRequests } = await import('../../lib/appNavigationRequests');
  expect(requestAutomateArea('run')).toBe(false);
  expect(requestAutomateArea('create')).toBe(true);
  await act(async () => { root.render(<WorkspaceVisible.Provider value={false}><AutomateView /></WorkspaceVisible.Provider>); });
  expect(document.querySelector('[role=dialog]')).toBeNull();
  expect(useAppNavigationRequests.getState().automateArea).toEqual({ area: 'create' });
  await act(async () => { root.render(<WorkspaceVisible.Provider value><AutomateView /></WorkspaceVisible.Provider>); });
  await settle();
  expect(useAppNavigationRequests.getState().automateArea).toBeNull();
  const dialog = document.querySelector('[role=dialog]')!;
  act(() => [...dialog.querySelectorAll('button')].find(b => b.textContent === 'Project check-in')!.click());
  act(() => { requestAutomateArea('create'); });
  expect(dialog.querySelector('textarea')?.value).toContain('unresolved blockers');
  expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url === '/schedule/create')).toBe(false);
});

it('keeps the draft intact and explains how to resolve a duplicate schedule', async () => {
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  act(() => [...container.querySelectorAll('button')].find(button => button.textContent?.includes('+ Create'))!.click());
  const dialog = document.querySelector('[role=dialog]')!;
  act(() => [...dialog.querySelectorAll('button')].find(b => b.textContent === 'Meeting follow-ups')!.click());
  const prompt = dialog.querySelector('textarea')!.value;
  sourceResponses['/schedule/create'] = [Promise.reject(Object.assign(new Error('already exists'), { status: 409 }))];
  await act(async () => { dialog.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
  await settle();
  expect(dialog.textContent).toContain('choose a different name');
  expect(dialog.querySelector('textarea')!.value).toBe(prompt);
  expect(dialog.isConnected).toBe(true);
});

it('opens a schedule from search when the job list arrives, without running it', async () => {
  const { requestAutomateArea, useAppNavigationRequests } = await import('../../lib/appNavigationRequests');
  expect(requestAutomateArea('create', okJob.id)).toBe(false);
  expect(requestAutomateArea('automations', okJob.id)).toBe(true);
  await act(async () => { root.render(<AutomateView />); });
  await settle();
  expect(useAppNavigationRequests.getState().automateArea).toBeNull();
  expect(container.textContent).toContain('Recipe settings');
  expect(container.querySelector('[data-testid="automation-next-runs"]')).toBeTruthy();
  expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url.endsWith('/run'))).toBe(false);
  act(() => { requestAutomateArea('automations', 'deleted'); });
  expect(container.textContent).toContain('no longer in your schedule');
  expect(container.textContent).not.toContain('Recipe settings');
});
