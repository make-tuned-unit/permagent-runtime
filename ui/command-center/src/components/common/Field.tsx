/**
 * Field — text, search, multi-line and select inputs (Liquid Glass phase 2,
 * step B4).
 *
 * There was no field primitive: 197 `<input|textarea|select>` in 70 files and
 * nine hand-rolled recipes that disagreed on corner (6 vs 8), fill
 * (`inputBg`, `fillSubtle`, white-alpha), size (12/13/14px) and padding
 * (6x8 … 10x12), most of them tracking focus in JS state and suppressing
 * the outline inline, which killed the keyboard ring. This is the spec's
 * field (§6.7) in one place:
 *
 *   - height from `metrics.field` — medium 24 (13px), small 22 (11px);
 *   - the field corner (`shape.field`, 6) and a 0.5px rim, not a border;
 *   - hover, focus, invalid (`aria-invalid`) and disabled in CSS
 *     (`.pa-field` in index.css), with colours fed per instance as custom
 *     properties so the theme and Increase Contrast reach them;
 *   - the global focus ring, hard against the edge; with a `prefix`/`suffix`
 *     the group draws it via :focus-within.
 *
 * Placeholder ink is `textMuted` (AA on the field fill) rather than a
 * fainter grey — the spec darkens Apple's own placeholderTextColor for the
 * same reason (§2.6 note, §8 item 2).
 */

import { forwardRef } from 'react';
import type {
  CSSProperties, InputHTMLAttributes, ReactNode, SelectHTMLAttributes, TextareaHTMLAttributes,
} from 'react';
import { FiChevronDown, FiSearch } from 'react-icons/fi';

import { alpha, icon, metrics, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export type FieldSize = 'small' | 'medium';

/** The per-instance colours and geometry `.pa-field` reads. */
export function fieldVars(colors: ThemeColors, size: FieldSize = 'medium'): CSSProperties {
  return {
    '--pa-field-h': `${metrics.field[size]}px`,
    '--pa-field-font': `${size === 'small' ? textSize.micro : textSize.small}px`,
    '--pa-field-bg': colors.inputBg,
    '--pa-field-fg': colors.text,
    // The spec's field rim (§6.1: label colour at 16%). `colors.border` was
    // too faint: on the dark themes inputBg equals `surface`, so on a card
    // the field had no visible edge at all.
    '--pa-field-rim': alpha(colors.text, 0.16),
    '--pa-field-rim-hover': colors.borderHi,
    '--pa-field-invalid': colors.danger,
    '--pa-field-placeholder': colors.textMuted,
  } as CSSProperties;
}

interface FieldExtras {
  size?: FieldSize;
  /** Error state: `aria-invalid`, drawn as a danger rim. */
  invalid?: boolean;
  /** Content before / after the text, inside the field (a glyph, a unit). */
  prefix?: ReactNode;
  suffix?: ReactNode;
}

export type TextFieldProps = Omit<InputHTMLAttributes<HTMLInputElement>, 'size' | 'prefix'> & FieldExtras;

export const TextField = forwardRef<HTMLInputElement, TextFieldProps>(function TextField(
  { size = 'medium', invalid, prefix, suffix, className, style, disabled, ...rest },
  ref,
) {
  const { colors } = useTheme();
  const vars = fieldVars(colors, size);
  if (prefix == null && suffix == null) {
    return (
      <input
        {...rest}
        ref={ref}
        disabled={disabled}
        aria-invalid={invalid || undefined}
        className={['pa-field', className].filter(Boolean).join(' ')}
        style={{ ...vars, ...style }}
      />
    );
  }
  return (
    <span
      className="pa-field--group"
      data-invalid={invalid ? 'true' : undefined}
      data-disabled={disabled ? 'true' : undefined}
      style={{ ...vars, ...style }}
    >
      {prefix != null && <span className="pa-field__affix" aria-hidden="true">{prefix}</span>}
      <input
        {...rest}
        ref={ref}
        disabled={disabled}
        aria-invalid={invalid || undefined}
        className={['pa-field__input', className].filter(Boolean).join(' ')}
      />
      {suffix != null && <span className="pa-field__affix">{suffix}</span>}
    </span>
  );
});

/** A search box: the search glyph inside a TextField, `type="search"`. */
export const SearchField = forwardRef<HTMLInputElement, Omit<TextFieldProps, 'type'>>(function SearchField(
  { size = 'medium', ...rest },
  ref,
) {
  return (
    <TextField
      {...rest}
      ref={ref}
      size={size}
      type="search"
      prefix={<FiSearch size={size === 'small' ? icon.sm - 2 : icon.sm} />}
    />
  );
});

export type TextAreaProps = TextareaHTMLAttributes<HTMLTextAreaElement> & Pick<FieldExtras, 'invalid' | 'size'>;

export const TextArea = forwardRef<HTMLTextAreaElement, TextAreaProps>(function TextArea(
  { size = 'medium', invalid, className, style, ...rest },
  ref,
) {
  const { colors } = useTheme();
  return (
    <textarea
      {...rest}
      ref={ref}
      aria-invalid={invalid || undefined}
      className={['pa-field', className].filter(Boolean).join(' ')}
      style={{ ...fieldVars(colors, size), ...style }}
    />
  );
});

export type SelectProps = Omit<SelectHTMLAttributes<HTMLSelectElement>, 'size'> & Pick<FieldExtras, 'invalid' | 'size'>;

/** A native `<select>` in the field recipe, with a token chevron instead of
 *  the platform arrow (the old ones were an SVG data URI in `%23888`). */
export const Select = forwardRef<HTMLSelectElement, SelectProps>(function Select(
  { size = 'medium', invalid, className, style, children, ...rest },
  ref,
) {
  const { colors } = useTheme();
  return (
    <span style={{ position: 'relative', display: 'inline-flex', minWidth: 0 }}>
      <select
        {...rest}
        ref={ref}
        aria-invalid={invalid || undefined}
        className={['pa-field', 'pa-field--select', className].filter(Boolean).join(' ')}
        style={{ ...fieldVars(colors, size), width: '100%', ...style }}
      >
        {children}
      </select>
      <span className="pa-field__chevron" aria-hidden="true"
        style={{ '--pa-field-placeholder': colors.textMuted } as CSSProperties}>
        <FiChevronDown size={icon.sm - 2} />
      </span>
    </span>
  );
});
