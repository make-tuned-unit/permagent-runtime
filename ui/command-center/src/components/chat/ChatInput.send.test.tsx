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
import { createRef } from 'react';

vi.mock('../voice/VoiceButton', () => ({ VoiceButton: () => null }));

import { ChatInput, type ChatInputHandle } from './ChatInput';
import { useCommandCenter } from '../../lib/store';
import { getThemedColors, setTheme } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const chatInputRef = createRef<ChatInputHandle>();
const originalSendMessage = useCommandCenter.getState().sendMessage;
beforeEach(() => {
  setTheme('dark');
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => { useCommandCenter.setState({ isStreaming: false, chatDraft: { text: '', files: [] }, chatDraftsBySession: {}, pendingChatDraftsBySession: {}, chatSessionId: null }); });
  act(() => root.render(<ChatInput ref={chatInputRef} />));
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

  it('puts the draft first in reading order, followed by attachment and send controls', () => {
    const attach = container.querySelector('[aria-label="Attach files"]')!;
    const send = container.querySelector('[aria-label="Send message"]')!;
    expect(field().compareDocumentPosition(attach) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(attach.compareDocumentPosition(send) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('disappears as soon as there is text, so it cannot sit under the caret', () => {
    type();
    expect(container.querySelector('[aria-hidden="true"]')).toBeNull();
  });
});

describe('draft ownership while the composer stays open', () => {
  it('never publishes text or attachments into the destination chat during a switch', () => {
    const a = new File(['a'], 'a.txt');
    const b = new File(['b'], 'b.txt');
    act(() => useCommandCenter.setState({ chatSessionId: 'A' }));
    type('private to A');
    act(() => chatInputRef.current!.addFiles([a]));
    const destination = { text: 'unfinished in B', files: [b] };
    useCommandCenter.getState().saveChatDraftForSession('B', destination);

    const observed: typeof destination[] = [];
    const unsubscribe = useCommandCenter.subscribe(state => {
      if (state.chatSessionId === 'B') observed.push(state.getChatDraftForSession('B'));
    });
    try {
      act(() => useCommandCenter.setState({ chatSessionId: 'B' }));
    } finally {
      unsubscribe();
    }
    expect(field().value).toBe(destination.text);
    expect(observed.length).toBeGreaterThan(0);
    for (const draft of observed) {
      expect(draft.text).toBe(destination.text);
      expect(draft.files).toHaveLength(1);
      expect(draft.files[0]).toBe(b);
    }
    act(() => useCommandCenter.setState({ chatSessionId: 'A' }));
    expect(field().value).toBe('private to A');
    expect(useCommandCenter.getState().getChatDraftForSession('A').files[0]).toBe(a);
  });

  it('does not resurrect a provisional draft after it moves to the resolved chat', () => {
    const file = new File(['private'], 'notes.txt');
    type('working offline');
    act(() => chatInputRef.current!.addFiles([file]));
    act(() => {
      useCommandCenter.getState().moveChatDraftToSession(null, 'A');
      useCommandCenter.setState({ chatSessionId: 'A' });
    });
    expect(field().value).toBe('working offline');
    expect(useCommandCenter.getState().getChatDraftForSession('A').files[0]).toBe(file);
    act(() => useCommandCenter.setState({ chatSessionId: null }));
    expect(field().value).toBe('');
    expect(useCommandCenter.getState().getChatDraftForSession(null).files).toEqual([]);
  });

  it('keeps a recovered draft when its send fails in the same turn as navigation', () => {
    const store = useCommandCenter.getState();
    act(() => useCommandCenter.setState({ chatSessionId: 'A' }));
    const failed = { text: 'retry me', files: [new File(['a'], 'a.txt')] };
    act(() => store.beginChatDraftSubmission('A', 'failed', failed));
    type('next thought');
    act(() => {
      store.settleChatDraftSubmission('failed', failed);
      useCommandCenter.setState({ chatSessionId: 'B' });
    });
    expect(field().value).toBe('');
    act(() => useCommandCenter.setState({ chatSessionId: 'A' }));
    expect(field().value).toBe('retry me\n\nnext thought');
    expect(store.getChatDraftForSession('A').files[0]).toBe(failed.files[0]);
  });

  it('rejects a stale Enter event after selection changes but before the composer repaints', () => {
    const sendMessage = vi.fn().mockResolvedValue(undefined);
    act(() => useCommandCenter.setState({ sendMessage, chatSessionId: 'A' }));
    type('only for A');
    act(() => {
      useCommandCenter.setState({ chatSessionId: 'B' });
      field().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(sendMessage).not.toHaveBeenCalled();
    expect(field().value).toBe('');
    expect(useCommandCenter.getState().getChatDraftForSession('A').text).toBe('only for A');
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

  it('restores a route-refused image send with edits made during preparation', async () => {
    let finish!: (value: boolean | void) => void;
    const pendingSend = new Promise<boolean | void>(resolve => { finish = resolve; });
    const sendMessage = vi.fn().mockReturnValueOnce(pendingSend).mockResolvedValueOnce(undefined);
    act(() => useCommandCenter.setState({ sendMessage }));
    const first = new File(['image bytes'], 'original.png', { type: 'image/png' });
    const second = new File(['note'], 'later.txt', { type: 'text/plain' });
    type('original question');
    act(() => chatInputRef.current?.addFiles([first]));
    act(() => send().click());
    type('newer draft while preparing');
    act(() => chatInputRef.current?.addFiles([second]));
    await act(async () => { finish(false); await pendingSend; });
    expect(field().value).toBe('original question\n\nnewer draft while preparing');
    expect(container.textContent).toContain('original.png');
    expect(container.textContent).toContain('later.txt');
    expect(useCommandCenter.getState().chatDraft.files).toEqual([first, second]);
  });

  it('restores failed text and attachments while preserving edits made during preparation', async () => {
    let finish!: (value: { restoreDraft: true }) => void;
    const sendMessage = vi.fn(() => new Promise<{ restoreDraft: true }>(resolve => { finish = resolve; }));
    act(() => useCommandCenter.setState({ sendMessage }));
    const first = new File(['a'], 'original.png', { type: 'image/png' });
    const second = new File(['b'], 'new-note.txt', { type: 'text/plain' });
    type('original question');
    act(() => chatInputRef.current?.addFiles([first]));
    act(() => send().click());
    type('newer draft while preparing');
    act(() => chatInputRef.current?.addFiles([second]));
    await act(async () => { finish({ restoreDraft: true }); await Promise.resolve(); });
    expect(field().value).toBe('original question\n\nnewer draft while preparing');
    expect(container.textContent).toContain('original.png');
    expect(container.textContent).toContain('new-note.txt');
  });

  it('ignores a second submit while preparation is pending and keeps typing enabled', async () => {
    let finish!: (value: false) => void;
    const pending = new Promise<false>(resolve => { finish = resolve; });
    const sendMessage = vi.fn(() => pending);
    act(() => useCommandCenter.setState({ sendMessage }));
    type('first payload');
    act(() => send().click());
    type('new edits');
    act(() => send().click());
    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(field().value).toBe('new edits');
    expect(chatInputRef.current?.freezeDraft()).toBeNull();
    await act(async () => { finish(false); await pending; });
    expect(field().value).toBe('first payload\n\nnew edits');
  });

  it('restores the failed A payload into a remounted A composer without allowing another send or handoff', async () => {
    let finish!: (value: false) => void;
    const pending = new Promise<false>(resolve => { finish = resolve; });
    const sendMessage = vi.fn(() => pending);
    const originalFile = new File(['original'], 'original.png', { type: 'image/png' });
    const newFile = new File(['new'], 'new.txt', { type: 'text/plain' });
    act(() => useCommandCenter.setState({ sendMessage, chatSessionId: 'session-A' }));
    type('submitted A');
    act(() => chatInputRef.current?.addFiles([originalFile]));
    act(() => send().click());

    act(() => root.unmount());
    root = createRoot(container);
    act(() => root.render(<ChatInput ref={chatInputRef} />));
    type('newer A text');
    act(() => chatInputRef.current?.addFiles([newFile]));
    expect(chatInputRef.current?.isSubmitting()).toBe(true);
    expect(send().getAttribute('aria-busy')).toBe('true');
    expect((send() as HTMLButtonElement).disabled).toBe(true);
    act(() => send().click());
    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(chatInputRef.current?.freezeDraft()).toBeNull();

    await act(async () => { finish(false); await pending; });
    expect(chatInputRef.current?.isSubmitting()).toBe(false);
    expect(field().value).toBe('submitted A\n\nnewer A text');
    expect(container.textContent).toContain('original.png');
    expect(container.textContent).toContain('new.txt');
    expect(useCommandCenter.getState().getChatDraftForSession('session-A')).toEqual({
      text: 'submitted A\n\nnewer A text', files: [originalFile, newFile],
    });
  });

  it('moves the in-flight null-session lock to A before remount and restores a rejected first send with later edits', async () => {
    let finish!: (value: { restoreDraft: true }) => void;
    const pending = new Promise<{ restoreDraft: true }>(resolve => { finish = resolve; });
    const sendMessage = vi.fn(() => {
      // Session hydration can move token ownership while the picker write is
      // still unresolved; the eventual refusal does not identify its owner.
      useCommandCenter.getState().moveChatDraftToSession(null, 'session-A');
      useCommandCenter.setState({ chatSessionId: 'session-A' });
      return pending;
    });
    const originalFile = new File(['original'], 'first.png', { type: 'image/png' });
    const laterFile = new File(['later'], 'later.txt', { type: 'text/plain' });
    act(() => useCommandCenter.setState({ sendMessage, chatSessionId: null }));
    type('first session payload');
    act(() => chatInputRef.current?.addFiles([originalFile]));
    act(() => send().click());

    act(() => useCommandCenter.setState({ chatSessionId: 'session-A' }));
    expect(useCommandCenter.getState().hasPendingChatDraftSubmission(null)).toBe(false);
    expect(useCommandCenter.getState().hasPendingChatDraftSubmission('session-A')).toBe(true);
    act(() => root.unmount());
    root = createRoot(container);
    act(() => root.render(<ChatInput ref={chatInputRef} />));
    type('edits after reopening');
    act(() => chatInputRef.current?.addFiles([laterFile]));
    act(() => send().click());
    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(chatInputRef.current?.freezeDraft()).toBeNull();

    await act(async () => { finish({ restoreDraft: true }); await pending; });
    expect(field().value).toBe('first session payload\n\nedits after reopening');
    expect(container.textContent).toContain('first.png');
    expect(container.textContent).toContain('later.txt');
    expect(useCommandCenter.getState().hasPendingChatDraftSubmission('session-A')).toBe(false);
    expect(useCommandCenter.getState().getChatDraftForSession('session-A')).toEqual({
      text: 'first session payload\n\nedits after reopening', files: [originalFile, laterFile],
    });
  });

  it('releases a successful null-session send from A without moving its draft over B', async () => {
    let finish!: () => void;
    const pending = new Promise<void>(resolve => { finish = resolve; });
    const sendMessage = vi.fn(async () => {
      useCommandCenter.getState().moveChatDraftToSession(null, 'session-A');
      useCommandCenter.setState({ chatSessionId: 'session-A' });
      await pending;
      return undefined;
    });
    const bFile = new File(['B'], 'b.txt', { type: 'text/plain' });
    act(() => useCommandCenter.setState({ sendMessage, chatSessionId: null }));
    type('message for A');
    act(() => send().click());
    act(() => {
      useCommandCenter.getState().saveChatDraftForSession('session-B', { text: 'unrelated B draft', files: [bFile] });
      useCommandCenter.setState({ chatSessionId: 'session-B' });
    });
    await act(async () => { finish(); await pending; });
    expect(useCommandCenter.getState().getChatDraftForSession('session-B')).toEqual({ text: 'unrelated B draft', files: [bFile] });
    expect(useCommandCenter.getState().getChatDraftForSession('session-A')).toEqual({ text: '', files: [] });
    expect(useCommandCenter.getState().hasPendingChatDraftSubmission('session-A')).toBe(false);
  });

  it('keeps an A draft scoped to A when selection changes to B during preparation', async () => {
    let finish!: (value: { restoreDraft: true; sessionId: string }) => void;
    const pending = new Promise<{ restoreDraft: true; sessionId: string }>(resolve => { finish = resolve; });
    const sendMessage = vi.fn(() => pending);
    act(() => useCommandCenter.setState({ sendMessage, chatSessionId: 'session-A' }));
    type('draft for A');
    act(() => send().click());
    act(() => useCommandCenter.setState({ chatSessionId: 'session-B' }));
    type('draft for B');
    await act(async () => { finish({ restoreDraft: true, sessionId: 'session-A' }); await pending; });

    expect(field().value).toBe('draft for B');
    act(() => root.unmount());
    root = createRoot(container);
    act(() => root.render(<ChatInput ref={chatInputRef} />));
    expect(field().value).toBe('draft for B');
    act(() => useCommandCenter.setState({ chatSessionId: 'session-A' }));
    expect(field().value).toBe('draft for A');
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
