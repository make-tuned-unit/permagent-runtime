/**
 * @vitest-environment jsdom
 *
 * "Ask Aria about this" must work when the chat dock is ALREADY open (Opus
 * review S6): the composer read the store draft only at mount, so the question
 * never appeared and the next keystroke overwrote it. It must also never send.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

vi.mock('../voice/VoiceButton', () => ({ VoiceButton: () => null }));

import { ChatInput } from './ChatInput';
import { useCommandCenter } from '../../lib/store';
import { askAbout } from '../../lib/askAria';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const sendMessage = vi.fn();
beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  sendMessage.mockReset();
  act(() => useCommandCenter.setState({
    isStreaming: false, chatSessionId: null, chatDraft: { text: '', files: [] },
    chatDraftsBySession: {}, sendMessage,
  }));
  act(() => root.render(<ChatInput />));
});
afterEach(() => { act(() => root.unmount()); container.remove(); });
const field = () => container.querySelector('textarea') as HTMLTextAreaElement;
function type(text: string) {
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    setter.call(field(), text);
    field().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('askAbout with the composer already mounted', () => {
  it('puts the question in the open composer, and a keystroke keeps it', () => {
    act(() => askAbout('What does this charge cover?'));
    expect(field().value).toBe('What does this charge cover?');
    type(`${field().value} It looks high.`);
    expect(field().value).toBe('What does this charge cover? It looks high.');
    expect(sendMessage).not.toHaveBeenCalled();
  });
  it('keeps what the owner already typed, adds the question after it, and does not stack a repeat', () => {
    type('Hello');
    act(() => askAbout('Why this one?'));
    expect(field().value).toBe('Hello\n\nWhy this one?');
    act(() => askAbout('Why this one?'));
    expect(field().value).toBe('Hello\n\nWhy this one?');
    expect(sendMessage).not.toHaveBeenCalled();
  });
});

it('asks in the newly selected session even when the dock was closed during navigation', () => {
  act(() => useCommandCenter.setState({ chatSessionId: 'A' }));
  type('Private to A');
  act(() => root.unmount());
  root = createRoot(container);
  const store = useCommandCenter.getState();
  const file = new File(['b'], 'for-b.txt');
  store.saveChatDraftForSession('B', { text: 'Work in B', files: [file] });
  useCommandCenter.setState({ chatSessionId: 'B' });
  askAbout('What is this charge?');
  askAbout('What is this charge?');
  act(() => root.render(<ChatInput />));

  expect(field().value).toBe('Work in B\n\nWhat is this charge?');
  expect(store.getChatDraftForSession('B').files[0]).toBe(file);
  expect(store.getChatDraftForSession('A').text).toBe('Private to A');
  expect(sendMessage).not.toHaveBeenCalled();
});
