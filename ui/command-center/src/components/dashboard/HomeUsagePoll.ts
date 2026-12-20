import { useCallback, useEffect, useRef, useState } from 'react';
import { apiFetch } from '../../lib/api';
import { usePollWhenVisible } from '../../lib/usePollWhenVisible';

// Both readings are optional. Never let one stall the other, overlap a slow
// read, or let a pre-toggle response roll back the owner's choice.
export function useUsageRead<T>(path: string, interval: number, enabled: boolean, accept: (value: T) => void) {
  const [failed, setFailed] = useState(false);
  const active = useRef<AbortController | null>(null);
  const callback = useRef(accept);
  callback.current = accept;
  const mounted = useRef(false);

  const load = useCallback(async (replace = false) => {
    if (!mounted.current) return;
    if (active.current && !replace) return;
    active.current?.abort();
    active.current = null;
    if (document.visibilityState !== 'visible') return;
    const request = new AbortController();
    active.current = request;
    const timeout = setTimeout(() => {
      if (request === active.current) {
        request.abort();
        active.current = null;
        setFailed(true);
      }
    }, 15_000);
    request.signal.addEventListener('abort', () => clearTimeout(timeout), { once: true });
    try {
      const result = await apiFetch<T>(path, { signal: request.signal });
      if (request.signal.aborted) return;
      callback.current(result);
      setFailed(false);
    } catch {
      if (!request.signal.aborted) setFailed(true);
    } finally {
      clearTimeout(timeout);
      if (active.current === request) active.current = null;
    }
  }, [path]);

  useEffect(() => {
    if (!enabled) return;
    mounted.current = true;
    void load();
    return () => {
      mounted.current = false;
      active.current?.abort();
      active.current = null;
    };
  }, [enabled, load]);
  usePollWhenVisible(() => void load(), interval, enabled, false);
  const refresh = useCallback(() => void load(true), [load]);
  return { failed, refresh };
}
