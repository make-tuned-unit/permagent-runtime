/**
 * AfterCard — "Just after" (spec §4c): what the owner sees where the live panel
 * was once they end the meeting. The app does not navigate and no toast is
 * shown. Props only; the container maps the recorder and the write-up receipt
 * onto `status`. Every failure line says what is saved first.
 */
import { useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { space, tabularNums, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Skeleton } from '../common/Skeleton';

export type AfterStatus =
  | 'finishing' | 'writing' | 'ready' | 'empty' | 'nothing-said' | 'failed' | 'no-model' | 'local-unreachable' | 'slow' | 'unknown' | 'save-failed' | 'meeting-deleted';

export interface AfterTodo { title: string; owner: string; due: string }

export interface AfterCardProps {
  meeting: { title: string; durationSeconds?: number };
  status: AfterStatus;
  /** Summary lines for the ready card (at most two are shown). */
  lines?: string[];
  /** Label above `lines`. Absent until the write-up has a decisions field (§2.5 interim). */
  linesLabel?: string;
  todos?: AfterTodo[];
  /** All to-dos the write-up produced, when known (a count line if more than `todos`). */
  todoCount?: number;
  followUpCount?: number;
  /** One quiet sentence under the status, e.g. how many stretches were not written down. */
  notice?: string | null;
  onOpen?: () => void;
  onRetry?: () => unknown;
  onDismiss?: () => void;
  onCheckAgain?: () => unknown;
  onChooseModel?: () => void;
  onSaveCopy?: () => void;
  onDelete?: () => void;
  /** For the harness and tests: start with the delete confirmation open. */
  initialConfirmDelete?: boolean;
}

export function durationLabel(seconds?: number): string | null {
  if (seconds === undefined || !Number.isFinite(seconds)) return null;
  const m = Math.round(seconds / 60);
  if (m < 1) return 'Under a minute';
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60); const r = m % 60;
  return r ? `${h} hr ${r} min` : `${h} hr`;
}

interface Copy { line?: string; body?: string }
/** The sentence pairs for every outcome that is not a result (spec §4c table). Exported for tests. */
export const OUTCOME_COPY: Partial<Record<AfterStatus, Copy>> = {
  empty: { line: 'Nothing was said that could be written up.', body: 'The recording is saved.' },
  'nothing-said': { line: 'Nothing was said, so no notes were saved.', body: 'There was nothing to keep.' },
  failed: { line: 'The notes could not be written.', body: 'Your recording, transcript and typed notes are saved.' },
  'no-model': { line: 'The notes were not written, because no model is set up for this.', body: 'Your recording and transcript are saved.' },
  'local-unreachable': { line: 'The notes were not written. The model on this Mac did not answer.', body: 'Nothing was sent anywhere. Your recording and transcript are saved.' },
  slow: { line: 'Still writing. This one is taking longer than usual.', body: 'You can leave this. The notes will be on the meeting when they are done.' },
  unknown: { line: 'Saved.', body: 'Open the meeting to see the notes.' },
  'save-failed': { line: 'The meeting could not be saved.', body: 'Your words are safe on this Mac until you close Permagent.' },
  'meeting-deleted': { line: 'This meeting was deleted, so it was not saved.', body: 'Your words are kept as a draft on this Mac.' },
};

export function AfterCardBody(p: AfterCardProps) {
  const { colors } = useTheme();
  const [confirmDelete, setConfirmDelete] = useState(p.initialConfirmDelete ?? false);
  const keepRef = useRef<HTMLButtonElement>(null);
  const dur = durationLabel(p.meeting.durationSeconds);
  const quiet = { '--pa-btn-fg': colors.textMutedOnGlass } as CSSProperties;
  // On a floating card the skeleton needs a firmer base than the primitive's default.
  const skel = { '--pa-skel-base': colors.fillActive, '--pa-skel-shine': colors.borderHi } as CSSProperties;
  const label: CSSProperties = { ...type.label, color: colors.textMutedOnGlass };
  const line: CSSProperties = { fontSize: textSize.body, lineHeight: 1.4, color: colors.text };
  const small: CSSProperties = { fontSize: textSize.micro, lineHeight: 1.45, color: colors.textMutedOnGlass };
  const stagger = (i: number): { className: string; style: CSSProperties } => ({
    className: 'pa-mtg-in', style: { '--pa-mtg-origin': 'center top', '--pa-mtg-delay': `${Math.min(i, 5) * 32}ms` } as CSSProperties,
  });

  const titleRow = (
    <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md }}>
      <span style={{ ...type.headline, flex: 1, minWidth: 0, color: colors.text }}>{p.meeting.title}</span>
      {dur && <span style={{ ...tabularNums, fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap' }}>{dur}</span>}
    </div>
  );
  const dismiss = p.onDismiss && <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={p.onDismiss} style={quiet}>Dismiss</Button>;
  const row = (children: ReactNode) => <div style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>{children}</div>;

  // Writing and finishing: one status sentence, a skeleton the shape of the result.
  if (p.status === 'finishing' || p.status === 'writing') {
    return (
      <>
        {titleRow}
        <div role="status" style={{ fontSize: textSize.body, color: colors.text }}>
          {p.status === 'finishing' ? 'Finishing the transcript…' : 'Writing your notes…'}
        </div>
        {/* The shape of the interim result: two lines, then a short one (the to-do count). */}
        <div aria-hidden style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
          <Skeleton width="92%" height={10} style={skel} />
          <Skeleton width="78%" height={10} style={skel} />
          <Skeleton width="42%" height={10} style={{ marginTop: space.sm, ...skel }} />
        </div>
        {p.notice && <div style={small}>{p.notice}</div>}
        <div style={small}>
          {p.status === 'finishing'
            ? 'Your recording and notes are being saved.'
            : 'The recording and your notes are saved. This usually takes under a minute, and you can carry on.'}
        </div>
        {p.status === 'writing' && p.onOpen && row(<Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={p.onOpen}>Open meeting</Button>)}
      </>
    );
  }

  if (p.status === 'ready') {
    const lines = (p.lines ?? []).slice(0, 2);
    const todos = (p.todos ?? []).slice(0, 3);
    const total = Math.max(p.todoCount ?? 0, todos.length);
    const more = total - todos.length;
    const follow = p.followUpCount ?? 0;
    const extra = [more > 0 ? `${more} more` : '', follow > 0 ? `${follow} follow-up${follow === 1 ? '' : 's'}` : ''].filter(Boolean);
    const noTodos = total === 0 && p.todoCount === 0;
    return (
      <>
        {titleRow}
        {lines.length > 0 && (
          <div {...stagger(0)}>
            <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
              {p.linesLabel && <div style={label}>{p.linesLabel}</div>}
              {lines.map((l, i) => <div key={i} style={{ ...line, lineHeight: 1.45 }}>{l}</div>)}
            </div>
          </div>
        )}
        {(todos.length > 0 || total > 0 || noTodos) && (
          <div {...stagger(1)}>
            <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
              {todos.length > 0 && <div style={label}>To do</div>}
              {todos.map((t, i) => (
                <div key={i} style={{ display: 'flex', alignItems: 'baseline', gap: space.md, ...line }}>
                  <span style={{ flex: 1, minWidth: 0 }}>{t.title}</span>
                  <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, flexShrink: 0 }}>{t.owner}, {t.due}</span>
                </div>
              ))}
              {todos.length === 0 && total > 0 && <div style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass }}>{total === 1 ? '1 to-do came out of this.' : `${total} to-dos came out of this.`}{follow > 0 ? ` Plus ${follow} follow-up${follow === 1 ? '' : 's'}.` : ''}</div>}
              {todos.length > 0 && extra.length > 0 && <div style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass }}>and {extra.join(', plus ')}</div>}
              {noTodos && <div style={line}>No to-dos came out of this one.</div>}
            </div>
          </div>
        )}
        {p.notice && <div {...stagger(2)}><div style={small}>{p.notice}</div></div>}
        <div {...stagger(p.notice ? 3 : 2)}>
          {row(<>
            <Button colors={colors} variant="primary" size="large" flashSuccess={false} onClick={p.onOpen}>Open notes</Button>
            <span style={{ flex: 1 }} />
            {dismiss}
          </>)}
        </div>
      </>
    );
  }

  // Every other outcome: a line, what is saved, and the way forward.
  const copy = OUTCOME_COPY[p.status]!;
  const saveFailed = p.status === 'save-failed';
  const dismissOnly = p.status === 'nothing-said' || p.status === 'meeting-deleted';
  let actions: ReactNode;
  if (saveFailed && confirmDelete) {
    actions = (
      <div role="group" aria-label="Delete this meeting's words?" style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <div style={line}>Delete this meeting's words? This cannot be undone.</div>
        {row(<>
          <Button ref={keepRef} colors={colors} variant="ghost" size="large" onClick={() => setConfirmDelete(false)} autoFocus>Keep</Button>
          <Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={() => p.onDelete?.()} style={{ '--pa-btn-fg': colors.danger } as CSSProperties}>Delete</Button>
        </>)}
      </div>
    );
  } else if (saveFailed) {
    actions = row(<>
      <Button colors={colors} variant="primary" size="large" flashSuccess={false} onClick={() => p.onRetry?.()}>Try again</Button>
      {p.onSaveCopy && <Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={p.onSaveCopy}>Save a copy</Button>}
      {p.onDelete && <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={() => setConfirmDelete(true)} style={quiet}>Delete…</Button>}
    </>);
  } else {
    const open = p.onOpen ? (primary: boolean) => <Button colors={colors} variant={primary ? 'primary' : 'ghost'} size="large" flashSuccess={false} onClick={p.onOpen}>Open meeting</Button> : undefined;
    const retry = (primary: boolean) => p.onRetry && <Button colors={colors} variant={primary ? 'primary' : 'ghost'} size="large" flashSuccess={false} onClick={() => p.onRetry?.()}>Try again</Button>;
    actions = row(<>
      {p.status === 'failed' && <>{retry(true)}{open?.(false)}</>}
      {p.status === 'no-model' && <>
        {p.onChooseModel && <Button colors={colors} variant="primary" size="large" flashSuccess={false} onClick={p.onChooseModel}>Choose a model</Button>}
        {retry(false)}
      </>}
      {p.status === 'local-unreachable' && <>{retry(true)}{open?.(false)}</>}
      {p.status === 'slow' && <>
        {p.onCheckAgain && <Button colors={colors} variant="ghost" size="large" flashSuccess={false} onClick={() => p.onCheckAgain?.()}>Check again</Button>}
        {open?.(false)}
      </>}
      {p.status === 'unknown' && open?.(true)}
      {p.status === 'empty' && open?.(false)}
      {dismissOnly && null}
      <span style={{ flex: 1 }} />
      {dismiss}
    </>);
  }
  return (
    <>
      {titleRow}
      <div role={saveFailed ? 'alert' : 'status'} style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
        <div style={{ ...line, fontWeight: 600 }}>{copy.line}</div>
        <div style={line}>{copy.body}</div>
        {p.notice && <div style={small}>{p.notice}</div>}
      </div>
      {actions}
    </>
  );
}
