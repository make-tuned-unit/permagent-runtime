/**
 * One line at the top of Automate: paused schedules, reported problems, or
 * digest availability. See `jobHealthModel.ts`.
 */
import { cardAttrs } from '../common/Card';
import type { CSSProperties } from 'react';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { withAlpha } from '../dashboard/decisions/format';
import type { DeadLetterEntry, HealthProblem, HealthSummary } from './jobHealthModel';

const KIND_WORD: Record<HealthProblem['kind'], string> = {
  failing: 'Failing',
  missed: 'Missed',
  never: 'Never ran',
  wedged: 'Stuck',
  dead_letters: 'Undelivered',
};

export function JobHealthStrip({ summary, onOpen, canOpen, onClear, clearBusy, clearError, deadEntries, onRetryNote, retryBusy, retryMessage }: {
  summary: HealthSummary | null;
  /** Open a schedule's detail. */
  onOpen?: (id: string) => void;
  /** Which problem ids are schedules on this page. Built-in loops (the Guard,
   *  the Librarian) have no detail here, so they are not buttons. */
  canOpen?: (id: string) => boolean;
  onClear?: () => void;
  clearBusy?: boolean;
  clearError?: string | null;
  deadEntries?: DeadLetterEntry[];
  onRetryNote?: (entry: DeadLetterEntry) => void;
  retryBusy?: string | null;
  retryMessage?: string | null;
}) {
  const { colors } = useTheme();
  if (!summary) return null;
  const tone = summary.state === 'ok' ? colors.success : summary.state === 'problems' ? colors.warning : colors.textDim;
  return (
    <div
      role="status"
      data-testid="job-health-strip"
      data-state={summary.state}
      {...(summary.state === 'problems' ? {} : summary.state === 'ok' ? {} : cardAttrs)}
      style={{
        display: 'flex', alignItems: 'flex-start', gap: space.lg, flexWrap: 'wrap',
        padding: summary.state === 'ok' ? `${space.xs}px 0` : `${space.md}px ${space.xxl}px`, borderRadius: radius.md, marginBottom: space.xl,
        background: summary.state === 'ok' ? 'transparent' : withAlpha(tone, 0.08), border: summary.state === 'ok' ? 'none' : `1px solid ${withAlpha(tone, 0.22)}`,
        fontFamily: font.body,
      }}
    >
      <span style={{ width: 8, height: 8, borderRadius: '50%', background: tone, flexShrink: 0, marginTop: 5 }} />
      <span style={{ fontSize: textSize.caption, fontWeight: summary.state === 'ok' ? 400 : 600, color: summary.state === 'ok' ? colors.textMuted : colors.text, minWidth: 0 }}>{summary.message}</span>
      {summary.state === 'problems' && (
        <span style={{ display: 'flex', flexWrap: 'wrap', gap: space.sm, flex: 1, minWidth: 0 }}>
          {summary.problems.map(p => {
            const color = p.kind === 'failing' || p.kind === 'wedged' ? colors.danger : colors.warning;
            const body = (
              <>
                <span style={{ fontFamily: font.mono, fontSize: textSize.micro, color }}>{KIND_WORD[p.kind]}</span>
                <span style={{ fontSize: textSize.micro, color: colors.text, fontWeight: 600 }}>{p.label}</span>
                <span style={{ fontSize: textSize.micro, color: colors.textMuted }}>{p.reason}</span>
              </>
            );
            const chip: CSSProperties = {
              display: 'inline-flex', alignItems: 'baseline', gap: space.sm,
              padding: `${space.xxs}px ${space.md}px`, borderRadius: radius.sm,
              background: colors.fillSubtle, border: `1px solid ${colors.border}`,
            };
            return onOpen && canOpen?.(p.id) ? (
              <button
                key={`${p.kind}:${p.id}`}
                type="button"
                className="pa-btn pa-btn--composite"
                data-testid="job-health-problem"
                onClick={() => onOpen(p.id)}
                style={{
                  ...chip,
                  '--pa-btn-bg': colors.fillSubtle, '--pa-btn-bg-hover': colors.surfaceHi,
                  '--pa-btn-border': colors.border, '--pa-btn-border-hover': colors.borderHi,
                  '--pa-btn-pad': `${space.xxs}px ${space.md}px`, '--pa-btn-radius': `${radius.sm}px`,
                } as CSSProperties}
              >{body}</button>
            ) : (
              <span key={`${p.kind}:${p.id}`} data-testid="job-health-problem" style={chip}>{body}</span>
            );
          })}
        </span>
      )}
      {summary.state === 'problems' && onClear && summary.problems.some(p => p.failureId) && (
        <button type="button" className="pa-btn pa-btn--composite" disabled={clearBusy} onClick={onClear}
          data-testid="clear-stale-failures"
          style={{ color: colors.textMuted, fontFamily: font.body, fontSize: textSize.micro, marginLeft: 'auto', whiteSpace: 'nowrap' }}>
          {clearBusy ? 'Saving…' : 'Clear stale failures'}
        </button>
      )}
      {!!deadEntries?.length && (
        <details style={{ width: '100%', color: colors.text, fontSize: textSize.caption }}>
          <summary>Undelivered effect details ({deadEntries.length})</summary>
          <ul style={{ paddingLeft: space.xxl }}>
            {deadEntries.map(entry => (
              <li key={entry.id} style={{ marginTop: space.md, overflowWrap: 'anywhere' }}>
                <strong>{entry.headline}</strong> · {entry.kind} · {entry.attempts} attempts · <time dateTime={entry.updated_at}>{new Date(entry.updated_at).toLocaleString()}</time>
                <div>{entry.last_error || 'The worker did not record an error message.'}</div>
                <div>{entry.recovery_detail}</div>
                {entry.decision_id && <div>Decision <code>{entry.decision_id}</code></div>}
                {entry.retry_revision && onRetryNote && (
                  <button type="button" className="pa-btn pa-btn--composite" disabled={!!retryBusy}
                    onClick={() => onRetryNote(entry)}>{retryBusy === entry.id ? 'Queueing…' : 'Retry filing this note once'}</button>
                )}
              </li>
            ))}
          </ul>
        </details>
      )}
      {retryMessage && <span role="status" style={{ width: '100%', fontSize: textSize.caption }}>{retryMessage}</span>}
      {clearError && <span role="alert" style={{ width: '100%', color: colors.danger, fontSize: textSize.micro }}>{clearError}</span>}
    </div>
  );
}
