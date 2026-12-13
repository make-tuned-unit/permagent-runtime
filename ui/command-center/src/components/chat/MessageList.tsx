import { useRef, useEffect, useMemo, useState, useCallback, type CSSProperties } from 'react';
import { FiChevronDown, FiMessageSquare, FiVolume2 } from 'react-icons/fi';
import { useCommandCenter } from '../../lib/store';
import { font, radius, space, textSize, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { BUBBLE_MAX_WIDTH, MessageBubble } from './MessageBubble';
import { AssistantWorkGroup, groupChatItems } from './AssistantWorkGroup';
import { StreamingIndicator } from './StreamingIndicator';
import { usePersona } from '../settings/useSettings';
import { useVoicePreview } from '../../lib/useVoices';
import { hasSpokenKey, markReplySpoken, replyDedupeKey } from '../../lib/speakReplies';
import type { ChatMessage } from '../../lib/store';

import { Tooltip } from '../common/Tooltip';
import { useEnteringIds } from '../common/useEnteringIds';
import { resetActivitySource, useFeedActivity } from '../common/useSurfaceMotion';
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

/** Slack, in pixels, that still counts as "reading the live end" — someone a
 *  line or two off the bottom is following the stream, not browsing history. */
const BOTTOM_SLACK_PX = 60;

/** Exported pure for the autoscroll regression test: jsdom reports every box as
 *  0x0, so the decision has to be testable apart from a real scroll container. */
export function isAtBottom(box: { scrollHeight: number; scrollTop: number; clientHeight: number }): boolean {
  return box.scrollHeight - box.scrollTop - box.clientHeight < BOTTOM_SLACK_PX;
}

/** True when a scroll event carries a position WE wrote, not one the reader
 *  chose. Exact-match works only because the pin below writes `scrollTop`
 *  directly; a `behavior: 'smooth'` scroll reports dozens of intermediate
 *  positions we never wrote, and every one of them would read as "the reader
 *  scrolled away" — which is precisely how autoscroll used to disengage
 *  mid-stream and flash the jump pill on. */
export function isSelfScroll(observedTop: number, lastWrittenTop: number | null): boolean {
  return lastWrittenTop !== null && Math.abs(observedTop - lastWrittenTop) <= 1;
}

/** True when the scroller's box was resized (or its content shrank) since the
 *  baseline AND the reader is no further from the bottom than that size change
 *  explains, so a scroll event arriving now is the browser re-clamping, not the
 *  reader moving. Content GROWING is deliberately not layout-driven: a stream
 *  grows the transcript between every pin and the reader's drag. */
export function isLayoutDrivenScroll(
  pinned: { scrollHeight: number; clientHeight: number },
  now: { scrollHeight: number; scrollTop: number; clientHeight: number },
): boolean {
  const resized = now.clientHeight !== pinned.clientHeight || now.scrollHeight < pinned.scrollHeight;
  if (!resized) return false;
  const explained = Math.abs(now.clientHeight - pinned.clientHeight) + Math.abs(now.scrollHeight - pinned.scrollHeight);
  return now.scrollHeight - now.scrollTop - now.clientHeight <= explained;
}

export function MessageList() {
  const { colors } = useTheme();
  const chatMessages = useCommandCenter(s => s.chatMessages);
  const isStreaming = useCommandCenter(s => s.isStreaming);
  const agentName = useCommandCenter(s => s.agentName);
  // C8 / #568 lesson: a transient history-load failure surfaces inline with a
  // retry — never a silent catch that leaves an inexplicably empty chat.
  const sessionLoadError = useCommandCenter(s => s.sessionLoadError);
  // Same lesson, one layer lower: with no daemon credential every request 401s,
  // including the /events stream replies arrive on, so the agent simply never
  // answers. Said out loud here rather than left as an unexplained silence.
  const daemonAuthError = useCommandCenter(s => s.daemonAuthError);
  const chatSessionId = useCommandCenter(s => s.chatSessionId);
  const loadSessionMessages = useCommandCenter(s => s.loadSessionMessages);
  // W3a: in-character opening greeting shown at conversation start. Display-only
  // — never pushed into chatMessages, so it never enters LLM context, is never
  // replayed, and vanishes the moment a real message exists.
  const { data: persona } = usePersona();
  const greeting = persona?.opening_greeting?.trim();
  // W3b: speak the opening greeting in the persona's chosen voice at
  // conversation start. Auto-attempts once per distinct greeting (degrades
  // silently when voice assets are absent or autoplay is blocked); the speaker
  // button on the bubble is the gesture-driven replay/fallback.
  const { preview: speak, playingId: speaking } = useVoicePreview();
  // Greeting gating (pop-out regression, 2026-08-05): the history fetch races
  // the (much cheaper) identity fetch, so a freshly popped-out window showed —
  // and SPOKE — the greeting over an existing conversation every time.
  const chatHistoryLoaded = useCommandCenter(s => s.chatHistoryLoaded);
  const chatSendNonce = useCommandCenter(s => s.chatSendNonce);

  const scrollRef = useRef<HTMLDivElement>(null);
  const [autoScroll, setAutoScroll] = useState(true);
  const [showJump, setShowJump] = useState(false);
  // Where our own last scroll write landed, so the scroll event it provokes is
  // not mistaken for the reader scrolling away. Null ⇒ the next event is theirs.
  const selfScrollTop = useRef<number | null>(null);
  const pinFrame = useRef<number | null>(null);

  // Mirror of `autoScroll` for the scroll handler, and the scroller's box sizes
  // at our last pin: a scroll event arriving after the box itself changed size
  // (composer growing, indicator unmounting, dock width animating) is layout's
  // doing, not the reader's, and must not disengage the pin.
  const autoScrollRef = useRef(true);
  const pinnedSize = useRef<{ scrollHeight: number; clientHeight: number } | null>(null);

  const pinToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight - el.clientHeight;
    selfScrollTop.current = el.scrollTop; // read back: the assignment clamps
    pinnedSize.current = { scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
  }, []);

  const schedulePin = useCallback(() => {
    if (pinFrame.current !== null) return; // a write is already queued this frame
    pinFrame.current = requestAnimationFrame(() => {
      pinFrame.current = null;
      pinToBottom();
    });
  }, [pinToBottom]);

  /** Follow the live end again: the reader has just acted (sent, or a reply
   *  began) or the list has just loaded. */
  const engage = useCallback(() => {
    autoScrollRef.current = true;
    setAutoScroll(true);
    setShowJump(false);
    schedulePin();
  }, [schedulePin]);

  // Keep the baseline fresh while the box resizes with nobody scrolling (the
  // composer growing): otherwise the reader's first scroll-up afterwards would
  // read as layout-driven and be re-pinned. Feature-detected for jsdom.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      if (autoScrollRef.current) {
        pinnedSize.current = { scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const handleScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    if (isSelfScroll(el.scrollTop, selfScrollTop.current)) {
      selfScrollTop.current = null; // consumed — the next event is the reader's
      return;
    }
    selfScrollTop.current = null;
    const prev = pinnedSize.current;
    if (prev && autoScrollRef.current && isLayoutDrivenScroll(prev, el)) {
      // The box changed under us; the browser clamped or shifted scrollTop.
      // Not evidence of the reader — re-baseline and re-pin.
      pinnedSize.current = { scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
      schedulePin();
      return;
    }
    const atBottom = isAtBottom(el);
    autoScrollRef.current = atBottom;
    setAutoScroll(atBottom);
    setShowJump(!atBottom);
  }, [schedulePin]);

  const timeline = useMemo(() => {
    return [...chatMessages].sort((a, b) =>
      new Date(a.timestamp || 0).getTime() - new Date(b.timestamp || 0).getTime()
    );
  }, [chatMessages]);
  const renderable = useMemo(() => timeline.filter(isRenderableChatMessage), [timeline]);
  // A message that arrives after the conversation has loaded enters once; the
  // loaded history, a remount or another session's history never animates.
  // Keyed by TURN and role (`turnSlotKeys`), not by message id or position: the
  // Finish rehydrate swaps a streamed reply's client id for the daemon's AND
  // splits the one live aggregate into several rows (text, tools, text), none
  // of which is new to the owner.
  const slotKeys = useMemo(() => turnSlotKeys(renderable), [renderable]);
  const groupedItems = useMemo(
    () => groupChatItems(renderable, slotKeys, isStreaming),
    [renderable, slotKeys, isStreaming],
  );
  const entering = useEnteringIds(`chat:${chatSessionId ?? ''}`, chatHistoryLoaded ? [...new Set(slotKeys)] : null);

  // Tool calls: a live call without a result is running (never one from history, never one waiting for approval); when its result lands it is
  // a confirmed finish. The first loaded list is a silent baseline, and a
  // different conversation starts a new one.
  useEffect(() => { resetActivitySource('tools'); }, [chatSessionId]);
  const toolSnap = useMemo(() => (chatHistoryLoaded ? toolSnapshot(renderable, isStreaming) : null), [renderable, chatHistoryLoaded, isStreaming]);
  useFeedActivity(toolSnap);

  // Keep the live end in view while the reply streams.
  //
  // This used to call `scrollIntoView({ behavior: 'smooth' })` on every store
  // change — measured at one call per streamed delta. Each call cancels the
  // in-flight smooth animation and restarts it from wherever it had got to, so
  // at delta rates the scroll never settles: that restart-per-token IS the
  // reported stutter. Two changes fix it: coalesce to at most one write per
  // animation frame (deltas can land several times a frame), and write
  // `scrollTop` directly so there is no animation to restart. The pin lands on
  // the same frame the new text paints, so nothing is delayed to buy this.
  useEffect(() => {
    if (!autoScroll) return;
    schedulePin();
  }, [chatMessages, autoScroll, isStreaming, schedulePin]);

  // Re-engage on the reader's own acts: sending a message, a new assistant turn
  // starting (isStreaming false -> true), and the list mounting with history.
  // Before this, only scrolling back to the bottom or the pill re-armed the pin,
  // so one stray scroll event left every later reply below the fold.
  useEffect(() => { engage(); }, [chatSendNonce, engage]);
  const wasStreaming = useRef(isStreaming);
  useEffect(() => {
    if (isStreaming && !wasStreaming.current) engage();
    wasStreaming.current = isStreaming;
  }, [isStreaming, engage]);
  useEffect(() => {
    if (chatHistoryLoaded) engage();
  }, [chatHistoryLoaded, chatSessionId, engage]);

  useEffect(() => () => {
    if (pinFrame.current !== null) cancelAnimationFrame(pinFrame.current);
  }, []);

  const jumpToBottom = () => {
    // Instant, not smooth, for the same reason as the pin: a smooth animation
    // would report intermediate positions through onScroll and immediately
    // flip the pill it was pressed to dismiss back on.
    pinToBottom();
    autoScrollRef.current = true;
    setAutoScroll(true);
    setShowJump(false);
  };

  // Auto-speak the greeting once when the empty chat first shows it. Gated on
  // history having SETTLED (not "list is momentarily empty"), and deduped via
  // the cross-window spoken-reply ring — a per-mount ref is structurally
  // incapable of surviving a pop-out, so the new window re-spoke it.
  useEffect(() => {
    if (timeline.length === 0 && !isStreaming && chatHistoryLoaded && greeting) {
      const key = replyDedupeKey(chatSessionId, greeting);
      if (!hasSpokenKey(key)) {
        markReplySpoken(chatSessionId, greeting);
        void speak(persona?.voice_id, greeting);
      }
    }
  }, [timeline.length, isStreaming, chatHistoryLoaded, greeting, chatSessionId, persona?.voice_id, speak]);

  // Visible for the WHOLE in-flight turn — not just before the first token —
  // so mid-turn tool-use silences still read as alive ("Thinking…" escalates
  // with elapsed time; see StreamingIndicator.stageLabel).
  const showStreamingIndicator = isStreaming;

  return (
    <div className="relative flex-1 min-h-0 overflow-hidden">
      <div
        ref={scrollRef}
        data-testid="message-scroller"
        onScroll={handleScroll}
        // overflow-x-hidden is load-bearing: with only overflow-y-auto set,
        // CSS promotes overflow-x from visible to auto, so any wide child gave
        // the whole message list a horizontal scrollbar. Wide content (code,
        // tables) scrolls inside its own block instead.
        className="h-full overflow-y-auto overflow-x-hidden p-4 space-y-3"
      >
        {daemonAuthError && (
          <div
            data-testid="daemon-auth-error"
            role="alert"
            className="flex items-start gap-2.5 rounded-lg px-3 py-2"
            style={{ border: `1px solid ${alpha(colors.danger, 0.267)}`, backgroundColor: colors.surface }}
          >
            <span className="text-pa-caption" style={{ color: colors.danger, fontFamily: font.body }}>
              Not connected to your agent: {daemonAuthError}
            </span>
          </div>
        )}

        {sessionLoadError && chatSessionId && (
          <div
            className="flex items-center gap-2.5 rounded-lg px-3 py-2"
            style={{ border: `1px solid ${alpha(colors.danger, 0.267)}`, backgroundColor: colors.surface }}
          >
            <span className="text-pa-caption" style={{ color: colors.danger, fontFamily: font.body }}>
              Couldn't load this conversation: {sessionLoadError}
            </span>
            <Button size="legacy"
              colors={colors}
              variant="bare"
              className="shrink-0 hover:underline"
              onClick={() => void loadSessionMessages(chatSessionId)}
              style={{
                '--pa-btn-fg': colors.accentText,
                '--pa-btn-bg-hover': 'transparent',
                '--pa-btn-pad': '0',
                '--pa-btn-weight': 600,
                fontFamily: font.body,
                fontSize: textSize.caption,
              } as CSSProperties}
            >
              Retry
            </Button>
          </div>
        )}

        {timeline.length === 0 && !isStreaming && chatHistoryLoaded && !sessionLoadError && (
          greeting ? (
            // Agent's in-character opening, rendered as a top-left assistant
            // bubble (matches MessageBubble's assistant styling) — the identity
            // moment. Display-only; not part of the conversation timeline.
            <div className="flex justify-start">
              <div
                className="rounded-xl px-3.5 py-2.5"
                style={{
                  maxWidth: BUBBLE_MAX_WIDTH,
                  backgroundColor: colors.surface,
                  boxShadow: colors.cardHighlight ? `${colors.cardShadow}, ${colors.cardHighlight}` : colors.cardShadow,
                  overflowWrap: 'break-word', wordBreak: 'break-word', minWidth: 0,
                }}
              >
                <div className="flex items-center gap-2 mb-1">
                  <span className="text-pa-micro" style={{ fontFamily: font.display, fontWeight: 600, color: colors.textMuted }}>
                    {agentName}
                  </span>
                  <Tooltip content="Hear greeting">
                    <Button size="legacy"
                      colors={colors}
                      variant="bare"
                      onClick={() => void speak(persona?.voice_id, greeting)}
                      aria-label="Hear greeting"
                      style={{
                        '--pa-btn-fg': speaking ? colors.accentText : colors.textMuted,
                        '--pa-btn-fg-hover': colors.accentText,
                        '--pa-btn-bg-hover': 'transparent',
                        '--pa-btn-pad': '0',
                        opacity: speaking ? 1 : 0.6,
                      } as CSSProperties}
                    >
                      <FiVolume2 size={13} />
                    </Button>
                  </Tooltip>
                </div>
                <div className="text-pa-small leading-relaxed whitespace-pre-wrap" style={{ fontFamily: font.body, color: colors.text }}>
                  {greeting}
                </div>
              </div>
            </div>
          ) : (
            <div className="flex flex-col items-center justify-center h-full text-xs text-center gap-2" style={{ color: colors.textMuted, fontFamily: font.body }}>
              <FiMessageSquare size={24} style={{ opacity: 0.3, color: colors.accentText }} />
              <div>Send a message to start a conversation with your agent.</div>
            </div>
          )
        )}

        {groupedItems.map(item =>
          item.kind === 'work_group' ? (
            <AssistantWorkGroup
              key={item.id}
              messages={item.messages}
              active={item.active}
              entering={entering.has(item.slotKey)}
            />
          ) : (
            <MessageBubble
              key={item.message.id}
              message={item.message}
              entering={entering.has(item.slotKey)}
            />
          ),
        )}

        {showStreamingIndicator && <StreamingIndicator />}
      </div>

      {showJump && (
        <div className="absolute bottom-3 left-1/2 -translate-x-1/2 z-10">
          <Button size="regular"
            colors={colors}
            onClick={jumpToBottom}
            style={{
              '--pa-btn-bg': colors.surface,
              '--pa-btn-fg': colors.accentText,
              '--pa-btn-border': alpha(colors.cyan, 0.2),
              '--pa-btn-bg-hover': colors.surfaceHi,
              '--pa-btn-border-hover': colors.cyan,
              '--pa-btn-radius': `${radius.pill}px`,
              fontFamily: font.mono,
              fontSize: textSize.micro,
              gap: space.xs,
              boxShadow: colors.cardShadow,
            } as CSSProperties}
          >
            <FiChevronDown size={12} /> Jump to latest
          </Button>
        </div>
      )}
    </div>
  );
}
