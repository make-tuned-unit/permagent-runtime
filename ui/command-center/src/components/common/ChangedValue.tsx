/**
 * ChangedValue: a figure that crossfades ONLY when its text really changes
 * (live containers, Phase 3, 2026-11-24).
 *
 * The first paint, an identical poll and a remount are all still: nothing is
 * keyed on time, only on the text. When the text does change, the old text
 * fades out over the new one in place (150 ms, ease.out; no travel, no scale),
 * so a poll that lands a new number reads as "this changed", not "this
 * repainted". Admission goes through the motion coordinator (at most
 * `maxActiveSurfaces` figures fade at once, one per figure per cooldown, user
 * input cancels them, a hidden window plays none); a figure that is not
 * admitted, Reduce Motion and a non-animating engine update at once. Text-only on purpose: a number that carries meaning in its colour
 * or unit passes them in `children` already formatted.
 */
import { useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties } from 'react';
import { surfaceMotion } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { motionCoordinator, useSurfaceMotion } from './useSurfaceMotion';
import '../../styles/surfaceMotion.css';

export function ChangedValue({ text, style, className, 'data-testid': testId }: {
  text: string;
  style?: CSSProperties;
  className?: string;
  'data-testid'?: string;
}) {
  const { reduceMotion } = useTheme();
  const surfaceId = `value:${useId()}`;
  // Subscribing attaches the coordinator's window pause and input preemption.
  useSurfaceMotion(surfaceId, () => false);
  const shown = useRef(text);
  const [fade, setFade] = useState<{ from: string; n: number } | null>(null);
  const count = useRef(0);
  const release = useRef<(() => void) | null>(null);
  const settle = () => { release.current?.(); release.current = null; };

  // A layout effect: the old text is back on screen before the new text paints.
  useLayoutEffect(() => {
    if (shown.current === text) return;
    const from = shown.current;
    shown.current = text;
    settle();
    const r = reduceMotion ? null : motionCoordinator.admit({
      surfaceId, kind: 'value', priority: 1, elements: 1,
      cancel: () => { release.current = null; setFade(null); },
    });
    if (!r || !r.admitted) { setFade(null); return; }
    release.current = r.done;
    count.current += 1;
    setFade({ from, n: count.current });
  }, [text, reduceMotion]); // eslint-disable-line react-hooks/exhaustive-deps

  // The fade releases its slot even where no animation ever starts.
  useEffect(() => {
    if (!fade) return;
    const t = setTimeout(() => { settle(); setFade(null); }, surfaceMotion.resultChange + 120);
    return () => clearTimeout(t);
  }, [fade]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => settle, []); // eslint-disable-line react-hooks/exhaustive-deps

  const fading = fade !== null && fade.from !== text;
  return (
    <span className={['pa-cv', className].filter(Boolean).join(' ')} style={style} data-testid={testId}>
      {fading && <span className="pa-cv__old" aria-hidden="true" data-cv-old>{fade.from}</span>}
      <span key={fading ? fade.n : 0} className={fading ? 'pa-cv__new' : undefined} data-cv-new={fading ? '' : undefined}>{text}</span>
    </span>
  );
}
