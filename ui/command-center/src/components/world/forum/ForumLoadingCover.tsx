import { useEffect, useState } from 'react';
import './forumCover.css';

/** Cover fade: opacity only (motion rule 6). Reduced motion shortens it to the 150 ms fade. */
export const FORUM_COVER_FADE_MS = 250;
export const FORUM_COVER_FADE_REDUCED_MS = 150;

/**
 * The surface the World builds behind. It stays opaque until ground, structures, lighting and the
 * agents are all ready, then fades once, so the scene is never seen half built. It carries no
 * messages of its own: the stage status box sits above it and says what is happening.
 */
export function ForumLoadingCover({ revealed, reducedMotion }: { revealed: boolean; reducedMotion: boolean }) {
  const [gone, setGone] = useState(false);
  useEffect(() => {
    if (!revealed) { setGone(false); return; }
    const timer = window.setTimeout(() => setGone(true), (reducedMotion ? FORUM_COVER_FADE_REDUCED_MS : FORUM_COVER_FADE_MS) + 50);
    return () => window.clearTimeout(timer);
  }, [revealed, reducedMotion]);
  if (gone) return null;
  return <div className="forum-cover" data-testid="forum-loading-cover" data-revealed={revealed ? 'true' : 'false'} data-reduced={reducedMotion ? 'true' : undefined} aria-hidden="true" />;
}
