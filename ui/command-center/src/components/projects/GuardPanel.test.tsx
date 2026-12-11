/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import type { GuardFinding, GuardSummary } from '../../lib/api';

const setPendingTerminalLaunch = vi.fn();
const navigateToTool = vi.fn(() => true);
vi.mock('../../lib/store', async () => {
  const actual = await vi.importActual<Record<string, unknown>>('../../lib/store');
  return {
    ...actual,
    useCommandCenter: (sel: (s: Record<string, unknown>) => unknown) => sel({ setPendingTerminalLaunch }),
    navigateToTool: (...a: unknown[]) => (navigateToTool as (...x: unknown[]) => boolean)(...a),
  };
});

const getGuard = vi.fn();
const probeGuardDependencies = vi.fn();
const markGuardFindingSent = vi.fn();
const verifyGuardFinding = vi.fn();
const setGuardFindingStatus = vi.fn();
const requestGuardRescan = vi.fn();
const importGuardSarif = vi.fn();
const configureGuardPassiveSource = vi.fn();
const getGuardPassiveSource = vi.fn();
const isNativeDesktop = vi.fn(() => true);
vi.mock('../../lib/api', () => ({
  isNativeDesktop: () => isNativeDesktop(),
  api: {
    getGuard: (...a: unknown[]) => getGuard(...a),
    probeGuardDependencies: (...a: unknown[]) => probeGuardDependencies(...a),
    markGuardFindingSent: (...a: unknown[]) => markGuardFindingSent(...a),
    verifyGuardFinding: (...a: unknown[]) => verifyGuardFinding(...a),
    setGuardFindingStatus: (...a: unknown[]) => setGuardFindingStatus(...a),
    requestGuardRescan: (...a: unknown[]) => requestGuardRescan(...a),
    importGuardSarif: (...a: unknown[]) => importGuardSarif(...a),
    configureGuardPassiveSource: (...a: unknown[]) => configureGuardPassiveSource(...a),
    getGuardPassiveSource: (...a: unknown[]) => getGuardPassiveSource(...a),
  },
}));

import { GuardPanel } from './GuardPanel';
import type { Project } from './types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const project = {
  id: 'p1', slug: 'shop', name: 'Shop', rootPath: '/dev/shop', metadataJson: {},
} as unknown as Project;

const finding = (over: Partial<GuardFinding>): GuardFinding => ({
  id: 'f:1', title: 'Hardcoded key', severity: 'high', found_at: '2026-10-01T00:00:00Z', ...over,
});

const summary = (findings: GuardFinding[], over: Partial<GuardSummary> = {}): GuardSummary => ({
  findings,
  counts: {
    active: findings.filter(f => f.status !== 'fixed' && f.status !== 'dismissed').length,
    open: 0, sent: 0, awaiting_rescan: 0, unconfirmed: 0,
    fixed: findings.filter(f => f.status === 'fixed').length,
    dismissed: findings.filter(f => f.status === 'dismissed').length,
  },
  last_scan: '2026-10-02T00:00:00Z', last_attempt: '2026-10-02T00:00:00Z',
  rescan_requested_at: null, enabled: true, ...over,
});

let container: HTMLDivElement;
let root: Root;

async function mount(g: GuardSummary) {
  getGuard.mockResolvedValue(g);
  await act(async () => { root.render(<GuardPanel project={project} />); });
  await act(async () => { await Promise.resolve(); });
}
const btn = (label: string) =>
  Array.from(container.querySelectorAll('button')).find(b => b.textContent?.includes(label)) as HTMLButtonElement | undefined;
const click = async (el: HTMLElement | undefined) => {
  expect(el).toBeTruthy();
  await act(async () => { el!.dispatchEvent(new MouseEvent('click', { bubbles: true })); });
  await act(async () => { await Promise.resolve(); });
};

beforeEach(() => {
  vi.clearAllMocks();
  isNativeDesktop.mockReturnValue(true);
  getGuardPassiveSource.mockResolvedValue({ path: null, enabled: false, root_matches: false, error: null });
  navigateToTool.mockReturnValue(true);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); });

describe('GuardPanel empty states', () => {
  it('says the Guard is off', async () => {
    await mount(summary([], { enabled: false, last_scan: null, last_attempt: null }));
    expect(container.textContent).toContain('The Guard is off');
  });
  it('says never scanned', async () => {
    await mount(summary([], { last_scan: null, last_attempt: null }));
    expect(container.textContent).toContain('Never scanned');
  });
  it('says the last sweep did not finish', async () => {
    await mount(summary([], { last_scan: '2026-09-01T00:00:00Z', last_attempt: '2026-10-05T00:00:00Z' }));
    expect(container.textContent).toContain('Last sweep did not finish');
  });
  it('says scanned clean', async () => {
    await mount(summary([]));
    expect(container.textContent).toContain('no open findings');
  });
});

describe('GuardPanel status chips and summary', () => {
  it('shows each plain-language chip and a count line', async () => {
    await mount(summary([
      finding({ id: 'a', status: 'open' }),
      finding({ id: 'b', status: 'sent', sent_agent: 'claude' }),
      finding({ id: 'c', status: 'fix_committed', fix_commit: 'abcdef1234', fix_commit_subject: 'Fix it' }),
      finding({ id: 'd', status: 'not_seen' }),
      finding({ id: 'e', status: 'reopened' }),
    ]));
    const chips = Array.from(container.querySelectorAll('[data-testid="guard-chip"]')).map(c => c.textContent);
    expect(chips).toEqual([
      'Open', 'Sent to Claude', 'Fix committed (waiting for rescan)',
      'Not seen in latest scan (unconfirmed)', 'Reopened',
    ]);
    expect(container.querySelector('[data-testid="guard-summary"]')?.textContent).toContain('5 active');
  });

  it('keeps closed items collapsed with counts, and shows the fix commit when opened', async () => {
    await mount(summary([
      finding({ id: 'a', status: 'open' }),
      finding({ id: 'z', status: 'fixed', fix_commit: 'abcdef1234567', fix_commit_subject: 'Remove key' }),
      finding({ id: 'y', status: 'dismissed', dismissed_reason: 'test fixture' }),
    ]));
    expect(container.querySelector('[data-testid="guard-closed"]')).toBeNull();
    expect(btn('closed (1 fixed, 1 dismissed)')).toBeTruthy();
    await click(btn('closed ('));
    const closed = container.querySelector('[data-testid="guard-closed"]')!;
    expect(closed.textContent).toContain('abcdef1');
    expect(closed.textContent).not.toContain('abcdef12');
    expect(closed.textContent).toContain('Remove key');
    expect(closed.textContent).toContain('Reopen');
  });
});

describe('GuardPanel actions', () => {
  it('Fix with agent queues a Build launch, then marks the finding sent', async () => {
    await mount(summary([finding({ id: 'a/b:1' })]));
    await click(btn('Fix with agent'));
    expect(setPendingTerminalLaunch).toHaveBeenCalledTimes(1);
    const launch = setPendingTerminalLaunch.mock.calls[0][0];
    expect(launch.rootPath).toBe('/dev/shop');
    expect(launch.command).toBe('claude');
    expect(launch.followUpInput).toContain('Guard: a/b:1');
    expect(navigateToTool).toHaveBeenCalledWith('build');
    expect(markGuardFindingSent).toHaveBeenCalledWith('p1', 'a/b:1', 'claude');
    expect(getGuard).toHaveBeenCalledTimes(2);
  });

  it('does not mark sent when Build cannot open', async () => {
    navigateToTool.mockReturnValue(false);
    await mount(summary([finding({ id: 'a' })]));
    await click(btn('Fix with agent'));
    expect(markGuardFindingSent).not.toHaveBeenCalled();
    expect(container.textContent).toContain('Open the Build workspace');
  });

  it('shows a failed verify as checks, not an error', async () => {
    verifyGuardFinding.mockResolvedValue({
      verified: false, finding: finding({}), detail: 'No commit touches src/a.ts yet.', commit: null,
      rescan_requested: false,
      checks: [{ id: 'commit', label: 'A commit since it was sent', passed: false, detail: 'none found' }],
    });
    await mount(summary([finding({ id: 'a' })]));
    await click(btn('Verify fix'));
    const v = container.querySelector('[data-testid="guard-verify"]')!;
    expect(v.textContent).toContain('No fix found yet.');
    expect(v.textContent).toContain('A commit since it was sent');
    expect(v.textContent).toContain('none found');
    expect(getGuard).toHaveBeenCalledTimes(2);
  });

  it('validates the dismiss reason (1-280 characters) before posting', async () => {
    await mount(summary([finding({ id: 'a' })]));
    await click(btn('Dismiss'));
    expect(btn('Confirm dismiss')!.disabled).toBe(true);
    const input = container.querySelector('input[aria-label="Reason for dismissing"]') as HTMLInputElement;
    const setValue = async (v: string) => {
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(input, v);
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
    };
    await setValue('x'.repeat(281));
    expect(btn('Confirm dismiss')!.disabled).toBe(true);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('280');
    await setValue('Test fixture only');
    expect(btn('Confirm dismiss')!.disabled).toBe(false);
    await click(btn('Confirm dismiss'));
    expect(setGuardFindingStatus).toHaveBeenCalledWith('p1', 'a', { status: 'dismissed', reason: 'Test fixture only' });
  });

  it('reopens a closed item', async () => {
    await mount(summary([finding({ id: 'z', status: 'dismissed', dismissed_reason: 'r' })]));
    await click(btn('closed ('));
    await click(btn('Reopen'));
    expect(setGuardFindingStatus).toHaveBeenCalledWith('p1', 'z', { status: 'open' });
  });
});

describe('GuardPanel rescan', () => {
  it('shows queued', async () => {
    requestGuardRescan.mockResolvedValue({ queued: true, requested_at: 'now', reason: null });
    await mount(summary([]));
    await click(btn('Rescan now'));
    expect(container.querySelector('[data-testid="guard-rescan-note"]')?.textContent).toContain('queued');
  });
  it('shows the server reason when refused', async () => {
    requestGuardRescan.mockResolvedValue({ queued: false, requested_at: null, reason: 'Scanned 10 minutes ago.' });
    await mount(summary([]));
    await click(btn('Rescan now'));
    expect(container.querySelector('[data-testid="guard-rescan-note"]')?.textContent).toContain('Scanned 10 minutes ago.');
  });
  it('disables Rescan now when the Guard is off', async () => {
    await mount(summary([], { enabled: false }));
    expect(btn('Rescan now')!.disabled).toBe(true);
  });
});

describe('Guard local SARIF import', () => {
  const report = JSON.stringify({ version: '2.1.0', runs: [] });

  async function choose(file: File) {
    const input = container.querySelector('input[aria-label="Choose local SARIF report"]') as HTMLInputElement;
    expect(input).toBeTruthy();
    if (!file.text) Object.defineProperty(file, 'text', { configurable: true, value: async () => await new Promise<string>(resolve => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result));
      reader.readAsText(file);
    }) });
    await act(async () => {
      Object.defineProperty(input, 'files', { configurable: true, value: [file] });
      input.dispatchEvent(new Event('change', { bubbles: true }));
      await Promise.resolve();
    });
    await act(async () => { await Promise.resolve(); });
  }

  it('imports the selected local file and reports findings, queueing and scanner state', async () => {
    importGuardSarif.mockResolvedValue({ imported: 2, eligible: 2, goals_created: 1, skipped: 1, failed: 0, scanner_started: false });
    await mount(summary([]));
    expect(container.textContent).toContain('owner desktop only');
    await choose(new File([report], 'advisories.sarif', { type: 'application/sarif+json' }));
    expect(importGuardSarif).toHaveBeenCalledWith('p1', report);
    expect(container.querySelector('[data-testid="guard-sarif-import-note"]')?.textContent)
      .toContain('Imported 2 new findings · 2 eligible for local repair · 1 repair queued · 1 skipped by Guard settings or limits · No scanner was run.');
  });

  it('rejects oversized reports before sending them and leaves an actionable retry path', async () => {
    await mount(summary([]));
    await choose(new File(['x'.repeat(512 * 1024 + 1)], 'large.sarif'));
    expect(importGuardSarif).not.toHaveBeenCalled();
    expect(container.textContent).toContain('over 512 KB');
  });

  it('reports daemon failures and offers a retry without claiming the report was imported', async () => {
    importGuardSarif.mockRejectedValue(new Error('HTTP 503'));
    await mount(summary([]));
    await choose(new File([report], 'advisories.sarif'));
    expect(container.textContent).toContain('Check that the daemon is online, then retry this file');
    expect(container.textContent).toContain('HTTP 503');
  });

  it('keeps the owner-only boundary clear outside the native desktop app', async () => {
    isNativeDesktop.mockReturnValue(false);
    await mount(summary([]));
    expect(container.textContent).toContain('available from the owner desktop app');
    expect(container.querySelector('input[aria-label="Choose local SARIF report"]')).toBeNull();
    isNativeDesktop.mockReturnValue(true);
  });

  it('makes scanner outage explicit while keeping passive import available', async () => {
    await mount(summary([], { service: { target: 'local', dependency_preflight: {
      checked_at: '2026-12-02T00:00:00Z', target: 'local', dependencies_ready: false, error: 'Scanner service stopped',
    } } }));
    expect(container.textContent).toContain('The scanner is unavailable; local report import remains available.');
    expect(container.querySelector('input[aria-label="Choose local SARIF report"]')).toBeTruthy();
  });

  it('configures an owner-only fixed relative report and reports the polling cadence', async () => {
    configureGuardPassiveSource.mockResolvedValue({
      path: 'reports/guard.sarif', enabled: true, configured_at: 'now',
      imported: 1, eligible: 1, goals_created: 1, skipped: 0, failed: 0, scanner_started: false,
    });
    getGuardPassiveSource.mockResolvedValue({ path: 'reports/guard.sarif', enabled: true, root_matches: true, error: null });
    await mount(summary([]));
    const input = container.querySelector('input[aria-label="Fixed local SARIF path"]') as HTMLInputElement;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(input, 'reports/guard.sarif');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(btn('Watch this file'));
    expect(configureGuardPassiveSource).toHaveBeenCalledWith('p1', 'reports/guard.sarif');
    expect(container.textContent).toContain('1 repair queued');
    expect(container.textContent).toContain('Future file changes are checked at startup and every five minutes.');
  });

  it('does not invent zero counts when a compatible daemon only acknowledges source configuration', async () => {
    configureGuardPassiveSource.mockResolvedValue({ path: 'reports/guard.sarif', enabled: true });
    getGuardPassiveSource.mockResolvedValue({ path: 'reports/guard.sarif', enabled: true, root_matches: true });
    await mount(summary([]));
    const input = container.querySelector('input[aria-label="Fixed local SARIF path"]') as HTMLInputElement;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(input, 'reports/guard.sarif');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(btn('Watch this file'));
    expect(container.textContent).toContain('Saved. Future file changes are checked at startup');
    expect(container.textContent).not.toContain('Imported 0 new findings');
  });

  it('pauses a watched report when the project root no longer matches its owner binding', async () => {
    getGuardPassiveSource.mockResolvedValue({ path: 'reports/guard.sarif', enabled: true, root_matches: false, error: 'project-root-changed' });
    await mount(summary([], { passive_sarif_source_configured: true, passive_sarif_source_root_matches: false }));
    expect(container.textContent).toContain('project’s local root changed');
    expect(btn('Remove watched file')).toBeTruthy();
  });

  it('shows how to recover a missing watched report without exposing raw report text', async () => {
    getGuardPassiveSource.mockResolvedValue({ path: 'reports/guard.sarif', enabled: true, root_matches: true, error: 'report-unavailable' });
    await mount(summary([], { passive_sarif_source_configured: true, passive_sarif_source_root_matches: true }));
    expect(container.querySelector('[data-testid="guard-passive-source-error"]')?.textContent)
      .toContain('Restore the file at the shown project-relative path or choose another report.');
    expect((container.querySelector('input[aria-label="Fixed local SARIF path"]') as HTMLInputElement).value)
      .toBe('reports/guard.sarif');
  });
});

describe('compact overview', () => {
  it('shows the full risk count and opens all existing review controls on demand', async () => {
    getGuard.mockResolvedValue(summary(Array.from({length: 10}, (_, i) => finding({id: `f${i}`, title: `Finding ${i}`}))));
    await act(async () => root.render(<GuardPanel project={project} compact />));
    expect(container.textContent).toContain('10 active findings · 10 high or critical');
    expect(container.textContent).not.toContain('Finding 2');
    expect(container.querySelector('select')).toBeNull();
    await click(btn('Review security'));
    const dialog = document.querySelector('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.querySelectorAll('[data-testid="guard-finding"]')).toHaveLength(8);
    expect(dialog.textContent).toContain('Rescan now');
    expect(dialog.querySelector('select[aria-label="Coding agent"]')).toBeTruthy();
    expect(markGuardFindingSent).not.toHaveBeenCalled();
    expect(requestGuardRescan).not.toHaveBeenCalled();
  });
});


describe('Guard dependency checks', () => {
  it('shows timestamped remote dependencies without claiming or requesting a scan', async () => {
    await mount(summary([], { last_scan: null, last_attempt: null }));
    const preflight = { checked_at: '2026-11-13T02:00:00Z', target: 'fixture-remote', dependencies_ready: true, error: null };
    probeGuardDependencies.mockResolvedValue({ preflight, service: { target: 'fixture-remote', dependency_preflight: preflight } });
    await click(btn('Check dependencies'));
    expect(container.textContent).toContain('Dependencies ready on fixture-remote');
    expect(container.textContent).toContain('checked');
    expect(container.textContent).toContain('does not run a scan');
    expect(container.textContent).toContain('Never scanned');
    expect(requestGuardRescan).not.toHaveBeenCalled();
  });
  it('reports failed dependency request without changing scan history', async () => {
    await mount(summary([], { last_scan: null, last_attempt: null }));
    probeGuardDependencies.mockRejectedValue(new Error('fixture network error'));
    await click(btn('Check dependencies'));
    expect(container.textContent).toContain('No scan was started');
    expect(container.textContent).toContain('Never scanned');
    expect(requestGuardRescan).not.toHaveBeenCalled();
  });
});
