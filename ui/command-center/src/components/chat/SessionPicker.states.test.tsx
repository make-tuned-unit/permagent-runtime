/** @vitest-environment jsdom
 *
 * C3: the dropdown is a Popover now, portalled to <body>, so its content is
 * read from document.body (same assertions).
 *
 * R2 (dagK UX standard, 2026-09-25): SessionPicker's dropdown had only a
 * populated state — a slow or unreachable daemon drew the same empty-looking
 * list as an agent with no other sessions, and a failed "+ New session"
 * silently closed the dropdown with nothing to explain why nothing happened.
 * This pins the three states it was missing: loading, error+retry and a
 * truthful empty state, plus the create-failure staying open and saying so.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { getSessions, createSession } = vi.hoisted(() => ({
  getSessions: vi.fn(),
  createSession: vi.fn(),
}));

vi.mock('../../lib/api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../lib/api')>();
  return { ...actual, api: { ...actual.api, getSessions, createSession } };
});

import { useCommandCenter } from '../../lib/store';
import { SessionPicker } from './SessionPicker';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

async function flush() {
  await act(async () => { await Promise.resolve(); await Promise.resolve(); });
}

function openPicker() {
  const toggle = container.querySelector('[aria-label="Choose chat session"]') as HTMLButtonElement;
  act(() => { toggle.click(); });
}

beforeEach(() => {
  getSessions.mockReset();
  createSession.mockReset();
  useCommandCenter.setState({ sessions: [], sessionsError: false, chatSessionId: 'sess-1', agentName: 'Henry' });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe('SessionPicker states', () => {
  it('shows a loading state while the list is in flight, then the populated list', async () => {
    let resolve!: (v: unknown) => void;
    getSessions.mockReturnValueOnce(new Promise(r => { resolve = r; }));
    act(() => { root.render(<SessionPicker />); });
    openPicker();
    expect(document.body.textContent).toContain('Loading sessions');

    await act(async () => { resolve([{ id: 's2', name: 'Other', message_count: 3, updated_at: new Date().toISOString() }]); await flush(); });
    expect(document.body.textContent).not.toContain('Loading sessions');
    expect(document.body.textContent).toContain('Other');
  });

  it('shows a truthful empty state, not a blank dropdown, when there really are no other sessions', async () => {
    getSessions.mockResolvedValueOnce([]);
    act(() => { root.render(<SessionPicker />); });
    openPicker();
    await flush();
    expect(document.body.textContent).toContain('No other sessions yet');
  });

  it('shows an error with retry when the daemon is unreachable, distinct from empty', async () => {
    getSessions.mockRejectedValueOnce(new Error('network'));
    act(() => { root.render(<SessionPicker />); });
    openPicker();
    await flush();
    expect(document.body.textContent).toContain("Couldn't reach the daemon");
    expect(document.body.textContent).not.toContain('No other sessions yet');

    getSessions.mockResolvedValueOnce([{ id: 's3', name: 'Recovered', message_count: 1, updated_at: new Date().toISOString() }]);
    const retry = Array.from(document.body.querySelectorAll('button')).find(b => b.textContent === 'Retry') as HTMLButtonElement;
    act(() => { retry.click(); });
    await flush();
    expect(document.body.textContent).toContain('Recovered');
  });

  it('keeps the dropdown open and reports a failed "New session" instead of closing silently', async () => {
    getSessions.mockResolvedValueOnce([]);
    createSession.mockRejectedValueOnce(new Error('no daemon'));
    act(() => { root.render(<SessionPicker />); });
    openPicker();
    await flush();

    const newSessionBtn = Array.from(document.body.querySelectorAll('button')).find(b => b.textContent === '+ New session') as HTMLButtonElement;
    await act(async () => { newSessionBtn.click(); await flush(); });

    // Still open (the dropdown DOM is present) and the failure is named.
    expect(document.body.textContent).toContain("Couldn't start a new session");
    expect(container.querySelector('[aria-label="Choose chat session"]')?.getAttribute('aria-expanded')).toBe('true');
  });
  it('filters locally, moves focus to a result and starts fresh on reopen', async () => {
    getSessions.mockResolvedValue([
      { id: 'sess-1', name: 'Original', message_count: 2, updated_at: 'invalid' },
      { id: 's2', name: 'Travel', user_set_name: true, first_user_text: 'Tickets to Halifax', message_count: 1 },
    ]);
    act(() => { root.render(<SessionPicker />); });
    openPicker();
    await flush();
    const search = () => document.querySelector<HTMLInputElement>('[aria-label="Search conversations"]')!;
    const results = () => document.querySelectorAll<HTMLElement>('[data-chat-result]');
    const input = search();
    const filter = (value: string) => act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(results()).toHaveLength(2);
    // The title, check and message count share the selection ink in both
    // themes. A block row would drop the check onto a third line.
    const current = results()[0];
    expect(current.style.display).toBe('flex');
    expect(current.style.color).toContain('--pa-row-selected-fg');
    expect(current.querySelector(':scope > svg')).not.toBeNull();
    expect(document.body.textContent).not.toContain('NaN');
    input.focus();
    filter('zzz');
    expect(results()).toHaveLength(0);
    expect(document.body.textContent).toContain('No matching conversations');
    filter('  HALIFAX ');
    expect(results()).toHaveLength(1);
    expect(results()[0].textContent).toContain('Travel');
    act(() => { input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })); });
    expect(document.activeElement).toBe(results()[0]);
    expect(getSessions).toHaveBeenCalledTimes(1);
    expect(useCommandCenter.getState().chatSessionId).toBe('sess-1');
    openPicker();
    openPicker();
    await flush();
    expect(search().value).toBe('');
    expect(results()).toHaveLength(2);
  });

  it('opens with focus on the current session, never on "+ New session" (R2-M3)', async () => {
    let resolve!: (v: unknown) => void;
    getSessions.mockReturnValueOnce(new Promise(r => { resolve = r; }));
    act(() => { root.render(<SessionPicker />); });
    openPicker();
    // Still loading: the bare panel holds focus, not the mutating action.
    expect(document.activeElement?.hasAttribute('data-popover')).toBe(true);
    await act(async () => {
      resolve([
        { id: 's2', name: 'Other', message_count: 3, updated_at: new Date().toISOString() },
        { id: 'sess-1', name: 'Current one', message_count: 5, updated_at: new Date().toISOString() },
      ]);
      await flush();
    });
    expect(document.activeElement?.textContent).toContain('Current one');
    expect(document.activeElement?.getAttribute('aria-current')).toBe('true');
  });
});

/**
 * R3-N1: every open after the first starts with the sessions CACHED in the
 * store, so the Popover focuses the current row at once — and the refresh the
 * open starts used to unmount every row while it loaded, dropping focus to
 * <body>, where the refocus effect (it only acted while the bare panel held
 * focus) never picked it up again. The tests above seed `sessions: []` and so
 * could not see it.
 */
describe('SessionPicker focus with cached sessions (R3-N1)', () => {
  type Sessions = ReturnType<typeof useCommandCenter.getState>['sessions'];
  const now = new Date().toISOString();
  const cached = [
    { id: 's2', name: 'Other', message_count: 3, updated_at: now },
    { id: 'sess-1', name: 'Current one', message_count: 5, updated_at: now },
  ];
  const trigger = () => container.querySelector('[aria-label="Choose chat session"]') as HTMLButtonElement;
  const key = (el: Element, k: string) => act(() => {
    el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
  });
  async function openAndRefresh() {
    let resolve!: (v: unknown) => void;
    getSessions.mockReturnValueOnce(new Promise(r => { resolve = r; }));
    openPicker();
    // On open, while the list refreshes: the cached rows stay, and focus is
    // on the current session's row.
    expect(document.activeElement?.getAttribute('aria-current')).toBe('true');
    expect(document.activeElement?.textContent).toContain('Current one');
    expect(document.body.textContent).toContain('Refreshing');
    await act(async () => { resolve(cached); await flush(); });
    expect(document.body.textContent).not.toContain('Refreshing');
    // ... and after the load resolves, still there.
    expect(document.activeElement?.getAttribute('aria-current')).toBe('true');
    expect(document.activeElement?.textContent).toContain('Current one');
  }

  it('keeps focus on the current row through the refresh; Enter selects it', async () => {
    const switchToSession = vi.fn(async () => {});
    useCommandCenter.setState({ sessions: cached as unknown as Sessions, switchToSession });
    act(() => { root.render(<SessionPicker />); });
    await openAndRefresh();

    key(document.activeElement!, 'Enter');
    expect(switchToSession).toHaveBeenCalledWith('sess-1');
    expect(trigger().getAttribute('aria-expanded')).toBe('false');
  });

  it('on a second open too; Tab from the current (last) row returns focus to the trigger', async () => {
    useCommandCenter.setState({ sessions: cached as unknown as Sessions });
    act(() => { root.render(<SessionPicker />); });
    await openAndRefresh();
    act(() => { trigger().click(); }); // close
    expect(trigger().getAttribute('aria-expanded')).toBe('false');
    await openAndRefresh();

    key(document.activeElement!, 'Tab');
    expect(document.activeElement).toBe(trigger());
    expect(trigger().getAttribute('aria-expanded')).toBe('false');
  });

  // C9: focus the user put in a frame (the browser pane, a preview) stays
  // there. The refocus is for focus that is LOST — no element, <body> — or
  // parked on the bare panel; it used to pull focus back from anywhere
  // outside the panel on every refresh.
  it('does not pull focus back out of an iframe on a refresh', async () => {
    useCommandCenter.setState({ sessions: cached as unknown as Sessions });
    act(() => { root.render(<SessionPicker />); });
    await openAndRefresh();
    const frame = document.createElement('iframe');
    document.body.appendChild(frame);
    const active = vi.spyOn(document, 'activeElement', 'get').mockReturnValue(frame);
    const focus = vi.spyOn(HTMLElement.prototype, 'focus');
    // A refresh lands while focus is in the frame.
    await act(async () => { useCommandCenter.setState({ sessions: [...cached].reverse() as unknown as Sessions }); await flush(); });
    expect(focus).not.toHaveBeenCalled();
    // Focus that is genuinely lost (<body>) is still handed back.
    active.mockReturnValue(document.body);
    await act(async () => { useCommandCenter.setState({ sessions: cached as unknown as Sessions }); await flush(); });
    expect(focus).toHaveBeenCalled();
    active.mockRestore(); focus.mockRestore(); frame.remove();
  });

  it('falls back to the panel, not <body>, when a refresh of cached rows fails', async () => {
    useCommandCenter.setState({ sessions: cached as unknown as Sessions });
    getSessions.mockRejectedValueOnce(new Error('network'));
    act(() => { root.render(<SessionPicker />); });
    openPicker();
    await flush();
    expect(document.body.textContent).toContain("Couldn't reach the daemon");
    expect(document.activeElement?.hasAttribute('data-popover')).toBe(true);
  });
});
