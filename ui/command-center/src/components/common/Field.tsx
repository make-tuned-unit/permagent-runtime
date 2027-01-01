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
 *   - height from `metrics.field` — regular 24 (13px), small 22 (11px);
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

import { forwardRef, useId } from 'react';
import type {
  CSSProperties, HTMLAttributes, InputHTMLAttributes, ReactNode, SelectHTMLAttributes, TextareaHTMLAttributes,
} from 'react';
import { FiAlertCircle, FiChevronDown, FiSearch } from 'react-icons/fi';

import { alpha, font, icon, metrics, space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export type FieldSize = 'small' | 'regular';

/** The per-instance colours and geometry `.pa-field` reads. */
export function fieldVars(colors: ThemeColors, size: FieldSize = 'regular'): CSSProperties {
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
    '--pa-field-rim-ic': alpha(colors.text, 0.6),
  } as CSSProperties;
}

/** Label / description / error, wired to the control (R1-M3). */
export interface FieldLabels {
  /** Visible label, bound with htmlFor/id. */
  label?: ReactNode;
  /** Help text under the control, bound with aria-describedby. */
  description?: ReactNode;
  /** Error message: sets aria-invalid, joins aria-describedby, and is shown
   *  with a glyph and text — never by the rim colour alone. */
  error?: ReactNode;
}

/** Ids and the describedby string for a field's label/description/error. */
function useFieldIds(id: string | undefined, labels: FieldLabels, describedBy?: string) {
  const auto = useId();
  const controlId = id ?? auto;
  const descId = labels.description ? `${controlId}-desc` : undefined;
  const errId = labels.error ? `${controlId}-err` : undefined;
  const ids = [describedBy, descId, errId].filter(Boolean).join(' ') || undefined;
  // R2-M5: the control carries an id only when the caller gave one or a
  // label / description / error needs to point at it — an unused useId()
  // value churned DOM snapshots on unrelated changes and test order.
  const renderedId = id ?? (labels.label || labels.description || labels.error ? auto : undefined);
  return { controlId, renderedId, descId, errId, describedBy: ids };
}

/** The label above and description/error below a control, when given. */
function FieldFrame({ labels, ids, children }: {
  labels: FieldLabels; ids: ReturnType<typeof useFieldIds>; children: ReactNode;
}) {
  const { colors } = useTheme();
  if (!labels.label && !labels.description && !labels.error) return <>{children}</>;
  return (
    <span style={{ display: 'inline-flex', flexDirection: 'column', gap: space.xs, minWidth: 0 }}>
      {labels.label && (
        <label htmlFor={ids.controlId} style={{ fontFamily: font.body, fontSize: textSize.small, fontWeight: 600, color: colors.text }}>
          {labels.label}
        </label>
      )}
      {children}
      {labels.description && (
        <span id={ids.descId} style={{ fontSize: textSize.caption, color: colors.textMuted }}>{labels.description}</span>
      )}
      {labels.error && (
        <span id={ids.errId} style={{ display: 'inline-flex', alignItems: 'center', gap: space.xs, fontSize: textSize.caption, color: colors.danger }}>
          <FiAlertCircle aria-hidden="true" size={icon.sm - 2} />
          {labels.error}
        </span>
      )}
    </span>
  );
}

interface FieldExtras {
  size?: FieldSize;
  /** Error state: `aria-invalid`, drawn as a danger rim. */
  invalid?: boolean;
  /** Content before / after the text, inside the field (a glyph, a unit). */
  prefix?: ReactNode;
  suffix?: ReactNode;
}

export type TextFieldProps = Omit<InputHTMLAttributes<HTMLInputElement>, 'size' | 'prefix'> & FieldExtras & FieldLabels;

export const TextField = forwardRef<HTMLInputElement, TextFieldProps>(function TextField(
  { size = 'regular', invalid: invalidProp, prefix, suffix, className, style, disabled, label, description, error, id, ...rest },
  ref,
) {
  const { colors } = useTheme();
  const vars = fieldVars(colors, size);
  const labels = { label, description, error };
  const ids = useFieldIds(id, labels, rest['aria-describedby']);
  const invalid = invalidProp || Boolean(error);
  if (prefix == null && suffix == null) {
    return (
      <FieldFrame labels={labels} ids={ids}>
        <input
          {...rest}
          id={ids.renderedId}
          ref={ref}
          disabled={disabled}
          aria-invalid={invalid || undefined}
          aria-describedby={ids.describedBy}
          className={['pa-field', className].filter(Boolean).join(' ')}
          style={{ ...vars, ...style }}
        />
      </FieldFrame>
    );
  }
  return (
    <FieldFrame labels={labels} ids={ids}>
    <span
      className="pa-field--group"
      data-invalid={invalid ? 'true' : undefined}
      data-disabled={disabled ? 'true' : undefined}
      style={{ ...vars, ...style }}
    >
      {prefix != null && <span className="pa-field__affix" aria-hidden="true">{prefix}</span>}
      <input
        {...rest}
        id={ids.renderedId}
        ref={ref}
        disabled={disabled}
        aria-invalid={invalid || undefined}
        aria-describedby={ids.describedBy}
        className={['pa-field__input', className].filter(Boolean).join(' ')}
      />
      {suffix != null && <span className="pa-field__affix">{suffix}</span>}
    </span>
    </FieldFrame>
  );
});

/** A search box: the search glyph inside a TextField, `type="search"`. */
export const SearchField = forwardRef<HTMLInputElement, Omit<TextFieldProps, 'type'>>(function SearchField(
  { size = 'regular', ...rest },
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

/** Native local-file picker using the same label, focus, and disabled field contract. */
export type FilePickerInputProps = Omit<TextFieldProps, 'type' | 'multiple'>;

export const FilePickerInput = forwardRef<HTMLInputElement, FilePickerInputProps>(function FilePickerInput(
  props,
  ref,
) {
  return <TextField {...props} ref={ref} type="file" />;
});

export type TextAreaProps = TextareaHTMLAttributes<HTMLTextAreaElement> & Pick<FieldExtras, 'invalid' | 'size'> & FieldLabels & {
  /** Inside a FieldGroup the group supplies the rim, focus and field tokens. */
  grouped?: boolean;
};

export const TextArea = forwardRef<HTMLTextAreaElement, TextAreaProps>(function TextArea(
  { size = 'regular', grouped = false, invalid, className, style, label, description, error, id, ...rest },
  ref,
) {
  const { colors } = useTheme();
  const labels = { label, description, error };
  const ids = useFieldIds(id, labels, rest['aria-describedby']);
  return (
    <FieldFrame labels={labels} ids={ids}>
      <textarea
        {...rest}
        id={ids.renderedId}
        ref={ref}
        aria-invalid={invalid || Boolean(error) || undefined}
        aria-describedby={ids.describedBy}
        className={[grouped ? 'pa-field__input' : 'pa-field', className].filter(Boolean).join(' ')}
        style={grouped ? style : { ...fieldVars(colors, size), ...style }}
      />
    </FieldFrame>
  );
});

export type SelectProps = Omit<SelectHTMLAttributes<HTMLSelectElement>, 'size'> & Pick<FieldExtras, 'invalid' | 'size'> & {
  /** Layout for the wrapper that holds the select and its chevron — `style`
   *  goes on the <select> itself, so a select that must fill its row (C5:
   *  `{ display: 'flex', width: '100%' }`) or flex in it says so here. */
  wrapperStyle?: CSSProperties;
};

/** A native `<select>` in the field recipe, with a token chevron instead of
 *  the platform arrow (the old ones were an SVG data URI in `%23888`). */
export const Select = forwardRef<HTMLSelectElement, SelectProps>(function Select(
  { size = 'regular', invalid, className, style, wrapperStyle, children, ...rest },
  ref,
) {
  const { colors } = useTheme();
  return (
    <span style={{ position: 'relative', display: 'inline-flex', minWidth: 0, ...wrapperStyle }}>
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

export interface FieldGroupProps extends HTMLAttributes<HTMLElement> {
  size?: FieldSize;
  invalid?: boolean;
  disabled?: boolean;
  /** `form` when the group IS the composer's form (Enter submits it). */
  as?: 'div' | 'form';
}

/**
 * A multi-line field that holds its own controls — a composer (C2): the
 * field recipe (fill, 0.5px rim, hover rim, invalid rim, Increase Contrast
 * rim) around a `<TextArea grouped />` and its
 * buttons, growing with its content. The GROUP draws the focus ring
 * (:focus-within), so the textarea's own ring is made transparent by the
 * recipe — the replacement for the inline outline suppression composers used
 * to write, which left them with no ring at all. The textarea keeps its own
 * auto-grow (an inline height wins over the recipe's `height: auto`).
 */
export function FieldGroup({ size = 'regular', invalid, disabled, as: Tag = 'div', className, style, children, ...rest }: FieldGroupProps) {
  const { colors } = useTheme();
  return (
    <Tag
      {...rest}
      className={['pa-field--group', 'pa-field--multiline', className].filter(Boolean).join(' ')}
      data-invalid={invalid ? 'true' : undefined}
      data-disabled={disabled ? 'true' : undefined}
      style={{ ...fieldVars(colors, size), ...style }}
    >
      {children}
    </Tag>
  );
}
