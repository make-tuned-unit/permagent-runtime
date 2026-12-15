import { Suspense, useCallback, useEffect, useRef } from 'react';
import { useForumTexture as useTexture } from './useForumTexture';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import type { Appearance } from './bakedEnvironment';

function Prepared({ appearance, onPrepared }: { appearance: Appearance; onPrepared: (appearance: Appearance) => void }) {
  useEffect(() => { onPrepared(appearance); }, [appearance, onPrepared]);
  return null;
}
function TextureReady({ url, ...props }: { url: string; appearance: Appearance; onPrepared: (appearance: Appearance) => void }) {
  useTexture(url, 'color'); // Same decoded/uploaded resource as the real sky.
  return <Prepared {...props} />;
}
export function clearForumLightingPreparation(appearance: Appearance) {
  if (appearance === 'night') useTexture.clear(`${import.meta.env.BASE_URL}world/astronomy/gaia-edr3-milky-way.webp`);
}
export function ForumLightingPreparation({ appearance, compact, attempt, onPrepared, onFailure }: {
  appearance: Appearance; compact: boolean; attempt: number;
  onPrepared: (appearance: Appearance) => void; onFailure: (appearance: Appearance) => void;
}) {
  const url = `${import.meta.env.BASE_URL}world/astronomy/gaia-edr3-milky-way.webp`;
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const settled = useRef(false);
  const prepared = useCallback((next: Appearance) => { settled.current = true; clearTimeout(timer.current); onPrepared(next); }, [onPrepared]);
  const failed = useCallback(() => { settled.current = true; clearTimeout(timer.current); onFailure(appearance); }, [onFailure, appearance]);
  useEffect(() => {
    if (!settled.current) timer.current = setTimeout(failed, 5000);
    return () => clearTimeout(timer.current);
  }, [failed]);
  if (!compact || appearance === 'day') return <Prepared appearance={appearance} onPrepared={prepared} />;
  return <GardenAssetBoundary key={`${appearance}:${attempt}`} onFailure={failed}>
    <Suspense fallback={null}><TextureReady url={url} appearance={appearance} onPrepared={prepared} /></Suspense>
  </GardenAssetBoundary>;
}
