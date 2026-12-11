/**
 * Presence - enter and exit for a thing that is mounted conditionally
 * (motion rules 1 and 5). `{open && <Panel />}` becomes
 * `<Presence show={open}><Panel /></Presence>`: the child gets `.pa-enter` as it
 * arrives and `.pa-exit` for `duration.exit` as it leaves, then unmounts.
 * No wrapper element: the class is merged onto the single child, so layout is
 * unchanged. Reduced motion mounts and unmounts at once.
 *
 * A popover-like child passes `anchorRef`: the child's `--pa-origin` is then
 * set from the trigger (`originFromTrigger`), so it grows from the button.
 */
import { cloneElement, useLayoutEffect, useRef, useState } from 'react';
import type { CSSProperties, ReactElement, RefObject } from 'react';

import { duration } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { originFromTrigger } from '../../lib/motion';

export interface PresenceProps {
  show: boolean;
  children: ReactElement;
  /** The trigger, for the grow-from-the-button origin. */
  anchorRef?: RefObject<HTMLElement>;
  enterClass?: string;
  exitClass?: string;
}

/** Mounted while `show` and for the length of the exit; `leaving` marks the exit. */
export function usePresence(show: boolean): { present: boolean; leaving: boolean } {
  const { reduceMotion } = useTheme();
  const [present, setPresent] = useState(show);
  useLayoutEffect(() => {
    if (show) { setPresent(true); return; }
    if (reduceMotion) { setPresent(false); return; }
    const t = setTimeout(() => setPresent(false), duration.exit);
    return () => clearTimeout(t);
  }, [show, reduceMotion]);
  return { present: present || show, leaving: !show && present };
}

export function Presence({ show, children, anchorRef, enterClass = 'pa-enter', exitClass = 'pa-exit' }: PresenceProps) {
  const { present, leaving } = usePresence(show);
  const nodeRef = useRef<HTMLElement | null>(null);

  useLayoutEffect(() => {
    const node = nodeRef.current;
    const anchor = anchorRef?.current;
    if (!show || !node || !anchor) return;
    const origin = originFromTrigger(anchor.getBoundingClientRect(), node.getBoundingClientRect());
    if (origin) node.style.setProperty('--pa-origin', origin);
  }, [show, present, anchorRef]);

  if (!present) return null;
  const child = children as ReactElement<{ className?: string; style?: CSSProperties }>;
  const className = [child.props.className, leaving ? exitClass : enterClass].filter(Boolean).join(' ');
  const inheritedRef = (child as unknown as { ref?: unknown }).ref;
  return cloneElement(child, {
    className,
    'aria-hidden': leaving ? true : undefined,
    ref: (node: HTMLElement | null) => {
      nodeRef.current = node;
      if (typeof inheritedRef === 'function') inheritedRef(node);
      else if (inheritedRef && typeof inheritedRef === 'object') (inheritedRef as { current: unknown }).current = node;
    },
    style: leaving ? { ...child.props.style, pointerEvents: 'none' } : child.props.style,
  } as Record<string, unknown>);
}
