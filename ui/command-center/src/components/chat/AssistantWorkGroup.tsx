import { useId, useMemo, useState, type CSSProperties } from 'react';
import { FiChevronDown, FiChevronRight } from 'react-icons/fi';
import type { ChatMessage } from '../../lib/store';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { ownerMustSee } from '../../lib/chatHold';
import { BUBBLE_MAX_WIDTH, MessageBubble } from './MessageBubble';

export type GroupedChatItem =
  | { kind: 'message'; message: ChatMessage; slotKey: string }
  | { kind: 'work_group'; id: string; messages: ChatMessage[]; slotKey: string; active: boolean };

/** True when an assistant message is an intermediate tool-working step that can
 *  safely collapse into a quiet activity strip when followed by another
 *  assistant message in the same turn (or while the turn is still streaming). */
export function isCollapsibleWorkStep(msg: ChatMessage): boolean {
  if (msg.role !== 'assistant') return false;
  const tools = msg.tool_calls ?? [];
  if (tools.length === 0) return false;
  // Never hide an approval prompt, an image, or a billing/error notice.
  // `holdVisible`: a card the hold keeps on screen until the turn ends.
  return !ownerMustSee(msg) && !msg.holdVisible;
}

/** Collapse consecutive intermediate tool-calling assistant turns into a single
 *  quiet expandable activity strip so multi-step replies read as one clean
 *  final answer instead of 6–8 stacked narration + tool bubbles. */
export function groupChatItems(
  messages: readonly ChatMessage[],
  slotKeys: readonly string[],
  isStreaming: boolean,
): GroupedChatItem[] {
  const out: GroupedChatItem[] = [];
  let i = 0;

  while (i < messages.length) {
    const msg = messages[i];
    if (msg.role !== 'assistant') {
      out.push({ kind: 'message', message: msg, slotKey: slotKeys[i] });
      i += 1;
      continue;
    }

    // Collect the contiguous run of assistant messages in this turn.
    let end = i;
    while (end < messages.length && messages[end].role === 'assistant') {
      end += 1;
    }
    const runLen = end - i;
    const isTailRun = end === messages.length;

    // A single standalone assistant message renders directly as a normal bubble,
    // EXCEPT while actively streaming with tool calls: keep tool activity tucked
    // in the collapsed Working… pill and stream only the post-tool answer below
    // so Finish never yanks away an intermediate narration bubble.
    if (runLen === 1) {
      if (isTailRun && (isStreaming || msg.liveAnswerStart !== undefined) && isCollapsibleWorkStep(msg)) {
        const anyToolRunning = (msg.tool_calls ?? []).some(tc => tc.result === undefined);
        const answer = msg.content.slice(msg.liveAnswerStart ?? 0);
        const narration = msg.content.slice(0, Math.max(0, (msg.liveAnswerStart ?? 0) - 2));
        const hasAnswerText = answer.trim().length > 0;
        out.push({
          kind: 'work_group',
          id: `work-${msg.id}`,
          messages: [{ ...msg, content: narration }],
          slotKey: slotKeys[i],
          active: isStreaming && (anyToolRunning || !hasAnswerText),
        });
        if ((!isStreaming || !anyToolRunning) && hasAnswerText) {
          out.push({
            kind: 'message',
            message: { ...msg, content: answer, tool_calls: undefined },
            slotKey: `${slotKeys[i]}-answer`,
          });
        }
      } else {
        out.push({ kind: 'message', message: msg, slotKey: slotKeys[i] });
      }
      i = end;
      continue;
    }

    // Walk the run, grouping any contiguous intermediate collapsible work steps
    // that sit BEFORE another assistant message (or before the live stream end).
    let cursor = i;
    while (cursor < end) {
      const canCollapseHere =
        isCollapsibleWorkStep(messages[cursor]) &&
        (cursor < end - 1 || (isTailRun && isStreaming));

      if (!canCollapseHere) {
        out.push({ kind: 'message', message: messages[cursor], slotKey: slotKeys[cursor] });
        cursor += 1;
        continue;
      }

      const groupStart = cursor;
      while (
        cursor < end &&
        isCollapsibleWorkStep(messages[cursor]) &&
        (cursor < end - 1 || (isTailRun && isStreaming))
      ) {
        cursor += 1;
      }
      const groupMsgs = messages.slice(groupStart, cursor);
      out.push({
        kind: 'work_group',
        id: `work-${groupMsgs[0].id}`,
        messages: groupMsgs,
        slotKey: slotKeys[groupStart],
        active: isTailRun && isStreaming && cursor === end,
      });
    }

    i = end;
  }

  return out;
}

export function summarizeWorkGroup(messages: readonly ChatMessage[], active: boolean): string {
  const toolCount = messages.reduce((sum, m) => sum + (m.tool_calls?.length ?? 0), 0);
  const stepCount = toolCount > 0 ? toolCount : messages.length;
  const noun = stepCount === 1 ? 'step' : 'steps';
  return `${stepCount} ${noun}${active ? " so far" : ""}`;
}

export function AssistantWorkGroup({
  messages,
  active,
  entering,
}: {
  messages: ChatMessage[];
  active: boolean;
  entering?: boolean;
}) {
  const { colors } = useTheme();
  const [expanded, setExpanded] = useState(false);
  const label = summarizeWorkGroup(messages, active);
  const detailsId = useId();
  // While the turn runs the note before a tool call rides `holdNote` (the row's
  // own content is withheld); it is shown here and nowhere else.
  const shown = useMemo(() => messages.map(m => (m.holdNote !== undefined ? { ...m, content: m.holdNote } : m)), [messages]);

  return (
    <div
      data-testid="assistant-work-group"
      className="flex flex-col items-start"
      style={{ maxWidth: BUBBLE_MAX_WIDTH }}
    >
      <button
        type="button"
        aria-expanded={expanded}
        aria-controls={expanded ? detailsId : undefined}
        data-testid="assistant-work-group-toggle"
        onClick={() => setExpanded(prev => !prev)}
        className="pa-btn"
        style={{
          '--pa-btn-fg': colors.textMuted,
          '--pa-btn-fg-hover': colors.text,
          '--pa-btn-bg': 'transparent',
          '--pa-btn-bg-hover': colors.fillHover,
          '--pa-btn-border': 'transparent',
          '--pa-btn-pad': `${space.xs}px ${space.md}px`,
          '--pa-btn-radius': `${radius.md}px`,
          fontFamily: font.body,
          fontSize: textSize.caption,
          gap: space.xs,
        } as CSSProperties}
      >
        {expanded ? <FiChevronDown size={12} aria-hidden /> : <FiChevronRight size={12} aria-hidden />}
        <span>{label}</span>
      </button>

      {expanded && (
        <div
          id={detailsId}
          data-testid="assistant-work-group-details"
          className="w-full space-y-2"
          style={{
            marginTop: space.sm,
            paddingLeft: space.md,
            borderLeft: `2px solid ${colors.border}`,
          }}
        >
          {shown.map(m => (
            <MessageBubble key={m.id} message={m} entering={entering} anchor={false} />
          ))}
        </div>
      )}
    </div>
  );
}
