/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useCommandCenter } from '../../lib/store';
import { VoiceButton } from './VoiceButton';
import { VoiceTurnBar } from './VoiceTurnBar';

let host: HTMLDivElement;
let root: Root;
const controls = { startRecording: vi.fn(), stopRecording: vi.fn(), interrupt: vi.fn(),
  activate: vi.fn(), deactivate: vi.fn(), setHandsFree: vi.fn() };
function show(state: string, error: string | null = null) {
  act(() => useCommandCenter.setState({ voiceEngine: { state, error, wakeWord: {}, handsFree: false, ...controls } as never }));
}
beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  vi.clearAllMocks();
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  show('ready');
  act(() => root.render(<><VoiceButton /><VoiceTurnBar /><select /><button>Approve</button></>));
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  useCommandCenter.setState({ voiceEngine: null });
});
function space(target: EventTarget, options: KeyboardEventInit = {}) {
  act(() => { target.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, code: 'Space', ...options })); });
}
it('leaves focused controls, IME and shortcuts alone and releases a lost key on blur', () => {
  space(host.querySelector('select')!);
  space(host.lastElementChild!);
  space(window, { metaKey: true });
  space(window, { isComposing: true });
  expect(controls.startRecording).not.toHaveBeenCalled();
  space(window);
  space(window, { repeat: true });
  expect(controls.startRecording).toHaveBeenCalledTimes(1);
  act(() => { window.dispatchEvent(new Event('blur')); window.dispatchEvent(new KeyboardEvent('keyup', { code: 'Space' })); });
  expect(controls.stopRecording).toHaveBeenCalledTimes(1);
});
it('releases a fast pointer press before a recording render and ignores the follow-up click', () => {
  const mic = host.querySelector('button')!;
  for (const type of ['pointerdown', 'pointerup', 'click']) {
    act(() => { mic.dispatchEvent(new MouseEvent(type, { bubbles: true, detail: 1, button: 0 })); });
  }
  expect(controls.startRecording).toHaveBeenCalledOnce();
  expect(controls.stopRecording).toHaveBeenCalledOnce();
  expect(controls.deactivate).not.toHaveBeenCalled();
});
it('can enter hands-free before the first reply and exposes full recovery text', () => {
  const find = (title: string) => Array.from(host.querySelectorAll('button')).find(el => el.textContent === title)!;
  act(() => find('Hands-free').click());
  expect(controls.setHandsFree).toHaveBeenCalledWith(true);
  show('error', 'Microphone unavailable. Check microphone access.');
  expect(host.querySelector('[role=alert]')?.textContent).toContain('Check microphone access.');
  act(() => find('Retry voice').click());
  expect(controls.activate).toHaveBeenCalledOnce();
});
