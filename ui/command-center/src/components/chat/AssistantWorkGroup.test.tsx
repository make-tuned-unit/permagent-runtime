import { describe, it, expect } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import type { ChatMessage } from '../../lib/store';
import {
  AssistantWorkGroup,
  groupChatItems,
  isCollapsibleWorkStep,
  summarizeWorkGroup,
} from './AssistantWorkGroup';
import { turnSlotKeys } from './MessageList';

const mkMsg = (overrides: Partial<ChatMessage> & { id: string; role: 'user' | 'assistant' }): ChatMessage => ({
  content: '',
  timestamp: '2026-12-09T14:20:00Z',
  ...overrides,
});

describe('AssistantWorkGroup', () => {
  it('collapses multiple intermediate tool-calling assistant turns before the final reply', () => {
    const msgs: ChatMessage[] = [
      mkMsg({ id: 'u1', role: 'user', content: 'its in /dev/picker' }),
      mkMsg({
        id: 'a1',
        role: 'assistant',
        content: "I'll check configure.",
        tool_calls: [{ id: 't1', name: 'read_configure', arguments: {}, result: 'ok' }],
      }),
      mkMsg({
        id: 'a2',
        role: 'assistant',
        content: "I'll check the folder.",
        tool_calls: [{ id: 't2', name: 'shell', arguments: {}, result: 'ok' }],
      }),
      mkMsg({
        id: 'a3',
        role: 'assistant',
        content: 'Scanner is started and running.',
      }),
    ];
    const items = groupChatItems(msgs, turnSlotKeys(msgs), false);
    expect(items.map(i => i.kind)).toEqual(['message', 'work_group', 'message']);
    if (items[1].kind === 'work_group') {
      expect(items[1].messages.map(m => m.id)).toEqual(['a1', 'a2']);
      expect(summarizeWorkGroup(items[1].messages, false)).toBe('Worked through 2 steps');
    }
    if (items[2].kind === 'message') {
      expect(items[2].message.id).toBe('a3');
    }
  });

  it('never collapses a tool call awaiting user approval', () => {
    const waiting = mkMsg({
      id: 'a1',
      role: 'assistant',
      content: 'Need approval',
      tool_calls: [{ id: 't1', name: 'shell', arguments: {}, awaitingApproval: true }],
    });
    expect(isCollapsibleWorkStep(waiting)).toBe(false);

    const msgs = [
      mkMsg({ id: 'u1', role: 'user', content: 'run it' }),
      waiting,
      mkMsg({ id: 'a2', role: 'assistant', content: 'Done' }),
    ];
    const items = groupChatItems(msgs, turnSlotKeys(msgs), false);
    expect(items.map(i => i.kind)).toEqual(['message', 'message', 'message']);
  });

  it('leaves a single standalone assistant message ungrouped', () => {
    const msgs = [
      mkMsg({ id: 'u1', role: 'user', content: 'hi' }),
      mkMsg({
        id: 'a1',
        role: 'assistant',
        content: 'Hello!',
        tool_calls: [{ id: 't1', name: 'check', arguments: {}, result: 'ok' }],
      }),
    ];
    const items = groupChatItems(msgs, turnSlotKeys(msgs), false);
    expect(items.map(i => i.kind)).toEqual(['message', 'message']);
  });

  it('renders a compact collapsed disclosure pill by default', () => {
    const work = [
      mkMsg({
        id: 'a1',
        role: 'assistant',
        content: 'Checking…',
        tool_calls: [{ id: 't1', name: 'read_configure', arguments: {}, result: 'ok' }],
      }),
      mkMsg({
        id: 'a2',
        role: 'assistant',
        content: 'Retrying…',
        tool_calls: [{ id: 't2', name: 'start_picker', arguments: {}, result: 'ok' }],
      }),
    ];
    const html = renderToStaticMarkup(<AssistantWorkGroup messages={work} active={false} />);
    expect(html).toContain('Worked through 2 steps');
    expect(html).toContain('aria-expanded="false"');
    expect(html).not.toContain('Checking…');
  });
});
