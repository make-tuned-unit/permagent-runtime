import { describe, expect, it } from 'vitest';
import { isLoopbackHost, resolvePairingBase } from './pairingBase';

const loop = 'http://127.0.0.1:3001';

describe('resolvePairingBase', () => {
  it('uses the Serve URL when present', () => {
    expect(resolvePairingBase({ serveUrl: 'http://mac.tail1.ts.net', typedHost: '', fallbackBase: loop }))
      .toBe('http://mac.tail1.ts.net');
  });
  it('returns null (no QR) when only loopback is known', () => {
    expect(resolvePairingBase({ serveUrl: null, typedHost: '', fallbackBase: loop })).toBeNull();
    expect(resolvePairingBase({ serveUrl: null, typedHost: '', fallbackBase: 'http://localhost:3001' })).toBeNull();
    expect(resolvePairingBase({ serveUrl: loop, typedHost: '', fallbackBase: '' })).toBeNull();
    expect(resolvePairingBase({ serveUrl: null, typedHost: '127.0.0.1', fallbackBase: loop })).toBeNull();
  });
  it('does not append the hub port to a typed ts.net host', () => {
    expect(resolvePairingBase({ serveUrl: null, typedHost: 'mac.tail1.ts.net', fallbackBase: loop }))
      .toBe('http://mac.tail1.ts.net');
  });
  it('uses a typed host:port as is', () => {
    expect(resolvePairingBase({ serveUrl: null, typedHost: 'mac.tail1.ts.net:8080', fallbackBase: loop }))
      .toBe('http://mac.tail1.ts.net:8080');
    expect(resolvePairingBase({ serveUrl: null, typedHost: '100.64.0.5:3001', fallbackBase: loop }))
      .toBe('http://100.64.0.5:3001');
  });
  it('appends the hub port to a bare non-ts.net host', () => {
    expect(resolvePairingBase({ serveUrl: null, typedHost: '100.64.0.5', fallbackBase: loop }))
      .toBe('http://100.64.0.5:3001');
  });
  it('keeps a reachable page origin as the fallback', () => {
    expect(resolvePairingBase({ serveUrl: null, typedHost: '', fallbackBase: 'http://mac.tail1.ts.net' }))
      .toBe('http://mac.tail1.ts.net');
  });
  it('accepts only an http(s) scheme on a typed host', () => {
    expect(resolvePairingBase({ serveUrl: null, typedHost: 'https://mac.tail1.ts.net', fallbackBase: loop }))
      .toBe('https://mac.tail1.ts.net');
    for (const t of ['javascript://x', 'ftp://mac.ts.net', 'file://mac.ts.net']) {
      expect(resolvePairingBase({ serveUrl: null, typedHost: t, fallbackBase: loop })).toBeNull();
    }
  });
  it('treats [::], v4-mapped loopback and trailing-dot forms as loopback', () => {
    for (const h of ['[::]', '[::ffff:127.0.0.1]', 'localhost.', '127.0.0.1.']) {
      expect(isLoopbackHost(h), h).toBe(true);
      expect(resolvePairingBase({ serveUrl: null, typedHost: h, fallbackBase: loop }), h).toBeNull();
    }
  });
  it('classifies loopback hosts', () => {
    for (const h of ['localhost', '127.0.0.1', '[::1]', '0.0.0.0']) expect(isLoopbackHost(h)).toBe(true);
    expect(isLoopbackHost('mac.ts.net')).toBe(false);
  });
});
