import { useState, useEffect } from 'react';
import { COLORS } from './constants';
import { AGENT_TRIM } from './shared/palette';
import { api } from '../../lib/api';
import { radius, space, textSize, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { IconButton } from '../common/IconButton';
import { HudShell, Section, StatRow, useTabReset } from './HudShell';
import type { HudTab } from './HudShell';
import { HenryIdentityTab } from './HenryIdentityTab';
import { useOrchestratorName } from './shared/useOrchestratorName';
import { subscribeHenryStatus } from './shared/henryStatusPoll';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';

import { Tooltip } from '../common/Tooltip';

/** H1: the briefing severity enum's labels; anything else shows as sent. */
const BRIEFING_SEVERITY_LABEL: Record<string, string> = { 'action required': 'Action Required', info: 'Info', notice: 'Notice', warning: 'Warning' };
// ── Types ────────────────────────────────────────────────────────────

type HenryState = 'idle' | 'in_conversation' | 'tool_call';

interface HenryStatus {
  identity: { name: string; traits: string[]; tone: string };
  current_state: HenryState;
  active_sessions: { id: string; name: string; started_at: string }[];
  current_tool: string | null;
  tasks_in_flight: number;
  recent_tasks: { id: string; description: string; status: string; tool_used: string | null; completed_at: string | null }[];
  today_totals: { messages_sent: number | null; tasks_dispatched: number | null; scheduled_fires: number | null; memories_formed: number | null };
  lifetime_stats: { total_memories: number | null; total_sessions: number | null; days_active: number | null; first_active: string | null };
  next_scheduled: { id: string; cron: string; currently_running: boolean } | null;
  /** Unread reports from the worker agents — the same list, in the same
   *  severity order, that Henry sees in his own brief. Optional so an older
   *  daemon (no `briefings` field) renders without the panel rather than
   *  crashing on undefined. */
  briefings?: { id: string; from: string; severity: string; summary: string; created_at: string }[];
}

// ── Henry's trim color ──────────────────────────────────────────────

// Warm white-gold (#F0E6D0) per WORLD_VIEW_BIBLE.md §2 / §9 D2 — resolves issue #87.
const HENRY_TRIM = AGENT_TRIM.henry;

// ── State badge colors ──────────────────────────────────────────────

function stateColors(c: { fillSubtle: string; textMuted: string; border: string; cyanSoft: string; cyan: string; borderHi: string; staleSoft: string; warning: string }) {
  return {
    idle: { bg: c.fillSubtle, text: c.textMuted, border: c.border },
    in_conversation: { bg: c.cyanSoft, text: c.cyan, border: c.borderHi },
    tool_call: { bg: c.staleSoft, text: c.warning, border: c.warning },
  } as const;
}

// ── Tab definitions ─────────────────────────────────────────────────

function henryTabs(success: string): HudTab[] {
  return [
    { id: 'status', label: 'Status', accentColor: COLORS.neonCyan },
    { id: 'identity', label: 'Identity', accentColor: success },
    { id: 'chat', label: 'Chat', accentColor: COLORS.neonAmber, disabled: true, disabledLabel: 'Soon' },
    { id: 'tools', label: 'Tools', accentColor: AGENT_TRIM.felix, disabled: true, disabledLabel: 'Soon' },
  ];
}

// ── Helpers ──────────────────────────────────────────────────────────

function stateName(state: HenryState): string {
  switch (state) {
    case 'idle': return 'Idle';
    case 'in_conversation': return 'In Conversation';
    case 'tool_call': return 'Tool Call';
  }
}

function relativeTime(iso: string): string {
  const diff = Date.now() - new Date(iso).getTime();
  const mins = Math.floor(diff / 60000);
  if (mins < 1) return 'just now';
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  const days = Math.floor(hrs / 24);
  return `${days}d ago`;
}

const NOT_COUNTED = '—';

function formatDate(iso: string | null): string {
  if (!iso) return NOT_COUNTED;
  const d = new Date(iso);
  return d.toLocaleDateString('en-US', { month: 'short', day: 'numeric', year: 'numeric' });
}

function truncate(s: string, max: number): string {
  return s.length <= max ? s : s.slice(0, max) + '…';
}

// ── Component ────────────────────────────────────────────────────────

interface HenryHUDProps {
  visible: boolean;
  onClose: () => void;
}

export function HenryHUD({ visible, onClose }: HenryHUDProps) {
  const { colors: theme } = useTheme();
  const [status, setStatus] = useState<HenryStatus | null>(null);
  const [activeTab, setActiveTab] = useTabReset(visible, 'status');
  const orchestratorName = useOrchestratorName();

  const onScreen = useWorkspaceVisible();
  useEffect(() => {
    if (!visible || !onScreen) return;
    // No answer: the last one stays.
    return subscribeHenryStatus((s) => { if (s) setStatus(s as HenryStatus); });
  }, [visible, onScreen]);

  if (!visible) return null;

  const state = status ? ((status.current_state as HenryState) || 'idle') : 'idle';
  const colors = stateColors(theme)[state] ?? stateColors(theme).idle;
  const displayName = status?.identity?.name ?? orchestratorName ?? 'Agent';
  const tabs = henryTabs(theme.success);

  const statusPill = (
    <div style={{
      display: 'inline-block',
      padding: `${space.xxs}px ${space.md}px`,
      borderRadius: radius.xs,
      fontSize: textSize.micro,
      fontWeight: 700,
      background: colors.bg,
      color: colors.text,
      border: `1px solid ${colors.border}`,
    }}>
      {stateName(state)}
    </div>
  );

  return (
    <HudShell
      visible={visible}
      onClose={onClose}
      title={displayName}
      statusPill={statusPill}
      tabs={tabs}
      activeTab={activeTab}
      onTabChange={setActiveTab}
    >
      {activeTab === 'status' && <HenryStatusBody status={status} />}
      {activeTab === 'identity' && <HenryIdentityTab />}
    </HudShell>
  );
}

// ── Status tab body (pixel-identical to previous full HUD) ──────────

function HenryStatusBody({ status }: { status: HenryStatus | null }) {
  // Locally hide acked briefings until the next status poll confirms.
  const [ackedIds, setAckedIds] = useState<string[]>([]);
  const { colors: themeColors } = useTheme();
  if (!status) return null;

  const { today_totals: today, lifetime_stats: lt } = status;
  const briefings = (status.briefings ?? []).filter((b) => !ackedIds.includes(b.id));

  return (
    <>
      {/* State badge area (current tool indicator) */}
      {status.current_tool && (
        <div style={{ padding: '4px 14px 0' }}>
          <span style={{ fontSize: textSize.micro, color: COLORS.neonAmber }}>
            <span style={spinnerStyle}>◠</span> processing…
          </span>
        </div>
      )}

      {/* Active sessions */}
      {status.active_sessions.length > 0 && (
        <Section title="Active Sessions" trimColor={HENRY_TRIM}>
          {status.active_sessions.slice(0, 3).map((s) => (
            <div key={s.id} style={{ fontSize: textSize.micro, lineHeight: 1.6 }}>
              <span style={{ color: themeColors.text }}>{truncate(s.name, 32)}</span>
              <span style={{ color: themeColors.textDim, marginLeft: space.md }}>{relativeTime(s.started_at)}</span>
            </div>
          ))}
        </Section>
      )}

      {/* Tasks */}
      <Section title="Tasks" trimColor={HENRY_TRIM}>
        <StatRow label="Tasks running" value={status.tasks_in_flight} />
        {status.recent_tasks.length > 0 && (
          <div style={{ marginTop: space.sm }}>
            <div style={{ fontSize: textSize.micro, color: themeColors.textDim, marginBottom: space.xxs }}>Recent:</div>
            {status.recent_tasks.slice(0, 5).map((t) => (
              <div key={t.id} style={{ fontSize: textSize.micro, lineHeight: 1.5, display: 'flex', justifyContent: 'space-between' }}>
                <span style={{ color: themeColors.text, maxWidth: 180, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {truncate(t.description, 30)}
                </span>
                <span style={{ color: t.status === 'completed' ? themeColors.success : themeColors.dangerStrong, fontSize: textSize.micro }}>
                  {t.status === 'completed' ? '✓' : '✗'}
                </span>
              </div>
            ))}
          </div>
        )}
      </Section>

      {/* Briefings from the worker agents. Placed above TODAY because this is
          the only panel that can be waiting on someone — the same reason it
          renders first in Henry's own brief. Omitted entirely when nothing is
          unread rather than showing an empty box. */}
      {briefings.length > 0 && (
        <Section title="Briefings" trimColor={COLORS.neonAmber}>
          {briefings.map((b) => (
            <div key={b.id} style={briefingRowStyle}>
              <div style={{ display: 'flex', alignItems: 'center', gap: space.sm }}>
                <span
                  style={{
                    ...briefingSeverityStyle,
                    color:
                      b.severity === 'action required'
                        ? COLORS.neonAmber
                        : COLORS.marbleVeining,
                    opacity: b.severity === 'info' ? 0.7 : 1,
                  }}
                >
                  {BRIEFING_SEVERITY_LABEL[b.severity] ?? b.severity}
                </span>
                <span style={briefingFromStyle}>{b.from}</span>
                {/* Ack = "seen", never approval (briefings.rs contract).
                    Wave-1 item 5: the unacked list previously grew forever —
                    no route, no button. */}
                <Tooltip content="Mark as seen">
                  {/* C9: a glyph button on IconButton small (20px, the
                      control corner, muted ink up to `text` over the fill
                      ladder — the look it set by hand on a '2px 4px' pad). */}
                  <IconButton
                    colors={themeColors}
                    size="small"
                    type="button"
                    label="Mark as seen"
                    onClick={() => api.ackBriefings([b.id])
                      .then(() => { setAckedIds((ids) => [...ids, b.id]); return true; })
                      // The row stays and the next status load retells the truth,
                      // so `false` keeps the button from ticking over a failure.
                      .catch(() => false)}
                    style={{ marginLeft: 'auto', fontSize: textSize.micro, lineHeight: 1 }}
                  >
                    ✓
                  </IconButton>
                </Tooltip>
              </div>
              <div style={briefingSummaryStyle}>{b.summary}</div>
            </div>
          ))}
        </Section>
      )}

      {/* Today */}
      <Section title="Today" trimColor={COLORS.neonAmber}>
        <StatRow label="Messages sent" value={today.messages_sent ?? NOT_COUNTED} />
        <StatRow label="Tasks dispatched" value={today.tasks_dispatched ?? NOT_COUNTED} />
        <StatRow label="Scheduled fires" value={today.scheduled_fires ?? NOT_COUNTED} />
        <StatRow label="Memories formed" value={today.memories_formed ?? NOT_COUNTED} />
      </Section>

      {/* Lifetime */}
      <Section title="Lifetime" trimColor={COLORS.marbleVeining}>
        <StatRow label="Total memories" value={lt.total_memories ?? NOT_COUNTED} />
        <StatRow label="Total sessions" value={lt.total_sessions ?? NOT_COUNTED} />
        <StatRow label="Days active" value={lt.days_active ?? NOT_COUNTED} />
        <StatRow label="Member since" value={formatDate(lt.first_active)} />
      </Section>

      {/* Schedule */}
      {status.next_scheduled && (
        <Section title="Next Scheduled" trimColor={COLORS.marbleVeining}>
          <StatRow label="Job" value={status.next_scheduled.id} />
          <StatRow label="Cron" value={status.next_scheduled.cron} />
          <StatRow
            label="Status"
            value={status.next_scheduled.currently_running ? 'Running' : 'Waiting'}
          />
        </Section>
      )}
    </>
  );
}

// ── Styles ───────────────────────────────────────────────────────────

const briefingRowStyle: React.CSSProperties = {
  padding: '6px 0',
  borderBottom: `1px solid ${alpha(COLORS.marbleVeining, 0.133)}`,
};

const briefingSeverityStyle: React.CSSProperties = {
  // read at render, so it follows the text-size setting (M2)
  get fontSize() { return textSize.micro; },
  fontWeight: 600,
};

const briefingFromStyle: React.CSSProperties = {
  // read at render, so it follows the text-size setting (M2)
  get fontSize() { return textSize.micro; },
  color: COLORS.marbleVeining,
};

const briefingSummaryStyle: React.CSSProperties = {
  // read at render, so it follows the text-size setting (M2)
  get fontSize() { return textSize.micro; },
  marginTop: space.xxs,
  lineHeight: 1.4,
};

const spinnerStyle: React.CSSProperties = {
  display: 'inline-block',
  animation: 'henrySpin 1s linear infinite',
};

// Inject keyframes once
if (typeof document !== 'undefined' && !document.getElementById('henry-hud-styles')) {
  const style = document.createElement('style');
  style.id = 'henry-hud-styles';
  style.textContent = `@keyframes henrySpin { to { transform: rotate(360deg); } }`;
  document.head.appendChild(style);
}
