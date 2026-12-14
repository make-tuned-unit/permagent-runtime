/** Which base URL a pairing link / QR may be built from.
 *
 *  A pairing link is opened on ANOTHER device, so a loopback base is always
 *  wrong: it points the phone at itself. This returns null whenever no
 *  reachable (non-loopback) base is known, and the caller shows a "turn on
 *  Remote access" message instead of a QR. */

export function isLoopbackHost(hostname: string): boolean {
  const h = hostname.trim().toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
  return h === 'localhost' || h.endsWith('.localhost') || h === '::1' || h === '::' || h === '0.0.0.0' || h.startsWith('::ffff:7f') || h.startsWith('::ffff:127.')
    || /^127\.\d+\.\d+\.\d+$/.test(h);
}

function parseBase(base: string): URL | null {
  try { return new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(base) ? base : `http://${base}`); }
  catch { return null; }
}

/** `base` unchanged (minus trailing slash) when it is reachable from another
 *  device; null when it is empty, unparsable or loopback. */
export function reachableBase(base: string | null | undefined): string | null {
  const b = (base ?? '').trim().replace(/\/+$/, '');
  if (!b) return null;
  const u = parseBase(b);
  if (!u || isLoopbackHost(u.hostname)) return null;
  return b;
}

export function resolvePairingBase(opts: {
  serveUrl: string | null | undefined;
  typedHost: string;
  /** Hub origin this page talks to (loopback inside the desktop app). */
  fallbackBase: string;
}): string | null {
  const serve = reachableBase(opts.serveUrl);
  if (serve) return serve;

  const typed = opts.typedHost.trim().replace(/\/+$/, '');
  if (typed) {
    const u = parseBase(typed);
    if (!u || isLoopbackHost(u.hostname)) return null;
    if (/^https?:\/\//i.test(typed)) return typed; // explicit http(s): as typed
    if (/^[a-z][a-z0-9+.-]*:\/\//i.test(typed)) return null; // any other scheme is not a pairing base
    // Tailscale Serve publishes on :80/:443, never the local hub port, and an
    // explicit port from the user always wins.
    const explicitPort = u.port !== '' || /:\d+$/.test(typed);
    if (explicitPort || u.hostname.endsWith('.ts.net')) return `http://${typed}`;
    const fb = parseBase(opts.fallbackBase);
    const hubPort = fb?.port ?? '';
    return `http://${typed}${hubPort ? `:${hubPort}` : ''}`;
  }
  return reachableBase(opts.fallbackBase);
}
