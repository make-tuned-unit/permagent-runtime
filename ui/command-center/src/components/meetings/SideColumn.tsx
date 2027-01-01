/**
 * The side column of the meeting page: To-dos and Follow-ups. Rows are the
 * owner's: a tick box is the owner's, and nothing here sends anything to an
 * agent. "Send to agent" is NOT rendered (§2.5: absent until node A1 exists).
 */
import type { ReactNode } from 'react';
import { Button } from '../common/Button';
import { font, space, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import type { MeetingCard, MeetingPersonRow } from '../../lib/api';
import { dueLabel } from './format';
import { TickBox } from './TickBox';

export function ColumnHeading({ children }: { children: ReactNode }) {
  const { colors } = useTheme();
  return <h3 style={{ ...type.heading, margin: 0, marginBottom: space.md, color: colors.text, whiteSpace: 'nowrap' }}>{children}</h3>;
}

export function TodoRow({ card, done, pending, error, onToggle, onOpen }: {
  card: MeetingCard;
  /** Why the last tick did not go through, shown beside the row. */
  error?: string;
  done: boolean;
  pending?: boolean;
  onToggle: (next: boolean) => void;
  onOpen: () => void;
}) {
  const { colors } = useTheme();
  // The service's words for the owner; no owner at all is the owner's own to-do.
  const owner = !card.ownerLabel && !card.ownerEntityUuid ? 'You' : card.ownerLabel || 'You';
  const current = !done && card.status === 'open' && !card.superseded && !card.archived &&
    !card.ownerEntityUuid && owner === 'You';
  const prep = current && card.ownerLabel === 'You' ? card.preparation : null;
  const prepared = prep && typeof prep.evidence === 'string' && prep.evidence.trim() &&
    Array.isArray(prep.steps) && prep.steps.length > 0 && prep.steps.length <= 3 &&
    prep.steps.every(line => typeof line === 'string' && line.trim());
  return (
    <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, padding: `${space.md}px 0`, borderTop: `1px solid ${colors.border}` }}>
      <span style={{ paddingTop: space.xxs }}><TickBox checked={done} pending={pending} onChange={onToggle} label={`Done: ${card.title}`} /></span>
      <div style={{ flex: 1, minWidth: 0 }}>
        <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={onOpen}
          style={{
            '--pa-btn-pad': '0', '--pa-btn-fg': done ? colors.textMuted : colors.text, justifyContent: 'flex-start', textAlign: 'left',
            height: 'auto', fontFamily: font.body, fontSize: textSize.body, lineHeight: 1.4, fontWeight: 400, textDecoration: done ? 'line-through' : 'none',
            whiteSpace: 'normal', minHeight: 0,
          } as React.CSSProperties}>
          {card.title}
        </Button>
        <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.xxs, display: 'flex', gap: space.md, flexWrap: 'wrap' }}>
          <span>{owner}</span><span>{dueLabel(card.due)}</span>
          {card.superseded && <span style={{ color: colors.textDim }}>Not in the latest notes</span>}
        </div>
        {prepared && prep && (
          <details style={{ color: colors.text, marginTop: space.sm, fontSize: textSize.body }}>
            <summary style={{ cursor: 'pointer', fontSize: textSize.caption, color: colors.accentText }}>
              {prep.steps.length === 1 ? 'Review 1 suggested step' : `Review ${prep.steps.length} suggested steps`}
            </summary>
            <div style={{ userSelect: 'text', overflowWrap: 'anywhere', lineHeight: 1.5 }}>
              <ol style={{ marginBlock: space.sm, paddingInlineStart: space.xl }}>
                {prep.steps.map((line, i) => <li key={i}><bdi>{line}</bdi></li>)}
              </ol>
              <blockquote style={{ margin: 0, borderInlineStart: `2px solid ${colors.border}`, paddingInlineStart: space.md, color: colors.textMuted, fontSize: textSize.small }}>
                <div style={{ fontSize: textSize.caption, marginBlockEnd: space.xxs }}>From the meeting</div>
                <bdi>“{prep.evidence}”</bdi>
              </blockquote>
            </div>
          </details>
        )}
        {card.draft && current && (
          <details style={{ color: colors.text, marginTop: space.sm, fontSize: textSize.body }}>
            <summary style={{ cursor: 'pointer', fontSize: textSize.caption, color: colors.textMuted }}>Review unsent draft</summary>
            <p dir="auto" style={{ margin: `${space.sm}px 0 0`, userSelect: 'text', overflowWrap: 'anywhere', lineHeight: 1.5 }}>
              {card.draft}
            </p>
          </details>
        )}
        {error && <div role="alert" style={{ fontSize: textSize.caption, color: colors.danger, marginTop: space.xxs }}>{error}</div>}
      </div>
    </div>
  );
}

export function FollowUpRow({ row, done, pending, error, onToggle, onOpenPerson }: {
  row: MeetingPersonRow;
  error?: string;
  done: boolean;
  pending?: boolean;
  onToggle: (next: boolean) => void;
  onOpenPerson: () => void;
}) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, padding: `${space.md}px 0`, borderTop: `1px solid ${colors.border}` }}>
      <span style={{ paddingTop: space.xxs }}><TickBox checked={done} pending={pending} onChange={onToggle} label={`Done: follow up with ${row.displayName}`} /></span>
      <div style={{ flex: 1, minWidth: 0 }}>
        <Button colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={onOpenPerson}
          style={{ '--pa-btn-pad': '0', '--pa-btn-fg': colors.text, '--pa-btn-weight': 600, justifyContent: 'flex-start', height: 'auto', minHeight: 0, fontSize: textSize.body, lineHeight: 1.4 } as React.CSSProperties}>
          {row.displayName}
        </Button>
        <div style={{ fontSize: textSize.body, lineHeight: 1.4, color: done ? colors.textMuted : colors.text, textDecoration: done ? 'line-through' : 'none' }}>{row.followUpNote}</div>
        <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.xxs }}>{dueLabel(row.followUpAt)}</div>
        {error && <div role="alert" style={{ fontSize: textSize.caption, color: colors.danger, marginTop: space.xxs }}>{error}</div>}
      </div>
    </div>
  );
}
