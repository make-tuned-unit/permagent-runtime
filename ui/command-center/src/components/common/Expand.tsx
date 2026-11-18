/**
 * Expand - the disclosure body primitive (motion rule 5).
 *
 * Content that opens animates its HEIGHT, from 0 to whatever it needs: no
 * pixel heights, so longer copy just takes longer to reveal and still fits.
 * The CSS is `.pa-expand` (index.css): `height: auto` through
 * `interpolate-size: allow-keywords` where the engine has it, else a
 * `grid-template-rows: 0fr -> 1fr` transition, on the snappy spring. Reduced
 * motion: no travel, an opacity fade only.
 *
 * Mounting: the children are mounted while open and for the length of the
 * close, then unmounted, so a closed disclosure does not keep a long body in
 * the tree. `keepMounted` keeps them mounted for good (`'lazy'`: from the first open on) (a transcript that must
 * not be refetched, a form that keeps its state); closed, the body is still
 * `inert` and `aria-hidden`. Under reduced motion it mounts and unmounts at once.
 *
 * Once open and settled the wrapper stops clipping (`data-settled`), so focus
 * rings and non-portalled dropdowns inside the body are not cut off.
 *
 * FOCUS CAVEAT: closing makes the body `inert`, which drops focus that was
 * inside it. The caller owns where focus goes (normally it is on the toggle
 * button, which sits outside the body, so nothing is lost).
 */
import { useEffect, useRef, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';

import { duration } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export interface ExpandProps {
  open: boolean;
  children: ReactNode;
  id?: string;
  className?: string;
  style?: CSSProperties;
  /** Keep the children mounted while closed (default: unmount after the close).
   *  `'lazy'`: mount on the FIRST open, then keep them (an expensive body that
   *  need not exist until someone asks for it, and must not be rebuilt after). */
  keepMounted?: boolean | 'lazy';
  'data-testid'?: string;
}

export function Expand({ open, children, id, className, style, keepMounted = false, ...rest }: ExpandProps) {
  const { reduceMotion } = useTheme();
  // Mounted while open and for the length of the close.
  const [present, setPresent] = useState(open);
  // The data-open the CSS transitions on: flips a frame AFTER mount on open.
  const [shown, setShown] = useState(open);
  // Open and finished moving: stop clipping.
  const [settled, setSettled] = useState(open);

  useEffect(() => {
    if (reduceMotion) { setPresent(open); setShown(open); setSettled(open); return; }
    if (open) {
      setPresent(true);
      let inner = 0;
      let t: ReturnType<typeof setTimeout> | undefined;
      const outer = requestAnimationFrame(() => {
        inner = requestAnimationFrame(() => {
          setShown(true);
          t = setTimeout(() => setSettled(true), duration.snappy);
        });
      });
      return () => { cancelAnimationFrame(outer); cancelAnimationFrame(inner); if (t) clearTimeout(t); };
    }
    setSettled(false);
    setShown(false);
    const t = setTimeout(() => setPresent(false), duration.snappy);
    return () => clearTimeout(t);
  }, [open, reduceMotion]);

  const everOpened = useRef(open);
  if (open) everOpened.current = true;
  const retained = keepMounted === true || (keepMounted === 'lazy' && everOpened.current);
  if (!retained && !present && !open) return null;
  const hidden = !open;
  return (
    <div
      id={id}
      data-testid={rest['data-testid']}
      className={['pa-expand', className].filter(Boolean).join(' ')}
      data-open={shown && open ? 'true' : 'false'}
      data-settled={settled && open ? 'true' : undefined}
      aria-hidden={hidden || undefined}
      {...(hidden ? { inert: '' } : null)}
      style={style}
    >
      <div className="pa-expand__inner">{retained || present || open ? children : null}</div>
    </div>
  );
}
