import { useId, useState, type CSSProperties } from 'react';
import { FiChevronDown, FiChevronRight } from 'react-icons/fi';
import type { ChatMessage } from '../../lib/store';
import { MarkdownContent } from './MarkdownContent';
import { ImageMessage } from './ImageMessage';
import { ReasoningBlock } from './ReasoningBlock';
import { ToolResult, toolActivityId } from '../tool-results/ToolResult';
import { alpha, font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

interface MessageRendererProps {
  message: ChatMessage;
}

function CollapsibleToolTray({
  messageId,
  calls,
}: {
  messageId: string;
  calls: { call: NonNullable<ChatMessage['tool_calls']>[number]; index: number }[];
}) {
  const { colors } = useTheme();
  const [expanded, setExpanded] = useState(false);
  const detailsId = useId();
  const running = calls.some(c => c.call.result === undefined);
  const label = running
    ? `Working… (${calls.length} steps)`
    : `Worked through ${calls.length} steps`;

  return (
    <div className="mt-2">
      <button
        type="button"
        onClick={() => setExpanded(prev => !prev)}
        aria-expanded={expanded}
        aria-controls={expanded ? detailsId : undefined}
        className="pa-btn gap-1.5 text-left"
        style={{
          fontFamily: font.body,
          fontSize: textSize.caption,
          '--pa-btn-fg': colors.textMuted,
          '--pa-btn-fg-hover': colors.text,
          '--pa-btn-bg': alpha(colors.surface, 0.55),
          '--pa-btn-bg-hover': colors.surfaceHi,
          '--pa-btn-border': alpha(colors.border, 0.7),
          '--pa-btn-radius': `${radius.md}px`,
          '--pa-btn-pad': `${space.xxs}px ${space.md}px`,
        } as CSSProperties}
      >
        {expanded ? <FiChevronDown size={11} /> : <FiChevronRight size={11} />}
        <span>{label}</span>
      </button>
      {expanded && (
        <div
          id={detailsId}
          className="mt-1.5 space-y-1 pl-2 border-l"
          style={{ borderColor: alpha(colors.border, 0.55) }}
        >
          {calls.map(({ call, index }) => (
            <ToolResult
              key={`${messageId}-tc-${index}`}
              call={call}
              activityId={toolActivityId(messageId, call, index)}
            />
          ))}
        </div>
      )}
    </div>
  );
}

export function MessageRenderer({ message }: MessageRendererProps) {
  const { colors } = useTheme();
  const isUser = message.role === 'user';

  // Inline images ride on the message as base64 (message.images). Render each
  // through ImageMessage so it is click-to-zoom via the shared Lightbox, with
  // gallery nav across every image in the message. 2026-07 wiring audit: this
  // was a bare <img> and ImageMessage/Lightbox were orphaned behind an
  // `attachments` prop the sole caller (MessageBubble) never passed.
  const inlineImages = (message.images ?? []).map(img => `data:${img.mimeType};base64,${img.data}`);

  return (
    <>
      {inlineImages.length > 0 && (
        <div className="flex flex-wrap gap-2 mb-2">
          {inlineImages.map((src, i) => (
            <ImageMessage
              key={`${message.id}-img-${i}`}
              src={src}
              alt="Attached image"
              allImages={inlineImages}
            />
          ))}
        </div>
      )}

      {!isUser && message.thinking && (
        <ReasoningBlock thinking={message.thinking} hasAnswer={!!message.content} />
      )}

      {/* The daemon speaking about itself, not the model answering. It is
          styled apart from the reply on purpose: "you are out of credit" is
          not something the agent said, and dressing it as prose would put
          words in the agent's mouth. */}
      {message.notice && (
        <div
          role="status"
          data-notice={message.notice.kind}
          className="text-pa-small leading-relaxed rounded-lg px-3 py-2 border"
          style={{
            fontFamily: font.body,
            color: colors.text,
            borderColor: message.notice.kind === 'creditsExhausted' ? colors.warning : colors.border,
            background: colors.surfaceHi,
            marginTop: message.content ? 8 : 0,
          }}
        >
          {message.notice.text}
        </div>
      )}

      {message.content && (
        isUser ? (
          <div
            className="text-pa-body leading-relaxed whitespace-pre-wrap"
            style={{ fontFamily: font.body, color: colors.userBubbleText }}
          >
            {message.content}
          </div>
        ) : (
          <div
            className="text-pa-body leading-relaxed"
            style={{ fontFamily: font.body, color: colors.text, overflowWrap: 'break-word', wordBreak: 'break-word' }}
          >
            <MarkdownContent content={message.content} />
          </div>
        )
      )}

      {message.tool_calls && message.tool_calls.length > 0 && (() => {
        const indexed = message.tool_calls.map((call, index) => ({ call, index }));
        const approvalCalls = indexed.filter(x => x.call.awaitingApproval === true);
        const regularCalls = indexed.filter(x => x.call.awaitingApproval !== true);
        return (
          <>
            {regularCalls.length >= 2 ? (
              <CollapsibleToolTray messageId={message.id} calls={regularCalls} />
            ) : (
              regularCalls.length === 1 && (
                <div className="mt-2 space-y-1">
                  <ToolResult
                    key={`${message.id}-tc-${regularCalls[0].index}`}
                    call={regularCalls[0].call}
                    activityId={toolActivityId(message.id, regularCalls[0].call, regularCalls[0].index)}
                  />
                </div>
              )
            )}
            {approvalCalls.length > 0 && (
              <div className="mt-2 space-y-1">
                {approvalCalls.map(({ call, index }) => (
                  <ToolResult
                    key={`${message.id}-tc-${index}`}
                    call={call}
                    activityId={toolActivityId(message.id, call, index)}
                  />
                ))}
              </div>
            )}
          </>
        );
      })()}
    </>
  );
}
