/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { VoiceTraffic } from './VoiceTraffic';

const read = vi.hoisted(() => vi.fn<(path: string, init: RequestInit) => Promise<unknown>>());
vi.mock('../../lib/api', () => ({ apiFetch: read }));

const report = { days: 30, including_bots: false, event_count: 400, unique_visitors: 41, pageviews: 112, daily: [] };
const result = {
  identity: 'session', steps: [{ label: '/plans', sessions: 20 }, { label: 'paid', sessions: 5 }],
  conversionRate: 0.25, value: 765.42, excludedNoIdentity: 8, excludedBots: 3,
};
const projectId = 'cedar & co';
const stepsKey = `permagent-funnel-steps-${projectId}`;
const identityKey = `permagent-funnel-identity-${projectId}`;
let host: HTMLDivElement;
let root: Root;
const render = async (id = projectId) => {
  await act(async () => { root.render(<VoiceTraffic report={{ ...report }} projectId={id} />); });
};
const toggle = async (open: boolean) => {
  const details = host.querySelector('details')!;
  await act(async () => {
    details.open = open;
    details.dispatchEvent(new Event('toggle'));
  });
  await act(async () => { await vi.dynamicImportSettled(); });
};

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  read.mockReset().mockResolvedValue(result);
  localStorage.setItem(stepsKey, '/plans,event:paid');
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('voice traffic and conversion', () => {
  it('loads only on expansion with Grow settings and never treats a numeric value as money', async () => {
    const write = vi.spyOn(Storage.prototype, 'setItem');
    await render();
    expect(read).not.toHaveBeenCalled();
    await toggle(true);
    await render();
    await render();
    expect(read).toHaveBeenCalledTimes(1);
    expect(read.mock.calls[0][0]).toBe('/api/projects/cedar%20%26%20co/analytics/first_party/funnel?steps=path%3A%2Fplans%2Cevent%3Apaid&days=30&identity=session&includeBots=false');
    expect(host.textContent).toContain('25% · 5 of 20 sessions');
    expect(host.textContent).toContain('3 bot events and 8 events without an identity');
    expect(host.textContent).not.toMatch(/765|revenue|\$/i);
    expect(write).not.toHaveBeenCalled();
  });

  it('counts daily visitor signatures, names their limitations and shows measured zero', async () => {
    localStorage.setItem(identityKey, 'visitor');
    read.mockResolvedValue({ ...result, identity: 'visitor', conversionRate: 0,
      steps: [result.steps[0], { label: 'paid', sessions: 0 }] });
    await render();
    await toggle(true);
    expect(read.mock.calls[0][0]).toContain('&identity=visitor');
    expect(host.textContent).toContain('0% · 0 of 20 visitor signatures');
    expect(host.textContent).toContain('reset daily');
  });

  it('never invents a zero rate when the denominator is empty', async () => {
    read.mockResolvedValue({ ...result, conversionRate: 0, steps: result.steps.map(s => ({ ...s, sessions: 0 })) });
    await render();
    await toggle(true);
    expect(host.textContent).toContain('No sessions entered');
    expect(host.textContent).not.toContain('%');
  });

  it.each(['', 'event:single', '/plans,/plans', '/plans,event:', 'event:foo,,path:/finish',
    Array.from({ length: 9 }, (_, i) => 'event:step-' + i).join(',')])('leaves unusable sequence %s alone', async wire => {
    localStorage.setItem(stepsKey, wire);
    await render();
    await toggle(true);
    expect(read).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain('%');
  });

  it.each([{ ...result, identity: 'visitor' }, { ...result, conversionRate: 0.70 }, { ...result, steps: result.steps.slice().reverse() }])(
    'rejects a response that disagrees with the requested sequence, counts or identity', async response => {
      read.mockResolvedValue(response);
      await render();
      await toggle(true);
      expect(host.textContent).toContain('Couldn’t confirm the saved funnel');
      expect(host.textContent).not.toContain('%');
    });

  it('cancels work on collapse and never shows another project’s late response', async () => {
    let release!: (v: unknown) => void;
    read.mockImplementation(() => new Promise(resolve => { release = resolve; }));
    await render();
    await toggle(true);
    const signal = read.mock.calls[0][1].signal!;
    await toggle(false);
    expect(signal.aborted).toBe(true);
    await render('birch');
    await toggle(true);
    await act(async () => { release(result); });
    expect(host.textContent).not.toContain('5 of 20 sessions');
    expect(read).toHaveBeenCalledTimes(1);
  });
});
