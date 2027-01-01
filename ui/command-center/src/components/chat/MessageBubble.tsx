import { memo, useMemo, useCallback, type CSSProperties } from 'react';
import { FiAlertCircle, FiCheck, FiCopy } from 'react-icons/fi';
import { useCommandCenter, type ChatMessage } from '../../lib/store';
import { MessageRenderer } from './MessageRenderer';
import { CitationMarker } from '../awareness/CitationMarker';
import { useCopyToClipboard } from '../../lib/clipboard';
import { dispatchBody } from './dispatchBody';
import { font, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

import { Tooltip } from '../common/Tooltip';

/** A bubble's ceiling: 85% of the transcript, but never wider than a readable
 *  measure. The dock can now be dragged to half a 2560px window (960px), and a
 *  paragraph run edge to edge at that width is ~140 characters a line — past
 *  where the eye loses its place on the return sweep. 72ch holds a comfortable
 *  line in the bubble's own type size; a narrow dock still gets the 85%. */
export const BUBBLE_MAX_WIDTH = 'min(85%, 72ch)';

interface BubbleProps {
  message: ChatMessage;
  entering?: boolean;
  /** False for a bubble inside the steps strip, so `data-message-id` marks
   *  only the row drawn in the transcript itself (the scroll anchor). */
  anchor?: boolean;
}

// The list owns the author name once; a standalone bubble (World's shared
// conversation, the expanded steps) reads it from the store itself.
export function MessageBubble(props: BubbleProps) {
  const agentName = useCommandCenter(s => s.agentName);
  return <TranscriptBubble {...props} agentName={agentName} />;
}

function MessageBubbleInner({ message, entering = false, anchor = true, agentName }: BubbleProps & {
  agentName: string;
}) {
  const { colors } = useTheme();
  const isUser = message.role === 'user';
  const isSystem = message.role === 'system';
  const time = useMemo(() => new Date(message.timestamp).toLocaleTimeString([], {
    hour: '2-digit', minute: '2-digit',
  }), [message.timestamp]);
  const ctx = message.context_attached;

  const { state: copyState, copy } = useCopyToClipboard();
  const handleCopy = useCallback(() => {
    void copy(dispatchBody(message.content));
  }, [copy, message.content]);
  // The reader wrote their own messages; the thing worth lifting out of the
  // transcript is what the agent drafted for them.
  const canCopy = !isUser && !!message.content?.trim();

  const bubbleStyle = isUser
    ? { backgroundColor: colors.userBubble, border: `1px solid ${colors.border}` }
    : undefined;

  return (
    <div data-message-id={anchor ? message.id : undefined} className={`flex ${isUser ? 'justify-end' : 'justify-start'}${entering ? ' pa-row-in' : ''}`} style={entering ? { transformOrigin: isUser ? 'right bottom' : 'left bottom' } : undefined}>
      <div data-message-role={message.role} className={isUser ? 'rounded-xl px-3.5 py-2.5' : 'py-1'} style={{ ...bubbleStyle, maxWidth: BUBBLE_MAX_WIDTH, overflowWrap: 'break-word', wordBreak: 'break-word', minWidth: 0 }}>
        <div className="flex items-center gap-2 mb-1">
          <span
            className="text-pa-caption"
            style={{ fontFamily: font.body, fontWeight: 600, color: isUser ? colors.textMuted : colors.text }}
          >
            {isUser ? 'You' : isSystem ? 'System' : agentName}
          </span>
          <span
            className="text-pa-caption1"
            style={{ fontFamily: font.body, color: colors.textMuted }}
          >
            {time}
          </span>

          {canCopy && (
            <Tooltip content="Copy message">
              <Button size="legacy"
                colors={colors}
                variant="bare"
                type="button"
                onClick={handleCopy}
                aria-label="Copy message"
                // Dim rather than hidden. A hover-only control is the house
                // pattern for code blocks, but the report here was "I have to
                // select it and then copy" — an affordance nobody found. It has
                // to be visible without knowing to hover for it. The dim-to-full
                // is expressed in CSS rather than by JS mouse handlers writing to
                // `currentTarget.style`, which is what the primitive replaces.
                className={`ml-auto shrink-0 ${copyState === 'idle' ? 'opacity-[0.55] hover:opacity-100' : 'opacity-100'}`}
                style={{
                  '--pa-btn-fg': copyState === 'failed' ? colors.danger : copyState === 'copied' ? colors.success : colors.textDim,
                  '--pa-btn-bg-hover': 'transparent',
                  '--pa-btn-pad': '0',
                  fontFamily: font.mono,
                  fontSize: textSize.micro,
                  gap: space.xs,
                } as CSSProperties}
              >
                {copyState === 'copied' ? <><FiCheck size={11} /> Copied</>
                  : copyState === 'failed' ? <><FiAlertCircle size={11} /> Copy failed</>
                  : <FiCopy size={11} />}
              </Button>
            </Tooltip>
          )}

          {/* Announced to screen readers, which cannot see the icon swap above.
              Outside the button so its accessible name stays stable. */}
          <span role="status" aria-live="polite" className="sr-only">
            {copyState === 'copied' ? 'Message copied to clipboard'
              : copyState === 'failed' ? 'Could not copy the message'
              : ''}
          </span>
        </div>

        {isSystem ? (
          <div
            className="text-pa-caption leading-relaxed whitespace-pre-wrap"
            style={{ fontFamily: font.body, color: colors.textMuted }}
          >
            {message.content}
          </div>
        ) : (
          <MessageRenderer message={message} />
        )}

        {ctx && (ctx.probed_memories.length > 0 || ctx.recalled_memories.length > 0) && (
          <div className="flex justify-end mt-1.5">
            <CitationMarker probed={ctx.probed_memories} recalled={ctx.recalled_memories} />
          </div>
        )}
      </div>
    </div>
  );
}

// The store preserves unchanged message objects across text deltas.
export const TranscriptBubble = memo(MessageBubbleInner);
