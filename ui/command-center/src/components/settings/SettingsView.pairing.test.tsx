/** @vitest-environment jsdom
 *
 * Settings → Devices: the pairing QR/link is never built from a loopback base.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

vi.mock('../../lib/api', () => ({
  api: new Proxy({ listDevices: vi.fn(), getHealth: vi.fn(), pairDevice: vi.fn() } as Record<string, unknown>, {
    get: (t, k: string) => (k in t ? t[k] : () => new Promise(() => {})),
  }),
  apiFetch: vi.fn(),
  getApiBaseUrl: vi.fn(() => 'http://127.0.0.1:3001'),
}));
vi.mock('./MessagingGatewaysSection', () => ({ MessagingGatewaysSection: () => null, default: () => null }));

import { api, apiFetch } from '../../lib/api';
import { DevicesPanel } from './SettingsView';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const flush = async () => { await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); }); };

function mockHub(access: { enabled: boolean; serve_url: string | null }, dns: string | null) {
  vi.mocked(apiFetch).mockReset().mockImplementation(((path: string) => {
    if (path === '/api/tailnet/access') return Promise.resolve({ ...access, available: true });
    if (path === '/api/tailnet/status') return Promise.resolve({ installed: true, running: !!dns, magic_dns_name: dns });
    return new Promise(() => {});
  }) as never);
}

async function render() {
  await act(async () => { root.render(<DevicesPanel />); });
  await flush();
}

async function typeInto(selector: string, value: string) {
  const el = container.querySelector(selector) as HTMLInputElement;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function createLink() {
  await typeInto('input[placeholder="e.g. iPhone"]', 'iPhone');
  const btn = Array.from(container.querySelectorAll('button')).find(b => b.textContent === 'Create pairing link')!;
  await act(async () => { btn.click(); });
  await flush();
}

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  vi.mocked(api.getHealth).mockReset().mockResolvedValue(true as never);
  vi.mocked(api.listDevices).mockReset().mockResolvedValue([] as never);
  vi.mocked(api.pairDevice).mockReset().mockResolvedValue({ claim_code: 'abc123', expires_at: new Date().toISOString() } as never);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe('Devices pairing base', () => {
  it('puts the enrolment secret after the claim code, in the fragment', async () => {
    vi.mocked(api.pairDevice).mockResolvedValue({
      claim_code: 'abc123', enrolment_secret: 's3cr-t_', expires_at: new Date().toISOString(),
    } as never);
    mockHub({ enabled: true, serve_url: 'http://mac.tail1.ts.net' }, 'mac.tail1.ts.net');
    await render();
    await createLink();
    expect(container.querySelector('code')?.textContent).toBe('http://mac.tail1.ts.net/ui/#claim=abc123&k=s3cr-t_');
  });

  it('shows a ts.net link when the Serve URL is present', async () => {
    mockHub({ enabled: true, serve_url: 'http://mac.tail1.ts.net' }, 'mac.tail1.ts.net');
    await render();
    await createLink();
    expect(container.textContent).toContain('http://mac.tail1.ts.net/ui/#claim=abc123');
    expect(container.textContent).not.toContain('127.0.0.1');
    expect(container.querySelector('[data-testid="pairing-needs-remote"]')).toBeNull();
    expect(container.querySelector('svg[aria-label="Pairing QR code"]')).not.toBeNull();
  });

  it('shows no QR and the Remote access message when no tailnet base is known', async () => {
    mockHub({ enabled: false, serve_url: null }, null);
    await render();
    await createLink();
    expect(container.querySelector('[data-testid="pairing-needs-remote"]')?.textContent)
      .toContain('Turn on Remote access so your phone can reach this Mac');
    expect(container.textContent).not.toContain('#claim=');
    expect(container.querySelector('svg[aria-label="Pairing QR code"]')).toBeNull();
  });

  it('does not append the hub port to a typed ts.net host', async () => {
    mockHub({ enabled: false, serve_url: null }, null);
    await render();
    await typeInto('input[placeholder="my-mac.tailnet-name.ts.net"]', 'mac.tail1.ts.net');
    await createLink();
    expect(container.textContent).toContain('http://mac.tail1.ts.net/ui/#claim=abc123');
    expect(container.textContent).not.toContain(':3001');
  });

  it('uses a typed host:port as is', async () => {
    mockHub({ enabled: false, serve_url: null }, null);
    await render();
    await typeInto('input[placeholder="my-mac.tailnet-name.ts.net"]', '100.64.0.5:4000');
    await createLink();
    expect(container.textContent).toContain('http://100.64.0.5:4000/ui/#claim=abc123');
  });

  it('withholds the QR when only the MagicDNS name is known (Serve off)', async () => {
    mockHub({ enabled: false, serve_url: null }, 'mac.tail1.ts.net');
    await render();
    await createLink();
    expect(container.querySelector('[data-testid="pairing-needs-remote"]')).not.toBeNull();
    expect(container.textContent).not.toContain('#claim=');
    const input = container.querySelector('input[placeholder="mac.tail1.ts.net"]') as HTMLInputElement | null;
    expect(input).not.toBeNull();
    expect(input!.value).toBe('');
  });

  it('says it is checking while the access state is still loading', async () => {
    vi.mocked(apiFetch).mockReset().mockReturnValue(new Promise(() => {}) as never);
    await render();
    expect(container.querySelector('[data-testid="pairing-needs-remote"]')?.textContent)
      .toContain('Checking remote access');
    expect(container.textContent).not.toContain('Turn on Remote access so your phone');
  });
});
