/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useCommandCenter } from '../../lib/store';
import { getThemePref, setTheme } from '../../styles/tokens';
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
const { workspaces, growProject } = useCommandCenter.getState();
const originalTheme = getThemePref();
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
  useCommandCenter.setState({ workspaces, growProject });
  setTheme(originalTheme);
  localStorage.clear();
  vi.restoreAllMocks();
});

describe('voice traffic and conversion', () => {
  it.each(['dark', 'silver'] as const)('shows independent field measurements and real zero without a new read on %s', async theme => {
    setTheme(theme);
    host.style.width = '232px';
    const vitals = {
      truncated: false, lcp_ms: { samples: 48, p75: 937.5 }, inp_ms: { samples: 29 }, cls: { samples: 30, p75: 0 },
    };
    await act(async () => { root.render(<VoiceTraffic report={{ ...report, vitals }} projectId={projectId} />); });
    expect(read).not.toHaveBeenCalled();
    await toggle(true);
    const panel = host.querySelector<HTMLElement>('section[aria-label="Field performance"]')!;
    expect(panel.textContent).toContain('75th percentile');
    expect(panel.querySelector('abbr')?.getAttribute('aria-label')).toBe('Largest Contentful Paint');
    const entries = panel.querySelectorAll('dd');
    expect(entries).toHaveLength(3);
    expect(entries[0].textContent).toContain((937.5).toLocaleString() + ' ms');
    expect(entries[0].textContent).toContain('48 samples');
    expect(entries[1].textContent).toBe('29 of 30 needed');
    expect(entries[2].querySelector('strong')?.textContent).toBe('0');
    expect(entries[2].textContent).not.toContain('ms');
    expect(panel.querySelector('dl')?.style.gridTemplateColumns).toContain('auto-fit');
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('separates unavailable, unreported, empty and truncated readings', async () => {
    const empty = { samples: 0 };
    const snapshot = { truncated: false, lcp_ms: empty, inp_ms: empty, cls: empty };
    const section = () => host.querySelector('section[aria-label="Field performance"]');
    await render();
    expect(section()).toBeNull();
    await act(async () => { root.render(<VoiceTraffic report={{ ...report, vitals: null }} projectId={null} />); });
    expect(section()?.textContent).toContain('Measurements unavailable');
    await act(async () => { root.render(<VoiceTraffic report={{ ...report, vitals: snapshot }} projectId={null} />); });
    expect(section()?.textContent).toContain('No measurements recorded');
    expect(section()?.textContent).not.toContain('0 ms');
    const truncated = { ...snapshot, truncated: true, inp_ms: { samples: 50_000, p75: 132 } };
    await act(async () => { root.render(<VoiceTraffic report={{ ...report, vitals: truncated }} projectId={null} />); });
    expect(section()?.textContent).toContain('Latest 50,000 events');
    expect(section()?.textContent).toContain('132 ms');
    expect(section()?.textContent).toContain('Not measured');
    await act(async () => { root.render(<VoiceTraffic report={{ ...report, vitals: truncated, including_bots: true }} projectId={null} />); });
    expect(section()).toBeNull();
  });

  it.each([
    { samples: -1 }, { samples: 29, p75: 1 }, { samples: 50_001, p75: 1 },
    { samples: 30 }, { samples: 30, p75: 11 }, { samples: 30, p75: NaN },
  ])('rejects contradictory or invalid CLS readings %o', async cls => {
    const vitals = { truncated: false, lcp_ms: { samples: 0 }, inp_ms: { samples: 0 }, cls };
    await act(async () => { root.render(<VoiceTraffic report={{ ...report, vitals }} projectId={null} />); });
    const section = host.querySelector('section[aria-label="Field performance"]')!;
    expect(section.textContent).toContain('Measurements unavailable');
    expect(section.querySelector('dl')).toBeNull();
  });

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
    expect(host.textContent).toContain('Largest drop · 15 of 20 sessions · /plans → paid');
    expect(host.textContent).not.toContain('median');
    expect(host.textContent).toContain('3 bot events and 8 events without an identity');
    expect(host.textContent).not.toMatch(/765|revenue|\$/i);
    expect(write).not.toHaveBeenCalled();
  });

  it.each(['dark', 'silver'] as const)('shows absolute losses and time to advance on %s', async theme => {
    setTheme(theme);
    host.style.width = '232px';
    const checkout = 'checkout-' + 'x'.repeat(120);
    localStorage.setItem(stepsKey, `/plans,event:${checkout},event:paid`);
    read.mockResolvedValue({ ...result, conversionRate: 0.05, biggestDropStep: 2, steps: [
      result.steps[0], { label: checkout, sessions: 8, dropped: 12, medianSecondsFromPrev: 62 },
      { label: 'paid', sessions: 1, dropped: 7, medianSecondsFromPrev: 0 },
    ] });
    await render();
    await toggle(true);
    const section = host.querySelector<HTMLElement>('section[aria-label="Conversion"]')!;
    expect(section.style.overflowWrap).toBe('anywhere');
    // The second transition has the higher loss rate, but fewer lost sessions.
    expect(section.textContent).toContain(`Largest drop · 12 of 20 sessions · /plans → ${checkout}`);
    const rows = section.querySelectorAll('ol li');
    expect(rows[1].textContent).toContain('8 of 20 · −12 · 1m 2s median');
    expect(rows[2].textContent).toContain('1 of 8 · −7 · <1s median');
    const bars = section.querySelectorAll<HTMLElement>('li [aria-hidden="true"] > div');
    expect([...bars].map(bar => bar.style.width)).toEqual(['100%', '40%', '5%']);
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('identifies tied losses and omits invalid or unavailable timings', async () => {
    localStorage.setItem(stepsKey, '/plans,event:checkout,event:paid');
    read.mockResolvedValue({ ...result, conversionRate: 0.5, biggestDropStep: 2, steps: [
      result.steps[0], { label: 'checkout', sessions: 15, medianSecondsFromPrev: -1 },
      { label: 'paid', sessions: 10, medianSecondsFromPrev: null },
    ] });
    await render();
    await toggle(true);
    expect(host.textContent).toContain('Largest drop · 5 sessions at each of 2 transitions');
    expect(host.textContent).toContain('15 of 20 · −5');
    expect(host.textContent).toContain('10 of 15 · −5');
    expect(host.textContent).not.toContain('median');
  });

  it('refreshes the saved sequence independently from the original traffic snapshot', async () => {
    await render();
    await toggle(true);
    expect(host.textContent).toContain('30-day funnel · refreshed on open');
    expect(host.textContent).toContain('Traffic was saved with the request');
    await toggle(false);
    localStorage.setItem(stepsKey, '/plans,event:trial');
    read.mockResolvedValue({ ...result, conversionRate: 0.75, steps: [result.steps[0], { label: 'trial', sessions: 15 }] });
    await toggle(true);
    expect(read).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain('112 pageviews');
    expect(host.textContent).toContain('75% · 15 of 20 sessions');
    expect(host.textContent).toContain('/plans → trial');
    expect(host.textContent).not.toContain('paid');
  });

  it('shows no drop for full completion and opens only a reachable Grow workspace for this project', async () => {
    const open = vi.fn();
    useCommandCenter.setState({ workspaces: [], growProject: open });
    read.mockResolvedValue({ ...result, conversionRate: 1, biggestDropStep: null,
      steps: result.steps.map(s => ({ ...s, sessions: 1, dropped: 0 })) });
    await render();
    await toggle(true);
    expect(host.textContent).toContain('100% · 1 of 1 session completed');
    expect(host.textContent).not.toMatch(/Largest drop|Open Grow/);
    act(() => useCommandCenter.setState({ workspaces: [{
      id: 'grow', name: 'Grow', icon: '', sortOrder: 1, isDefault: false,
      layoutJson: { type: 'panel', tool: 'grow', config: {} },
    }] }));
    const button = host.querySelector('button')!;
    expect(button.textContent).toBe('Open Grow');
    act(() => button.click());
    expect(open).toHaveBeenCalledExactlyOnceWith(projectId);
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('counts daily visitor signatures, names their limitations and shows measured zero', async () => {
    localStorage.setItem(identityKey, 'visitor');
    read.mockResolvedValue({ ...result, identity: 'visitor', conversionRate: 0,
      steps: [result.steps[0], { label: 'paid', sessions: 0, medianSecondsFromPrev: 88 }] });
    await render();
    await toggle(true);
    expect(read.mock.calls[0][0]).toContain('&identity=visitor');
    expect(host.textContent).toContain('0% · 0 of 20 visitor signatures');
    expect(host.textContent).toContain('Largest drop · 20 of 20 visitor signatures');
    expect(host.textContent).not.toContain('median');
    expect(host.textContent).toContain('reset daily');
  });

  it('never invents a zero rate when the denominator is empty', async () => {
    read.mockResolvedValue({ ...result, conversionRate: 0, steps: result.steps.map(s => ({ ...s, sessions: 0 })) });
    await render();
    await toggle(true);
    expect(host.textContent).toContain('No sessions entered');
    expect(host.textContent).not.toMatch(/%|Largest drop/);
    expect(host.querySelector('li [aria-hidden]')).toBeNull();
  });

  it.each(['', 'event:single', '/plans,/plans', '/plans,event:', 'event:foo,,path:/finish',
    Array.from({ length: 9 }, (_, i) => 'event:step-' + i).join(',')])('leaves unusable sequence %s alone', async wire => {
    localStorage.setItem(stepsKey, wire);
    await render();
    await toggle(true);
    expect(read).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain('%');
  });

  it.each([{ ...result, identity: 'visitor' }, { ...result, conversionRate: 0.70 }, { ...result, steps: result.steps.slice().reverse() },
    { ...result, biggestDropStep: 1 }, { ...result, steps: [result.steps[0], { ...result.steps[1], dropped: 16 }] }])(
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
