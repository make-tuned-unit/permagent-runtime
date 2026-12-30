/** @vitest-environment jsdom */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { beforeEach, afterEach, expect, it, vi } from 'vitest';
import { DetailPanel, RunDetail, findingsReportNotice, FindingsPanel, FindingRow, BulkConfirmDialog, type Finding, type BulkSweepSummary } from './AutomateView';
import { idleJob } from '../../hooks/useLongRunningJob';
import { MIN_PENDING_MS } from '../common/Button';
import { apiFetch } from '../../lib/api';
import { REGENERABLE_ACK, REVIEW_ACK } from './findingCategories';

vi.mock('../../lib/api', async importOriginal => ({
  ...await importOriginal<typeof import('../../lib/api')>(), apiFetch: vi.fn(),
}));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const gb = 1024 ** 3;
const rows = (category: string, count: number, bytes: number): Finding[] => Array.from({ length: count }, (_, i) => ({
  id: `${category}-${i}`, path: `/fixture/${category}/${i}`, type: 'dev_cache', category,
  size_bytes: bytes / count, age_days: null, recommendation: category, consequence: 'Fixture consequence',
  action_taken: null, actioned_at: null, size_recovered_bytes: null,
}));
const ledger = [
  ...rows('in_use', 12, 30 * gb), ...rows('review_before_removing', 5, 2.4 * gb),
  ...rows('regenerable_costly', 4, 1.1 * gb), ...rows('managed_by_macos', 1, 1.5 * gb),
];
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.clearAllMocks();
  container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); });

it('acceptance 7: September 15 hero and dialog account for all 22 pending items without selecting 35 GB', async () => {
  vi.mocked(apiFetch).mockResolvedValue({ findings: ledger, availability: ledger.map(f => ({
    finding_id: f.id, category: f.category, eligible: !['in_use', 'managed_by_macos'].includes(f.category!),
    reason: 'Fixture consequence', protection: 'probe-only',
  })) });
  await act(async () => root.render(<FindingsPanel runId="09-15" findings={ledger} actionInFlight={null}
    onAction={vi.fn()} onBulkAction={vi.fn()} totalRecovered={0} allActioned={false} lifetime={null} />));
  expect(container.textContent).toContain('35.0 GB found (estimate)');
  const open = [...container.querySelectorAll('button')].find(b => b.textContent === 'Review cleanup options');
  expect(open).toBeTruthy();
  await act(async () => open!.click());
  expect(container.textContent).toContain('Selected — 0 items · 0 B estimated');
  expect(container.textContent).toContain('Optional — rebuildable — 4 items · 1.1 GB estimated');
  expect(container.textContent).toContain('Optional — requiring review — 5 items · 2.4 GB estimated');
  expect(container.textContent).toContain('Excluded — will not be removed — 13 items · 31.5 GB estimated');
  // Exactly once: count leaf elements whose text is exactly the path (textContent
  // concatenates the path and the size with no separator, so substring counts lie).
  const leaves = [...container.querySelectorAll('*')].filter(el => el.childElementCount === 0);
  for (const f of ledger) expect(leaves.filter(el => el.textContent === f.path).length).toBe(1);
  for (const button of container.querySelectorAll('button')) expect(button.textContent).not.toContain('35.0 GB');
  const confirm = [...container.querySelectorAll('button')].find(b => b.textContent === 'Move 0 items to Trash — 0 B');
  expect(confirm?.disabled).toBe(true);
  expect(container.textContent).toContain(REGENERABLE_ACK);
  expect(container.textContent).toContain(REVIEW_ACK);
});

it('acceptance 2 and 7: both acknowledgments select only their named buckets with one confirmation', async () => {
  const confirm = vi.fn();
  await act(async () => root.render(<BulkConfirmDialog pending={ledger} includeRegenerable includeReview
    onToggleRegenerable={vi.fn()} onToggleReview={vi.fn()} onCancel={vi.fn()} onConfirm={confirm}
    sweep={idleJob<BulkSweepSummary>()} />));
  const move = [...container.querySelectorAll('button')].find(b => b.textContent === 'Move 9 items to Trash — 3.5 GB');
  expect(move?.disabled).toBe(false);
  await act(async () => move!.click());
  expect(confirm).toHaveBeenCalledOnce();
  expect(confirm.mock.calls[0][0]).toHaveLength(9);
});

it('acceptance 3 and 5: availability checks and failed checks disable confirmation', async () => {
  for (const props of [{ checking: true }, { checkError: 'Activity check timed out' }]) {
    await act(async () => root.render(<BulkConfirmDialog pending={ledger} includeRegenerable includeReview
      onToggleRegenerable={vi.fn()} onToggleReview={vi.fn()} onCancel={vi.fn()} onConfirm={vi.fn()}
      sweep={idleJob<BulkSweepSummary>()} {...props} />));
    const buttons = [...container.querySelectorAll('button')];
    expect(buttons[buttons.length - 1]?.disabled).toBe(true);
    expect(container.textContent).toContain(props.checking ? 'Checking availability…' : 'Activity check timed out');
  }
});

it('acceptance 7: a partial sweep reports moved and skipped counts without claiming freed bytes', async () => {
  const safe = rows('safe_to_remove', 2, gb);
  vi.mocked(apiFetch).mockResolvedValue({ findings: safe, availability: safe.map(f => ({
    finding_id: f.id, category: f.category, eligible: true, reason: 'Available', protection: 'probe-only',
  })) });
  const onBulkAction = vi.fn().mockResolvedValue({ cleaned: 1, failed: 1, bytes: gb / 2 });
  await act(async () => root.render(<FindingsPanel runId="partial" findings={safe} actionInFlight={null}
    onAction={vi.fn()} onBulkAction={onBulkAction} totalRecovered={0} allActioned={false} lifetime={null} />));
  const open = [...container.querySelectorAll('button')].find(b => b.textContent === 'Review cleanup — 1.0 GB selected');
  await act(async () => open!.click());
  const move = [...container.querySelectorAll('button')].find(b => b.textContent === 'Move 2 items to Trash — 1.0 GB');
  await act(async () => move!.click());
  expect(onBulkAction).toHaveBeenCalledWith(safe.map(f => f.id), { include_regenerable: false, include_review: false });
  expect(container.textContent).toContain('Moved 1 to Trash · 1 could not be removed');
  expect(container.textContent).not.toContain('recovered');
  expect(container.textContent).not.toContain('freed');
});


it('acceptance 8: September 22 ok/error without a ledger never claims an empty successful scan', () => {
  for (const status of ['ok', 'error'] as const) {
    expect(findingsReportNotice({ ledger_state: 'missing', findings: [] }, status))
      .toBe('Report incomplete — cleanup findings could not be saved.');
  }
  expect(findingsReportNotice({ ledger_state: 'unverified', findings: [] }, 'ok'))
    .toBe('Report incomplete — cleanup findings could not be saved.');
  expect(findingsReportNotice({ ledger_state: 'valid', findings: [] }, 'ok'))
    .toBe('Scan complete — no cleanup candidates found.');
  expect(findingsReportNotice({ ledger_state: 'valid', findings: [] }, 'error'))
    .toBe('Report incomplete — cleanup findings could not be saved.');
});

it('acceptance 8: missing September 22 ledger retains September 15 report with its original date', async () => {
  const previousDate = '2026-09-15T09:00:00Z';
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url === '/automation/run/09-22/findings') return { ledger_state: 'missing', findings: [] };
    if (url === '/automation/run/09-15/findings') return {
      ledger_state: 'valid', findings: ledger, created_at: previousDate,
    };
    if (url.startsWith('/schedule/storage/sessions')) return [{ id: '09-15', createdAt: previousDate }];
    if (url === '/api/sessions/09-15') return {
      conversation: [{ role: 'assistant', content: [{ type: 'text', text: 'Previous storage report' }] }],
    };
    return {};
  });
  for (const lastStatus of ['ok', 'error'] as const) {
    await act(async () => root.render(<RunDetail key={lastStatus} run={{
      id: '09-22', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-22T09:00:00Z',
      workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10,
      inputTokens: 5, outputTokens: 5,
    }} displayName="Storage Insights" starterId="storage_insights" lastStatus={lastStatus} />));
    expect(container.textContent).toContain('Report incomplete — cleanup findings could not be saved.');
    expect(container.textContent).not.toContain('Scan complete — no cleanup candidates found.');
    expect(container.textContent).toContain('Previous storage report');
    expect(container.textContent).toContain('Previous valid report — ' + previousDate);
    expect(container.querySelector(`time[datetime="${previousDate}"]`)).not.toBeNull();
  }
});

it('loads cleanup findings only for storage runs while generic and model-review reports keep their own views', async () => {
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url === '/api/sessions/generic-run') return {
      conversation: [{ role: 'assistant', content: [{ type: 'text', text: 'Synthetic automation completed.' }] }],
    };
    if (url === '/api/sessions/storage-run' || url === '/api/sessions/model-run') return { conversation: [] };
    if (url === '/automation/run/storage-run/findings') return { ledger_state: 'missing', findings: [] };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    if (url === '/schedule/storage-insights/sessions?limit=100') return [];
    if (url === '/api/model-review/findings') return [];
    throw new Error(`Unexpected API request: ${url}`);
  });

  await act(async () => root.render(<RunDetail run={{
    id: 'generic-run', jobId: 'synthetic-digest', name: 'Synthetic digest', createdAt: '2026-11-15T02:00:00Z',
    workingDir: '/', scheduleId: 'synthetic-digest', messageCount: 2, totalTokens: 10,
    inputTokens: 5, outputTokens: 5,
  }} displayName="Synthetic digest" />));
  expect(container.textContent).toContain('Synthetic automation completed.');
  expect(container.textContent).not.toContain('cleanup findings could not be saved');
  expect(vi.mocked(apiFetch).mock.calls.map(([url]) => String(url))).toEqual(['/api/sessions/generic-run']);

  vi.mocked(apiFetch).mockClear();
  await act(async () => root.render(<RunDetail run={{
    id: 'storage-run', jobId: 'storage-insights', name: 'Storage Insights', createdAt: '2026-11-15T02:00:00Z',
    workingDir: '/', scheduleId: 'storage-insights', messageCount: 2, totalTokens: 10,
    inputTokens: 5, outputTokens: 5,
  }} displayName="Storage Insights" starterId="storage_insights" />));
  expect(container.textContent).toContain('Report incomplete — cleanup findings could not be saved.');
  expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url === '/automation/run/storage-run/findings')).toBe(true);

  vi.mocked(apiFetch).mockClear();
  await act(async () => root.render(<RunDetail run={{
    id: 'model-run', jobId: 'model-review', name: 'Model Review', createdAt: '2026-11-15T02:00:00Z',
    workingDir: '/', scheduleId: 'model-review', messageCount: 2, totalTokens: 10,
    inputTokens: 5, outputTokens: 5,
  }} displayName="Model Review" starterId="model_review" />));
  expect(container.querySelector('[data-testid="model-review-findings"]')).not.toBeNull();
  expect(container.textContent).not.toContain('cleanup findings could not be saved');
  const modelReviewCalls = vi.mocked(apiFetch).mock.calls.map(([url]) => String(url));
  expect(modelReviewCalls).toHaveLength(2);
  expect(modelReviewCalls).toEqual(expect.arrayContaining([
    '/api/sessions/model-run', '/api/model-review/findings',
  ]));
});

it('acceptance 2 and 7: confirms exact idle profile paths and excludes busy and unsupported bytes', async () => {
  const target: Finding = { ...rows('regenerable_costly', 1, 30 * gb)[0], path: '/fixture/target' };
  const profiles = [
    { path: '/fixture/target/debug', bytes: gb, status: 'eligible', reason: 'Available build outputs' },
    { path: '/fixture/target/release', bytes: 2 * gb, status: 'busy', reason: 'Profile in use: active process' },
    { path: '/fixture/target/custom', bytes: 3 * gb, status: 'unsupported', reason: 'Unsupported layout: missing .cargo-build-lock' },
  ].map(p => ({ ...p, moved: 0, skipped: 0, failed: 0, moved_bytes: 0 }));
  vi.mocked(apiFetch).mockResolvedValue({ findings: [target], availability: [{
    finding_id: target.id, category: target.category, eligible: true, reason: 'Available build outputs',
    protection: 'cargo-profile-locks', profiles,
  }] });
  const onBulkAction = vi.fn().mockResolvedValue({ cleaned: 1, failed: 1, bytes: gb, profiles: [
    { ...profiles[0], status: 'moved', moved: 1, moved_bytes: gb },
    { ...profiles[1], skipped: 1 }, profiles[2],
  ] });
  await act(async () => root.render(<FindingsPanel runId="profiles" findings={[target]} actionInFlight={null}
    onAction={vi.fn()} onBulkAction={onBulkAction} totalRecovered={0} allActioned={false} lifetime={null} />));
  await act(async () => [...container.querySelectorAll('button')].find(b => b.textContent === 'Review cleanup options')!.click());
  expect(container.textContent).toContain('Build outputs are cleaned per profile. Profiles in use are skipped. Profile folders and Cargo lock files remain. Cleaned outputs will need rebuilding.');
  expect(container.textContent).toContain('Eligible profile contents — 1.0 GB estimated');
  expect(container.textContent).toContain('Busy profile contents — 2.0 GB estimated');
  expect(container.textContent).toContain('Unsupported profile contents — 3.0 GB estimated');
  await act(async () => (container.querySelector('input[type="checkbox"]') as HTMLInputElement).click());
  const confirm = [...container.querySelectorAll('button')].find(b => b.textContent === 'Move 1 items to Trash — 1.0 GB');
  expect(confirm).toBeTruthy();
  await act(async () => confirm!.click());
  expect(onBulkAction).toHaveBeenCalledWith([target.id], {
    include_regenerable: true, include_review: false,
    profile_paths: { [target.id]: ['/fixture/target/debug'] },
  });
  expect(container.textContent).toContain('1 moved · 0 skipped · 0 failed · 1.0 GB moved');
  expect(container.textContent).toContain('0 moved · 1 skipped · 0 failed');
});

const savedRun = [
  { id: 'xcode', path: '/fixture/xcode/DerivedData', type: 'build_artifact', category: 'safe_to_remove',
    size_bytes: 4 * gb, age_days: 3, recommendation: 'Safe to remove', consequence: 'the next Xcode build is a full rebuild',
    action_taken: null, actioned_at: null, size_recovered_bytes: null },
  { id: 'npm', path: '/fixture/.npm', type: 'app_cache', category: 'regenerable_costly',
    size_bytes: 2 * gb, age_days: 1, recommendation: 'Regenerable but costly', consequence: 're-downloads the next time npm is used',
    action_taken: null, actioned_at: null, size_recovered_bytes: null },
  { id: 'live', path: '/fixture/proj/node_modules', type: 'dev_cache', category: 'in_use',
    size_bytes: 8 * gb, age_days: 0, recommendation: 'In use — do not remove', consequence: 'permagentd is using this directory',
    action_taken: null, actioned_at: null, size_recovered_bytes: null, blocked_reason: null },
  { id: 'nested', path: '/fixture/proj/node_modules/pkg/node_modules', type: 'dev_cache', category: 'safe_to_remove',
    size_bytes: gb, age_days: 0, recommendation: 'Safe to remove', consequence: 'npm install re-fetches this package tree',
    action_taken: null, actioned_at: null, size_recovered_bytes: null, contained_in: 'live' },
  { id: 'download', path: '/fixture/Downloads/archive.iso', type: 'large_file', category: 'review_before_removing',
    size_bytes: 500 * 1024 * 1024, age_days: 40, recommendation: 'Review before removing', consequence: 'Needs review',
    action_taken: null, actioned_at: null, size_recovered_bytes: null },
] satisfies Finding[];

it('a prose report with a saved ledger renders selectable cleanup and keeps protected items out', async () => {
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    if (url === '/api/sessions/saved') return {
      conversation: [{ role: 'assistant', content: [{ type: 'text', text: '**Your disk has 6.9 GB of cleanup opportunities across 13 items.**' }] }],
    };
    if (url === '/automation/run/saved/findings') return {
      ledger_state: 'valid',
      findings: savedRun,
      rejected: [{ id: 'outside', path: '/fixture/not-a-cache', reason: 'Path is outside the scanner cleanup scope' }],
      created_at: '2026-09-27T12:00:00Z',
    };
    if (url.includes('bulk-preview')) return {
      findings: savedRun,
      availability: savedRun.map(f => ({
        finding_id: f.id, category: f.category, eligible: !['in_use', 'managed_by_macos'].includes(f.category!) && !f.contained_in && !f.blocked_reason,
        reason: f.blocked_reason || f.consequence, protection: 'probe-only',
      })),
    };
    return {};
  });
  await act(async () => root.render(<RunDetail run={{
    id: 'saved', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-27T12:00:00Z',
    workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10, inputTokens: 5, outputTokens: 5,
  }} displayName="Storage Insights" starterId="storage_insights" lastStatus="ok" />));
  expect(container.textContent).not.toContain('Report incomplete — cleanup findings could not be saved.');
  expect(container.textContent).not.toContain('6.9 GB of cleanup opportunities');
  expect(container.textContent).toContain('Not saved — /fixture/not-a-cache: Path is outside the scanner cleanup scope');
  const open = [...container.querySelectorAll('button')].find(b => b.textContent?.startsWith('Review cleanup'));
  expect(open).toBeTruthy();
  await act(async () => open!.click());
  expect(container.textContent).toContain('/fixture/xcode/DerivedData');
  expect(container.textContent).toContain('/fixture/.npm');
  expect(container.textContent).toContain('/fixture/proj/node_modules');
  expect(container.textContent).toContain('/fixture/Downloads/archive.iso');
  expect(container.textContent).toContain('14.5 GB found (estimate)');
  expect(container.textContent).toContain('2 items · 8.0 GB');
  expect(container.textContent).toContain('Selected — 1 items');
  expect(container.textContent).toContain('Optional — rebuildable — 1 items');
  expect(container.textContent).toContain('Optional — requiring review — 1 items');
  expect(container.textContent).toContain('Excluded — will not be removed — 2 items · 8.0 GB estimated');
  expect(container.textContent).toContain('Included in another finding; not counted separately');
  const move = [...container.querySelectorAll('button')].find(b => b.textContent === 'Move 1 items to Trash — 4.0 GB');
  expect(move?.disabled).toBe(false);
});

it('saved findings stay selectable when the run status is an error', async () => {
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url === '/automation/run/saved/findings') return { ledger_state: 'valid', findings: [savedRun[0]], created_at: '2026-09-27T12:00:00Z' };
    if (url === '/api/sessions/saved') return { conversation: [{ role: 'assistant', content: [{ type: 'text', text: 'Partial narration' }] }] };
    return {};
  });
  await act(async () => root.render(<RunDetail run={{
    id: 'saved', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-27T12:00:00Z',
    workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10, inputTokens: 5, outputTokens: 5,
  }} displayName="Storage Insights" starterId="storage_insights" lastStatus="error" />));
  expect(container.textContent).not.toContain('Report incomplete — cleanup findings could not be saved.');
  const open = [...container.querySelectorAll('button')].find(b => b.textContent?.startsWith('Review cleanup'));
  await act(async () => open!.click());
  expect(container.textContent).toContain('/fixture/xcode/DerivedData');
});

it('a failed delete shows the reason and retry sends the action again', async () => {
  const row = { ...savedRun[0], failed_action: 'trash', error_message: 'Native Trash failed' };
  const onAction = vi.fn();
  await act(async () => root.render(<FindingRow finding={row} loading={false} onAction={onAction} />));
  expect(container.textContent).toContain('Could not move this folder to the Trash: Native Trash failed');
  expect([...container.querySelectorAll('button')].some(b => b.textContent === 'Keep')).toBe(true);
  const retry = [...container.querySelectorAll('button')].find(b => b.textContent === 'Retry');
  expect(retry).toBeTruthy();
  await act(async () => retry!.click());
  expect(onAction).toHaveBeenCalledWith('trash');
});

/** Opens a saved clean-up run with its first group unfolded. `send` answers the row actions. */
const openRun = async (findings: Finding[], send: (action: string) => unknown, extra: object = {}) => {
  vi.mocked(apiFetch).mockImplementation(async (path, options) => {
    const url = String(path);
    if (url.endsWith('/action')) return send(JSON.parse(String(options?.body)).action);
    if (url === '/automation/run/saved/findings') return { ledger_state: 'valid', findings, created_at: '2026-09-27T12:00:00Z', ...extra };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    if (url.includes('bulk-preview')) return {
      findings, availability: findings.map(f => ({ finding_id: f.id, category: f.category, eligible: true, reason: 'Available', protection: 'probe-only' })),
    };
    return {};
  });
  await act(async () => root.render(<RunDetail run={{
    id: 'saved', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-27T12:00:00Z',
    workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10, inputTokens: 5, outputTokens: 5,
  }} displayName="Storage Insights" starterId="storage_insights" lastStatus="ok" />));
  const unfold = container.querySelector<HTMLButtonElement>('button[aria-label^="Show the items"]');
  await act(async () => unfold?.click());
};
const press = (label: string) => act(async () => {
  [...container.querySelectorAll('button')].find(b => b.textContent === label)!.click();
});
const film: Finding = {
  id: 'film', path: '/fixture/Downloads/film.mov', type: 'large_file', category: 'review_before_removing',
  size_bytes: gb, age_days: 40, recommendation: 'Review before removing', consequence: null,
  action_taken: null, actioned_at: null, size_recovered_bytes: null,
};

it('a failed Keep stays open and Retry keeps, never trashes', async () => {
  const sent: string[] = [];
  await openRun([film], action => {
    sent.push(action);
    if (sent.length === 1) throw new Error('disk full');
    return { action_taken: 'keep', timestamp: '2026-09-27T13:00:00Z' };
  });
  await press('Keep');
  expect(container.textContent).toContain('Could not keep this file: disk full');
  expect(container.textContent).not.toContain('Done');
  expect(container.textContent).toContain('1 items · 1.0 GB');
  await press('Retry');
  expect(sent).toEqual(['keep', 'keep']);
  expect(container.textContent).toContain('Done');
  expect(container.textContent).not.toContain('Could not keep');
});

it('a failed Trash can still be kept, and a moved file says where it came from', async () => {
  const sent: string[] = [];
  await openRun([film], action => {
    sent.push(action);
    if (sent.length === 1) throw new Error('This file has changed since the scan. Scan again.');
    return { action_taken: 'trashed', timestamp: '2026-09-27T13:00:00Z', size_recovered_bytes: gb };
  });
  await press('Trash');
  expect(container.textContent).toContain('Could not move this file to the Trash: This file has changed since the scan. Scan again.');
  expect(container.textContent).not.toContain('Done');
  expect([...container.querySelectorAll('button')].some(b => b.textContent === 'Keep' && !b.disabled)).toBe(true);
  await press('Retry');
  expect(sent).toEqual(['trash', 'trash']);
  expect(container.textContent).toContain('Moved to the Trash from /fixture/Downloads');
  expect(container.textContent).not.toContain('Put Back');
});

it('a file that was moved but not written down is not offered again', async () => {
  const message = '"film.mov" was moved to the Trash, but this could not be written down (disk full). The clean-up stopped there.';
  await openRun([film], () => {
    throw Object.assign(new Error(message), {
      body: { action_taken: 'trashed', timestamp: '2026-09-27T13:00:00Z', size_recovered_bytes: gb, error: message },
    });
  });
  await press('Trash');
  expect(container.textContent).toContain('Moved to the Trash from /fixture/Downloads');
  expect(container.textContent).toContain(message);
  expect([...container.querySelectorAll('button')].some(b => ['Trash', 'Retry', 'Keep'].includes(b.textContent || ''))).toBe(false);
});

it('a clean-up that stopped half way shows what it moved', async () => {
  const message = '"b.mov" was moved to the Trash, but this could not be written down (disk full). The clean-up stopped there.';
  const files = ['a', 'b', 'c'].map(name => ({ ...film, id: name, path: `/fixture/Downloads/${name}.mov` }));
  await openRun(files, () => ({}));
  const moved = { action_taken: 'trashed', size_recovered_bytes: gb };
  vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({
    run_id: 'saved', blocked: [], availability: [], error: message,
    results: [{ finding_id: 'a', ...moved, error: null }, { finding_id: 'b', ...moved, error: message }],
  }), { status: 500 })));
  try {
    await press('Review cleanup options');
    await act(async () => container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')[1].click());
    await press('Move 3 items to Trash — 3.0 GB');
    await vi.waitFor(() => expect(container.textContent).toContain(`Moved 2 to Trash, then stopped. ${message}`));
  } finally {
    vi.unstubAllGlobals();
  }
  expect(container.textContent!.match(/Moved to the Trash from \/fixture\/Downloads/g)).toHaveLength(2);
  expect(container.textContent).toContain('1 items · 1.0 GB');
  expect(container.textContent).not.toContain('Done');
});

it('a row kept while a clean-up runs stays kept when the answer arrives', async () => {
  const files = ['a', 'b'].map(name => ({ ...film, id: name, path: `/fixture/Downloads/${name}.mov` }));
  await openRun(files, action => ({ action_taken: action, timestamp: '2026-09-27T13:00:00Z' }));
  let finish: (answer: Response) => void = () => {};
  vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(resolve => { finish = resolve; })));
  try {
    await press('Review cleanup options');
    await act(async () => container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')[1].click());
    await press('Move 2 items to Trash — 2.0 GB');
    await press('Keep');
    expect(container.textContent).toContain('Kept');
    await act(async () => finish(new Response(JSON.stringify({
      run_id: 'saved', blocked: [], availability: [], results: [
        { finding_id: 'a', action_taken: null, size_recovered_bytes: null, error: 'This file has changed since the scan. Scan again.' },
        { finding_id: 'b', action_taken: 'trashed', size_recovered_bytes: gb, error: null },
      ],
    }), { status: 200 })));
    await vi.waitFor(() => expect(container.textContent).toContain('Moved 1 to Trash · 1 could not be removed'));
  } finally {
    vi.unstubAllGlobals();
  }
  expect(container.textContent).toContain('Kept');
  expect(container.textContent).not.toContain('Could not move this file');
  expect(container.textContent).toContain('Done');
});

it('a late answer for one run does not change the rows of the next one', async () => {
  let answerA: (answer: unknown) => void = () => {};
  const late = new Promise<unknown>(resolve => { answerA = resolve; });
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url.endsWith('/action')) return late;
    // Both scans call their first row the same.
    if (url === '/automation/run/run-a/findings') return { ledger_state: 'valid', created_at: '2026-09-27T12:00:00Z', findings: [{ ...film, path: '/fixture/Downloads/a.mov' }] };
    if (url === '/automation/run/run-b/findings') return { ledger_state: 'valid', created_at: '2026-09-28T12:00:00Z', findings: [{ ...film, path: '/fixture/Downloads/b.mov' }] };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    return {};
  });
  const open = async (id: string) => {
    await act(async () => root.render(<DetailPanel detail={{ kind: 'run', displayName: 'Storage Insights', run: {
      id, jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-27T12:00:00Z',
      workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10, inputTokens: 5, outputTokens: 5,
    } }} lastStatus="ok" starterId="storage_insights" onClose={vi.fn()} onRunNow={vi.fn()} onPause={vi.fn()} onUnpause={vi.fn()}
      onDelete={vi.fn()} onKill={vi.fn()} onResetToDefault={vi.fn()} onOpenLastRun={vi.fn()} actionStates={{}} onActionDone={vi.fn()} />));
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label^="Show the items"]')!.click());
  };
  await open('run-a');
  expect(container.textContent).toContain('a.mov');
  await press('Trash');
  await open('run-b');
  expect(container.textContent).toContain('b.mov');
  await act(async () => answerA({ action_taken: 'trashed', timestamp: '2026-09-27T13:00:00Z', size_recovered_bytes: gb }));
  expect(container.textContent).not.toContain('Moved to the Trash from');
  expect(container.textContent).not.toContain('Done');
  expect([...container.querySelectorAll('button')].some(b => b.textContent === 'Keep' && !b.disabled)).toBe(true);
});

it('an item an interrupted clean-up could not return is shown with its place', async () => {
  await openRun([film], () => ({}), { waiting: [{ waiting_path: '/fixture/waiting/film.mov', original_path: '/fixture/Downloads/film.mov' }] });
  expect(container.textContent).toContain('A clean-up was interrupted. /fixture/Downloads/film.mov could not go back to its place. It lies in /fixture/waiting/film.mov');
});

it('a kept row can be decided again, and a failed try leaves it kept', async () => {
  const sent: string[] = [];
  await openRun([{ ...film, action_taken: 'keep' }], action => {
    sent.push(action);
    if (sent.length === 1) throw new Error('disk full');
    return { action_taken: null, timestamp: '2026-09-27T13:00:00Z' };
  });
  // The same button stays mounted and disabled through its pending animation.
  vi.useFakeTimers();
  try {
    await press('Decide again');
    expect(container.textContent).toContain('Could not take this decision back: disk full');
    expect(container.textContent).toContain('Kept');
    await act(async () => { await vi.advanceTimersByTimeAsync(MIN_PENDING_MS); });
  } finally {
    vi.useRealTimers();
  }
  await press('Decide again');
  expect(sent).toEqual(['reopen', 'reopen']);
  expect(container.textContent).not.toContain('Kept');
  expect([...container.querySelectorAll('button')].some(b => b.textContent === 'Trash' && !b.disabled)).toBe(true);
});

it('says when the scan could not tell what was kept', async () => {
  const notice = 'Items you decided to keep may be listed as open, because the file with what you decided to keep cannot be read: /fixture/kept';
  await openRun([film], () => ({}), { notice });
  expect(container.textContent).toContain(notice);
});

it('a review window asks only for its own open rows', async () => {
  const caches = rows('regenerable_costly', 2, gb);
  await openRun([film, { ...film, id: 'kept', action_taken: 'keep' }, ...caches], () => ({}));
  const review = (n: number) => act(async () => {
    [...container.querySelectorAll('button')].filter(b => b.textContent === 'Review cleanup options')[n].click();
  });
  const asked = () => vi.mocked(apiFetch).mock.calls.map(([path]) => new URL(String(path), 'http://localhost'))
    .filter(url => url.pathname.endsWith('/bulk-preview')).map(url => url.searchParams.get('finding_ids'));
  await review(1);
  await press('Recheck availability');
  expect(asked()).toEqual(['film', 'film']);
  expect(container.textContent).not.toContain(caches[0].path);
  await review(2);
  expect(asked()[2]).toBe(caches.map(f => f.id).join(','));
  expect(container.textContent).toContain(caches[0].path);
  // The first button is the one for everything.
  await review(0);
  expect(asked()[3]).toBe(['film', ...caches.map(f => f.id)].join(','));
});

it('"Trash" on build output opens the window with that row only', async () => {
  const sent: string[] = [];
  const target = { ...film, id: 'target', path: '/fixture/app/target', type: 'build_artifact' };
  const other = { ...target, id: 'other', path: '/fixture/lib/ci-cargo-target' };
  await openRun([target, other], action => { sent.push(action); return {}; });
  await press('Trash');
  const asked = vi.mocked(apiFetch).mock.calls.map(([path]) => String(path)).filter(path => path.includes('bulk-preview'));
  expect(asked.map(path => new URL(path, 'http://localhost').searchParams.get('finding_ids'))).toEqual(['target']);
  expect(container.textContent).toContain(target.path);
  expect(container.textContent).not.toContain(other.path);
  expect(sent).toEqual([]);
});

it.each([
  [['trashed', 'trashed'], 'Moved to Trash — 2.0 GB estimated'],
  [['trashed', 'keep'], '1 moved to Trash, 1 kept — 1.0 GB estimated'],
  [['keep', 'skip'], '2 kept'],
])('a finished group says what happened: %j', async (decided, line) => {
  await openRun(decided.map((action_taken, i) => ({
    ...film, id: `film-${i}`, action_taken, size_recovered_bytes: action_taken === 'trashed' ? gb : null,
  })), () => ({}));
  const name = [...container.querySelectorAll('div')].find(div => div.textContent === 'Large User Files')!;
  expect(name.nextElementSibling?.textContent).toBe(line);
});

it('a build output that is kept or decided again does not lose the bytes that moved earlier', async () => {
  const target = { ...film, path: '/fixture/app/target', type: 'build_artifact', size_recovered_bytes: gb };
  await openRun([target], action => ({
    action_taken: action === 'keep' ? 'keep' : null, timestamp: '2026-09-27T13:00:00Z', size_recovered_bytes: null,
  }));
  await press('Keep');
  expect(container.textContent).toContain('1.0 GB moved to Trash (estimate)');
  await press('Decide again');
  await press('Keep');
  expect(container.textContent).toContain('1.0 GB moved to Trash (estimate)');
});

it('a report in which everything was kept does not speak of the Trash', async () => {
  await openRun([{ ...film, action_taken: 'keep' }], () => ({}));
  expect(container.textContent).toContain('Everything was kept');
  expect(container.textContent).not.toContain('0 B moved to Trash (estimate)');
});

it('a build output in the history does not read as if its folder were gone', async () => {
  const target = { ...film, path: '/fixture/app/target', action_taken: 'trashed' };
  await act(async () => root.render(<FindingRow finding={target} loading={false} onAction={vi.fn()} />));
  expect(container.textContent).toContain('Build output moved to the Trash from /fixture/app/target');
});

it('a row that is missing in the new answer is no longer eligible', async () => {
  const files = ['a', 'b'].map(name => ({ ...savedRun[0], id: name, path: `/fixture/${name}` }));
  let known = files;
  vi.mocked(apiFetch).mockImplementation(async () => ({ findings: known, availability: known.map(f => ({
    finding_id: f.id, category: f.category, eligible: true, reason: 'Available', protection: 'probe-only',
  })) }));
  await act(async () => root.render(<FindingsPanel runId="missing" findings={files} actionInFlight={null}
    onAction={vi.fn()} onBulkAction={vi.fn()} totalRecovered={0} allActioned={false} lifetime={null} />));
  await press('Review cleanup options');
  expect(container.textContent).toContain('Selected — 2 items');
  known = files.slice(1);
  await press('Recheck availability');
  expect(container.textContent).toContain('Selected — 1 items');
  expect(container.textContent).toContain('Excluded — will not be removed — 1 items');
  expect(container.textContent).toContain('Availability was not returned');
});

it('a failed sweep stays on screen and can be tried again without dropping blocked items', async () => {
  const safe = [savedRun[0]];
  vi.mocked(apiFetch).mockResolvedValue({ findings: safe, availability: [{
    finding_id: safe[0].id, category: safe[0].category, eligible: true, reason: 'Available', protection: 'probe-only',
  }] });
  const onBulkAction = vi.fn()
    .mockRejectedValueOnce(new Error('Trash is unavailable'))
    .mockResolvedValueOnce({ cleaned: 1, failed: 0, bytes: safe[0].size_bytes });
  await act(async () => root.render(<FindingsPanel runId="retry" findings={safe} actionInFlight={null}
    onAction={vi.fn()} onBulkAction={onBulkAction} totalRecovered={0} allActioned={false} lifetime={null} />));
  await act(async () => [...container.querySelectorAll('button')].find(b => b.textContent === 'Review cleanup — 4.0 GB selected')!.click());
  await act(async () => [...container.querySelectorAll('button')].find(b => b.textContent === 'Move 1 items to Trash — 4.0 GB')!.click());
  expect(container.textContent).toContain('Trash is unavailable');
  const again = [...container.querySelectorAll('button')].find(b => b.textContent === 'Try again');
  expect(again).toBeTruthy();
  await act(async () => again!.click());
  expect(onBulkAction).toHaveBeenCalledTimes(2);
  expect(container.textContent).toContain('Moved 1 to Trash');
});


it('nested and blocked findings remain visible without independent Trash or Retry actions', async () => {
  for (const row of [
    { ...savedRun[3], action_taken: null },
    { ...savedRun[0], failed_action: 'trash', blocked_reason: 'Contains a protected checkout' },
  ]) {
    const onAction = vi.fn();
    await act(async () => root.render(<FindingRow finding={row} loading={false} onAction={onAction} />));
    expect(container.textContent).toContain(row.path.split('/').pop()!);
    expect(container.textContent).toContain(row.blocked_reason || 'Included in another finding');
    expect([...container.querySelectorAll('button')].map(b => b.textContent)).toEqual(['Keep']);
    await act(async () => container.querySelector('button')!.click());
    expect(onAction).toHaveBeenCalledWith('keep');
  }
});

it('both acknowledgments include optional rows but never nested or blocked findings', async () => {
  const blocked = { ...savedRun[0], id: 'blocked', blocked_reason: 'Contains a protected checkout' };
  const onConfirm = vi.fn();
  await act(async () => root.render(<BulkConfirmDialog pending={[...savedRun, blocked]} includeRegenerable includeReview
    onToggleRegenerable={vi.fn()} onToggleReview={vi.fn()} onCancel={vi.fn()} onConfirm={onConfirm}
    sweep={idleJob<BulkSweepSummary>()} />));
  expect(container.textContent).toContain('Contains a protected checkout');
  const move = [...container.querySelectorAll('button')].find(b => b.textContent === 'Move 3 items to Trash — 6.5 GB');
  expect(move?.disabled).toBe(false);
  await act(async () => move!.click());
  expect(onConfirm.mock.calls[0][0].map((f: Finding) => f.id)).toEqual(['xcode', 'npm', 'download']);
});


it('an all-rejected validated scan shows reasons without empty-success or Trash controls', async () => {
  const rejected = [
    { id: 'outside', path: '/fixture/outside', reason: 'Outside cleanup scope' },
    { id: 'invalid', reason: 'Invalid path' },
  ];
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url === '/automation/run/rejected/findings') return { ledger_state: 'valid', findings: [], rejected };
    if (url === '/api/sessions/rejected') return { conversation: [] };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    throw new Error(`Unexpected API request: ${url}`);
  });
  for (const lastStatus of ['ok', 'error'] as const) {
    await act(async () => root.render(<RunDetail key={lastStatus} run={{
      id: 'rejected', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-27T12:00:00Z',
      workingDir: '/', scheduleId: 'storage', messageCount: 0, totalTokens: 0, inputTokens: 0, outputTokens: 0,
    }} displayName="Storage Insights" starterId="storage_insights" lastStatus={lastStatus} />));
    expect(container.textContent).toContain('No actionable cleanup findings — scanned items were rejected.');
    expect(container.textContent).toContain('Not saved — /fixture/outside: Outside cleanup scope');
    expect(container.textContent).toContain('Not saved — invalid: Invalid path');
    expect(container.textContent).not.toContain('no cleanup candidates found');
    expect(container.textContent).not.toContain('Report incomplete');
    expect(container.textContent).not.toContain('No report was captured');
    expect([...container.querySelectorAll('button')].some(b => /Trash|Review cleanup/.test(b.textContent || ''))).toBe(false);
    expect(container.textContent).not.toContain('Recover saved scan results');
  }
});

const recoveredFinding: Finding = {
  id: 'app', path: '/fixture/Library/Caches/App', type: 'app_cache', category: 'safe_to_remove',
  size_bytes: 100, age_days: null, recommendation: 'Safe to remove', consequence: 'caches rebuild',
  action_taken: null, actioned_at: null, size_recovered_bytes: null,
};

it('offers recover only for a missing ledger, then reloads the saved scan without sending rows', async () => {
  let releasePost: () => void = () => {};
  const postGate = new Promise<void>(resolve => { releasePost = resolve; });
  let findingsReads = 0;
  const calls: Array<{ url: string; method?: string; body?: BodyInit | null }> = [];
  vi.mocked(apiFetch).mockImplementation(async (path, options) => {
    const url = String(path);
    calls.push({ url, method: options?.method, body: options?.body });
    if (url === '/api/sessions/saved-run') return { conversation: [{ role: 'assistant', content: [{ type: 'text', text: '6.9 GB across 13 items.' }] }] };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    if (url === '/automation/run/saved-run/recover-findings') {
      await postGate;
      return {};
    }
    if (url === '/automation/run/saved-run/findings') {
      findingsReads += 1;
      if (findingsReads === 1) return { ledger_state: 'missing', findings: [] };
      return {
        ledger_state: 'valid', findings: [recoveredFinding], rejected: [],
        created_at: '2026-09-10T00:00:00Z', recovered_at: '2026-09-27T23:00:00Z',
      };
    }
    if (url.includes('/bulk-preview')) return { findings: [recoveredFinding], availability: [{ finding_id: recoveredFinding.id, category: recoveredFinding.category, eligible: true }] };
    if (url.startsWith('/schedule/')) return [];
    throw new Error(`Unexpected API request: ${url}`);
  });
  const run = {
    id: 'saved-run', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-22T09:00:00Z',
    workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10, inputTokens: 5, outputTokens: 5,
  };
  await act(async () => root.render(<RunDetail run={run} displayName="Storage Insights" starterId="storage_insights" lastStatus="error" />));
  expect(container.textContent).toContain('Report incomplete — cleanup findings could not be saved.');
  const button = [...container.querySelectorAll('button')].find(b => b.textContent === 'Recover saved scan results');
  expect(button).toBeTruthy();
  await act(async () => { button!.click(); });
  expect(container.textContent).toContain('Recovering saved scan results…');
  await act(async () => { releasePost(); await postGate; });
  await act(async () => [...container.querySelectorAll('button')].find(b => b.textContent === 'Review cleanup — 100 B selected')!.click());
  expect(container.textContent).toContain('/fixture/Library/Caches/App');
  expect(container.textContent).toContain('Recovered saved scan results at 2026-09-27T23:00:00Z');
  expect(container.textContent).toContain('Original scan 2026-09-10T00:00:00Z');
  expect(container.textContent).toContain('Sizes are the saved estimates.');
  expect(container.textContent).not.toContain('Report incomplete — cleanup findings could not be saved.');
  expect(container.textContent).not.toContain('no cleanup candidates found');
  const post = calls.find(call => call.url === '/automation/run/saved-run/recover-findings');
  expect(post?.method).toBe('POST');
  expect(post?.body).toBeUndefined();
});

it('a failed recovery stays incomplete and keeps the previous valid report', async () => {
  const previousDate = '2026-09-15T09:00:00Z';
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url === '/automation/run/saved-run/recover-findings') {
      throw new Error('Saved scan results could not be recovered. incomplete scan findings JSON');
    }
    if (url === '/automation/run/saved-run/findings') return { ledger_state: 'missing', findings: [] };
    if (url === '/automation/run/09-15/findings') return {
      ledger_state: 'valid',
      findings: [{ ...recoveredFinding, id: 'old', path: '/fixture/previous-cache' }],
      created_at: previousDate,
    };
    if (url.startsWith('/schedule/storage/sessions')) return [{ id: '09-15', createdAt: previousDate }];
    if (url === '/api/sessions/09-15') return {
      conversation: [{ role: 'assistant', content: [{ type: 'text', text: 'Previous storage report' }] }],
    };
    if (url === '/api/sessions/saved-run') return { conversation: [] };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    throw new Error(`Unexpected API request: ${url}`);
  });
  await act(async () => root.render(<RunDetail run={{
    id: 'saved-run', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-22T09:00:00Z',
    workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10, inputTokens: 5, outputTokens: 5,
  }} displayName="Storage Insights" starterId="storage_insights" lastStatus="error" />));
  const button = [...container.querySelectorAll('button')].find(b => b.textContent === 'Recover saved scan results');
  await act(async () => { button!.click(); });
  expect(container.textContent).toContain('Report incomplete — cleanup findings could not be saved.');
  expect(container.textContent).toContain('Saved scan results could not be recovered. incomplete scan findings JSON');
  expect(container.textContent).toContain('Previous valid report — ' + previousDate);
  expect(container.textContent).toContain('Previous storage report');
  expect(container.textContent).toContain('/fixture/previous-cache');
  expect(container.textContent).not.toContain('/fixture/Library/Caches/App');
  expect([...container.querySelectorAll('button')].some(b => /Trash|Review cleanup/.test(b.textContent || ''))).toBe(false);
});

it('does not offer recovery when a ledger is already valid or unverified', async () => {
  for (const [index, ledger] of [
    { ledger_state: 'unverified', findings: [] },
    { ledger_state: 'valid', findings: [recoveredFinding], created_at: '2026-09-10T00:00:00Z' },
    { ledger_state: 'valid', findings: [{ ...recoveredFinding, action_taken: 'trashed', size_recovered_bytes: 100 }], created_at: '2026-09-10T00:00:00Z' },
  ].entries()) {
    vi.mocked(apiFetch).mockImplementation(async path => {
      const url = String(path);
      if (url === '/automation/run/saved-run/findings') return ledger;
      if (url === '/api/sessions/saved-run') return { conversation: [] };
      if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
      if (url.startsWith('/schedule/')) return [];
      throw new Error(`Unexpected API request: ${url}`);
    });
    await act(async () => root.render(<RunDetail key={index} run={{
      id: 'saved-run', jobId: 'storage', name: 'Storage Insights', createdAt: '2026-09-22T09:00:00Z',
      workingDir: '/', scheduleId: 'storage', messageCount: 2, totalTokens: 10, inputTokens: 5, outputTokens: 5,
    }} displayName="Storage Insights" starterId="storage_insights" lastStatus="ok" />));
    expect(container.textContent).not.toContain('Recover saved scan results');
    expect(vi.mocked(apiFetch).mock.calls.some(([url]) => String(url).endsWith('/recover-findings'))).toBe(false);
    if (index === 2) expect(container.textContent).toContain('100 B moved to Trash (estimate)');
  }
});


it('missing ledgers offer recovery only for storage cleanup, including legacy job identity', async () => {
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url.includes('/model-review/')) return [];
    if (url.endsWith('/findings')) return { ledger_state: 'missing', findings: [] };
    if (url.startsWith('/api/sessions/')) return { conversation: [] };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    if (url.startsWith('/schedule/')) return [];
    throw new Error(`Unexpected API request: ${url}`);
  });
  for (const [jobId, starterId, expected] of [
    ['renamed-storage-job', 'storage_insights', true],
    ['storage-insights', undefined, true],
    ['digest', undefined, false],
    ['storage-insights', 'other_starter', false],
    ['model', 'model_review', false],
  ] as const) {
    await act(async () => root.render(<RunDetail key={jobId + starterId} run={{
      id: 'saved-run', jobId, name: 'Fixture', createdAt: '2026-09-22T09:00:00Z',
      workingDir: '/', scheduleId: 'storage-insights', messageCount: 0, totalTokens: 0, inputTokens: 0, outputTokens: 0,
    }} displayName="Fixture" starterId={starterId} />));
    expect(container.textContent?.includes('Recover saved scan results')).toBe(expected);
  }
});

it('switching runs resets recovery state and ignores an old recovery completion or failure', async () => {
  for (const shouldReject of [false, true]) {
    let finishPost: () => void = () => {};
    let rejectPost: (error: Error) => void = () => {};
    const pendingPost = new Promise<void>((resolve, reject) => { finishPost = resolve; rejectPost = reject; });
    const reads: Record<string, number> = {};
    vi.mocked(apiFetch).mockImplementation(async path => {
      const url = String(path);
      if (url.endsWith('/recover-findings')) { await pendingPost; return {}; }
      if (url.endsWith('/findings')) { reads[url] = (reads[url] || 0) + 1; return { ledger_state: 'missing', findings: [] }; }
      if (url.startsWith('/api/sessions/')) return { conversation: [] };
      if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
      if (url.startsWith('/schedule/')) return [];
      throw new Error(`Unexpected API request: ${url}`);
    });
    const run = { id: 'old', jobId: 'storage-insights', name: 'Fixture', createdAt: '2026-09-22T09:00:00Z',
      workingDir: '/', scheduleId: 'storage-insights', messageCount: 0, totalTokens: 0, inputTokens: 0, outputTokens: 0 };
    // Same mounted component: changing props must invalidate the old request.
    await act(async () => root.render(<RunDetail key={String(shouldReject)} run={run} displayName="Fixture" starterId="storage_insights" />));
    await act(async () => [...container.querySelectorAll('button')].find(b => b.textContent === 'Recover saved scan results')!.click());
    expect([...container.querySelectorAll('button')].find(b => b.textContent === 'Recovering saved scan results…')?.disabled).toBe(true);
    await act(async () => root.render(<RunDetail key={String(shouldReject)} run={{ ...run, id: 'new' }} displayName="Fixture" starterId="storage_insights" />));
    const newButton = [...container.querySelectorAll('button')].find(b => b.textContent === 'Recover saved scan results');
    expect(newButton?.disabled).toBe(false);
    const readsBefore = reads['/automation/run/new/findings'];
    await act(async () => { if (shouldReject) rejectPost(new Error('OLD recovery error')); else finishPost(); });
    expect(container.textContent).not.toContain('OLD recovery error');
    expect(container.textContent).not.toContain('Recovering saved scan results…');
    expect(reads['/automation/run/new/findings']).toBe(readsBefore);
  }
});


it('a displayed recovery error clears when another run is selected', async () => {
  vi.mocked(apiFetch).mockImplementation(async path => {
    const url = String(path);
    if (url.endsWith('/recover-findings')) throw new Error('OLD run has no saved payload');
    if (url.endsWith('/findings')) return { ledger_state: 'missing', findings: [] };
    if (url.startsWith('/api/sessions/')) return { conversation: [] };
    if (url === '/automation/recovery/total') return { total_recovered_bytes: 0, runs_with_recovery: 0, items_trashed: 0 };
    if (url.startsWith('/schedule/')) return [];
    throw new Error(`Unexpected API request: ${url}`);
  });
  const run = { id: 'old', jobId: 'storage-insights', name: 'Fixture', createdAt: '2026-09-22T09:00:00Z',
    workingDir: '/', scheduleId: 'storage-insights', messageCount: 0, totalTokens: 0, inputTokens: 0, outputTokens: 0 };
  await act(async () => root.render(<RunDetail run={run} displayName="Fixture" starterId="storage_insights" />));
  await act(async () => [...container.querySelectorAll('button')].find(b => b.textContent === 'Recover saved scan results')!.click());
  expect(container.textContent).toContain('OLD run has no saved payload');
  await act(async () => root.render(<RunDetail run={{ ...run, id: 'new' }} displayName="Fixture" starterId="storage_insights" />));
  expect(container.textContent).not.toContain('OLD run has no saved payload');
  expect([...container.querySelectorAll('button')].find(b => b.textContent === 'Recover saved scan results')?.disabled).toBe(false);
});
