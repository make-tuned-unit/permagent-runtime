/**
 * @vitest-environment jsdom
 *
 * The Start popover (spec §4a), rendered for real inside MeetingRecorder; only
 * the network is mocked. Replaces the old modal picker's focus and sources
 * suites: pre-fill, focus, Esc / outside click, the caption, the sides, Start
 * gating. DOM focus semantics in jsdom only; the native pass covers macOS.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { apiFetchOptional } = vi.hoisted(() => ({ apiFetchOptional: vi.fn(async () => null as unknown) }));
const { apiFetch } = vi.hoisted(() => ({
  apiFetch: vi.fn(async (..._a: unknown[]): Promise<unknown> => [
    { id: 'p1', name: 'Synthetic One', status: 'active' },
    { id: 'p2', name: 'Synthetic Two', status: 'active' },
  ]),
}));
vi.mock('../../lib/api', () => ({ api: {}, apiFetch, apiFetchOptional }));
const { readiness, sys } = vi.hoisted(() => ({
  readiness: { status: 'ready', message: 'Local model found', retry: vi.fn(async () => {}) },
  sys: { available: false },
}));
vi.mock('../../lib/systemAudio', async orig => ({
  ...(await orig<typeof import('../../lib/systemAudio')>()),
  systemAudioAvailable: async () => sys.available,
  listSystemAudioApps: async () => [],
}));
vi.mock('../../lib/dictationReadiness', () => ({ useDictationReadiness: () => readiness, getDictationReadiness: () => readiness }));

import { MeetingRecorder } from './MeetingRecorder';
import { requestRecordOpen, useAppNavigationRequests } from '../../lib/appNavigationRequests';
import { useCommandCenter } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  localStorage.clear();
  // The real apiFetchOptional rejects (with .status) when the route is absent.
  apiFetchOptional.mockReset(); apiFetchOptional.mockRejectedValue(Object.assign(new Error('Not Found'), { status: 404 }));
  readiness.status = 'ready'; readiness.retry.mockClear(); sys.available = false;
  useAppNavigationRequests.setState({ recordOpen: null });
  act(() => useCommandCenter.setState({ currentProjectId: null }));
  host = document.createElement('div'); document.body.appendChild(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

const mount = async () => {
  await act(async () => { root = createRoot(host); root.render(<MeetingRecorder open />); });
  await act(async () => { await Promise.resolve(); });
};
const recordButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="Meetings"]')!;
const popover = () => document.querySelector<HTMLElement>('[role="dialog"][aria-label="New meeting"]');
const start = () => popover()!.querySelector<HTMLButtonElement>('[data-testid="meeting-start"]')!;
const btn = (text: string) => Array.from(popover()!.querySelectorAll('button')).find(b => b.textContent?.trim() === text)!;

async function flush() {
  await act(async () => {
    await new Promise(r => setTimeout(r, 0));
    await new Promise(r => requestAnimationFrame(() => r(null)));
  });
}
async function open() { act(() => recordButton().click()); await flush(); }
const esc = () => act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });

describe('Start popover', () => {
  it('is a popover, not a modal: no scrim, no aria-modal, focus lands on Start', async () => {
    act(() => useCommandCenter.setState({ currentProjectId: 'p1' }));
    await mount();
    recordButton().focus();
    await open();
    expect(popover()).not.toBeNull();
    expect(popover()!.hasAttribute('aria-modal')).toBe(false);
    expect(document.querySelector('[data-testid="record-picker-scrim"]')).toBeNull();
    expect(popover()!.querySelector('input[type="checkbox"]')).toBeNull();
    expect(document.activeElement).toBe(start());
  });

  it('resting shows four controls: project, Start, Options, All meetings', async () => {
    await mount(); await open();
    const controls = popover()!.querySelectorAll('button, input, select, textarea');
    expect(controls).toHaveLength(4);
    expect(Array.from(controls).map(c => c.tagName)).toEqual(['SELECT', 'BUTTON', 'BUTTON', 'BUTTON']);
    expect(popover()!.querySelector('[data-testid="meeting-open-library"]')!.textContent).toBe('All meetings');
  });

  it('pre-fills the project open in Projects; with two projects and no hint Start waits for a choice', async () => {
    await mount(); await open();
    expect(start().disabled).toBe(true);
    expect(popover()!.textContent).toContain('Choose where the notes go.');
    esc(); await flush();
    act(() => useCommandCenter.setState({ currentProjectId: 'p2' }));
    await open();
    expect(popover()!.querySelector('select')!.value).toBe('p2');
    expect(start().disabled).toBe(false);
  });

  it('pre-fills the last meeting\'s project, and the only project when there is exactly one', async () => {
    localStorage.setItem('permagent-meeting-last-project', 'p1');
    await mount(); await open();
    expect(popover()!.querySelector('select')!.value).toBe('p1');
    esc(); await flush();
    localStorage.clear();
    apiFetch.mockImplementationOnce(async () => [{ id: 'only', name: 'Only', status: 'active' }]);
    await open();
    expect(popover()!.querySelector('select')!.value).toBe('only');
  });

  it('Escape closes it and focus goes back to the Record row', async () => {
    await mount();
    recordButton().focus();
    await open();
    esc();
    await act(async () => { await new Promise(r => setTimeout(r, 200)); });
    expect(popover()).toBeNull();
    expect(document.activeElement).toBe(recordButton());
  });

  it('a click outside closes it', async () => {
    await mount(); await open();
    act(() => { for (const t of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) document.body.dispatchEvent(new MouseEvent(t, { bubbles: true })); });
    await act(async () => { await new Promise(r => setTimeout(r, 200)); });
    expect(popover()).toBeNull();
  });

  it('Tab wraps inside it in both directions instead of leaving', async () => {
    await mount(); await open();
    const stops = Array.from(popover()!.querySelectorAll<HTMLElement>('button:not([disabled]), select, input')).filter(el => !el.closest('[inert]'));
    stops[stops.length - 1].focus();
    const fwd = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    act(() => { stops[stops.length - 1].dispatchEvent(fwd); });
    expect(fwd.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(stops[0]);
    const back = new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true });
    act(() => { stops[0].dispatchEvent(back); });
    expect(back.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(stops[stops.length - 1]);
  });

  it('an agent open request shows it without acquiring microphone media', async () => {
    const original = Object.getOwnPropertyDescriptor(navigator, 'mediaDevices');
    const getUserMedia = vi.fn();
    Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: { getUserMedia } });
    try {
      await mount();
      act(() => requestRecordOpen()); await flush();
      expect(popover()).not.toBeNull(); expect(useAppNavigationRequests.getState().recordOpen).toBeNull();
      expect(getUserMedia).not.toHaveBeenCalled();
    } finally {
      if (original) Object.defineProperty(navigator, 'mediaDevices', original);
      else Reflect.deleteProperty(navigator, 'mediaDevices');
    }
  });

  it('transcription not set up: Start is off, the line says so, Set it up checks again and opens Settings', async () => {
    readiness.status = 'unavailable';
    await mount(); await open();
    expect(popover()!.textContent).toContain('Transcription is not set up on this Mac yet.');
    expect(start().disabled).toBe(true);
    act(() => btn('Set it up').click());
    expect(readiness.retry).toHaveBeenCalledTimes(1);
  });

  it('says what it does before recording: sound stays here, the text may go to a cloud model, tell people', async () => {
    await mount(); await open();
    const text = popover()!.textContent!;
    expect(text).toContain('the sound stays here');
    expect(text).toContain('that model may be in the cloud');
    expect(text).toContain('choose a model on this Mac in Settings');
    expect(text).toContain('Let people know you are recording.');
    // A build that cannot hear the other side says so instead of promising it.
    expect(text).toContain('Hearing the other side needs macOS 14.4 or later.');
  });
});

describe('Start popover with the other side available', () => {
  beforeEach(() => { sys.available = true; });

  it('first time: both sides on; Options holds the sides; none chosen blocks Start with one line', async () => {
    localStorage.setItem('permagent-meeting-last-project', 'p1');
    await mount(); await open();
    expect(popover()!.textContent).toContain('Listens to both sides on this Mac, and the sound stays here.');
    act(() => btn('Options').click());
    const chip = (name: string) => btn(name);
    expect(chip('You').getAttribute('aria-pressed')).toBe('true');
    expect(chip('The other side').getAttribute('aria-pressed')).toBe('true');
    expect(start().disabled).toBe(false);
    act(() => chip('You').click());
    act(() => chip('The other side').click());
    expect(start().disabled).toBe(true);
    expect(popover()!.textContent).toContain('Choose at least one side to listen to.');
    act(() => start().click());
    expect(popover()).not.toBeNull();
    act(() => chip('You').click());
    expect(start().disabled).toBe(false);
  });
});

describe('Write notes on this Mac only (the last row of Options)', () => {
  beforeEach(() => { act(() => useCommandCenter.setState({ currentProjectId: 'p1' })); });
  const toggle = () => popover()!.querySelector<HTMLButtonElement>('button[role="switch"]');
  const optionsOpen = async () => { await mount(); await open(); act(() => btn('Options').click()); await flush(); };

  it('is absent when the service has no such route (null on 404/405), and the caption points at Settings', async () => {
    await optionsOpen();
    expect(toggle()).toBeNull();
    expect(popover()!.textContent).toContain('choose a model on this Mac in Settings.');
  });

  it('off: a switch in the last row, and the fourth sentence points at it', async () => {
    apiFetchOptional.mockResolvedValue({ localOnly: false, overriddenByEnv: false });
    await optionsOpen();
    expect(toggle()!.getAttribute('aria-checked')).toBe('false');
    expect(popover()!.textContent).toContain('Write notes on this Mac only');
    expect(popover()!.textContent).toContain('To keep the text here too, turn on Write notes on this Mac only in Options.');
    expect(popover()!.textContent).not.toContain('choose a model on this Mac in Settings');
    // Options stay inside the budget: select, Start, Options, All meetings, title, search, You, switch (no other side here).
    expect(popover()!.querySelectorAll('button, input, select, textarea')).toHaveLength(8);
  });

  it('turning it on writes it, and the caption becomes one sentence that nothing leaves this device', async () => {
    apiFetchOptional.mockResolvedValue({ localOnly: false, overriddenByEnv: false });
    apiFetch.mockImplementation((async (url: string, init?: { method?: string }) => {
      if (url === '/api/meetings/settings' && init?.method === 'PUT') return { localOnly: true, overriddenByEnv: false };
      return [{ id: 'p1', name: 'Synthetic One', status: 'active' }];
    }) as never);
    await optionsOpen();
    await act(async () => { toggle()!.click(); await new Promise(r => setTimeout(r, 0)); });
    expect(apiFetch).toHaveBeenCalledWith('/api/meetings/settings', { method: 'PUT', body: JSON.stringify({ localOnly: true }) });
    expect(toggle()!.getAttribute('aria-checked')).toBe('true');
    const text = popover()!.textContent!;
    expect(text).toContain('The notes are written on this Mac too. Nothing leaves this device.');
    expect(text).not.toContain('may be in the cloud');
    expect(text).toContain('Let people know you are recording.');
  });

  it('a paired device is refused (403): the switch goes back and says who can change it', async () => {
    apiFetchOptional.mockResolvedValue({ localOnly: false, overriddenByEnv: false });
    apiFetch.mockImplementation((async (url: string, init?: { method?: string }) => {
      if (url === '/api/meetings/settings' && init?.method === 'PUT') throw Object.assign(new Error('forbidden'), { status: 403 });
      return [{ id: 'p1', name: 'Synthetic One', status: 'active' }];
    }) as never);
    await optionsOpen();
    await act(async () => { toggle()!.click(); await new Promise(r => setTimeout(r, 0)); });
    expect(toggle()!.getAttribute('aria-checked')).toBe('false');
    expect(popover()!.textContent).toContain('Only the Mac that runs Permagent can change this.');
  });

  it('set by the environment: shown on and disabled', async () => {
    apiFetchOptional.mockResolvedValue({ localOnly: true, overriddenByEnv: true });
    await optionsOpen();
    expect(toggle()!.getAttribute('aria-checked')).toBe('true');
    expect(toggle()!.disabled).toBe(true);
  });

  it('environment forces it OFF: the switch is disabled and the caption does not tell the owner to turn it on', async () => {
    apiFetchOptional.mockResolvedValue({ localOnly: false, overriddenByEnv: true });
    await optionsOpen();
    expect(toggle()!.disabled).toBe(true);
    expect(popover()!.textContent).not.toContain('turn on Write notes on this Mac only');
    expect(popover()!.textContent).toContain('choose a model on this Mac in Settings.');
  });

  it('Start waits while the switch is being written, so a refusal is never lost behind a closed popover', async () => {
    apiFetchOptional.mockResolvedValue({ localOnly: false, overriddenByEnv: false });
    let release!: () => void;
    apiFetch.mockImplementation((async (url: string, init?: { method?: string }) => {
      if (url === '/api/meetings/settings' && init?.method === 'PUT') { await new Promise<void>(r => { release = r; }); return { localOnly: true, overriddenByEnv: false }; }
      return [{ id: 'p1', name: 'Synthetic One', status: 'active' }];
    }) as never);
    await optionsOpen();
    await act(async () => { toggle()!.click(); await new Promise(r => setTimeout(r, 0)); });
    expect(start().disabled).toBe(true);
    await act(async () => { release(); await new Promise(r => setTimeout(r, 0)); });
    expect(start().disabled).toBe(false);
  });
});
