import { memo, useMemo, useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from 'react';
import { FiAlertCircle, FiCheck, FiCopy } from 'react-icons/fi';
import { recordStreamVisibleContent, useCommandCenter, type ChatMessage } from '../../lib/store';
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
}

// Standalone bubbles (World and expanded work details) follow the store
// directly. In the transcript the list owns these two subscriptions once.
export function MessageBubble({ paceLiveText = true, ...props }: BubbleProps & { paceLiveText?: boolean }) {
  const agentName = useCommandCenter(s => s.agentName);
  const isLiveStream = useCommandCenter(s => paceLiveText && s._streamingMessageId === props.message.id);
  return <TranscriptBubble {...props} agentName={agentName} isLiveStream={isLiveStream} />;
}

function MessageBubbleInner({ message, entering = false, agentName, isLiveStream }: BubbleProps & {
  agentName: string;
  isLiveStream: boolean;
}) {
  const { colors } = useTheme();
  const isUser = message.role === 'user';
  const isSystem = message.role === 'system';
  const text = message.content ?? '';
  const hasPaceHint = typeof message.paceInitialVisibleChars === 'number';
  // Only a paced row needs a code point index. A live row keeps pacing
  // after Finish, even if the server replaces its last delta.
  const [paced, setPaced] = useState(() => message.role === 'assistant' && (
    (isLiveStream && text.length > 0) ||
    (hasPaceHint && Math.max(0, message.paceInitialVisibleChars!) < Array.from(text).length)
  ));
  const pacedRef = useRef(paced);
  const needsIndex = message.role === 'assistant' && (paced || isLiveStream || hasPaceHint);
  const points = useMemo(() => {
    if (!needsIndex || !/[\ud800-\udbff]/.test(text)) return text;
    return Array.from(text);
  }, [text, needsIndex]);
  const time = useMemo(() => new Date(message.timestamp).toLocaleTimeString([], {
    hour: '2-digit', minute: '2-digit',
  }), [message.timestamp]);
  const initialVisible = Math.max(0, Math.min(points.length, message.paceInitialVisibleChars ?? 0));
  const [revealed, setRevealed] = useState(initialVisible);
  const streamingRef = useRef(false);
  const bypassRef = useRef(false);
  const targetRef = useRef(0);
  const revealedRef = useRef(initialVisible);
  const lastTickAtRef = useRef(Date.now());
  targetRef.current = points.length;
  streamingRef.current = isLiveStream;
  revealedRef.current = revealed;

  // Pace the live row and any authoritative segments that Finish derives from
  // it. If the row survives Finish, keep revealing at the same rate until its
  // complete server text is visible. Ordinary history always renders in full.
  useEffect(() => {
    const shouldPace = points.length > 0 && (
      isLiveStream || (hasPaceHint && initialVisible < points.length)
    );
    if (!shouldPace || bypassRef.current) return;
    if (!pacedRef.current) {
      pacedRef.current = true;
      setPaced(true);
      setRevealed(initialVisible);
      revealedRef.current = initialVisible;
      lastTickAtRef.current = Date.now();
    }
  }, [isLiveStream, points.length, initialVisible, hasPaceHint]);

  // Stop is an explicit request to end the paced presentation as well as the
  // provider turn. The store marks the current row fully visible before its
  // authoritative Finish re-read starts.
  useLayoutEffect(() => {
    if (isLiveStream || !hasPaceHint || initialVisible < points.length || !paced) return;
    bypassRef.current = true;
    pacedRef.current = false;
    revealedRef.current = points.length;
    setRevealed(points.length);
    setPaced(false);
  }, [isLiveStream, hasPaceHint, initialVisible, points.length, paced]);

  useEffect(() => {
    if (!paced) return;
    const timer = window.setInterval(() => {
      const now = Date.now();
      const elapsed = Math.min(100, Math.max(0, now - lastTickAtRef.current));
      lastTickAtRef.current = now;
      const increment = Math.max(1, Math.floor(elapsed * 42 / 1000));
      const next = Math.min(targetRef.current, revealedRef.current + increment);
      if (next !== revealedRef.current) {
        revealedRef.current = next;
        setRevealed(next);
      }
      if (!streamingRef.current && next >= targetRef.current) {
        pacedRef.current = false;
        setPaced(false);
        window.clearInterval(timer);
      }
    }, 100);
    return () => window.clearInterval(timer);
  }, [paced, message.id]);

  const showAll = () => {
    bypassRef.current = true;
    pacedRef.current = false;
    revealedRef.current = targetRef.current;
    setRevealed(targetRef.current);
    recordStreamVisibleContent(message.id, text);
    setPaced(false);
  };
  // When the reasoning row mounted before the first answer delta, hide that
  // delta in this render already; waiting for the effect would flash it once.
  // Apply the hint in render as well as the effect below. A Finish can replace
  // an empty streaming placeholder with authoritative text while reusing this
  // component; waiting for the effect would commit the full answer once, then
  // shrink it back to the paced prefix (a visible flash).
  const renderPaced = !bypassRef.current && (
    paced || (isLiveStream && points.length > 0) || (hasPaceHint && initialVisible < points.length)
  );
  const shownContent = !renderPaced || revealed >= points.length ? text
    : typeof points === 'string' ? points.slice(0, revealed) : points.slice(0, revealed).join('');

  // Keep the live display progress available to the Finish reconciliation
  // without causing a store render for every reveal tick.
  useEffect(() => {
    if (isLiveStream) recordStreamVisibleContent(message.id, shownContent);
  }, [isLiveStream, message.id, shownContent]);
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
    <div className={`flex ${isUser ? 'justify-end' : 'justify-start'}${entering ? ' pa-row-in' : ''}`} style={entering ? { transformOrigin: isUser ? 'right bottom' : 'left bottom' } : undefined}>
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
          <MessageRenderer message={shownContent === message.content ? message : { ...message, content: shownContent }} />
        )}

        {renderPaced && revealed < points.length && (
          <Button
            colors={colors}
            variant="bare"
            size="small"
            onClick={showAll}
            className="mt-1 text-pa-micro underline underline-offset-2 opacity-70 hover:opacity-100"
            style={{ '--pa-btn-fg': colors.textMuted, fontFamily: font.body } as CSSProperties}
          >
            Show all
          </Button>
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
