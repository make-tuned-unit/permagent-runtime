/**
 * @vitest-environment jsdom
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import {
  CodingSubscriptionsView,
  describeTool,
  selectExternalCliWorkers,
  whenLabel,
  type WorkerCapacityEntry,
} from './CodingSubscriptions';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const ZONE = 'America/Halifax';
// Wed Dec 16 2026, 10:00 in Halifax (UTC-4).
const NOW = Date.parse('2026-12-16T14:00:00Z');

const codexOut: WorkerCapacityEntry = {
  key: 'codex', display_name: 'Codex', engine: 'external_cli', available: true, enabled: true,
  quota: {
    worker_key: 'codex', windows: [], resets_at: '2026-12-21T23:00:31+00:00',
    observed_at: '2026-12-16T12:12:07Z', dispatches_24h: 0, status: 'out_of_usage',
    source: 'codex_sessions', summary: 'out of usage',
  },
};
const codexLow: WorkerCapacityEntry = {
  key: 'codex', display_name: 'Codex', engine: 'external_cli', available: true, enabled: true,
  quota: {
    worker_key: 'codex', dispatches_24h: 0, status: 'near_limit', source: 'codex_sessions', summary: '',
    observed_at: '2026-12-16T13:44:42Z', resets_at: '2026-12-21T23:00:31+00:00',
    windows: [{ label: 'weekly', window_minutes: 10080, used_percent: 94, left_percent: 6, resets_at: '2026-12-21T23:00:31+00:00' }],
  },
};
const claude: WorkerCapacityEntry = {
  key: 'claude_code', display_name: 'Claude Code', engine: 'external_cli', available: true, enabled: true,
  quota: {
    worker_key: 'claude_code', tokens_5h: 1_400_000, dispatches_24h: 2, status: 'ok',
    source: 'claude_sessions', summary: '', windows: [],
  },
};
const idle: WorkerCapacityEntry = {
  key: 'antigravity', display_name: 'Antigravity', engine: 'external_cli', available: true, enabled: true,
  quota: { worker_key: 'antigravity', dispatches_24h: 0, status: 'unknown', source: 'permagent_dispatches', summary: '' },
};
const cursorOff: WorkerCapacityEntry = {
  key: 'cursor', display_name: 'Cursor', engine: 'external_cli', available: true, enabled: false,
  quota: { worker_key: 'cursor', dispatches_24h: 0, status: 'unknown', source: 'permagent_dispatches', summary: '' },
};

describe('describeTool', () => {
  it('says out of usage with the local return time and no meter', () => {
    const t = describeTool(codexOut, NOW, ZONE);
    expect(t.line).toBe('Out of usage');
    expect(t.detail).toBe('Back Mon, Dec 21 at 7 PM');
    expect(t.tone).toBe('out');
    expect(t.meterLeft).toBeNull();
  });

  it('says what is left in the real window, flags running low in words, and dates an old reading', () => {
    const t = describeTool(codexLow, Date.parse('2026-12-16T15:00:00Z'), ZONE);
    expect(t.line).toBe('6% left this week');
    expect(t.detail).toBe('Running low · Resets Mon at 7 PM · as of 9:44 AM');
    expect(t.tone).toBe('low');
    expect(t.meterLeft).toBe(6);
  });

  it('does not date a fresh reading', () => {
    const fresh = { ...codexLow, quota: { ...codexLow.quota!, observed_at: '2026-12-16T13:55:00Z' } };
    expect(describeTool(fresh, NOW, ZONE).detail).toBe('Running low · Resets Mon at 7 PM');
  });

  it('counts tokens for Claude Code and says it does not report a limit, with no meter', () => {
    const t = describeTool(claude, NOW, ZONE);
    expect(t.line).toBe('1.4M tokens in the last 5 hours');
    expect(t.detail).toBe("Claude Code doesn't report its limit");
    expect(t.tone).toBe('neutral');
    expect(t.meterLeft).toBeNull();
    const floor = { ...claude, quota: { ...claude.quota!, tokens_5h_at_least: true } };
    expect(describeTool(floor, NOW, ZONE).line).toBe('At least 1.4M tokens in the last 5 hours');
  });

  it('says there are no tasks for a tool with no usage data, neutral', () => {
    const t = describeTool(idle, NOW, ZONE);
    expect(t.line).toBe('No tasks from Permagent in the last 24 hours');
    expect(t.tone).toBe('neutral');
    const busy = { ...idle, quota: { ...idle.quota!, dispatches_24h: 3 } };
    expect(describeTool(busy, NOW, ZONE).line).toBe('3 tasks from Permagent in the last 24 hours');
  });

  it('calls a stale Codex state unknown, never a figure', () => {
    const stale: WorkerCapacityEntry = {
      ...codexOut,
      quota: { ...codexOut.quota!, status: 'unknown', resets_at: null },
    };
    const t = describeTool(stale, NOW, ZONE);
    expect(t.line).toBe('Usage unknown');
    expect(t.tone).toBe('neutral');
    expect(t.meterLeft).toBeNull();
  });

  it('never prints a countdown like 128h 12m', () => {
    for (const w of [codexOut, codexLow, claude, idle]) {
      const t = describeTool(w, NOW, ZONE);
      expect(`${t.line} ${t.detail}`).not.toMatch(/\d+h \d+m/);
    }
  });

  it('formats moments in the given zone', () => {
    expect(whenLabel('2026-12-16T23:00:00Z', NOW, ZONE)).toBe('today at 7 PM');
    expect(whenLabel('2026-12-17T14:30:00Z', NOW, ZONE)).toBe('tomorrow at 10:30 AM');
    expect(whenLabel('2026-12-28T23:00:00Z', NOW, ZONE)).toBe('Mon, Dec 28 at 7 PM');
  });
});

describe('selectExternalCliWorkers', () => {
  it('keeps installed external CLIs (on or off), sorted by name', () => {
    const sel = selectExternalCliWorkers({
      codex: codexOut, antigravity: idle, cursor: cursorOff,
      missing: { ...idle, key: 'missing', display_name: 'Missing', available: false },
      permagent: { ...idle, key: 'permagent', display_name: 'Permagent', engine: 'internal_subagent' },
    });
    expect(sel.map(w => w.key)).toEqual(['antigravity', 'codex', 'cursor']);
  });
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  localStorage.setItem('permagent-reduce-motion', 'true');
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  localStorage.removeItem('permagent-reduce-motion');
});

const tool = (key: string) => container.querySelector(`[data-testid="coding-tool-${key}"]`);

describe('credits', () => {
  it('says Using credits when the plan allowance is spent but credits carry the work', () => {
    const t = describeTool({ ...codexOut, quota: { ...codexOut.quota!, status: 'ok', using_credits: true } }, NOW, ZONE);
    expect(t.line).toBe('Using credits');
    expect(t.tone).not.toBe('danger');
  });
});

describe('CodingSubscriptionsView', () => {
  it('renders the title, one status line per tool, and leaves a turned-off tool out', () => {
    act(() => {
      root.render(<CodingSubscriptionsView workers={[codexOut, claude, idle, cursorOff]} nowMs={NOW} timeZone={ZONE} />);
    });
    expect(container.textContent).toContain('Coding subscriptions');
    expect(container.textContent).not.toContain('CLI Capacity');
    expect(tool('codex')?.textContent).toContain('Out of usage');
    expect(tool('codex')?.textContent).toContain('Back Mon, Dec 21 at 7 PM');
    expect(tool('claude_code')?.textContent).toContain('1.4M tokens in the last 5 hours');
    expect(tool('antigravity')?.textContent).toContain('No tasks from Permagent in the last 24 hours');
    expect(tool('cursor')).toBeNull();
    // Words carry status without colour.
    expect(tool('codex')?.getAttribute('aria-label')).toContain('Out of usage');
  });

  it('keeps a way back to Manage when every tool is off', () => {
    act(() => {
      root.render(<CodingSubscriptionsView workers={[{ ...cursorOff }, { ...idle, enabled: false }]} nowMs={NOW} />);
    });
    expect(container.querySelector('[data-testid="coding-subscriptions-empty"]')).not.toBeNull();
    expect([...container.querySelectorAll('button')].some(b => b.textContent === 'Manage')).toBe(true);
  });

  it('renders nothing when no CLI tool is installed', () => {
    act(() => { root.render(<CodingSubscriptionsView workers={[]} />); });
    expect(container.innerHTML).toBe('');
  });

  it('opens Manage with a labelled switch per tool and the one-line explanation', () => {
    act(() => {
      root.render(<CodingSubscriptionsView workers={[codexOut, cursorOff]} nowMs={NOW} onToggle={async () => {}} />);
    });
    const manage = [...container.querySelectorAll('button')].find(b => b.textContent === 'Manage')!;
    expect(manage.getAttribute('aria-expanded')).toBe('false');
    act(() => { manage.click(); });
    expect(manage.getAttribute('aria-expanded')).toBe('true');
    const dialog = document.querySelector('[data-popover]')!;
    expect(dialog.textContent).toContain("Permagent won't use tools you turn off.");
    const switches = [...dialog.querySelectorAll('[role="switch"]')];
    expect(switches.map(s => s.getAttribute('aria-label'))).toEqual(['Use Codex', 'Use Cursor']);
    expect(switches.map(s => s.getAttribute('aria-checked'))).toEqual(['true', 'false']);
  });
});

describe('CodingSubscriptions toggling', () => {
  beforeEach(() => {
    vi.resetModules();
  });

  async function mountWith(save: (key: string, enabled: boolean) => Promise<void>) {
    // The "server": it remembers what was saved, as the real daemon does.
    let cursorEnabled = true;
    vi.doMock('../../lib/api', () => ({
      apiFetch: vi.fn(async () => ({ codex: codexOut, cursor: { ...cursorOff, enabled: cursorEnabled }, antigravity: idle })),
    }));
    const mod = await import('./CodingSubscriptions');
    const remembering = async (key: string, enabled: boolean) => {
      await save(key, enabled);
      if (key === 'cursor') cursorEnabled = enabled;
    };
    await act(async () => { root.render(<mod.CodingSubscriptions save={remembering} />); });
    await act(async () => { await Promise.resolve(); });
  }
  const openManage = () => {
    const manage = [...container.querySelectorAll('button')].find(b => b.textContent === 'Manage')!;
    act(() => { manage.click(); });
  };
  const sw = (name: string) => document.querySelector<HTMLButtonElement>(`[role="switch"][aria-label="${name}"]`)!;

  it('removes a tool from the strip at once, then keeps it removed after the save', async () => {
    let finish!: () => void;
    const save = vi.fn(() => new Promise<void>(res => { finish = res; }));
    await mountWith(save);
    expect(tool('cursor')).not.toBeNull();
    openManage();
    await act(async () => { sw('Use Cursor').click(); });
    expect(save).toHaveBeenCalledWith('cursor', false);
    expect(tool('cursor')).toBeNull(); // gone before the save returned
    await act(async () => { finish(); await Promise.resolve(); });
    expect(tool('cursor')).toBeNull();
  });

  it('rolls back and says why when the save fails', async () => {
    const save = vi.fn(async () => { throw new Error('daemon said no'); });
    await mountWith(save);
    openManage();
    await act(async () => { sw('Use Cursor').click(); });
    await act(async () => { await Promise.resolve(); });
    expect(tool('cursor')).not.toBeNull(); // rolled back
    // One message, not two: the switch says it while Manage is open and the card stays quiet.
    expect(container.querySelector('[data-testid="coding-subscriptions-error"]')).toBeNull();
    expect(document.querySelector('[data-popover]')?.textContent).toContain("Couldn't save");
    expect(sw('Use Cursor').getAttribute('aria-checked')).toBe('true');
    // Closing Manage lets the card carry it, once.
    const manage = [...container.querySelectorAll('button')].find(b => b.textContent === 'Manage')!;
    act(() => { manage.click(); });
    expect(container.querySelector('[data-testid="coding-subscriptions-error"]')?.textContent).toContain("Couldn't turn off Cursor");
  });

  it('ignores a poll that was requested before a toggle settled, and refetches after the save', async () => {
    const stale = { codex: codexOut, cursor: { ...cursorOff, enabled: true }, antigravity: idle };
    const fresh = { codex: codexOut, cursor: { ...cursorOff, enabled: false }, antigravity: idle };
    let release!: () => void;
    const slow = new Promise<typeof stale>(res => { release = () => res(stale); });
    let calls = 0;
    vi.doMock('../../lib/api', () => ({
      apiFetch: vi.fn(async () => {
        calls += 1;
        if (calls === 1) return stale; // first load
        if (calls === 2) return slow; // a poll still in flight when the toggle settles
        return fresh; // the refetch after the save
      }),
    }));
    const mod = await import('./CodingSubscriptions');
    vi.useFakeTimers();
    try {
      await act(async () => { root.render(<mod.CodingSubscriptions save={async () => {}} pollMs={1000} />); });
      await act(async () => { await Promise.resolve(); });
      await act(async () => { vi.advanceTimersByTime(1000); });
      openManage();
      await act(async () => { sw('Use Cursor').click(); });
      await act(async () => { await Promise.resolve(); });
      // The slow poll lands now with the old answer: it must not bring Cursor back.
      await act(async () => { release(); await Promise.resolve(); });
      expect(tool('cursor')).toBeNull();
      expect(calls).toBe(3); // the refetch after the successful save happened
    } finally {
      vi.useRealTimers();
    }
  });
});
