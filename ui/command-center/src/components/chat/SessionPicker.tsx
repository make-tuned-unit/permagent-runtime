import { useCallback, useEffect, useRef, useState, type CSSProperties } from 'react';
import { FiCheck, FiChevronDown, FiClock } from 'react-icons/fi';
import { useCommandCenter } from '../../lib/store';
import { labelSource, sessionDisplayLabel, sessionSearchText } from '../../lib/sessionLabel';
import { CONCENTRIC_MIN, concentric, font, shape, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { SearchField } from '../common/Field';
import { ListRow } from '../common/ListRow';
import { Popover } from '../common/Popover';

function timeAgo(dateStr: string): string | null {
  const diff = Date.now() - new Date(dateStr).getTime();
  if (!Number.isFinite(diff)) return null;
  const mins = Math.floor(diff / 60000);
  if (mins < 1) return 'just now';
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}

export function SessionPicker() {
  const { colors } = useTheme();
  const agentName = useCommandCenter(s => s.agentName);
  const sessions = useCommandCenter(s => s.sessions);
  const loadSessions = useCommandCenter(s => s.loadSessions);
  const switchToSession = useCommandCenter(s => s.switchToSession);
  const chatSessionId = useCommandCenter(s => s.chatSessionId);
  const sessionsError = useCommandCenter(s => s.sessionsError);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [loading, setLoading] = useState(false);
  const [createError, setCreateError] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const close = useCallback(() => setOpen(false), []);

  useEffect(() => {
    if (!open) return;
    setLoading(true);
    void loadSessions().finally(() => setLoading(false));
  }, [open, loadSessions]);

  // R2-M3: the first focus is the CURRENT session's row (data-autofocus),
  // never "+ New session" — that switches the current chat on every device.
  // On a first open the rows arrive after the panel opened (they load on
  // open): focus rests on the bare panel until the row renders. R3-N1: focus
  // can also have fallen OUT of the panel — to <body>, when the focused row
  // unmounts (a refresh that failed) — so hand it back whenever the panel no
  // longer holds it, or holds it only as the bare panel: to the current row,
  // else the panel itself. Focus on another control inside it is the user's
  // and is left alone.
  //
  // C9: hand it back ONLY when focus is nowhere — no active element, <body>
  // (or <html>) — or on the bare panel itself. Focus anywhere else outside
  // the panel is the user's: an iframe they clicked into (the browser pane,
  // a preview) does not fire a blur the panel could react to, and pulling
  // focus out of it on every refresh stole their typing.
  useEffect(() => {
    const panel = panelRef.current;
    if (!open || loading || !panel) return;
    const active = document.activeElement;
    const lost = active === null || active === document.body || active === document.documentElement;
    if (!lost && active !== panel) return;
    (panel.querySelector<HTMLElement>('[data-autofocus]') ?? panel).focus();
  }, [open, loading, sessions, chatSessionId, sessionsError]);

  const handleSelectSession = async (sessionId: string) => {
    setOpen(false);
    await switchToSession(sessionId);
  };

  const handleNewSession = async () => {
    setCreateError(false);
    try {
      const id = await useCommandCenter.getState().startNewCurrentChat();
      if (!id) throw new Error('new chat failed');
      setOpen(false);
      return true;
    } catch {
      setCreateError(true);
    }
    return false;
  };

  // R3-N1: the rows stay mounted while the list refreshes. Unmounting them
  // for the load (as the list did) dropped the focused current row — the
  // Popover focuses it at once from the cache on every open after the first —
  // and focus fell to <body>.
  const showRows = !sessionsError && sessions.length > 0;
  const needle = query.trim().toLowerCase();
  const visible = open && needle
    ? sessions.filter(session => sessionSearchText(labelSource(session)).includes(needle))
    : sessions;

  // Status lines sit on the popover's panel glass: the on-glass inks.
  const note: CSSProperties = { padding: `${space.lg}px ${space.xl}px`, fontSize: textSize.caption, fontFamily: font.body };

  return (
    <div data-testid="session-picker" style={{ position: 'relative', minWidth: 0 }}>
      {/* Disclosure toggle (aria-expanded/-controls pairing is what describes
          it), so it keeps the element and takes only the shared `.pa-btn`
          interaction rules — there is nothing to await here, and the pending
          floor and success tick of the Button primitive would both be wrong. */}
      <button
        ref={triggerRef}
        type="button"
        className="pa-btn"
        aria-label="Choose chat session"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => {
          if (!open) { setQuery(''); setCreateError(false); }
          setOpen(!open);
        }}
        style={{
          '--pa-btn-fg': colors.text,
          '--pa-btn-fg-hover': colors.accentText,
          '--pa-btn-bg-hover': 'transparent',
          '--pa-btn-pad': '0',
          '--pa-btn-weight': 600,
          display: 'flex', justifyContent: 'flex-start', gap: space.xs, maxWidth: '100%',
          fontSize: textSize.small, lineHeight: 1.5, fontFamily: font.body,
        } as CSSProperties}
      >
        <FiClock size={14} aria-hidden="true" style={{ flexShrink: 0, color: colors.textMuted }} />
        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', minWidth: 0 }}>
          {agentName}
        </span>
        <FiChevronDown size={12} aria-hidden="true" style={{ flexShrink: 0 }} />
      </button>

      {/* C3: on the Popover primitive — portalled panel glass (one tier, the
          text-bearing one) at z.popover with the menu corner, the snappy
          morph in and the 150ms exit, Escape / outside press / focus leaving
          to close, focus to its first control. It was a hand-rolled absolute
          box: gradient.dropdown under a raw blur(16px), a cyan borderHi
          border, a literal 40px black shadow, zIndex 100, no entrance — the
          backdropFilter debt register's entry for this file. */}
      <Popover
        open={open}
        onClose={close}
        anchorRef={triggerRef}
        kind="menu"
        label="Chat sessions"
        minWidth={260}
        panelRef={panelRef}
      >
        {showRows && (sessions.length > 1 || query) && (
          <div style={{ padding: space.xs, marginBottom: space.xs }}>
            <SearchField
              data-no-autofocus
              aria-label="Search conversations"
              placeholder="Search conversations"
              value={query}
              onChange={event => setQuery(event.target.value)}
              onKeyDown={event => {
                if (event.nativeEvent.isComposing || event.key !== 'ArrowDown') return;
                const first = panelRef.current?.querySelector<HTMLElement>('[data-chat-result]');
                if (first) { event.preventDefault(); first.focus(); }
              }}
              style={{ width: '100%' }}
            />
          </div>
        )}
        {/* The scroller clips at its edge, and the action's ring sits outside
            its box (3px + 1px offset): a 4px pad gives the ring room, and the
            matching negative margin keeps the footprint it had (R2-M3). */}
        <div style={{ width: 'min(304px, 80vw)', maxHeight: 'min(340px, 52vh)', overflow: 'auto', padding: space.xs, margin: -space.xs }}>
          <Button
            colors={colors}
            variant="bare"
            type="button"
            size="regular"
            data-no-autofocus
            onClick={handleNewSession}
            style={{
              '--pa-btn-fg': colors.accentText,
              '--pa-btn-bg-hover': colors.cyanSoft,
              '--pa-btn-radius': `${rowRadius}px`,
              width: '100%', justifyContent: 'flex-start', gap: space.sm,
              fontFamily: font.body,
            } as CSSProperties}
          >
            + New session
          </Button>
          <div role="separator" style={{ height: 1, margin: `${space.xs}px 0`, background: colors.border }} />

          {createError && (
            <div role="alert" style={{ ...note, padding: `${space.md}px ${space.xl}px`, color: colors.dangerOnGlass }}>
              Couldn't start a new session. Try again.
            </div>
          )}

          {/* R3-N1: a refresh keeps the cached rows on screen (and the
              focused one focused) and says so above them; only an empty
              cache shows the loading line in their place. */}
          {loading ? (
            <div style={{ ...note, color: colors.textMutedOnGlass }}>
              {showRows ? 'Refreshing…' : 'Loading sessions…'}
            </div>
          ) : sessionsError ? (
            <div style={{ ...note, color: colors.dangerOnGlass }}>
              Couldn't reach the daemon.{' '}
              <Button size="legacy"
                colors={colors}
                variant="bare"
                type="button"
                onClick={() => void loadSessions()}
                style={{
                  '--pa-btn-fg': colors.dangerOnGlass,
                  '--pa-btn-bg-hover': 'transparent',
                  '--pa-btn-pad': '0',
                  textDecoration: 'underline',
                  display: 'inline',
                } as CSSProperties}
              >
                Retry
              </Button>
            </div>
          ) : sessions.length === 0 ? (
            <div style={{ ...note, color: colors.textMutedOnGlass }}>
              No other sessions yet.
            </div>
          ) : null}

          {showRows && !visible.length && (
            <div role="status" style={{ ...note, color: colors.textMutedOnGlass }}>No matching conversations</div>
          )}
          {showRows && visible.map(session => {
            const isCurrent = session.id === chatSessionId;
            const age = session.updated_at && timeAgo(session.updated_at);
            // A session row: the row recipe (instant hover, inset ring); the
            // current session is the macOS selection — accentFill, white text.
            return (
              <ListRow
                key={session.id}
                variant="plain"
                selected={isCurrent}
                data-chat-result=""
                data-autofocus={isCurrent ? true : undefined}
                onOpen={() => { void handleSelectSession(session.id); }}
                style={{
                  display: 'flex', alignItems: 'center', gap: space.md,
                  padding: `${space.sm}px ${space.xl}px`,
                  color: isCurrent ? `var(--pa-row-selected-fg, ${colors.onAccentFill})` : colors.text,
                }}
              >
                <span style={{ minWidth: 0, flex: 1, lineHeight: 1.45, fontFamily: font.body }}>
                  <span style={{ display: 'block', whiteSpace: 'normal', overflowWrap: 'anywhere', fontSize: textSize.body, fontWeight: 500 }}>
                    {sessionDisplayLabel(labelSource(session))}
                  </span>
                  <span style={{ display: 'block', marginTop: space.xxs, fontSize: textSize.caption,
                    color: isCurrent ? 'inherit' : colors.textMutedOnGlass }}>
                    {session.message_count} {session.message_count === 1 ? 'message' : 'messages'}{age && ` · ${age}`}
                  </span>
                </span>
                {isCurrent && <FiCheck size={15} aria-hidden="true" style={{ flexShrink: 0 }} />}
              </ListRow>
            );
          })}
        </div>
      </Popover>
    </div>
  );
}

/** Rows and the action sit in the menu's corner: concentric with it. */
const rowRadius = concentric(shape.menu, space.sm, CONCENTRIC_MIN);
