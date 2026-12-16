// @vitest-environment jsdom
import { expect, it } from 'vitest';
import type { ChatMessage } from '../../lib/store';
import { groupChatItems } from './AssistantWorkGroup';
import { chatTimeline, isRenderableChatMessage, toolSnapshot, turnSlotKeys } from './chatTimeline';

const row = (id: number, role: ChatMessage['role'], content = 'body'): ChatMessage => ({
  id: String(id), role, content, timestamp: new Date(id * 1000).toISOString(),
});

function expectFull(input: ChatMessage[], streaming: boolean, projected: ReturnType<typeof chatTimeline>) {
  const visible = [...input].sort((a, b) => Date.parse(a.timestamp) - Date.parse(b.timestamp)).filter(isRenderableChatMessage);
  const slots = turnSlotKeys(visible);
  expect([...projected.history, ...projected.live]).toEqual(groupChatItems(visible, slots, streaming));
  expect(projected.slots).toEqual([...new Set(slots)]);
  expect(projected.tools).toEqual(toolSnapshot(visible, streaming));
}

it('keeps completed rows, animation keys and tool state stable through text deltas', () => {
  const a = [row(1, 'user'), row(2, 'assistant'), row(3, 'user'), row(4, 'assistant', 'hel')];
  const b = [...a.slice(0, 3), { ...a[3], content: 'hello' }];
  const start = chatTimeline(a, true);
  const next = chatTimeline(b, true, start);
  expectFull(b, true, next);
  expect(next.history).toBe(start.history);
  expect(next.slots).toBe(start.slots);
  expect(next.tools).toBe(start.tools);
  expect(next.live).not.toBe(start.live);
  expect(start.tail[0].content).toBe('hel');
});

it('matches a full replay through approval, tool result, reordered history, hidden placeholders and Finish', () => {
  const call = { id: 'check', name: 'read', arguments: {}, live: true };
  const first = row(1, 'user');
  const second = { ...row(2, 'assistant'), tool_calls: [call] } as ChatMessage;
  const prompt = row(3, 'user');
  const before = [first, second, prompt];
  const reply = row(4, 'assistant');
  const approval = { ...reply, tool_calls: [{ ...call, awaitingApproval: true }] } as ChatMessage;
  const result = { ...reply, tool_calls: [{ ...call, result: 'done' }] } as ChatMessage;
  let previous = chatTimeline(before, false);
  for (const input of [
    [...before, row(4, 'assistant', '')], [...before, reply], [...before, approval],
    [...before, { ...approval, content: 'checking' }], [...before, result],
    [...before, result, row(5, 'assistant')], [...before, result, row(5, 'assistant', 'updated')],
    [...before, result, row(5, 'assistant', '')], [second, prompt, first, reply],
    [second, prompt, first, { ...reply, timestamp: first.timestamp }],
    [first, row(2, 'system'), prompt, reply], [], [reply],
  ]) {
    const projected = chatTimeline(input, true, previous);
    expectFull(input, true, projected);
    expectFull(input, false, chatTimeline(input, false, projected));
    previous = projected;
  }
});
