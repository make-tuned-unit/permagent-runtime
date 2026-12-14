/**
 * SidesIndicator — the quiet "You / Them" row of the live panel (spec §4b).
 *
 * Two forms:
 *  - `interim` (what ships today): one dot per side, filled once that side has
 *    produced words, hollow until then. No animation, nothing invented: the
 *    recorder only knows "heard at least once".
 *  - bars (the recorder pipeline's `meeting_level` events, later node): twelve
 *    bars per side, newest on the right, fed by `you` / `them` (0..1).
 * The right-hand label says only what has happened. Props only.
 */
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export type Sides = 'mic' | 'system' | 'both';

export interface SidesLabelInput {
  sides: Sides;
  youHeard: boolean;
  themHeard: boolean;
  paused?: boolean;
  transitioning?: 'pausing' | 'resuming';
}

/** The words next to the indicator (spec §4b table). Pure; tested. */
export function sidesLabel({ sides, youHeard, themHeard, paused, transitioning }: SidesLabelInput): string {
  if (transitioning === 'pausing') return 'Pausing…';
  if (transitioning === 'resuming') return 'Resuming…';
  if (paused) return 'Not listening';
  const you = sides !== 'system' && youHeard;
  const them = sides !== 'mic' && themHeard;
  if (you && them) return 'Hearing both sides';
  if (you) return 'Hearing you';
  if (them) return 'Hearing them';
  return 'Listening…';
}

export interface SidesIndicatorProps extends SidesLabelInput {
  /** Bars, 0..1, newest last, up to 12. Omit (or set `interim`) for the dots. */
  you?: number[];
  them?: number[];
  interim?: boolean;
  /** A hint line is showing and replaces the label. */
  labelHidden?: boolean;
}

const BARS = 12;
const HEIGHT = 14;

function Side({ name, heard, levels, interim, paused }: { name: string; heard: boolean; levels?: number[]; interim: boolean; paused?: boolean }) {
  const { colors } = useTheme();
  const on = heard && !paused;
  return (
    <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
      {/* On glass, secondary text is textMutedOnGlass; textDim fails 4.5:1 there. */}
      <span style={{ fontSize: textSize.micro, color: colors.textMutedOnGlass }}>{name}</span>
      {interim ? (
        <span aria-hidden style={{
          width: 8, height: 8, borderRadius: radius.pill, boxSizing: 'border-box',
          background: on ? colors.text : 'transparent', opacity: on ? 0.9 : 1,
          border: on ? 'none' : `1.5px solid ${colors.textMutedOnGlass}`,
        }} />
      ) : (
        <span aria-hidden style={{ display: 'inline-flex', alignItems: 'center', gap: space.xxs, height: HEIGHT }}>
          {Array.from({ length: BARS }, (_, i) => {
            const n = levels?.length ?? 0;
            const v = paused ? 0.1 : (levels ?? [])[n - BARS + i] ?? 0.1;
            return (
              <span key={i} style={{
                width: 2, height: HEIGHT, borderRadius: radius.xxs, background: colors.text,
                // Height by transform, never layout (100ms linear per reading).
                transform: `scaleY(${Math.max(2 / HEIGHT, v)})`, transformOrigin: 'center',
                opacity: paused ? 0.3 : 0.4 + 0.55 * v, transition: paused ? 'none' : 'transform 100ms linear',
              }} />
            );
          })}
        </span>
      )}
    </span>
  );
}

export function SidesIndicator(p: SidesIndicatorProps) {
  const { colors } = useTheme();
  const interim = p.interim ?? !(p.you || p.them);
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: space.xxl, fontFamily: font.body }}>
      {p.sides !== 'system' && <Side name="You" heard={p.youHeard} levels={p.you} interim={interim} paused={p.paused} />}
      {p.sides !== 'mic' && <Side name="Them" heard={p.themHeard} levels={p.them} interim={interim} paused={p.paused} />}
      <span style={{ flex: 1 }} />
      {!p.labelHidden && (
        <span role="status" aria-live="polite" style={{ fontSize: textSize.micro, color: colors.textMutedOnGlass }}>{sidesLabel(p)}</span>
      )}
    </div>
  );
}
