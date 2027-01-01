import { useRef, useEffect, useLayoutEffect, useMemo, useState, useCallback, type CSSProperties } from 'react';
import { FiChevronDown, FiVolume2 } from 'react-icons/fi';
import { useCommandCenter } from '../../lib/store';
import { useDisplayChat, useHeldChatIds } from '../../lib/chatHold';
import { useReleasedIds } from './useReleasedIds';
import { font, radius, space, textSize, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { BUBBLE_MAX_WIDTH, TranscriptBubble } from './MessageBubble';
import { AssistantWorkGroup, type GroupedChatItem } from './AssistantWorkGroup';
import { StreamingIndicator } from './StreamingIndicator';
import { usePersona } from '../settings/useSettings';
import { useVoicePreview } from '../../lib/useVoices';
import { hasSpokenKey, markReplySpoken, replyDedupeKey } from '../../lib/speakReplies';

import { Tooltip } from '../common/Tooltip';
import { useEnteringIds } from '../common/useEnteringIds';
import { resetActivitySource, useFeedActivity } from '../common/useSurfaceMotion';
import { chatTimeline, type ChatTimeline } from './chatTimeline';
export { isRenderableChatMessage, turnSlotKeys, toolSnapshot } from './chatTimeline';

/** Slack, in pixels, that still counts as "reading the live end" — someone a
 *  line or two off the bottom is following the stream, not browsing history. */
const BOTTOM_SLACK_PX = 60;

/** What a screen reader should hear for markdown: the words, not the marks.
 *  Emphasis marks go; an underscore or asterisk inside a word (`snake_case`) stays. */
export function plainText(markdown: string): string {
  return markdown
    .replace(/```[^\n]*\n?/g, '')
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/^\s{0,3}(#{1,6}|>|[-*+]|\d+\.)\s+/gm, '')
    .replace(/(\*\*|__|~~)(?=\S)(.+?)(?<=\S)\1/g, '$2')
    .replace(/(?<![A-Za-z0-9])([*_])(?=\S)(.+?)(?<=\S)\1(?![A-Za-z0-9])/g, '$2')
    .replace(/`/g, '')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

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

/** Where to put the scroller when an answer has just arrived in one piece.
 *  An answer taller than the visible area is read from its beginning, not its
 *  end; a shorter one needs no special place (the normal pin shows all of it).
 *  Pure: jsdom has no layout, so the decision is tested apart from a scroller. */
export function answerRevealTop(box: {
  scrollTop: number; clientHeight: number; scrollerTop: number; answerTop: number; answerHeight: number;
}): number | null {
  if (box.answerHeight <= box.clientHeight) return null;
  return Math.max(0, box.scrollTop + (box.answerTop - box.scrollerTop) - space.sm);
}

function renderChatItem(item: GroupedChatItem, entering: ReadonlySet<string>, released: ReadonlySet<string>, agentName: string) {
  return item.kind === 'work_group' ? (
    <AssistantWorkGroup
      key={item.id}
      messages={item.messages}
      active={item.active}
      entering={entering.has(item.slotKey)}
    />
  ) : (
    <TranscriptBubble
      key={item.message.id}
      message={item.message}
      agentName={agentName}
      entering={entering.has(item.slotKey) || released.has(item.message.id) && !item.message.tool_calls?.length}
    />
  );
}

export function MessageList() {
  const { colors } = useTheme();
  // Everything drawn here goes through the one hold rule (lib/chatHold.ts):
  // while a turn runs, no prose and no reasoning; the answer arrives whole.
  const chatMessages = useDisplayChat();
  const heldIds = useHeldChatIds();
  const released = useReleasedIds(heldIds);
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
  const contentRef = useRef<HTMLDivElement>(null);
  const [autoScroll, setAutoScroll] = useState(true);
  const [showJump, setShowJump] = useState(false);
  // Where our own last scroll write landed, so the scroll event it provokes is
  // not mistaken for the reader scrolling away. Null ⇒ the next event is theirs.
  const selfScrollTop = useRef<number | null>(null);
  // Where our own last pin left the scroller. A browser delivers the reader's
  // scroll event a frame late, so a reveal must also read the live position.
  const lastPinTop = useRef<number | null>(null);
  const pinFrame = useRef<number | null>(null);
  // The session whose reader was placed at the start of a long answer.
  const engagedFor = useRef<string | null>(null);
  const [announcement, setAnnouncement] = useState('');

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
    lastPinTop.current = el.scrollTop;
    pinnedSize.current = { scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
  }, []);

  const schedulePin = useCallback(() => {
    if (pinFrame.current !== null) return; // a write is already queued this frame
    pinFrame.current = requestAnimationFrame(() => {
      pinFrame.current = null;
      // The reader may have scrolled away since this frame was queued.
      if (autoScrollRef.current) pinToBottom();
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

  // A paced reply, an image or deferred formatting can change height long
  // after the final store update. Observe one content box for the whole list.
  useEffect(() => {
    const el = scrollRef.current;
    const content = contentRef.current;
    if (!el || !content || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      if (!autoScrollRef.current) return;
      const { scrollHeight, clientHeight } = el;
      const previous = pinnedSize.current;
      if (previous?.scrollHeight === scrollHeight && previous.clientHeight === clientHeight) return;
      pinnedSize.current = { scrollHeight, clientHeight };
      schedulePin();
    });
    ro.observe(el);
    ro.observe(content);
    return () => ro.disconnect();
  }, [schedulePin]);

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

  const previous = useRef<ChatTimeline>();
  const timeline = useMemo(() => chatTimeline(chatMessages, isStreaming, previous.current), [chatMessages, isStreaming]);
  useLayoutEffect(() => { previous.current = timeline; }, [timeline]);
  const entering = useEnteringIds(`chat:${chatSessionId ?? ''}`, chatHistoryLoaded ? timeline.slots : null);
  // Keep the list flat so completing a turn never remounts a paced bubble.
  const history = useMemo(() => timeline.history.map(item => renderChatItem(item, entering, released, agentName)),
    [timeline.history, entering, released, agentName]);

  // Tool calls: a live call without a result is running (never one from history, never one waiting for approval); when its result lands it is
  // a confirmed finish. The first loaded list is a silent baseline, and a
  // different conversation starts a new one.
  useEffect(() => { resetActivitySource('tools'); }, [chatSessionId]);
  useFeedActivity(chatHistoryLoaded ? timeline.tools : null);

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
  // Said once: the live region is emptied after it has had time to be read.
  useEffect(() => {
    if (!announcement) return;
    const timer = setTimeout(() => setAnnouncement(''), 15_000);
    return () => clearTimeout(timer);
  }, [announcement]);
  const ownTurn = useRef(false);
  ownTurn.current = !!useCommandCenter(s => s._streamingMessageId);
  const wasStreaming = useRef(isStreaming);
  useEffect(() => {
    if (isStreaming && !wasStreaming.current) {
      setAnnouncement('');
      // Follow the end for this window's own turn only: a turn adopted from the
      // 10 s poll (started elsewhere) must not pull a reader who scrolled up.
      if (ownTurn.current) engage();
    }
    wasStreaming.current = isStreaming;
  }, [isStreaming, engage]);
  // The Finish rehydrate reloads the list; it must not drag a reader who was
  // just placed at the start of a long answer down to its end.
  useEffect(() => {
    // Follow the end when a session's history first loads. The reload at the end
    // of a turn is the same session: it must not pin a reader who scrolled up.
    if (chatHistoryLoaded && engagedFor.current !== chatSessionId) {
      engagedFor.current = chatSessionId;
      engage();
    }
  }, [chatHistoryLoaded, chatSessionId, engage]);

  // The answer arrives in one piece. If it is taller than the visible area,
  // show its beginning; if the reader has scrolled up, leave them where they
  // are. Also tell screen readers once, in one piece.
  const revealed = useRef<ReadonlySet<string>>(new Set());
  useLayoutEffect(() => {
    const newlyReleased = [...released].filter(id => !revealed.current.has(id));
    revealed.current = released;
    // Only an answer this window saw arrive: not a card (an approval row leaving
    // the hold) and not text that was already there when the chat opened.
    const texts: string[] = [];
    const fresh: string[] = [];
    for (const item of [...timeline.history, ...timeline.live]) {
      if (item.kind === 'message' && newlyReleased.includes(item.message.id) && !item.message.tool_calls?.length && item.message.content?.trim()) {
        texts.push(plainText(item.message.content));
        fresh.push(item.message.id);
      }
    }
    if (fresh.length === 0) return;
    setAnnouncement(texts.join('\n\n'));
    const el = scrollRef.current;
    const content = contentRef.current;
    if (!el || !content || !autoScrollRef.current) return;
    const target = [...content.querySelectorAll<HTMLElement>('[data-message-id]')]
      .find(node => fresh.includes(node.dataset.messageId ?? ''));
    if (!target) return;
    const rect = target.getBoundingClientRect();
    const scrollerTop = el.getBoundingClientRect().top;
    // The reader may have scrolled up and the Finish landed before their scroll
    // event did (browsers deliver it a frame late). Above our last pin AND the
    // answer starting well below the visible area is the reader. A scrollTop
    // pulled down by the browser when the range shrank leaves the answer starting
    // at the bottom edge, just below the fold, so it is not mistaken for them.
    const pinned = lastPinTop.current;
    if (pinned !== null && el.scrollTop < pinned - 1 && rect.top - scrollerTop > el.clientHeight + BOTTOM_SLACK_PX) {
      autoScrollRef.current = false;
      setAutoScroll(false);
      setShowJump(true);
      return;
    }
    const top = answerRevealTop({
      scrollTop: el.scrollTop, clientHeight: el.clientHeight,
      scrollerTop, answerTop: rect.top, answerHeight: rect.height,
    });
    if (top === null) return;
    if (pinFrame.current !== null) { cancelAnimationFrame(pinFrame.current); pinFrame.current = null; }
    el.scrollTop = top;
    selfScrollTop.current = el.scrollTop;
    lastPinTop.current = el.scrollTop;
    pinnedSize.current = null;
    autoScrollRef.current = false;
    setAutoScroll(false);
    setShowJump(true);
  }, [released]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => () => {
    if (pinFrame.current !== null) cancelAnimationFrame(pinFrame.current);
    pinFrame.current = null;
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

  const showEmpty = chatMessages.length === 0 && !isStreaming && chatHistoryLoaded && !sessionLoadError && !daemonAuthError;

  // Auto-speak the greeting once when the empty chat first shows it. Gated on
  // history having SETTLED (not "list is momentarily empty"), and deduped via
  // the cross-window spoken-reply ring — a per-mount ref is structurally
  // incapable of surviving a pop-out, so the new window re-spoke it.
  useEffect(() => {
    if (showEmpty && greeting) {
      const key = replyDedupeKey(chatSessionId, greeting);
      if (!hasSpokenKey(key)) {
        markReplySpoken(chatSessionId, greeting);
        void speak(persona?.voice_id, greeting);
      }
    }
  }, [showEmpty, greeting, chatSessionId, persona?.voice_id, speak]);

  // Visible for the WHOLE in-flight turn — not just before the first token —
  // including while a tool runs or an approval is waiting.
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

        {showEmpty && (
          greeting ? (
            // Agent's in-character opening, rendered as a top-left assistant
            // bubble (matches MessageBubble's assistant styling) — the identity
            // moment. Display-only; not part of the conversation timeline.
            <div className="flex justify-start">
              <div
                className="py-1"
                style={{
                  maxWidth: BUBBLE_MAX_WIDTH,
                  overflowWrap: 'break-word', wordBreak: 'break-word', minWidth: 0,
                }}
              >
                <div className="flex items-center gap-2 mb-1">
                  <span className="text-pa-caption" style={{ fontFamily: font.body, fontWeight: 600, color: colors.text }}>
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
            <div className="pa-chat-start" style={{ fontFamily: font.body, color: colors.text }}>
              <img src={`${import.meta.env.BASE_URL}mobius-idle/frame_00.webp`}
                width={80} height={45} alt="" draggable={false} />
              <h2 style={{ fontSize: textSize.title, fontWeight: 600, lineHeight: 1.25 }}>New conversation</h2>
              <div className="pa-empty-chat" style={{ fontSize: textSize.caption, color: colors.textMuted }}>
                <span><kbd>Enter</kbd> to send</span>
                <span><kbd>Shift</kbd> <kbd>Enter</kbd> for a new line</span>
              </div>
            </div>
          )
        )}

        {/* One polite announcement per finished answer. The working state is
            announced by the indicator below; no fragments in between. */}
        <div data-testid="reply-announcer" role="status" aria-live="polite" className="sr-only">{announcement}</div>
        <div ref={contentRef} className="space-y-3 empty:hidden">
          {history.concat(timeline.live.map(item => renderChatItem(item, entering, released, agentName)))}
          {showStreamingIndicator && <StreamingIndicator />}
        </div>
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
