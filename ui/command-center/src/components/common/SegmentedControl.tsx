/**
 * Segmented — the segmented control as a component (Liquid Glass phase 2,
 * step B5).
 *
 * `segmentedTab()` (./segmented.ts) gave every tab the same look but left the
 * behaviour to each caller: no roving focus, no arrow keys, an inline
 * outline override that removed the focus ring, and a selection that
 * swapped instantly. This is the spec's control (§6.6, §6.13):
 *
 *   - equal segments on a grid, one SELECTION INDICATOR that slides between
 *     them with `transform` on the smooth spring (spec §4.2: "Selection …
 *     transform of a single indicator, --spring-smooth") — never a layout
 *     property, and collapsed by Reduce Motion like everything else;
 *   - `role="tablist"` + `role="tab"` (view switching) or
 *     `role="radiogroup"` + `role="radio"` (a value), with roving tabindex,
 *     ←/→ and Home/End; selection follows focus (spec §6.13);
 *   - the strip is `shape.control` with a 2px inset, so each segment's
 *     corner is concentric: 8 − 2 = 6;
 *   - hover, press (the global role press), focus ring (global, no inline
 *     outline), selected (accent wash, `accentText`, weight 600) and
 *     disabled per item.
 */

import { useCallback, useRef } from 'react';
import type { CSSProperties, KeyboardEvent, ReactNode } from 'react';

import { concentric, control, font, space, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export interface SegmentedItem<K extends string> {
  key: K;
  label: ReactNode;
  disabled?: boolean;
  /** Element id / the panel it controls, for tablists. */
  id?: string;
  controls?: string;
  testId?: string;
}

export interface SegmentedProps<K extends string> {
  items: readonly SegmentedItem<K>[];
  value: K;
  onChange: (key: K) => void;
  /** Accessible name of the group. */
  label: string;
  /** `tabs` switches views (tablist); `value` picks a value (radiogroup). */
  kind?: 'tabs' | 'value';
  size?: 'small' | 'regular';
  style?: CSSProperties;
}

/** The strip's inset, and therefore the segment corner (concentric). */
export const SEGMENT_INSET = space.xxs;

export function Segmented<K extends string>({
  items, value, onChange, label, kind = 'tabs', size = 'regular', style,
}: SegmentedProps<K>) {
  const { colors } = useTheme();
  const refs = useRef<(HTMLButtonElement | null)[]>([]);
  const n = items.length;
  const sel = Math.max(0, items.findIndex(i => i.key === value));
  const itemRole = kind === 'tabs' ? 'tab' : 'radio';
  const c = control[size];
  // M1: the strip IS the control height (24 / 20); the segments sit inside the
  // inset and the 1px border, and their corner is concentric with both:
  // 8 − (2 + 1) = 5.
  const segR = concentric(c.radius, SEGMENT_INSET + 1);
  // M6: a segment is never under 20px (the small control's own height), so
  // with its 3px hit extension to the strip's edges it is a 24px+ target. At
  // regular that is the measured 18 + 6 = 24 (strip 24, unchanged); at small
  // the strip grows to fit (20 + 6 = 26, was 20 with 14px segments).
  const segH = Math.max(c.height - 2 * SEGMENT_INSET - 2, control.small.height);
  const stripH = segH + 2 * SEGMENT_INSET + 2;

  const move = useCallback((from: number, step: number | 'home' | 'end') => {
    const enabled = items.map((it, i) => (it.disabled ? -1 : i)).filter(i => i >= 0);
    if (enabled.length === 0) return;
    let next: number;
    if (step === 'home') next = enabled[0];
    else if (step === 'end') next = enabled[enabled.length - 1];
    else {
      const pos = enabled.indexOf(from);
      next = enabled[(pos + step + enabled.length) % enabled.length];
    }
    refs.current[next]?.focus();
    onChange(items[next].key);
  }, [items, onChange]);

  const onKeyDown = (i: number) => (e: KeyboardEvent<HTMLButtonElement>) => {
    const step = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1
      : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1
        : e.key === 'Home' ? 'home' : e.key === 'End' ? 'end' : null;
    if (step === null) return;
    e.preventDefault();
    move(i, step);
  };

  return (
    <div
      role={kind === 'tabs' ? 'tablist' : 'radiogroup'}
      aria-label={label}
      data-segmented=""
      style={{
        position: 'relative',
        display: 'grid',
        gridTemplateColumns: `repeat(${n}, 1fr)`,
        height: stripH,
        padding: SEGMENT_INSET,
        // A5: segments' hit areas reach exactly this far (the strip's own inset
        // plus the segment's 1px border) and no further.
        ...({ '--pa-seg-reach': `${SEGMENT_INSET + 1}px` } as CSSProperties),
        borderRadius: c.radius,
        background: colors.bgDeeper,
        border: `1px solid ${colors.border}`,
        isolation: 'isolate',
        boxSizing: 'border-box',
        ...style,
      }}
    >
      {/* The one moving part: transform only, so it composites. */}
      <span
        aria-hidden="true"
        data-segmented-thumb=""
        style={{
          position: 'absolute', zIndex: -1,
          top: SEGMENT_INSET, bottom: SEGMENT_INSET, left: SEGMENT_INSET,
          width: `calc((100% - ${2 * SEGMENT_INSET}px) / ${n})`,
          borderRadius: segR,
          // R1-H2: a raised neutral thumb (spec §6.6), not an accent wash —
          // the selected label sits on it in `text`.
          background: colors.selectionThumb,
          boxShadow: colors.cardShadow,
          transform: `translateX(${sel * 100}%)`,
          transition: transition('selection', 'transform'),
        }}
      />
      {items.map((it, i) => {
        const on = i === sel;
        return (
          <button
            key={it.key}
            ref={el => { refs.current[i] = el; }}
            type="button"
            role={itemRole}
            id={it.id}
            aria-controls={it.controls}
            aria-selected={kind === 'tabs' ? on : undefined}
            aria-checked={kind === 'value' ? on : undefined}
            tabIndex={on ? 0 : -1}
            disabled={it.disabled}
            data-testid={it.testId}
            className="pa-btn pa-seg"
            onClick={() => onChange(it.key)}
            onKeyDown={onKeyDown(i)}
            style={{
              '--pa-btn-bg': 'transparent',
              '--pa-btn-bg-hover': on ? 'transparent' : colors.fillHover,
              '--pa-btn-bg-active': on ? 'transparent' : colors.fillActive,
              '--pa-btn-fg': on ? colors.text : colors.textMuted,
              '--pa-btn-fg-hover': colors.text,
              '--pa-btn-border': 'transparent',
              '--pa-btn-border-hover': 'transparent',
              '--pa-btn-pad': `0 ${space.xl}px`,
              '--pa-btn-radius': `${segR}px`,
              '--pa-btn-weight': on ? 600 : 500,
              height: segH,
              fontSize: c.fontSize,
              fontFamily: font.body,
              minWidth: 0,
              whiteSpace: 'nowrap',
            } as CSSProperties}
          >
            {it.label}
          </button>
        );
      })}
    </div>
  );
}
