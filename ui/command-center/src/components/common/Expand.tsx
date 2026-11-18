/**
 * Expand - the disclosure body primitive (motion rule 5).
 *
 * Content that opens animates its HEIGHT, from 0 to whatever it needs: no
 * pixel heights, so longer copy just takes longer to reveal and still fits.
 * The CSS is `.pa-expand` (index.css): `height: auto` through
 * `interpolate-size: allow-keywords` where the engine has it, else a
 * `grid-template-rows: 0fr -> 1fr` transition. Reduced motion shortens it to
 * the 150 ms fade.
 *
 * The children stay mounted for the length of the close, then unmount (so a
 * closed disclosure does not keep a long body in the tree), and while it is
 * not open the body is `inert` and `aria-hidden`. Under reduced motion it
 * mounts and unmounts at once.
 */
import { useEffect, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';

import { duration } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export interface ExpandProps {
  open: boolean;
  children: ReactNode;
  id?: string;
  className?: string;
  style?: CSSProperties;
  'data-testid'?: string;
}

export function Expand({ open, children, id, className, style, ...rest }: ExpandProps) {
  const { reduceMotion } = useTheme();
  // Mounted while open and for the length of the close.
  const [present, setPresent] = useState(open);
  // The data-open the CSS transitions on: flips a frame AFTER mount on open.
  const [shown, setShown] = useState(open);

  useEffect(() => {
    if (reduceMotion) { setPresent(open); setShown(open); return; }
    if (open) {
      setPresent(true);
      let inner = 0;
      const outer = requestAnimationFrame(() => { inner = requestAnimationFrame(() => setShown(true)); });
      return () => { cancelAnimationFrame(outer); cancelAnimationFrame(inner); };
    }
    setShown(false);
    const t = setTimeout(() => setPresent(false), duration.smooth);
    return () => clearTimeout(t);
  }, [open, reduceMotion]);

  if (!present && !open) return null;
  const hidden = !open;
  return (
    <div
      id={id}
      data-testid={rest['data-testid']}
      className={['pa-expand', className].filter(Boolean).join(' ')}
      data-open={shown && open ? 'true' : 'false'}
      aria-hidden={hidden || undefined}
      {...(hidden ? { inert: '' } : null)}
      style={style}
    >
      <div className="pa-expand__inner">{children}</div>
    </div>
  );
}
