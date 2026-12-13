/** @vitest-environment jsdom
 *
 * The relocated per-agent settings (J8 / C7). These pin the half a rename
 * cannot: that the blocks which used to live under Models still write the
 * same config keys, and that they only appear on the agent they belong to.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const mocked = vi.hoisted(() => ({
  readConfig: vi.fn(async (_k: string) => null as unknown),
  upsertConfig: vi.fn(async () => ({})),
  setLibrarianSchedule: vi.fn(async (schedule: unknown) => schedule),
  getLibrarianSchedule: vi.fn(async () => null as unknown),
  getOllamaStatus: vi.fn(async () => ({ reachable: false, installed: [], running: [] })),
  runLibrarianNow: vi.fn(async () => ({ status: 'started' })),
  getLibrarianStatus: vi.fn(async () => ({ entities_awaiting_context: 0 } as unknown)),
}));

vi.mock('../../../lib/api', () => ({ api: mocked, apiFetch: vi.fn() }));

import { AgentSettingsBlock, AGENTS_WITH_SETTINGS, nextRunText } from './agentSettings';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  for (const fn of Object.values(mocked)) fn.mockClear();
  mocked.readConfig.mockImplementation(async () => null);
  mocked.getLibrarianSchedule.mockImplementation(async () => null);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function mount(agentId: string) {
  await act(async () => { root.render(<AgentSettingsBlock agentId={agentId} />); });
  await act(async () => { await Promise.resolve(); await Promise.resolve(); });
}

function testid(id: string) {
  return container.querySelector(`[data-testid="${id}"]`);
}

it('an agent with no extra settings gets no block at all', async () => {
  await mount('git_steward');
  expect(container.innerHTML).toBe('');
  expect(AGENTS_WITH_SETTINGS.has('git_steward')).toBe(false);
});

it('does not expose a Gmail mailbox setup or unattended precondition for the legacy Concierge', async () => {
  await mount('concierge');
  expect(container.innerHTML).toBe('');
  expect(AGENTS_WITH_SETTINGS.has('concierge')).toBe(false);
});

describe("the Guard's sweep settings", () => {
  it('preserves a custom sweep cadence and distinguishes an unreadable host', async () => {
    mocked.readConfig.mockImplementation(async key => {
      if (key === 'strix_sweep_hours') return 36;
      throw new Error('offline');
    });
    await mount('strix');
    expect((testid('guard-sweep-hours') as HTMLSelectElement).value).toBe('36');
    expect(container.textContent).toContain('Could not read the scanner host.');
  });

  it('reads and writes the cadence key that used to be written from Models', async () => {
    mocked.readConfig.mockImplementation(async (k: string) => (k === 'strix_sweep_hours' ? 72 : null));
    await mount('strix');

    const select = testid('guard-sweep-hours') as HTMLSelectElement;
    expect(select.value).toBe('72');

    select.value = '168';
    await act(async () => { select.dispatchEvent(new Event('change', { bubbles: true })); });
    expect(mocked.upsertConfig).toHaveBeenCalledWith('strix_sweep_hours', 168);
  });

  it('carries no second on/off switch — the agent page already has one', async () => {
    await mount('strix');
    // `AgentEnableRow` above this block is the switch. Two on one page would
    // rebuild the "which one is the real switch" problem the move fixed.
    expect(mocked.readConfig.mock.calls.map(c => c[0])).not.toContain('strix_enabled');
  });

  it('says where it scans when no remote host is configured', async () => {
    await mount('strix');
    expect(container.textContent).toContain('this Mac');
  });
});

describe("the Watcher's teaching keys", () => {
  it('keeps a failed read from overwriting a stored list on focus loss', async () => {
    mocked.readConfig.mockRejectedValueOnce(new Error('offline'));
    await mount('watcher');
    const input = testid('watcher-topics') as HTMLInputElement;
    expect(input.disabled).toBe(true);
    await act(async () => {
      input.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    });
    expect(mocked.upsertConfig).not.toHaveBeenCalled();
    expect(container.textContent).toContain('Could not read this list.');
  });

  it('saves topics as a list, trimmed, on Enter', async () => {
    await mount('watcher');
    const input = testid('watcher-topics') as HTMLInputElement;
    // React tracks its own value on the node; a bare assignment is invisible
    // to it, so drive the native setter the way React's own tests do.
    const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!;
    await act(async () => {
      setValue.call(input, 'local-first software, prediction markets ');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(mocked.upsertConfig).toHaveBeenCalledWith(
      'watcher_topics',
      ['local-first software', 'prediction markets'],
    );
  });
});

describe("the Librarian's schedule", () => {
  it('ignores a schedule poll started before a pending write', async () => {
    vi.useFakeTimers();
    try {
      const schedule = {
        enabled: true, start_time: '01:50', duration_minutes: 260,
        model: 'qwen3:8b', run_if_launched_in_window: true, pruning_enabled: false,
      };
      mocked.getLibrarianSchedule.mockResolvedValueOnce(schedule);
      let resolvePoll!: (value: unknown) => void;
      mocked.getLibrarianSchedule.mockImplementationOnce(() => new Promise(resolve => { resolvePoll = resolve; }));
      let resolveWrite!: (value: unknown) => void;
      mocked.setLibrarianSchedule.mockImplementationOnce(() => new Promise(resolve => { resolveWrite = resolve; }));
      await mount('librarian');
      await act(async () => { await vi.advanceTimersByTimeAsync(8000); });
      const toggle = container.querySelector<HTMLButtonElement>('[aria-label="Nightly librarian pass"]')!;
      await act(async () => { toggle.click(); });
      expect(toggle.disabled).toBe(true);
      expect(mocked.setLibrarianSchedule).toHaveBeenCalledWith({ ...schedule, enabled: false });
      await act(async () => { resolveWrite({ ...schedule, enabled: false }); });
      await act(async () => { resolvePoll(schedule); });
      expect(toggle.getAttribute('aria-checked')).toBe('false');
    } finally {
      vi.useRealTimers();
    }
  });

  it('distinguishes a schedule read failure from loading', async () => {
    mocked.getLibrarianSchedule.mockRejectedValueOnce(new Error('offline'));
    await mount('librarian');
    expect(container.textContent).toContain('Could not read the Librarian schedule.');
    expect(container.textContent).not.toContain('Reading the schedule…');
  });

  it('lets the daemon decide routing when Ollama status is unavailable and reports a conflict', async () => {
    mocked.getLibrarianSchedule.mockImplementation(async () => ({
      enabled: true, start_time: '01:50', duration_minutes: 260,
      model: 'qwen3:8b', run_if_launched_in_window: true, pruning_enabled: false,
    }));
    mocked.runLibrarianNow.mockResolvedValueOnce({ status: 'already_running' });
    await mount('librarian');
    expect(container.textContent).toContain('Model status unavailable');
    const button = [...container.querySelectorAll('button')].find(b => b.textContent?.includes('Run Librarian now'))!;
    expect(button.disabled).toBe(false);
    await act(async () => { button.click(); });
    expect(container.textContent).toContain('The Librarian is already running.');
  });

  it('waits for the schedule rather than drawing an empty one', async () => {
    await mount('librarian');
    expect(container.textContent).toContain('Reading the schedule…');
  });

  it('renders the schedule once the daemon answers', async () => {
    mocked.getLibrarianSchedule.mockImplementation(async () => ({
      enabled: true, start_time: '01:50', duration_minutes: 260,
      model: 'qwen3:8b', run_if_launched_in_window: true, pruning_enabled: false,
    }));
    await mount('librarian');
    expect(container.textContent).toContain('Next run');
    expect(container.textContent).toContain('Run Librarian now');
  });

  it('shows the entities-awaiting-context count when the daemon reports one', async () => {
    mocked.getLibrarianSchedule.mockImplementation(async () => ({
      enabled: true, start_time: '01:50', duration_minutes: 260,
      model: 'qwen3:8b', run_if_launched_in_window: true, pruning_enabled: false,
    }));
    mocked.getLibrarianStatus.mockImplementation(async () => ({ entities_awaiting_context: 4 }));
    await mount('librarian');
    await act(async () => { await Promise.resolve(); });
    expect(container.querySelector('[data-testid="librarian-awaiting-context"]')?.textContent).toBe('4 awaiting your context');
  });

  it('says nothing when the count is zero — the row is not an ambient warning', async () => {
    mocked.getLibrarianSchedule.mockImplementation(async () => ({
      enabled: true, start_time: '01:50', duration_minutes: 260,
      model: 'qwen3:8b', run_if_launched_in_window: true, pruning_enabled: false,
    }));
    mocked.getLibrarianStatus.mockImplementation(async () => ({ entities_awaiting_context: 0 }));
    await mount('librarian');
    await act(async () => { await Promise.resolve(); });
    expect(container.querySelector('[data-testid="librarian-awaiting-context"]')).toBeNull();
  });

  it('treats a daemon that predates the field as zero, not unknown', async () => {
    mocked.getLibrarianSchedule.mockImplementation(async () => ({
      enabled: true, start_time: '01:50', duration_minutes: 260,
      model: 'qwen3:8b', run_if_launched_in_window: true, pruning_enabled: false,
    }));
    mocked.getLibrarianStatus.mockImplementation(async () => ({}));
    await mount('librarian');
    await act(async () => { await Promise.resolve(); });
    expect(container.querySelector('[data-testid="librarian-awaiting-context"]')).toBeNull();
  });
});

it('nextRunText says Disabled rather than inventing a next run', () => {
  expect(nextRunText({
    enabled: false, start_time: '01:50', duration_minutes: 260,
    model: 'qwen3:8b', run_if_launched_in_window: true,
  })).toBe('Disabled');
});
