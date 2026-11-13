/** @vitest-environment jsdom
 *
 * 2026-08-11 report: "I want a Copy function when my agent writes a dispatch for
 * me so I dont have to select it and then copy." These pin the affordance and,
 * more importantly, its honesty — a copy button that shows nothing when the copy
 * fails is indistinguishable from one that is broken.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { commandState } = vi.hoisted(() => ({
  commandState: { agentName: 'Henry', _streamingMessageId: null as string | null },
}));
const { committedContents } = vi.hoisted(() => ({ committedContents: [] as string[] }));

vi.mock('../../lib/store', () => {
  const state = commandState;
  const useCommandCenter = Object.assign(
    (selector: (v: typeof state) => unknown) => selector(state),
    { getState: () => state },
  );
  return { useCommandCenter, recordStreamVisibleContent: vi.fn() };
});
vi.mock('./MessageRenderer', async () => {
  const react = await vi.importActual<typeof import('react')>('react');
  return {
    MessageRenderer: ({ message }: { message: { content: string } }) => {
      react.useLayoutEffect(() => { committedContents.push(message.content); }, [message.content]);
      return <div data-testid="rendered-content">{message.content}</div>;
    },
  };
});
vi.mock('../awareness/CitationMarker', () => ({ CitationMarker: () => null }));

import { MessageBubble } from './MessageBubble';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
let writeText: ReturnType<typeof vi.fn>;

function setClipboard(value: unknown) {
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value });
}

const msg = (over: Record<string, unknown>) => ({
  id: 'm1',
  role: 'assistant' as const,
  content: 'body',
  timestamp: '2026-08-11T10:30:00.000Z',
  ...over,
});

beforeEach(() => {
  commandState._streamingMessageId = null;
  committedContents.length = 0;
  writeText = vi.fn().mockResolvedValue(undefined);
  setClipboard({ writeText });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  setClipboard(undefined);
  vi.useRealTimers();
});

function copyButton() {
  return container.querySelector('button[aria-label="Copy message"]') as HTMLButtonElement | null;
}

async function render(message: unknown) {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  await act(async () => { root.render(<MessageBubble message={message as any} />); });
}

describe('copy control on an agent message', () => {
  it('copies the dispatch body without the fences the agent wrapped it in', async () => {
    await render(msg({ content: '```\nHi Sam — can you send over the invoice?\n```' }));
    await act(async () => { copyButton()!.click(); });
    expect(writeText).toHaveBeenCalledWith('Hi Sam — can you send over the invoice?');
  });

  it('copies the agent\'s own text, never the name/timestamp chrome around it', async () => {
    await render(msg({ content: 'Booked for Tuesday.' }));
    await act(async () => { copyButton()!.click(); });
    const copied = writeText.mock.calls[0][0] as string;
    expect(copied).toBe('Booked for Tuesday.');
    expect(copied).not.toContain('Henry');
    // The rendered bubble does carry the chrome — this is what was NOT copied.
    expect(container.textContent).toContain('Henry');
  });

  it('confirms the copy on screen and announces it to screen readers', async () => {
    await render(msg({}));
    expect(container.querySelector('[role="status"]')?.textContent).toBe('');
    await act(async () => { copyButton()!.click(); });
    expect(copyButton()!.textContent).toContain('Copied');
    expect(container.querySelector('[role="status"]')?.textContent).toBe('Message copied to clipboard');
  });

  it('says so when the copy fails instead of doing nothing visible', async () => {
    setClipboard(undefined); // insecure context, e.g. a paired device over LAN
    (document as unknown as Record<string, unknown>).execCommand = vi.fn().mockReturnValue(false);
    await render(msg({}));
    await act(async () => { copyButton()!.click(); });
    expect(copyButton()!.textContent).toContain('Copy failed');
    expect(container.querySelector('[role="status"]')?.textContent).toBe('Could not copy the message');
    delete (document as unknown as Record<string, unknown>).execCommand;
  });

  it('is a real button — reachable and operable from the keyboard, and labelled', async () => {
    await render(msg({}));
    const btn = copyButton()!;
    expect(btn.tagName).toBe('BUTTON');
    expect(btn.type).toBe('button');
    expect(btn.getAttribute('aria-label')).toBe('Copy message');
    expect(btn.hasAttribute('disabled')).toBe(false);
    // Enter/Space on a focused <button> dispatch a click; no tabIndex override
    // or aria-hidden may get in the way.
    expect(btn.getAttribute('tabindex')).toBeNull();
    expect(btn.closest('[aria-hidden="true"]')).toBeNull();
  });

  it('offers nothing to copy on the reader\'s own messages, or on an empty one', async () => {
    await render(msg({ role: 'user' }));
    expect(copyButton()).toBeNull();
    await render(msg({ content: '   ' }));
    expect(copyButton()).toBeNull();
  });
});

describe('live answer pacing', () => {
  it('paces the first delta after Thinking even when Finish follows immediately', async () => {
    vi.useFakeTimers();
    commandState._streamingMessageId = 'm1';
    await render(msg({ content: '', thinking: 'Working…' }));
    const body = 'a'.repeat(300);
    await render(msg({ content: body, thinking: 'Working…' }));
    const content = () => container.querySelector('[data-testid="rendered-content"]')?.textContent ?? '';
    expect(content()).toBe('');

    // Finish can race the first paint of the live delta. Reconciliation turns
    // the same row into authoritative, non-streaming content with zero chars
    // already shown; that transition must start (not cancel) the pacing timer.
    commandState._streamingMessageId = null;
    committedContents.length = 0;
    await render(msg({ content: body, paceInitialVisibleChars: 0 }));
    expect(committedContents[0]).toBe('');
    expect(committedContents).not.toContain(body);
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(content().length).toBe(40);
    expect(content().length).toBeLessThan(body.length);
    expect(container.textContent).toContain('Show all');
  });

  it('paces a final-only reply that arrives after an empty streaming placeholder', async () => {
    vi.useFakeTimers();
    commandState._streamingMessageId = 'm1';
    await render(msg({ content: '', thinking: 'Working…' }));
    commandState._streamingMessageId = null;
    const body = 'final reply with no text delta. '.repeat(12);
    await render(msg({ content: body, paceInitialVisibleChars: 0 }));
    const content = () => container.querySelector('[data-testid="rendered-content"]')?.textContent ?? '';

    expect(content()).toBe('');
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(content().length).toBe(40);
    expect(content().length).toBeLessThan(body.length);
  });

  it('renders ordinary historical assistant and user messages in full without pacing controls', async () => {
    const body = 'historical answer '.repeat(20);
    await render(msg({ content: body }));
    expect(container.querySelector('[data-testid="rendered-content"]')?.textContent).toBe(body);
    expect(container.textContent).not.toContain('Show all');
    await render(msg({ role: 'user', content: body }));
    expect(container.textContent).toContain(body);
    expect(container.textContent).not.toContain('Show all');
  });

  it('reveals at a measured pace, keeps going after Finish, and lets Show all bypass it', async () => {
    vi.useFakeTimers();
    commandState._streamingMessageId = 'm1';
    const body = 'a'.repeat(300);
    await render(msg({ content: body }));
    const content = () => container.querySelector('[data-testid="rendered-content"]')?.textContent ?? '';

    expect(content()).toBe('');
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(content().length).toBe(40);

    commandState._streamingMessageId = null; // Finish: keep revealing, do not flush.
    await render(msg({ content: body }));
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(content().length).toBe(80);
    expect(content().length).toBeLessThan(body.length);

    const showAll = [...container.querySelectorAll('button')].find(button => button.textContent === 'Show all');
    expect(showAll).toBeTruthy();
    await act(async () => { showAll!.click(); });
    expect(content()).toBe(body);
  });

  it('keeps the already visible prefix when Finish splits a live reply into history segments', async () => {
    vi.useFakeTimers();
    const body = 'a'.repeat(300);
    await render(msg({ content: body, paceInitialVisibleChars: 42 }));
    const content = () => container.querySelector('[data-testid="rendered-content"]')?.textContent ?? '';

    expect(content().length).toBe(42);
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(content().length).toBe(82);
    expect(content().slice(0, 42)).toBe('a'.repeat(42));
  });

  it('reveals the current row immediately when a Stop Finish arrives', async () => {
    vi.useFakeTimers();
    commandState._streamingMessageId = 'm1';
    const body = 'a'.repeat(300);
    await render(msg({ content: body }));
    const content = () => container.querySelector('[data-testid="rendered-content"]')?.textContent ?? '';
    expect(content()).toBe('');

    commandState._streamingMessageId = null;
    await render(msg({ content: body, paceInitialVisibleChars: body.length }));
    expect(content()).toBe(body);
    expect(container.textContent).not.toContain('Show all');
  });

  it('does not bank unused reveal time during a stream pause', async () => {
    vi.useFakeTimers();
    commandState._streamingMessageId = 'm1';
    await render(msg({ content: 'a'.repeat(10) }));
    const content = () => container.querySelector('[data-testid="rendered-content"]')?.textContent ?? '';
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(content().length).toBe(10);

    await render(msg({ content: 'a'.repeat(310) }));
    await act(async () => { await vi.advanceTimersByTimeAsync(100); });
    expect(content().length).toBe(14);
  });
});
