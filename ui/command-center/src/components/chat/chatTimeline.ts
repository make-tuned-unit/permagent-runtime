import type { ChatMessage } from '../../lib/store';
import { groupChatItems, type GroupedChatItem } from './AssistantWorkGroup';
import { toolActivityId } from '../tool-results/ToolResult';
import type { ActivitySnapshot } from '../../lib/surfaceActivity';
/** A contentless assistant message renders as a bare name-and-time bubble —
 *  which is exactly what the streaming placeholder is before its first token,
 *  sitting above the StreamingIndicator as a second empty bubble (reported
 *  2026-08-06). Nothing to read ⇒ nothing to draw; the indicator alone
 *  carries the in-flight state. Exported pure for the regression test.
 *
 *  The rule is role-agnostic: it used to exempt every non-assistant message,
 *  so an empty user-role message (a tool-result carrier from history, 2026-09-24)
 *  drew a bare "You 03:21 PM" bubble between two assistant turns. The carrier is
 *  dropped where history is converted (isToolResultCarrier); this is the
 *  backstop so no role can ever draw a bubble with nothing in it. */
export function isRenderableChatMessage(msg: ChatMessage): boolean {
  return !!msg.content?.trim()
    || !!msg.thinking?.trim()
    || (msg.images?.length ?? 0) > 0
    || (msg.tool_calls?.length ?? 0) > 0
    || !!msg.context_attached
    // A turn that produced only a notice ("out of credit") has no text and no
    // tools, and was dropped here — which is how a daemon that explained
    // itself on every turn still read as an agent saying nothing at all.
    || !!msg.notice;
}

/** The entrance key of each row: the turn it belongs to (user messages count
 *  the turns) and its role. Every assistant row of one turn shares a key, so a
 *  reply that is split into several rows when the turn finishes is still the
 *  one reply the owner watched arrive. Exported pure for its test. */
export function turnSlotKeys(messages: readonly ChatMessage[]): string[] {
  let turn = 0;
  return messages.map(m => {
    if (m.role === 'user') turn += 1;
    return `${turn}:${m.role}`;
  });
}

/** What the motion layer is told about tool calls, and only what the data says:
 *  a call is running only if it arrived on the live stream of the turn in
 *  flight and is not parked for the owner's approval. A result-less call from
 *  history, or one waiting for approval, is not fed at all. A result is a
 *  confirmed finish. Exported pure for its test. */
export function toolSnapshot(messages: readonly ChatMessage[], streaming: boolean): ActivitySnapshot {
  const entities: { id: string; revision: string }[] = [];
  const terminalIds: string[] = [];
  for (const m of messages) {
    (m.tool_calls ?? []).forEach((tc, i) => {
      const id = toolActivityId(m.id, tc, i);
      if (tc.result !== undefined) terminalIds.push(id);
      else if (streaming && tc.live === true && tc.awaitingApproval !== true) entities.push({ id, revision: 'running' });
    });
  }
  return { source: 'tools', entities, ok: true, terminalIds };
}

export interface ChatTimeline {
  input: readonly ChatMessage[];
  streaming: boolean;
  history: GroupedChatItem[];
  live: GroupedChatItem[];
  tail: ChatMessage[];
  tailKeys: string[];
  slots: string[];
  tools: ActivitySnapshot;
}

function onlyLastReplyChanged(messages: readonly ChatMessage[], previous: ChatTimeline) {
  const last = messages.length - 1;
  if (last < 0 || !previous.tail.length || messages.length !== previous.input.length) return false;
  const before = previous.input[last];
  const after = messages[last];
  if (previous.tail[previous.tail.length - 1] !== before || after.role !== 'assistant' ||
    after.id !== before.id || after.timestamp !== before.timestamp || !isRenderableChatMessage(after)) return false;
  for (let i = 0; i < last; i++) if (messages[i] !== previous.input[i]) return false;
  return true;
}

/** A text delta replaces one immutable message. Only its contiguous assistant
 * run can regroup. Any reordering, earlier edit, tool change or Finish goes
 * through the full projection, including the same stable timestamp ordering. */
export function chatTimeline(input: readonly ChatMessage[], streaming: boolean, previous?: ChatTimeline): ChatTimeline {
  if (streaming && previous?.streaming && onlyLastReplyChanged(input, previous)) {
    const last = input[input.length - 1];
    const tail = previous.tail.slice();
    if (last.tool_calls === tail[tail.length - 1].tool_calls) {
      tail[tail.length - 1] = last;
      return { ...previous, input, tail, live: groupChatItems(tail, previous.tailKeys, true) };
    }
  }

  const messages = input.filter(isRenderableChatMessage)
    .map(message => ({ message, time: new Date(message.timestamp || 0).getTime() }))
    .sort((a, b) => a.time - b.time)
    .map(row => row.message);
  let boundary = messages.length;
  while (boundary && messages[boundary - 1].role === 'assistant') boundary--;
  const keys = turnSlotKeys(messages);
  const tail = messages.slice(boundary);
  const tailKeys = keys.slice(boundary);
  return {
    input, streaming, tail, tailKeys,
    history: groupChatItems(messages.slice(0, boundary), keys.slice(0, boundary), false),
    live: groupChatItems(tail, tailKeys, streaming),
    slots: [...new Set(keys)],
    tools: toolSnapshot(messages, streaming),
  };
}
