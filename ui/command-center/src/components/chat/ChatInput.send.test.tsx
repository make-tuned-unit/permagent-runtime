/**
 * @vitest-environment jsdom
 *
 * The composer's send button. Reported 2026-09-20: "i dont like how the send
 * message button looks. it needs design work."
 *
 * What was wrong, in the markup: it was filled with `ribbonGradient` — the
 * brand mark's gradient, on a control — and its hover and press states were
 * set to that SAME gradient, so pressing it produced no change at all. It was
 * also 28px beside a 36px field, so the row ran at three different heights.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

vi.mock('../voice/VoiceButton', () => ({ VoiceButton: () => null }));

import { ChatInput } from './ChatInput';
import { useCommandCenter } from '../../lib/store';
import { getThemedColors, setTheme } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const originalSendMessage = useCommandCenter.getState().sendMessage;
beforeEach(() => {
  setTheme('dark');
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => { useCommandCenter.setState({ isStreaming: false, chatDraft: { text: '', files: [] } }); });
  act(() => root.render(<ChatInput />));
});
afterEach(() => {
  act(() => {
    useCommandCenter.setState({ sendMessage: originalSendMessage });
    root.unmount();
  });
  container.remove();
});

const send = () => container.querySelector('[aria-label="Send message"]') as HTMLElement;
const field = () => container.querySelector('textarea') as HTMLTextAreaElement;

/** Type into the composer the way React's controlled input hears it. */
function type(text = 'hello') {
  act(() => {
    const el = field();
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    setter.call(el, text);
    el.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('the composer placeholder', () => {
  // Reported twice on 2026-09-20: "Message your agent..." wrapped to a second
  // line in the docked composer and then overflowed the field's box. A
  // textarea's native placeholder wraps and cannot be ellipsized, so it is
  // drawn instead.
  it('is one line that truncates, never the textarea\'s own wrapping one', () => {
    expect(field().getAttribute('placeholder')).toBeNull();
    const drawn = container.querySelector('[aria-hidden="true"]') as HTMLElement;
    expect(drawn?.textContent).toMatch(/^Message /);
    expect(drawn.style.whiteSpace).toBe('nowrap');
    expect(drawn.style.textOverflow).toBe('ellipsis');
    expect(drawn.style.overflow).toBe('hidden');
    // The accessible name survives the swap.
    expect(field().getAttribute('aria-label')).toBe(drawn.textContent);
  });

  it('disappears as soon as there is text, so it cannot sit under the caret', () => {
    type();
    expect(container.querySelector('[aria-hidden="true"]')).toBeNull();
  });
});

describe('send button', () => {
  it('submits the trimmed draft to the store and clears the composer', async () => {
    const sendMessage = vi.fn().mockResolvedValue(undefined);
    act(() => useCommandCenter.setState({ sendMessage }));
    type('  hello agent  ');

    await act(async () => {
      send().click();
      await Promise.resolve();
    });

    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(sendMessage).toHaveBeenCalledWith('hello agent', undefined, { origin: 'typed' });
    expect(field().value).toBe('');
  });

  it('restores the draft when a pending model choice is refused', async () => {
    const sendMessage = vi.fn().mockResolvedValue(false);
    act(() => useCommandCenter.setState({ sendMessage }));
    type('  keep this if the route is refused  ');

    await act(async () => {
      send().click();
      await Promise.resolve();
    });

    expect(field().value).toBe('  keep this if the route is refused  ');
    expect(useCommandCenter.getState().chatDraft.text).toBe('  keep this if the route is refused  ');
  });

  it('merges the submitted text and files with edits made while a choice waits', async () => {
    let resolveSend!: (value: boolean) => void;
    const pendingSend = new Promise<boolean>(resolve => { resolveSend = resolve; });
    const sendMessage = vi.fn(() => pendingSend);
    act(() => useCommandCenter.setState({ sendMessage }));
    type('original words');
    const submittedFile = new File(['submitted'], 'submitted.txt', { type: 'text/plain' });
    const picker = container.querySelector('input[type="file"]') as HTMLInputElement;
    act(() => {
      Object.defineProperty(picker, 'files', { configurable: true, value: [submittedFile] });
      picker.dispatchEvent(new Event('change', { bubbles: true }));
    });

    await act(async () => { send().click(); await Promise.resolve(); });
    type('new words while waiting');
    const laterFile = new File(['later'], 'later.txt', { type: 'text/plain' });
    act(() => {
      Object.defineProperty(picker, 'files', { configurable: true, value: [laterFile] });
      picker.dispatchEvent(new Event('change', { bubbles: true }));
    });

    await act(async () => { resolveSend(false); await pendingSend; });

    expect(field().value).toBe('original words\nnew words while waiting');
    expect(useCommandCenter.getState().chatDraft.text).toBe('original words\nnew words while waiting');
    expect(useCommandCenter.getState().chatDraft.files).toEqual([submittedFile, laterFile]);
  });

  it('is square with the field, not a smaller box beside it', () => {
    expect(send().style.width).toBe(send().style.height);
    expect(send().style.width).toBe(field().style.minHeight);
  });

  it('never wears the brand gradient, and answers a press once it can send', () => {
    type();
    const style = send().style;
    expect(style.getPropertyValue('--pa-btn-bg')).not.toContain('gradient');
    // A press has to look like something happened; both were the same gradient.
    expect(style.getPropertyValue('--pa-btn-bg-active'))
      .not.toBe(style.getPropertyValue('--pa-btn-bg'));
  });

  it('goes quiet with nothing to send, and lights up once there is', () => {
    const colors = getThemedColors();
    expect((send() as HTMLButtonElement).disabled).toBe(true);
    expect(send().style.getPropertyValue('--pa-btn-bg')).toBe(colors.inputBg);

    type();
    expect((send() as HTMLButtonElement).disabled).toBe(false);
    expect(send().style.getPropertyValue('--pa-btn-bg')).toBe(colors.cyan);
  });
});

describe('Enter in the composer (R2, pre-existing IME bug)', () => {
  function enter(init: KeyboardEventInit & { keyCode?: number }, composing = false) {
    const e = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, ...init });
    if (init.keyCode !== undefined) Object.defineProperty(e, 'keyCode', { value: init.keyCode });
    Object.defineProperty(e, 'isComposing', { value: composing });
    act(() => { field().dispatchEvent(e); });
    return e;
  }

  it('does not send while an IME composition is being committed', () => {
    const sendMessage = vi.fn().mockResolvedValue(undefined);
    act(() => { useCommandCenter.setState({ sendMessage }); });
    type('こんにちは');
    expect(enter({}, true).defaultPrevented).toBe(false);
    expect(enter({ keyCode: 229 }).defaultPrevented).toBe(false);
    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('still sends on a plain Enter', () => {
    const sendMessage = vi.fn().mockResolvedValue(undefined);
    act(() => { useCommandCenter.setState({ sendMessage }); });
    type('hello');
    expect(enter({}).defaultPrevented).toBe(true);
    expect(sendMessage).toHaveBeenCalledTimes(1);
  });
});
