/**
 * PersonChip — the three things a name on a meeting can be, told apart by
 * shape before colour (spec §4d):
 *   linked     filled pill with the person's initials: the notes are on their page
 *   suggested  dashed outline with a question and a one-tap "Yes": not linked yet
 *   typed      plain outline, muted, no initials: a name only
 * `onRemove` adds the ×, used in Start and the live panel. Props only.
 */
import type { CSSProperties } from 'react';
import { FiX } from 'react-icons/fi';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { Tooltip } from '../common/Tooltip';

export interface PersonChipProps {
  kind: 'linked' | 'suggested' | 'typed';
  name: string;
  suggestion?: { name: string; detail?: string };
  onOpen?: () => void;
  onConfirm?: () => void;
  onDismissSuggestion?: () => void;
  onRemove?: () => void;
  /** Accessible name of the remove button (defaults to "Remove {name}"). */
  removeLabel?: string;
  /** The email, as a tooltip: two people with one name differ only by this. */
  detail?: string;
  size?: 'regular' | 'small';
}

export function initialsOf(name: string): string {
  return name.split(/\s+/).filter(Boolean).map(p => p[0]).slice(0, 2).join('').toUpperCase();
}

export function PersonChip({ kind, name, suggestion, onOpen, onConfirm, onDismissSuggestion, onRemove, removeLabel, detail, size = 'regular' }: PersonChipProps) {
  const { colors } = useTheme();
  const height = size === 'small' ? 20 : 24;
  const base: CSSProperties = {
    display: 'inline-flex', alignItems: 'center', gap: space.sm, height, boxSizing: 'border-box', maxWidth: '100%',
    borderRadius: radius.pill, fontSize: textSize.caption, fontFamily: font.body, whiteSpace: 'nowrap',
  };
  const remove = onRemove && (
    <IconButton colors={colors} size="small" label={removeLabel ?? `Remove ${name}`} onClick={onRemove}><FiX size={12} /></IconButton>
  );
  const nameEl = <span style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis' }}>{name}</span>;
  if (kind === 'suggested') {
    const who = suggestion?.name ?? name;
    return (
      <span role="group" aria-label={`${name}, not linked`} style={{ ...base, padding: `0 ${space.xs}px 0 ${space.lg}px`, border: `1px dashed ${colors.textDim}`, color: colors.text }}>
        {nameEl}
        <span style={{ color: colors.textMuted }}>Is this {who}?</span>
        <Button colors={colors} size="small" variant="ghostOn" onClick={onConfirm} aria-label={`Yes, ${name} is ${who}`}>Yes</Button>
        <IconButton colors={colors} size="small" label={`No, ${name} is not ${who}`} onClick={onDismissSuggestion}><FiX size={12} /></IconButton>
      </span>
    );
  }
  const linked = kind === 'linked';
  const style: CSSProperties = linked
    ? { ...base, padding: `0 ${onRemove ? space.xs : space.lg}px 0 ${space.xs}px`, background: colors.fillHover, border: `1px solid ${colors.border}`, color: colors.text }
    : { ...base, padding: `0 ${onRemove ? space.xs : space.lg}px 0 ${space.lg}px`, border: `1px solid ${colors.border}`, color: colors.textMuted };
  const label = linked ? `${name}, in your contacts` : `${name}, typed in, not in your contacts`;
  const disc = linked && (
    <span aria-hidden style={{
      width: 18, height: 18, borderRadius: radius.pill, flexShrink: 0, background: colors.cyanSoft, color: colors.accentText,
      fontSize: textSize.micro, fontWeight: 600, display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
    }}>{initialsOf(name)}</span>
  );
  const chip = (
    <span style={style}>
      {onOpen ? (
        <Button colors={colors} variant="bare" size="small" onClick={onOpen} aria-label={`${label}. Open their page`}
          style={{ '--pa-btn-fg': 'inherit', '--pa-btn-pad': `0px`, gap: space.sm, minWidth: 0 } as CSSProperties}>{disc}{nameEl}</Button>
      ) : (
        <span role="group" aria-label={label} style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm, minWidth: 0 }}>{disc}{nameEl}</span>
      )}
      {remove}
    </span>
  );
  // The email as a Tooltip (never a native title): two people with one name differ only by it.
  return detail ? <Tooltip content={detail}>{chip}</Tooltip> : chip;
}
