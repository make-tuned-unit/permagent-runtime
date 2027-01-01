import './settingsLayout.css';
import { Children, Fragment, isValidElement } from 'react';
import type { CSSProperties } from 'react';
import { font, radius, space, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { slabAttrs } from '../common/Slab';
import { TextArea, TextField } from '../common/Field';
import { ToggleLabelContext } from '../common/Toggle';

/**
 * The Settings visual language, in one file.
 *
 * Every pane is built from `H1`, `Section` and `Row`, so this is where the
 * calm Apple settings feel is either present or absent. It used to be absent
 * in a specific, nameable way: each `Section` was a bordered, filled CARD, and
 * every `Row` — including the first one in a group — drew a full-width rule
 * above itself, which put a hairline directly under the section title. That is
 * three pieces of decoration (card fill, card border, leading rule) doing the
 * job one piece of layout does, and WWDC25/356 is explicit about it:
 * *"Instead of relying on decoration, hierarchy should be expressed through
 * layout and grouping."*
 *
 * So the shape is Apple's grouped inset list:
 *   - a small section header OUTSIDE the group, inset to the row text;
 *   - one rounded group holding the rows;
 *   - inset separators BETWEEN rows only, never touching the rounded slab rim;
 *   - no `backdropFilter` anywhere in this file.
 *
 * All `.pa-set-*` layout rules live in static `settingsLayout.css` (imported
 * above), never injected via runtime `document.createElement('style')`, so
 * Tauri's CSP never blocks them in desktop builds.
 */

/**
 * The Settings select/input look. Lived in `SettingsView` until the Guard,
 * Watcher and Librarian panes moved out to Agents and needed the same
 * controls — one definition, so a relocated setting cannot look relocated.
 */
/**
 * Layout for a Settings `<Select>` (its `wrapperStyle`). C5: the look — 30px
 * box, 1px border, 6px corner, fill, type — is the Field primitive's now
 * (24px field, rim, hover rim, the global focus ring); this was
 * `selectStyle(colors)`, which carried all of it on a raw select element.
 * `min(…, 100%)`: a select never asks for more room than its row has. A bare
 * 240 pushed "Open on launch" past the card edge in a narrow column.
 */
export const SELECT_LAYOUT: CSSProperties = { minWidth: 'min(240px, 100%)', maxWidth: '100%' };

/** Whether an Ollama model is loaded, on disk, or absent. Shared by the Models
 *  pane's model table and the Librarian's schedule, wherever it lives. */
export function ModelStateBadge({ state }: { state: 'running' | 'installed' | 'missing' }) {
  const { colors } = useTheme();
  const styles: Record<string, { bg: string; text: string; label: string }> = {
    running: { bg: colors.cyanSoft, text: colors.cyan, label: 'Loaded' },
    installed: { bg: colors.fillSubtle, text: colors.textMuted, label: 'Installed' },
    missing: { bg: colors.fillSubtle, text: colors.danger, label: 'Not installed' },
  };
  const s = styles[state];
  return (
    <span style={{ fontSize: textSize.micro, fontWeight: 600, padding: `${space.xxs}px ${space.md}px`, borderRadius: radius.pill, background: s.bg, color: s.text }}>
      {s.label}
    </span>
  );
}

/** `H1` graduated to `components/common/H1.tsx` (#1177, #1185) — imported
 *  wherever the old settings pane title is still needed. */

/**
 * Give every direct child of a group the group's own padding.
 *
 * The group is edge-to-edge so that separators and hover fills run its full
 * width, which means the padding has to live on the rows. `Row` and `Block`
 * carry it; anything else a caller drops in — a paragraph, a button strip, a
 * grid of theme swatches — is wrapped in a `Block` so it cannot end up flush
 * against the border. Fragments are flattened first, because a fragment of
 * `Row`s is one of the commonest shapes here and wrapping it whole would pad
 * the rows twice.
 *
 * The alternative was making forty-odd call sites each say `<Block>`, and
 * being one `<Block>` short is invisible until someone looks at that pane.
 */
function padGroupChildren(children: React.ReactNode): React.ReactNode {
  return Children.map(children, child => {
    if (child == null || typeof child === 'boolean') return child;
    if (isValidElement(child)) {
      if (child.type === Fragment) {
        return padGroupChildren((child.props as { children?: React.ReactNode }).children);
      }
      if (child.type === Row || child.type === Block) return child;
    }
    return <Block>{child}</Block>;
  });
}

/**
 * A grouped inset list: header above, opaque group below.
 *
 * `sub` is the group's description and stays with the header rather than
 * moving into a footer, because several of these say something you need before
 * you touch the control ("Set both boxes together, or neither").
 */
export function Section({ title, sub, children }: { title: string; sub?: string; children: React.ReactNode }) {
  const { colors } = useTheme();
  return (
    <div style={{ marginBottom: space.huge }}>
      <div style={{ ...type.label, color: colors.textDim, padding: `0 ${space.xl}px ${space.md}px` }}>{title}</div>
      {sub && (
        <div style={{
          fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.5,
          padding: `0 ${space.xl}px ${space.lg}px`, maxWidth: 620,
        }}>{sub}</div>
      )}
      <div
        className="pa-set-group"
        {...slabAttrs}
        style={{
          '--pa-set-sep': colors.border,
          borderRadius: radius.lg,
          background: colors.surface,
          border: `1px solid ${colors.border}`,
          overflow: 'hidden',
        } as CSSProperties}
      >
        {padGroupChildren(children)}
      </div>
    </div>
  );
}

/**
 * One row of a group.
 *
 * `onClick` makes the whole row the target, and only then does it get the
 * pointer ladder — a hover fill on a row that cannot be pressed is a lie about
 * what is clickable, and Mac users read a hover highlight as "this is a
 * button". Rows that merely HOLD a control leave the feedback to the control.
 */
export function Row({ label, hint, children, onClick, dim }: {
  label: string; hint?: string; children?: React.ReactNode; onClick?: () => void;
  /** Fades the row for something never seen / not yet real — R3: honest, not
   *  hidden. A never-paired device or an inert integration is still LISTED,
   *  just visually secondary to the rows that are actually happening. */
  dim?: boolean;
}) {
  const { colors } = useTheme();
  return (
    <div
      className={onClick ? 'pa-set-row pa-set-row-tap' : 'pa-set-row'}
      onClick={onClick}
      role={onClick ? 'button' : undefined}
      tabIndex={onClick ? 0 : undefined}
      onKeyDown={onClick ? e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onClick(); } } : undefined}
      style={{
        padding: `${space.xl}px ${space.xxl}px`,
        opacity: dim ? 0.6 : 1,
        '--pa-set-hover': colors.fillHover,
        '--pa-set-active': colors.fillActive,
        '--pa-set-dur': '160ms',
        '--pa-set-ease': 'var(--pa-ease-smooth, cubic-bezier(0.22, 1, 0.36, 1))',
      } as CSSProperties}
    >
      <div className="pa-set-row-label">
        <div style={{ fontSize: textSize.small, fontWeight: 500, color: colors.text }}>{label}</div>
        {hint && <div style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.xs, lineHeight: 1.45 }}>{hint}</div>}
      </div>
      <div className="pa-set-row-control">
        <ToggleLabelContext.Provider value={label}>{children}</ToggleLabelContext.Provider>
      </div>
    </div>
  );
}

/** Free-form content inside a group — prose, a button strip, a table. Carries
 *  the group's own padding so a caller never has to guess it. */
export function Block({ children }: { children: React.ReactNode }) {
  return <div style={{ padding: `${space.xl}px ${space.xxl}px` }}>{children}</div>;
}

/**
 * The Settings text field, on the Field primitive (C5): the 24px field (a
 * textarea grows from 80px and resizes vertically), rim, hover rim,
 * disabled, and the global focus ring — it suppressed its ring inline and
 * drew a 1px border on a hand-set box. `mono` keeps the monospaced face for
 * keys and references; size and colour are the field's.
 */
export function TextInput({ value, onChange, placeholder, mono, multi, disabled = false }: {
  value: string; onChange?: (v: string) => void; placeholder?: string; mono?: boolean; multi?: boolean; disabled?: boolean;
}) {
  const layout: CSSProperties = { width: '100%', fontFamily: mono ? font.mono : font.body };
  return multi ? (
    <TextArea value={value} placeholder={placeholder} disabled={disabled}
      onChange={e => onChange?.(e.target.value)} style={{ ...layout, minHeight: 80 }} />
  ) : (
    <TextField value={value} placeholder={placeholder} disabled={disabled}
      onChange={e => onChange?.(e.target.value)} style={layout} />
  );
}

/* The resting look is unchanged — padding, pill radius, type and the on/off
   palette all ride across as `--pa-btn-*` declarations. What is new is that
   pressing a chip now looks different from not pressing one: an inline `style`
   object could express neither :hover nor :active, so a filter chip gave no
   acknowledgement at all until the list underneath it changed. */
export function Chip({ on, onClick, children }: { on: boolean; onClick?: () => void; children: React.ReactNode }) {
  const { colors } = useTheme();
  return (
    <Button size="regular"
      colors={colors}
      variant={on ? 'ghostOn' : 'ghost'}
      onClick={onClick}
      style={{
        '--pa-btn-bg': on ? colors.cyanSoft : 'transparent',
        '--pa-btn-fg': on ? colors.accentText : colors.textMuted,
        '--pa-btn-border': on ? colors.borderHi : colors.border,
        '--pa-btn-bg-hover': on ? colors.cyanSoft : colors.fillHover,
        '--pa-btn-fg-hover': on ? colors.accentText : colors.text,
        '--pa-btn-border-hover': on ? colors.cyan : colors.borderHi,
        '--pa-btn-radius': `${radius.pill}px`,
        '--pa-btn-weight': 500,
        fontFamily: font.body,
      } as CSSProperties}
    >
      {children}
    </Button>
  );
}

/* Toggle moved to `components/common/Toggle.tsx`. It was the only atom here
   with a server round trip behind it, and having no busy phase and no failure
   path it made six call sites hand-roll their own optimistic flip and revert.
   The primitive owns that contract now; import it from common. */

export function Slider({ value, onChange, min = 0, max = 100, suffix, disabled = false }: {
  value: number; onChange?: (v: number) => void; min?: number; max?: number; suffix?: string; disabled?: boolean;
}) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: space.xl }}>
      <input type="range" min={min} max={max} value={value} disabled={disabled}
        onChange={e => onChange?.(Number(e.target.value))}
        style={{ flex: 1, accentColor: colors.cyan, cursor: disabled ? 'not-allowed' : 'pointer', opacity: disabled ? 0.55 : 1 }} />
      <span style={{ fontFamily: font.mono, fontSize: textSize.caption, color: colors.textMuted, minWidth: 50, textAlign: 'right' }}>{value}{suffix}</span>
    </div>
  );
}

export function Kbd({ children }: { children: React.ReactNode }) {
  const { colors } = useTheme();
  return (
    <span style={{
      display: 'inline-block', padding: `${space.xxs}px ${space.sm}px`,
      fontFamily: font.mono, fontSize: textSize.micro, color: colors.text,
      background: colors.fillSubtle,
      border: `1px solid ${colors.border}`,
      borderRadius: radius.xs, minWidth: 22, textAlign: 'center',
    }}>{children}</span>
  );
}

// `Card`, `SectionLabel` and `StatRow` graduated to `components/common/Card.tsx`
// (#1177, #1185) — `history/SpendPanel` needed them from outside `settings/`.

export function SaveButton({ onClick, disabled, saving }: {
  onClick: () => void; disabled: boolean; saving: boolean;
}) {
  const { colors } = useTheme();
  return (
    // `saving` is the caller's own in-flight flag and the work runs off in the
    // caller's handler, so it arrives as `pending` (the form-submit shape): the
    // button reads as busy rather than merely unavailable while it writes, and
    // the pending floor keeps a 30ms save from flashing past unreadably.
    <Button size="large"
      colors={colors}
      variant="primary"
      onClick={onClick}
      disabled={disabled}
      pending={saving}
      // An ordinary "nothing to save yet" disabled state, not a dead preview
      // control — the settings-surface fitness scan (settingsPalette /
      // SettingsView.preview-controls.test.tsx) only allows a disabled
      // control that says why, so every `SaveButton` caller gets that for
      // free instead of re-deriving it per panel.
      data-disabled-reason={disabled ? (saving ? 'saving' : 'no changes to save') : undefined}
      style={{
        '--pa-btn-bg': disabled ? colors.cyanSoft : colors.cyan,
        // `textOnCyan`, not `textOnAccent`: the fill here is flat `colors.cyan`,
        // and the token's own rule is that white on flat cyan fails contrast
        // (and inverts to near-white on the silver theme). This is the same
        // colour `variant="primary"` already sets — the override was undoing it.
        '--pa-btn-fg': disabled ? colors.textDim : colors.textOnCyan,
        '--pa-btn-bg-hover': disabled ? colors.cyanSoft : colors.cyan,
        '--pa-btn-bg-active': disabled ? colors.cyanSoft : colors.cyan,
        fontFamily: font.body,
      } as CSSProperties}
    >
      {saving ? 'Saving...' : 'Save'}
    </Button>
  );
}

/**
 * Technical detail behind a disclosure (R3, UX_STANDARD.md).
 *
 * Several Section `sub` paragraphs used to be the whole explanation — crate
 * names, socket requirements, scanner internals — in the ONE line every
 * visitor reads before deciding whether the section is theirs. A plain-language
 * `sub` on the caller stays the default; this holds what a curious operator
 * (not everyone) needs. Native `<details>`/`<summary>`: free keyboard support
 * (Enter/Space toggle, Tab reaches it) and a platform disclosure triangle
 * rather than a hand-rolled chevron plus ARIA.
 */
export function Details({ summary, children }: { summary: string; children: React.ReactNode }) {
  const { colors } = useTheme();
  return (
    <details className="pa-set-details">
      <summary
        style={{
          cursor: 'pointer', fontSize: textSize.micro, color: colors.textMuted,
          fontFamily: font.body, userSelect: 'none',
        }}
      >
        {summary}
      </summary>
      <div style={{ marginTop: space.sm, fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.55 }}>
        {children}
      </div>
    </details>
  );
}
