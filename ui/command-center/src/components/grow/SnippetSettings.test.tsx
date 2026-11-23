/**
 * @vitest-environment jsdom
 *
 * The snippet's version and its two per-site opt-ins, as the analytics panel
 * shows them: what each toggle posts, and that a change is said to need a
 * re-copy rather than implied to be live.
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));

vi.mock('../../lib/api', () => ({
  apiFetch,
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

import { SnippetSettings } from './SnippetSettings';
import { FirstPartyAnalyticsPanel } from './FirstPartyAnalyticsPanel';
import { getThemedColors } from '../../styles/tokens';
import type { FirstPartySetup, SnippetOptionsView } from './growTypes';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const colors = getThemedColors();

function setup(over: Partial<FirstPartySetup & SnippetOptionsView> = {}) {
  return {
    enabled: true,
    siteKey: 'k'.repeat(32),
    ingestBase: null,
    ingestUrl: null,
    snippet: '<script>window.permagent.v = 3;</script>',
    agentPrompt: 'brief',
    drainUrl: null,
    drainSecret: null,
    cursor: null,
    lastDrainAt: null,
    lastError: null,
    receiving: false,
    snippetVersion: 3,
    frustrationClicks: false,
    identify: false,
    ...over,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  apiFetch.mockReset();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe('SnippetSettings', () => {
  it('shows the snippet version and both opt-ins off by default', () => {
    act(() => {
      root.render(<SnippetSettings colors={colors} projectId="p1" setup={setup()} onChanged={() => {}} />);
    });
    expect(container.textContent).toContain('Snippet v3');
    const rage = container.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Rage and dead clicks"]')!;
    const identify = container.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="identify()"]')!;
    expect(rage.getAttribute('aria-checked')).toBe('false');
    expect(identify.getAttribute('aria-checked')).toBe('false');
    expect(container.querySelector('[data-testid="snippet-settings-redeploy"]')).toBeNull();
  });

  it('posts one opt-in at a time, takes the re-baked setup, and says to redeploy', async () => {
    const onChanged = vi.fn();
    apiFetch.mockResolvedValueOnce(setup({ frustrationClicks: true }));
    act(() => {
      root.render(<SnippetSettings colors={colors} projectId="p 1" setup={setup()} onChanged={onChanged} />);
    });
    const rage = container.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Rage and dead clicks"]')!;
    act(() => rage.click());
    await flush();
    expect(apiFetch).toHaveBeenCalledWith(
      '/api/projects/p%201/analytics/first_party/options',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ frustrationClicks: true }) }),
    );
    expect(onChanged).toHaveBeenCalledWith(expect.objectContaining({ frustrationClicks: true }));
    expect(container.querySelector('[data-testid="snippet-settings-redeploy"]')?.textContent)
      .toContain('Re-copy the snippet');
  });

  it('shows a refusal instead of pretending the change landed', async () => {
    apiFetch.mockRejectedValueOnce(new Error('404 Not Found'));
    act(() => {
      root.render(<SnippetSettings colors={colors} projectId="p1" setup={setup()} onChanged={() => {}} />);
    });
    act(() => container.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="identify()"]')!.click());
    await flush();
    expect(container.textContent).toContain('404 Not Found');
    expect(container.querySelector('[data-testid="snippet-settings-redeploy"]')).toBeNull();
  });

  it('is part of the analytics panel once analytics is enabled', async () => {
    apiFetch.mockResolvedValue(setup({ identify: true }));
    act(() => {
      root.render(
        <FirstPartyAnalyticsPanel colors={colors} projectId="p1" stats={null} onRefresh={() => {}} />,
      );
    });
    await flush();
    expect(container.querySelector('[data-testid="snippet-settings"]')).not.toBeNull();
    expect(container.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="identify()"]')!.getAttribute('aria-checked')).toBe('true');
  });
});
