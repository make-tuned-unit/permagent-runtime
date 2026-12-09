import { useEffect, useState } from 'react';
import { radius, space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { apiFetch } from '../../lib/api';

export type QuotaStatus = 'ok' | 'near_limit' | 'rate_limited' | 'unknown';

export interface WorkerQuotaSnapshot {
  worker_key: string;
  window_5h_pct?: number | null;
  remaining_5h_pct?: number | null;
  window_7d_pct?: number | null;
  remaining_7d_pct?: number | null;
  resets_at?: string | null;
  tokens_5h?: number | null;
  dispatches_24h: number;
  status: QuotaStatus;
  source: string;
  summary: string;
}

export interface WorkerCapacityEntry {
  key: string;
  display_name: string;
  engine: string;
  cost_tier?: string;
  available: boolean;
  quota?: WorkerQuotaSnapshot | null;
}

export function formatResetCountdown(resetsAt?: string | null, nowMs = Date.now()): string | null {
  if (!resetsAt) return null;
  const target = Date.parse(resetsAt);
  if (Number.isNaN(target)) return null;
  const diffMin = Math.max(0, Math.round((target - nowMs) / 60_000));
  if (diffMin < 1) return 'resets soon';
  if (diffMin < 60) return `resets ${diffMin}m`;
  const hrs = Math.floor(diffMin / 60);
  const mins = diffMin % 60;
  return mins > 0 ? `resets ${hrs}h ${mins}m` : `resets ${hrs}h`;
}

export function selectExternalCliWorkers(
  workers: Record<string, WorkerCapacityEntry> | null | undefined,
): WorkerCapacityEntry[] {
  if (!workers) return [];
  return Object.values(workers)
    .filter(w => w.engine === 'external_cli' && w.available)
    .sort((a, b) => a.display_name.localeCompare(b.display_name));
}

export function HarnessCapacityStripView({
  workers,
  nowMs,
}: {
  workers: WorkerCapacityEntry[];
  nowMs?: number;
}) {
  const { colors } = useTheme();
  if (workers.length === 0) return null;

  return (
    <section
      aria-label="Harness CLI capacity"
      data-testid="harness-capacity-strip"
      style={{
        display: 'flex',
        flexWrap: 'wrap',
        alignItems: 'center',
        gap: space.sm,
        margin: `${space.sm}px 0 ${space.md}px`,
        padding: `${space.xs}px ${space.sm}px`,
        borderRadius: radius.md,
        border: `1px solid ${colors.border}`,
        background: colors.bgSecondary,
      }}
    >
      <span
        style={{
          fontSize: textSize.caption,
          fontWeight: 600,
          color: colors.textMuted,
          letterSpacing: '0.03em',
          textTransform: 'uppercase',
          marginRight: space.xs,
        }}
      >
        CLI Capacity
      </span>
      {workers.map(w => {
        const q = w.quota;
        const leftPct =
          typeof q?.remaining_5h_pct === 'number'
            ? Math.max(0, Math.min(100, Math.round(q.remaining_5h_pct)))
            : typeof q?.window_5h_pct === 'number'
              ? Math.max(0, Math.min(100, Math.round(100 - q.window_5h_pct)))
              : null;
        const status: QuotaStatus = q?.status ?? 'unknown';
        const dotColor =
          status === 'rate_limited'
            ? colors.error
            : status === 'near_limit'
              ? colors.warning
              : colors.success;
        const resetLabel = formatResetCountdown(q?.resets_at, nowMs);
        const detail =
          leftPct !== null
            ? `${leftPct}% left${resetLabel ? ` · ${resetLabel}` : ''}`
            : q?.summary || 'idle';

        return (
          <div
            key={w.key}
            data-testid={`harness-capacity-${w.key}`}
            title={q?.summary ?? `${w.display_name} available`}
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: space.sm,
              padding: `3px ${space.sm}px`,
              borderRadius: radius.sm,
              background: colors.bgPrimary,
              border: `1px solid ${colors.border}`,
              fontSize: textSize.caption,
              color: colors.textPrimary,
              ...tabularNums,
            }}
          >
            <span
              aria-hidden="true"
              style={{
                width: 7,
                height: 7,
                borderRadius: '50%',
                background: dotColor,
                flexShrink: 0,
              }}
            />
            <span style={{ fontWeight: 600 }}>{w.display_name}</span>
            {leftPct !== null && (
              <span
                aria-hidden="true"
                style={{
                  width: 36,
                  height: 5,
                  borderRadius: 999,
                  background: colors.border,
                  overflow: 'hidden',
                  display: 'inline-block',
                }}
              >
                <span
                  style={{
                    display: 'block',
                    width: `${leftPct}%`,
                    height: '100%',
                    background: dotColor,
                  }}
                />
              </span>
            )}
            <span style={{ color: status === 'rate_limited' ? colors.error : colors.textMuted }}>
              {detail}
            </span>
          </div>
        );
      })}
    </section>
  );
}

export function HarnessCapacityStrip() {
  const [workers, setWorkers] = useState<WorkerCapacityEntry[]>([]);

  useEffect(() => {
    let live = true;
    const load = async () => {
      try {
        const res = await apiFetch<Record<string, WorkerCapacityEntry>>('/api/agent/workers');
        if (live) setWorkers(selectExternalCliWorkers(res));
      } catch {
        // Optional capacity strip: stay hidden if daemon is unreachable
      }
    };
    void load();
    const id = setInterval(load, 120_000);
    return () => {
      live = false;
      clearInterval(id);
    };
  }, []);

  return <HarnessCapacityStripView workers={workers} />;
}
