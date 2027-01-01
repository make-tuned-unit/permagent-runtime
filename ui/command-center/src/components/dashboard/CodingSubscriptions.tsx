/**
 * Coding subscriptions: one quiet card on Home showing the coding tools
 * Permagent can hand work to (Claude Code, Codex, Cursor, Antigravity...), what
 * each has left, and a Manage popover to turn tools off.
 *
 * Plain sentences from `codingSubscriptionsText`; a thin meter only where the
 * tool reports a real percentage; colour only for "out of usage" and "running
 * low" (and every state is also said in words). A tool turned off leaves the
 * card at once; the save runs behind it and is rolled back, with the reason
 * on screen, if it fails.
 *
 * Motion rules touched: 1 (a tool enters and leaves with `Presence`, the
 * Manage popover grows from its button), 2 (Button/Toggle press feedback),
 * 6 (opacity and transform only). Skipped: 3-5, 7-10 (nothing here shakes,
 * slides between views, drags or expands).
 */
import { useCallback, useId, useRef, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { radius, space, tabularNums, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { apiFetch } from '../../lib/api';
import { Button } from '../common/Button';
import { Popover } from '../common/Popover';
import { Presence } from '../common/Presence';
import { Slab } from '../common/Slab';
import { Toggle } from '../common/Toggle';
import { useUsageRead } from './HomeUsagePoll';
import {
  describeTool,
  selectExternalCliWorkers,
  shownTools,
  type ToolText,
  type WorkerCapacityEntry,
} from './codingSubscriptionsText';

export * from './codingSubscriptionsText';

const POLL_MS = 120_000;
const MIN_TOOL_WIDTH = 176;

/** A plain function (not a component): `Presence` needs a host `<li>` to put its enter and exit classes on. */
function toolColumn(tool: WorkerCapacityEntry, text: ToolText, colors: ThemeColors) {
  const lineColor = text.tone === 'out' ? colors.danger : text.tone === 'low' ? colors.warningText : colors.text;
  const meterColor = text.tone === 'low' ? colors.warningText : colors.textMuted;
  return (
    <li
      data-testid={`coding-tool-${tool.key}`}
      data-tone={text.tone}
      aria-label={text.spoken}
      style={{
        display: 'flex',
        flexDirection: 'column',
        gap: space.xs,
        minWidth: 0,
        margin: 0,
        padding: 0,
      }}
    >
      <span style={{ fontSize: textSize.small, fontWeight: 600, color: colors.text }}>{tool.display_name}</span>
      <span style={{ fontSize: textSize.body, color: lineColor, lineHeight: 1.3, ...tabularNums }}>{text.line}</span>
      {text.meterLeft !== null && (
        <span
          aria-hidden="true"
          style={{
            display: 'block',
            height: 3,
            borderRadius: radius.pill,
            background: colors.border,
            overflow: 'hidden',
            maxWidth: 160,
          }}
        >
          <span
            style={{
              display: 'block',
              height: '100%',
              width: '100%',
              borderRadius: radius.pill,
              background: meterColor,
              transformOrigin: 'left center',
              transform: `scaleX(${text.meterLeft / 100})`,
            }}
          />
        </span>
      )}
      {text.detail && (
        <span style={{ fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.35, ...tabularNums }}>
          {text.detail}
        </span>
      )}
    </li>
  );
}

export interface CodingSubscriptionsViewProps {
  /** Every installed external CLI tool (on or off), sorted. */
  workers: WorkerCapacityEntry[];
  nowMs?: number;
  timeZone?: string;
  /** Persist a toggle. Reject (or resolve `false`) to say it failed. */
  onToggle?: (key: string, enabled: boolean) => Promise<void | boolean>;
  /** A visible save failure, owned by the container. */
  error?: string | null;
  /** Manage was opened: the owner is acting again, so an old card-level error is done with. */
  onManageOpened?: () => void;
  usageChart?: (workers: WorkerCapacityEntry[]) => ReactNode;
  failed?: boolean;
}

export function CodingSubscriptionsView({
  workers,
  nowMs = Date.now(),
  timeZone,
  onToggle,
  error,
  onManageOpened,
  usageChart,
  failed,
}: CodingSubscriptionsViewProps) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLButtonElement>(null);
  const titleId = useId();
  const close = useCallback(() => setOpen(false), []);
  if (workers.length === 0) return failed && usageChart
    ? <p role="status" style={{ color: colors.textMuted, fontSize: textSize.small }}>CLI usage unavailable.</p>
    : null;

  const anyOn = shownTools(workers).length > 0;
  // The daemon could not read the turned-off setting: say that, rather than claim the
  // owner turned every tool off, and keep the switches still until it can be read.
  const settingsUnreadable = workers.some(w => w.settings_unreadable === true);

  const grid: CSSProperties = {
    display: 'grid',
    gridTemplateColumns: `repeat(auto-fit, minmax(${MIN_TOOL_WIDTH}px, 1fr))`,
    gap: `${space.xl}px ${space.xxxl}px`,
    listStyle: 'none',
    margin: 0,
    padding: 0,
  };

  return (
    <Slab
      as="section"
      padding={space.xxl}
      data-testid="coding-subscriptions"
      aria-label="Coding subscriptions"
      style={{ margin: usageChart ? 0 : `${space.sm}px 0 ${space.xxl}px`, display: 'flex', flexDirection: 'column', gap: space.xl, minWidth: 0 }}
    >
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.xl }}>
        <h2 id={titleId} style={{ margin: 0, fontSize: textSize.body, fontWeight: 600, color: colors.text }}>
          {usageChart ? 'CLI usage' : 'Coding subscriptions'}
        </h2>
        <Button
          ref={anchor}
          colors={colors}
          variant="ghost"
          size="small"
          type="button"
          flashSuccess={false}
          aria-haspopup="dialog"
          aria-expanded={open}
          aria-controls={open ? `${titleId}-manage` : undefined}
          onClick={() => {
            if (!open) onManageOpened?.();
            setOpen(o => !o);
          }}
        >
          Manage
        </Button>
      </div>

      {/* While Manage is open the switch itself says what failed; one message, not two. */}
      {error && !open && (
        <p role="alert" data-testid="coding-subscriptions-error" style={{ margin: 0, fontSize: textSize.caption, color: colors.danger }}>
          {error}
        </p>
      )}

      {failed && <span role="status" style={{ color: colors.warningText, fontSize: textSize.caption }}>
        Couldn’t refresh CLI usage. Showing the last reading.
      </span>}
      {settingsUnreadable ? (
        <p role="status" data-testid="coding-subscriptions-unreadable" style={{ margin: 0, fontSize: textSize.body, color: colors.textMuted }}>
          Couldn&apos;t read your tool settings. Permagent isn&apos;t starting coding tools until it can.
        </p>
      ) : anyOn && usageChart ? usageChart(shownTools(workers)) : anyOn ? (
        <ul aria-labelledby={titleId} style={grid}>
          {workers.map(w => (
            <Presence key={w.key} show={w.enabled !== false}>
              {toolColumn(w, describeTool(w, nowMs, timeZone), colors)}
            </Presence>
          ))}
        </ul>
      ) : (
        <p data-testid="coding-subscriptions-empty" style={{ margin: 0, fontSize: textSize.body, color: colors.textMuted }}>
          Every coding tool is turned off. Permagent won&apos;t use them until you turn one back on.
        </p>
      )}

      <Popover
        open={open}
        onClose={close}
        anchorRef={anchor}
        placement="bottom-end"
        label="Manage coding subscriptions"
        minWidth={280}
        data-testid="coding-subscriptions-manage"
      >
        <div id={`${titleId}-manage`} style={{ display: 'flex', flexDirection: 'column', gap: space.xl, padding: space.xl, minWidth: 260 }}>
          <p style={{ margin: 0, fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.4 }}>
            {settingsUnreadable
              ? "Couldn't read your tool settings, so the switches are unavailable until Permagent can."
              : "Permagent won't use tools you turn off."}
          </p>
          <ul style={{ listStyle: 'none', margin: 0, padding: 0, display: 'flex', flexDirection: 'column', gap: space.lg }}>
            {workers.map(w => (
              <li
                key={w.key}
                data-testid={`coding-manage-${w.key}`}
                style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.xl }}
              >
                <span style={{ fontSize: textSize.body, color: colors.text }}>{w.display_name}</span>
                <Toggle
                  on={w.enabled !== false}
                  label={`Use ${w.display_name}`}
                  onChange={next => onToggle?.(w.key, next)}
                  disabled={!onToggle || settingsUnreadable}
                />
              </li>
            ))}
          </ul>
        </div>
      </Popover>
    </Slab>
  );
}

/** Flip one tool, optimistically. Exported for tests. */
export async function saveToolEnabled(key: string, enabled: boolean): Promise<void> {
  await apiFetch(`/api/agent/workers/${encodeURIComponent(key)}/enabled`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ enabled }),
  });
}

export function CodingSubscriptions({
  save = saveToolEnabled,
  pollMs = POLL_MS,
  usageChart,
  pollEnabled = true,
}: {
  save?: typeof saveToolEnabled;
  pollMs?: number;
  usageChart?: CodingSubscriptionsViewProps['usageChart'];
  pollEnabled?: boolean;
}) {
  const [workers, setWorkers] = useState<WorkerCapacityEntry[]>([]);
  const [error, setError] = useState<string | null>(null);
  /** Toggles asked for and not yet settled. A poll that lands mid-save must not undo them. */
  const pending = useRef<Map<string, boolean>>(new Map());
  const names = useRef<Record<string, string>>({});
  for (const w of workers) names.current[w.key] = w.display_name;
  const nameOf = (key: string) => names.current[key] ?? key;

  const { failed, refresh } = useUsageRead<Record<string, WorkerCapacityEntry>>(
    '/api/agent/workers', pollMs, pollEnabled, res => {
      if (!res || typeof res !== 'object' || Array.isArray(res)) throw new Error('Missing workers');
      setWorkers(
        selectExternalCliWorkers(res).map(w =>
          pending.current.has(w.key) ? { ...w, enabled: pending.current.get(w.key) } : w,
        ),
      );
    },
  );

  const onToggle = useCallback(
    async (key: string, enabled: boolean) => {
      setError(null);
      pending.current.set(key, enabled);
      setWorkers(list => list.map(w => (w.key === key ? { ...w, enabled } : w)));
      try {
        await save(key, enabled);
        pending.current.delete(key);
        // The server's own answer, so a tool turned back on shows its real status at once.
        refresh();
      } catch (e) {
        pending.current.delete(key);
        setWorkers(list => list.map(w => (w.key === key ? { ...w, enabled: !enabled } : w)));
        setError(`Couldn't ${enabled ? 'turn on' : 'turn off'} ${nameOf(key)}. ${e instanceof Error ? e.message : ''}`.trim());
        throw e;
      }
    },
    [save, refresh],
  );

  return <CodingSubscriptionsView workers={workers} onToggle={onToggle} error={error} onManageOpened={() => setError(null)}
    usageChart={usageChart} failed={failed} />;
}
