/**
 * ShakeAlert - an inline failure message that shakes once when it appears or
 * its text changes (motion rule 3), and is announced politely.
 *
 * For the hand-rolled forms that have no `FormModal` around them: the error
 * line is the thing that moves, always with its text and danger colour, never
 * on a keystroke (the signal only changes when a submit has just failed).
 * Dropped under both reduced-motion mechanisms (`shakeElement`).
 */
import { createElement, useEffect, useRef } from 'react';
import type { CSSProperties, ReactNode } from 'react';

import { shakeElement } from '../../lib/motion';

export interface ShakeAlertProps {
  /** The failure text (or any value that changes per failed attempt). Falsy = no shake. */
  signal: unknown;
  children: ReactNode;
  as?: 'div' | 'span';
  /** Announcement politeness. `assertive` for what used to be a bare `role="alert"`. */
  live?: 'polite' | 'assertive';
  /** Shake on appearance. False for load failures: only a failed SUBMIT shakes. */
  shake?: boolean;
  style?: CSSProperties;
  className?: string;
  'data-testid'?: string;
}

export function ShakeAlert({ signal, children, as = 'div', live = 'polite', shake = true, style, className, ...rest }: ShakeAlertProps) {
  const ref = useRef<HTMLElement>(null);
  useEffect(() => { if (signal && shake) shakeElement(ref.current); }, [signal, shake]);
  return createElement(as, {
    ref, role: 'alert', 'aria-live': live, className, 'data-testid': rest['data-testid'],
    // A transform only applies to a box: a span shakes as inline-block.
    style: as === 'span' ? { display: 'inline-block', ...style } : style,
  }, children);
}
