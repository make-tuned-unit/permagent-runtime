import { useId, useRef, useState, type CSSProperties } from 'react';
import { FiArrowUpRight, FiInfo } from 'react-icons/fi';
import type { ProbedMemoryRef, RecalledMemoryRef } from '../../lib/store';
import { useCommandCenter } from '../../lib/store';
import type { BrainMemoryTarget } from '../brain/brainMemoryFocus';
import { probedFocusTarget, recalledFocusTarget } from './citationFocus';
import { font, radius, shape, space, type ThemeColors, textSize, alpha, z } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { sizeVars } from '../common/Button';
import { useGlass } from '../common/Glass';
import { Tooltip } from '../common/Tooltip';
import { Presence } from '../common/Presence';

interface Props {
  probed: ProbedMemoryRef[];
  recalled: RecalledMemoryRef[];
}

export function CitationMarker({ probed, recalled }: Props) {
  const { colors } = useTheme();
  // Popover chrome floating above the message it annotates — the smallest
  // sanctioned glass surface, so the default `glass`.
  const glass = useGlass('glass');
  const focusBrainMemory = useCommandCenter(s => s.focusBrainMemory);
  const listId = useId();
  const [expanded, setExpanded] = useState(false);
  const anchorRef = useRef<HTMLDivElement>(null);
  const total = probed.length + recalled.length;
  if (total === 0) return null;

  // Close the "see-but-can't-touch" loop: a cited memory deep-links into the
  // Brain via the shared focus seam (#753), graph-preferred with a preview
  // fallback so a fresh, not-yet-in-graph memory still opens. Collapse the
  // popover on the way out (focusBrainMemory switches to the Brain workspace).
  const open = (target: BrainMemoryTarget) => {
    focusBrainMemory(target);
    setExpanded(false);
  };

  return (
    <div ref={anchorRef} style={{ position: 'relative', display: 'inline-block' }}>
      {/* A disclosure toggle, not an action: it opens the citation list below
          and there is nothing to await, so the pending floor and the success
          tick would both be the wrong signal. It takes the shared `.pa-btn`
          interaction rules directly and keeps the aria pairing that describes
          what pressing it does. */}
      <button
        type="button"
        className="pa-btn"
        aria-expanded={expanded}
        aria-controls={listId}
        onClick={() => setExpanded(!expanded)}
        style={{
          '--pa-btn-bg': expanded ? colors.purpleSoft : alpha(colors.purple, 0.094),
          '--pa-btn-fg': expanded ? colors.purple : colors.textDim,
          '--pa-btn-border': expanded ? colors.purpleGlow : alpha(colors.purple, 0.188),
          '--pa-btn-bg-hover': colors.purpleSoft,
          '--pa-btn-fg-hover': colors.purple,
          '--pa-btn-border-hover': colors.purpleGlow,
          '--pa-btn-bg-active': colors.purpleSoft,
          // C8: the small control box (a '2px 8px' pad, 10px label -> 20px,
          // 11px), keeping the capsule a chip has.
          ...sizeVars('small'),
          '--pa-btn-radius': `${radius.pill}px`,
          gap: space.xs,
          fontFamily: font.body,
        } as CSSProperties}
      >
        <FiInfo size={10} />
        based on {total} {total === 1 ? 'memory' : 'memories'}
      </button>

      {/* R3: restyled in place, NOT moved onto Popover — Popover would add
          Escape / outside-press dismissal, move focus into the panel and close
          on Tab out, none of which this click-toggled disclosure does today.
          The panel takes the menu's tokens instead: the glass rim is the edge
          (no cyan borderHi over it — same box, the 1px stays, transparent),
          the menu corner, a layer token (was a literal 100), and its section
          labels in their written case with no tracking (R1-D1; the 10px size
          is frozen for the product ruling). */}
      <Presence show={expanded} anchorRef={anchorRef}>
<div id={listId} style={{
          position: 'absolute', bottom: '100%', right: 0,
          marginBottom: space.sm, width: 320,
          ...glass,
          border: '1px solid transparent',
          borderRadius: shape.menu, padding: `${space.md}px 0`,
          // The glass rim supersedes `cardHighlight`: the material carries its
          // own specular top edge, in both polarities, so the silver-only
          // highlight override is no longer needed here.
          boxShadow: `${glass.boxShadow}, ${colors.cardShadow}`,
          // z.dock, not z.popover: it is not portalled and has no dismissal
          // of its own, so like the literal 100 it stays BELOW modals (120),
          // the tray and toasts — and above the chat's own layers (≤ 70).
          zIndex: z.dock,
          maxHeight: 280, overflow: 'auto',
        }}>
          {probed.length > 0 && (
            <div style={{ padding: `${space.xs}px ${space.xl}px ${space.xxs}px`, fontSize: textSize.micro, fontWeight: 600, fontFamily: font.display, color: colors.textMutedOnGlass }}>
              Probed memories
            </div>
          )}
          {probed.map((m, i) => (
            <Tooltip key={m.id || i} content="Open in Brain" placement="left">
              <button
                type="button"
                onClick={() => open(probedFocusTarget(m))}
                className="pa-row"
                data-interactive="true"
                style={memoryRowStyle(colors)}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, marginBottom: space.xxs }}>
                  <span style={{ fontSize: textSize.micro, fontFamily: font.mono, color: colors.accentText }}>
                    {m.relevance.toFixed(2)}
                  </span>
                  {m.wing && (
                    <span style={{ padding: '0 4px', borderRadius: radius.xs, fontSize: textSize.micro, background: colors.cyanSoft, color: colors.accentText }}>
                      {m.wing}
                    </span>
                  )}
                  <span style={{ flex: 1 }} />
                  <OpenArrow color={colors.purple} />
                </div>
                <div style={{ fontSize: textSize.micro, fontFamily: font.body, color: colors.textMuted, lineHeight: 1.3 }}>
                  {m.content_summary}
                </div>
              </button>
            </Tooltip>
          ))}
          {recalled.length > 0 && (
            <div style={{ padding: `${space.xs}px ${space.xl}px ${space.xxs}px`, fontSize: textSize.micro, fontWeight: 600, fontFamily: font.display, color: colors.textMutedOnGlass }}>
              Recalled memories
            </div>
          )}
          {recalled.map((m, i) => (
            <Tooltip key={m.id || i} content="Open in Brain" placement="left">
              <button
                type="button"
                onClick={() => open(recalledFocusTarget(m))}
                className="pa-row"
                data-interactive="true"
                style={memoryRowStyle(colors)}
              >
              <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, marginBottom: space.xxs }}>
                <span style={{ fontSize: textSize.micro, fontFamily: font.mono, color: colors.purple }}>
                  score: {m.signal_score.toFixed(2)}
                </span>
                <span style={{ flex: 1 }} />
                <OpenArrow color={colors.purple} />
              </div>
              <div style={{ fontSize: textSize.micro, fontFamily: font.body, color: colors.textMuted, lineHeight: 1.3 }}>
                {m.content_summary}
              </div>
            </button>
            </Tooltip>
          ))}
        </div>
</Presence>
    </div>
  );
}

/** Shared style for a clickable citation row (each opens its memory in Brain).
 *  These rows stay raw `<button>`s: the row IS the button, a stacked block of
 *  a meta line and a summary line laid out by the button itself, and
 *  `.pa-btn`'s inline-flex + centring would collapse that into one centred
 *  row. */
/** C8: a citation row takes the row recipe (`.pa-row` + data-interactive,
 *  index.css): the purple wash is its instant hover / press fill — it was two
 *  mouse handlers writing the row's background (no keyboard path) — and the
 *  focus ring is drawn inside the row. Square, full-bleed rows as before. */
function memoryRowStyle(colors: ThemeColors): React.CSSProperties {
  return {
    display: 'block', width: '100%', textAlign: 'left',
    '--pa-row-bg': 'transparent',
    '--pa-row-hover': colors.purpleSoft,
    '--pa-row-active': colors.purpleSoft,
    '--pa-row-radius': '0px',
    border: 'none', borderBottom: `1px solid ${colors.border}`,
    padding: `${space.xs}px ${space.xl}px`, cursor: 'pointer', color: 'inherit', fontFamily: font.body,
  } as React.CSSProperties;
}

/** "Open ↗" affordance — signals the row deep-links into the Brain. */
function OpenArrow({ color }: { color: string }) {
  return (
    <FiArrowUpRight
      size={11} color={color}
      aria-hidden style={{ flexShrink: 0, opacity: 0.75 }}
    />
  );
}
