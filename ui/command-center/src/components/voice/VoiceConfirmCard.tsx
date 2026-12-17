/**
 * The on-screen tap for a spoken side-effect (D4: a voice turn never runs a
 * side-effecting tool without a spoken ask plus an on-screen confirm).
 * Mounted once at app level, so it appears wherever voice runs on desktop —
 * over the World beside the avatar, or over the chat-pane Orb.
 */
import { useEffect, useState, useSyncExternalStore } from 'react';
import { api, type VoiceConfirmResult } from '../../lib/api';
import {
  applyVoiceConfirmEvent,
  dismissVoiceConfirm,
  getVoiceConfirms,
  subscribeVoiceConfirms,
  sweepVoiceConfirms,
  type VoiceConfirm,
} from '../../lib/voiceConfirm';
import { subscribeWorldEvents } from '../world/shared/worldEvents';
import { useCommandCenter } from '../../lib/store';
import { font, radius, space, type, z } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

export function secondsLeft(expiresAtMs: number, nowMs: number): number {
  return Math.max(0, Math.ceil((expiresAtMs - nowMs) / 1000));
}

/** A tap's failure is shown on its own after the card is gone, so it is never lost. */
export interface ConfirmNotice { id: string; summary: string; detail: string }

/** Why a tapped, approved call did not do its job, in words for the owner; null when it did. */
export function failureOf(res: VoiceConfirmResult): string | null {
  if (res.outcome !== 'approved') return null;
  if (res.is_error || res.ran === false) return (res.detail ?? '').trim().slice(0, 400) || 'That did not run.';
  return null;
}

/** The delay before Confirm can be tapped, as on the chat approval card. */
export const ARM_DELAY_MS = 500;

function ConfirmRow({ card, now, onNotice }: { card: VoiceConfirm; now: number; onNotice: (n: ConfirmNotice) => void }) {
  const { colors } = useTheme();
  // C10: the configured agent name, not a hard-coded persona.
  const agentName = useCommandCenter(s => s.agentName);
  const [failure, setFailure] = useState<string | null>(null);
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    const t = setTimeout(() => setArmed(true), ARM_DELAY_MS);
    return () => clearTimeout(t);
  }, []);
  const resolve = async (decision: 'approve' | 'deny') => {
    setFailure(null);
    try {
      const res = await api.resolveVoiceConfirm(card.confirmId, card.sessionId, decision);
      const why = res ? failureOf(res) : null;
      if (why) onNotice({ id: card.confirmId, summary: card.summary, detail: why });
      dismissVoiceConfirm(card.confirmId);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      // 404 = expired or already resolved elsewhere: nothing left to tap.
      if (/404|not found|expired/i.test(msg)) dismissVoiceConfirm(card.confirmId);
      else { setFailure(msg || "That didn't go through"); return false; }
    }
    return undefined;
  };
  return (
    <div
      role="alertdialog"
      aria-label="Confirm spoken request"
      data-testid="voice-confirm-card"
      style={{
        pointerEvents: 'auto',
        maxWidth: 360,
        padding: space.xxl,
        borderRadius: radius.lg,
        background: colors.surface,
        border: `1px solid ${colors.border}`,
        color: colors.text,
        fontFamily: font.body,
        display: 'flex',
        flexDirection: 'column',
        gap: space.md,
      }}
    >
      <div style={{ ...type.label, color: colors.textMuted }}>{agentName} is waiting for your tap</div>
      <div style={{ ...type.body }}>{card.summary}</div>
      {card.argsPreview && (
        <div
          data-testid="voice-confirm-preview"
          style={{
            ...type.caption, color: colors.textMuted, fontFamily: font.mono, wordBreak: 'break-word',
            whiteSpace: 'pre-wrap', maxHeight: 180, overflowY: 'auto',
          }}
        >
          {card.argsPreview}
        </div>
      )}
      {failure && <div role="alert" style={{ ...type.caption, color: colors.danger }}>{failure}</div>}
      <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
        <Button colors={colors} variant="primary" size="regular" disabled={!armed} onClick={() => resolve('approve')}>Confirm</Button>
        <Button colors={colors} variant="ghost" size="regular" onClick={() => resolve('deny')}>Cancel</Button>
        <span style={{ ...type.caption, color: colors.textMuted, marginLeft: 'auto' }} aria-live="off">
          {secondsLeft(card.expiresAtMs, now)}s
        </span>
      </div>
    </div>
  );
}

export function VoiceConfirmCard() {
  const cards = useSyncExternalStore(subscribeVoiceConfirms, getVoiceConfirms, getVoiceConfirms);
  const [now, setNow] = useState(() => Date.now());
  const [notices, setNotices] = useState<ConfirmNotice[]>([]);
  const addNotice = (n: ConfirmNotice) => setNotices(prev => [...prev.filter(p => p.id !== n.id), n]);
  const { colors } = useTheme();

  useEffect(() => subscribeWorldEvents(evt => {
    if (evt.replayed) return;
    applyVoiceConfirmEvent(evt.type, evt.payload);
  }), []);

  useEffect(() => {
    if (cards.length === 0) return;
    const id = setInterval(() => {
      const t = Date.now();
      setNow(t);
      sweepVoiceConfirms(t);
    }, 500);
    return () => clearInterval(id);
  }, [cards.length]);

  if (cards.length === 0 && notices.length === 0) return null;
  return (
    <div
      style={{
        position: 'fixed',
        left: '50%',
        transform: 'translateX(-50%)',
        bottom: space.huge * 3,
        zIndex: z.voiceConfirm,
        display: 'flex',
        flexDirection: 'column',
        gap: space.md,
        pointerEvents: 'none',
      }}
    >
      {notices.map(n => (
        <div
          key={n.id}
          role="alert"
          data-testid="voice-confirm-failure"
          style={{
            pointerEvents: 'auto', maxWidth: 360, padding: space.xxl, borderRadius: radius.lg,
            background: colors.surface, border: `1px solid ${colors.border}`, color: colors.text,
            fontFamily: font.body, display: 'flex', flexDirection: 'column', gap: space.md,
          }}
        >
          <div style={{ ...type.body }}>{n.summary}</div>
          <div style={{ ...type.caption, color: colors.danger, whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>
            Did not go through: {n.detail}
          </div>
          <div>
            <Button colors={colors} variant="ghost" size="regular" onClick={() => setNotices(prev => prev.filter(p => p.id !== n.id))}>Close</Button>
          </div>
        </div>
      ))}
      {cards.map(c => <ConfirmRow key={c.confirmId} card={c} now={now} onNotice={addNotice} />)}
    </div>
  );
}
