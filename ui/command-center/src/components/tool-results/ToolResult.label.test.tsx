/** @vitest-environment jsdom
 *
 * R3 (dagK UX standard, 2026-09-25): the tool card badge showed the wire
 * identifier (`card_create`, `gmail__search`) verbatim. It now shows
 * toolLabel(call.name) as the headline, with the raw name still available
 * on hover (Tooltip) and as a line in the expanded detail.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { ToolResult } from './ToolResult';
import type { ToolCall } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function render(call: ToolCall) {
  act(() => { root.render(<ToolResult call={call} />); });
}

describe('ToolResult label (R3)', () => {
  it('shows a plain-English label instead of the raw identifier for an overridden tool', () => {
    render({ name: 'card_create', arguments: { title: 'x' }, result: 'card 1 created', success: true });
    expect(container.textContent).toContain('Create a card');
    expect(container.textContent).not.toContain('card_create');
  });

  it('keeps the raw name reachable in the expanded detail even though the badge is renamed', () => {
    render({ name: 'gmail__search', arguments: {}, result: '[]', success: true });
    expect(container.textContent).toContain('Search Gmail');
    expect(container.textContent).not.toContain('gmail__search');

    const toggle = container.querySelector('button') as HTMLButtonElement;
    act(() => { toggle.click(); });
    expect(container.textContent).toContain('gmail__search');
  });

  it('falls back to the mechanical label for a tool with no override', () => {
    render({ name: 'widget_status', arguments: {}, result: undefined, success: undefined });
    expect(container.textContent).toContain('Widget status');
  });
});

describe('ToolResult live state', () => {
  it('says Running only for a call without a result while a reply streams, then a check mark when it finishes', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    act(() => { useCommandCenter.setState({ isStreaming: true } as never); });
    act(() => { root.render(<ToolResult call={{ id: 't1', name: 'developer__shell', arguments: {}, live: true }} activityId="m:t1" />); });
    expect(container.querySelector('[data-testid="tool-call"]')!.getAttribute('data-tool-state')).toBe('running');
    expect(container.textContent).toContain('Running');
    act(() => { root.render(<ToolResult call={{ id: 't1', name: 'developer__shell', arguments: {}, result: 'ok', success: true }} activityId="m:t1" />); });
    expect(container.querySelector('[data-testid="tool-call"]')!.getAttribute('data-tool-state')).toBe('done');
    expect(container.textContent).not.toContain('Running');
    // an old call with no result claims nothing once no reply is streaming
    act(() => { useCommandCenter.setState({ isStreaming: false } as never); });
    act(() => { root.render(<ToolResult call={{ id: 't2', name: 'developer__shell', arguments: {} }} activityId="m:t2" />); });
    expect(container.textContent).not.toContain('Running');
  });
});

describe('ToolResult never claims more than the data', () => {
  const state = () => container.querySelector('[data-testid="tool-call"]')!.getAttribute('data-tool-state');
  it('an old result-less call (no live mark) never says Running while a LATER turn streams', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    act(() => { useCommandCenter.setState({ isStreaming: true } as never); });
    act(() => { root.render(<ToolResult call={{ id: 'old', name: 'developer__shell', arguments: {} }} activityId="m0:old" />); });
    expect(state()).toBe('unknown');
    expect(container.textContent).not.toContain('Running');
    act(() => { useCommandCenter.setState({ isStreaming: false } as never); });
  });
  it('a live call parked for approval says so (in words that stay true) and is not Running', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    act(() => { useCommandCenter.setState({ isStreaming: true } as never); });
    act(() => { root.render(<ToolResult call={{ id: 'a', name: 'developer__shell', arguments: {}, live: true, awaitingApproval: true }} activityId="m:a" />); });
    expect(state()).toBe('awaiting-approval');
    expect(container.textContent).toContain('Approval requested');
    expect(container.textContent).not.toContain('Running');
    act(() => { useCommandCenter.setState({ isStreaming: false } as never); });
  });
  it('after an Error ends a turn, its result-less call never reads Running in the NEXT turn', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    act(() => { useCommandCenter.setState({ isStreaming: true, _streamingMessageId: 'live-1', chatMessages: [{ id: 'live-1', role: 'assistant', content: '', timestamp: new Date().toISOString(), tool_calls: [{ id: 'z', name: 'developer__shell', arguments: {}, live: true }] }] } as never); });
    act(() => { useCommandCenter.getState().handleSessionEvent({ type: 'Error', error: 'boom' } as never); });
    act(() => { useCommandCenter.setState({ isStreaming: true } as never); }); // a later turn streams
    const old = useCommandCenter.getState().chatMessages[0].tool_calls![0];
    act(() => { root.render(<ToolResult call={old} activityId="live-1:z" />); });
    expect(state()).toBe('unknown');
    expect(container.textContent).not.toContain('Running');
    act(() => { useCommandCenter.setState({ isStreaming: false } as never); });
  });
});
