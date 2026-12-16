import { useCallback, useEffect, useRef, useState } from 'react';

/** What reading a kit manifest told us. `incompatible` is permanent (a retry reads the same file);
 * `unavailable` is a network or server failure that may clear. */
export type KitManifestResult = 'ok' | 'incompatible' | 'unavailable';
export type KitPartPhase = 'loading' | 'built' | 'failed';
/** Waits before automatic retry 1, 2, 3. After the last one the part is `failed` until the user retries. */
export const KIT_RETRY_DELAYS_MS: readonly number[] = [1000, 2500, 6000];

/**
 * One independently loaded part of the World kit (the garden decor, or the agents). The manifest
 * check, a failed asset load reported by the part's error boundary, and the retry/backoff are all
 * owned here, so a failure of one part never touches the other and nothing else (the cover, the
 * notice, the tests) needs to know how retrying works.
 *
 * `mount` says whether the part's 3D component may render; re-key its boundary with `attempt` so a
 * retry gets a clean subtree. `onRetry(attempt)` runs before each automatic or manual retry so the
 * caller can drop only this part's cached asset.
 */
export function useKitPart(
  check: () => Promise<KitManifestResult>,
  { enabled = true, delays = KIT_RETRY_DELAYS_MS, onRetry }: { enabled?: boolean; delays?: readonly number[]; onRetry?: () => void } = {},
) {
  const [attempt, setAttempt] = useState(0);
  const [manifestOk, setManifestOk] = useState(false);
  const [built, setBuilt] = useState(false);
  const [exhausted, setExhausted] = useState(false);
  const [retrying, setRetrying] = useState(false);
  // The asset URL changes only when a retry follows a kit that never finished building (failed or hung). A kit
  // that built fine keeps its URL, so a manual Retry World never fetches or caches it a second time.
  const [urlAttempt, setUrlAttempt] = useState(0);
  const builtRef = useRef(false);
  const requestedRef = useRef(false);
  const bumpUrl = () => { if (requestedRef.current && !builtRef.current) setUrlAttempt(n => n + 1); requestedRef.current = false; };
  const failures = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const checkRef = useRef(check); checkRef.current = check;
  const onRetryRef = useRef(onRetry); onRetryRef.current = onRetry;

  const scheduleRetry = useCallback(() => {
    if (timer.current !== undefined) return;
    if (failures.current >= delays.length) { setRetrying(false); setExhausted(true); return; }
    const delay = delays[failures.current++];
    setRetrying(true);
    timer.current = setTimeout(() => {
      timer.current = undefined;
      onRetryRef.current?.();
      bumpUrl();
      setManifestOk(false); setBuilt(false); setAttempt(n => n + 1);
    }, delay);
  }, [delays]);

  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    checkRef.current().then(result => {
      if (cancelled) return;
      if (result === 'ok') { requestedRef.current = true; setManifestOk(true); setRetrying(false); }
      else if (result === 'incompatible') { setRetrying(false); setExhausted(true); }
      else scheduleRetry();
    });
    return () => { cancelled = true; };
  }, [attempt, enabled, scheduleRetry]);

  useEffect(() => () => { if (timer.current !== undefined) clearTimeout(timer.current); timer.current = undefined; }, []);

  /** Wire to the part's error boundary. */
  const reportFailure = useCallback(() => { builtRef.current = false; setBuilt(false); setManifestOk(false); scheduleRetry(); }, [scheduleRetry]);
  /** Wire to the part's "its objects exist" signal. */
  const reportBuilt = useCallback(() => { builtRef.current = true; setBuilt(true); }, []);
  /** The user's Retry: start over with a full set of automatic retries. */
  const retry = useCallback(() => {
    if (timer.current !== undefined) { clearTimeout(timer.current); timer.current = undefined; }
    failures.current = 0;
    onRetryRef.current?.();
    bumpUrl();
    setExhausted(false); setRetrying(false); setManifestOk(false); setBuilt(false); setAttempt(n => n + 1);
  }, []);

  const phase: KitPartPhase = exhausted ? 'failed' : built ? 'built' : 'loading';
  return { phase, attempt, urlAttempt, mount: enabled && manifestOk && !exhausted, retrying, reportFailure, reportBuilt, retry };
}

/** Reads one kit manifest. A network error or non-200 is `unavailable` (retryable); a readable
 * manifest with a version this build does not accept is `incompatible` (permanent). */
export const KIT_MANIFEST_TIMEOUT_MS = 15_000;
export async function checkKitManifest(url: string, accepts: (version: string | undefined) => boolean, load: typeof fetch = fetch): Promise<KitManifestResult> {
  // AbortSignal.timeout keeps the timer inside the browser, so it neither holds the page's own timers nor needs clearing.
  const signal = typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function' ? AbortSignal.timeout(KIT_MANIFEST_TIMEOUT_MS) : undefined;
  try {
    const response = await load(url, signal ? { signal } : undefined);
    if (!response.ok) return 'unavailable';
    const manifest = await response.json() as { version?: string } | null;
    return accepts(manifest?.version) ? 'ok' : 'incompatible';
  } catch { return 'unavailable'; }
}
