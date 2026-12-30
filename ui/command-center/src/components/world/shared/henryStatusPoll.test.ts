// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({ getHenryStatus: vi.fn() }));

vi.mock('../../../lib/api', () => ({
  loadDaemonToken: () => Promise.resolve('paired'),
  api: { getHenryStatus: h.getHenryStatus },
}));

import { noteHenryPush, subscribeHenryStatus } from './henryStatusPoll';

function showPage(visible: boolean) {
  Object.defineProperty(document, 'visibilityState', {
    value: visible ? 'visible' : 'hidden',
    configurable: true,
  });
  document.dispatchEvent(new Event('visibilitychange'));
}

const pass = (ms: number) => vi.advanceTimersByTimeAsync(ms);
const answer = { current_state: 'idle' };
const never = () => new Promise(() => {});

describe('the shared question for the status of the main agent', () => {
  let leave: Array<() => void> = [];
  const watch = () => {
    const viewer = vi.fn();
    leave.push(subscribeHenryStatus(viewer));
    return viewer;
  };

  beforeEach(() => {
    vi.useFakeTimers();
    showPage(true);
    h.getHenryStatus.mockReset().mockResolvedValue(answer);
  });
  afterEach(() => {
    leave.forEach((off) => off());
    leave = [];
    vi.useRealTimers();
  });

  it('is not asked while the page is hidden, and at once when it is visible again', async () => {
    watch();
    await pass(0);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(1);

    showPage(false);
    await pass(60_000);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(1);

    showPage(true);
    await pass(0);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(2);
    await pass(2_000);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(3);
  });

  it('is asked in a page that has the focus, although macOS still calls it hidden', async () => {
    showPage(false);
    const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(false);
    watch();
    window.dispatchEvent(new Event('focus'));
    await pass(2_000);
    expect(h.getHenryStatus).not.toHaveBeenCalled();

    focus.mockReturnValue(true);
    window.dispatchEvent(new Event('focus'));
    await pass(0);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(1);
    // Another viewer takes over: no new focus event comes for it.
    leave.forEach((off) => off());
    watch();
    await pass(0);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(2);
    focus.mockRestore();
  });

  it('runs one at a time, and is given up after ten seconds', async () => {
    h.getHenryStatus.mockImplementation(never);
    const viewer = watch();
    await pass(9_999);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(1);
    expect(viewer).not.toHaveBeenCalled();

    await pass(1);
    expect(viewer.mock.calls).toEqual([[null]]);
    expect(h.getHenryStatus.mock.calls[0][0].aborted).toBe(true);

    h.getHenryStatus.mockResolvedValue(answer);
    await pass(2_000);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(2);
    expect(viewer).toHaveBeenLastCalledWith(answer);
  });

  it('drops an answer that is older than a pushed state', async () => {
    let reply: (value: unknown) => void = () => {};
    h.getHenryStatus.mockImplementationOnce(() => new Promise((resolve) => { reply = resolve; }));
    const viewer = watch();
    await pass(500);
    noteHenryPush();
    reply({ current_state: 'tool_call' });
    await pass(0);
    expect(viewer).not.toHaveBeenCalled();

    await pass(1_500);
    expect(viewer.mock.calls).toEqual([[answer]]);
  });

  it('is asked once for two viewers, and no more when both have left', async () => {
    const world = watch();
    const hud = watch();
    await pass(0);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(1);
    expect(world).toHaveBeenCalledTimes(1);
    expect(hud).toHaveBeenCalledTimes(1);

    leave[0]();
    await pass(2_000);
    expect(world).toHaveBeenCalledTimes(1);
    expect(hud).toHaveBeenCalledTimes(2);

    leave[1]();
    await pass(60_000);
    expect(h.getHenryStatus).toHaveBeenCalledTimes(2);
  });
});
