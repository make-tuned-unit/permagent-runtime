/**
 * LOCAL MOTION BLOCK (docs/design/MOTION_RULES_2026-11-18.md). The custom
 * properties meetings.css reads, taken from the existing motion tokens. To be
 * swapped for src/lib/motion.ts when the shared utilities land.
 */
import type { CSSProperties } from 'react';
import { duration, ease, radius, space, textSize, readingLeading } from '../../styles/tokens';

export const motionVars = {
  '--ms-dur-enter': `${duration.enter}ms`,
  '--ms-dur-exit': `${duration.exit}ms`,
  '--ms-dur-fade': `${duration.fade}ms`,
  '--ms-dur-fast': `${duration.fast}ms`,
  '--ms-dur-smooth': `${duration.smooth}ms`,
  '--ms-dur-snappy': `${duration.snappy}ms`,
  '--ms-ease-out': ease.out,
  '--ms-ease-smooth': ease.smooth,
  '--ms-ease-snappy': ease.snappy,
  '--ms-slide': `${space.huge}px`,
  '--ms-shake': '6px',
  '--ms-fs': `${textSize.heading}px`,
  '--ms-leading': String(readingLeading),
  '--ms-head-lh': '20px',
  '--ms-gap-sm': `${space.md}px`,
  '--ms-gap-section': `${space.huge}px`,
  '--ms-indent': `${space.xxxl - 3}px`,
  '--ms-dot': '5px',
  '--ms-dot-r': `${radius.pill}px`,
} as CSSProperties;

/** Which way the user is travelling between the library and a page (rule 4). */
export type Travel = 'forward' | 'back';
