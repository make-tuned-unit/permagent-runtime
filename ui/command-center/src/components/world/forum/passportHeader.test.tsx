/** @vitest-environment jsdom */
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { loadGroups, navigate } = vi.hoisted(() => ({ loadGroups: vi.fn(), navigate: vi.fn() }));
vi.mock('../../../services/verifiedAgentEnrollment', () => ({ loadVerifiedGroups: loadGroups }));
vi.mock('../../../lib/store', () => ({ navigateToTool: navigate }));
vi.mock('../../../stores/identityStore', () => { throw new Error('World must not import the legacy identity store'); });
import { PassportRoom, openIdentityAgora, useAgoraIdentityRequest } from './passportRoom';
vi.mock('../shared/useOrchestratorName', () => ({ useOrchestratorName: () => 'Ada' }));
import { ForumPassport } from './ForumPassport';

/**
 * E2E QA, WebKit night render of World / Solar Forum: the Sovereign Passport
 * header collided. "SOVEREIGN PASSPORT" and "NOT YET READ" filled one line
 * edge to edge, with "AGENT" squeezed between and under them.
 *
 * Cause: the header was one flex row that could not wrap, and the status was
 * `white-space: nowrap`, so whenever the two phrases did not fit, the eyebrow
 * was the only thing that could break. That row also sets the card's width
 * (the right lane shrinks to fit, up to the 300px slot), so the two phrases
 * always touched, and "LAST KNOWN · OFFLINE" is wider than the slot. ("AGENT"
 * itself is the sovereign's in-world nameplate, a drei <Html> label; the
 * stacking half of that is covered in worldLabelStacking.test.tsx.)
 *
 * WHAT THIS PROVES: for every status the card can show, the header holds
 * exactly two phrases; the row may wrap; neither phrase can break inside
 * itself; and the status keeps to the right on a shared line while dropping
 * whole to its own line when there is no room. Under CSS flex rules that means
 * the two phrases can never share or overlap the same space.
 *
 * WHAT IT DOES NOT PROVE: jsdom has no layout engine, so it measures no text
 * widths and cannot show where the wrap falls. That needs the real WebKit
 * render.
 */

const CSS = readFileSync(join(dirname(fileURLToPath(new URL(import.meta.url, 'file:///'))), 'forum.css'), 'utf8')
  .replace(/\/\*[\s\S]*?\*\//g, '');

function ruleBody(selector: string): string {
  const bodies: string[] = [];
  for (const m of CSS.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (m[1].split(',').some(s => s.trim() === selector)) bodies.push(m[2]);
  }
  return bodies.join(';');
}

let root: Root;
let host: HTMLDivElement;
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
beforeEach(() => {
  loadGroups.mockReset().mockResolvedValue([]);
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

function group(expiresAt = Date.now() + 60_000) {
  const claims = { groupId: 'group-1234', agentId: 'Aster', deviceKeyId: 'public-device-fingerprint', membershipEpoch: 2, expiresAt };
  return {
    ...claims, localDeviceKeyId: claims.deviceKeyId, localAgentId: claims.agentId,
    pinAssurance: 'founder-created', invitation: claims, grant: claims,
    members: [{ ...claims, revoked: false }],
    get localDevicePrivateKey() { throw new Error('Private keys must never enter the view'); },
  };
}

describe('the passport header never runs its two phrases together', () => {
  it.each(['loading', 'empty', 'saved', 'unavailable'])('renders the eyebrow and status (%s)', async state => {
    if (state === 'loading') loadGroups.mockReturnValue(new Promise(() => {}));
    if (state === 'saved') loadGroups.mockResolvedValue([group()]);
    if (state === 'unavailable') loadGroups.mockRejectedValue(new Error('private storage details'));
    await act(async () => root.render(<ForumPassport />));
    const head = host.querySelector('.forum-passport-head')!;
    const kids = Array.from(head.children);
    expect(kids.map(k => k.className)).toEqual(['eyebrow', 'forum-passport-status']);
    expect(kids[0].textContent).toBe('Permagent ID');
    expect(kids[1].textContent!.length).toBeGreaterThan(0);
    expect(host.textContent).not.toMatch(/Chitin|Sovereign|private storage details/i);
  });

  it('lets the header row wrap between the two phrases', () => {
    const body = ruleBody('.forum-passport-head');
    expect(body).toMatch(/display:\s*flex/);
    expect(body, 'the row must be allowed to wrap').toMatch(/flex-wrap:\s*wrap/);
    expect(body, 'a wrapped status needs space above it').toMatch(/row-gap:\s*\d/);
  });

  it('keeps each phrase whole, so a break falls between them and not inside one', () => {
    expect(ruleBody('.forum-passport-head > .eyebrow')).toMatch(/white-space:\s*nowrap/);
    expect(ruleBody('.forum-passport-status')).toMatch(/white-space:\s*nowrap/);
  });

  it('keeps the status on the right whether it shares the line or has its own', () => {
    // `margin-left: auto` right-aligns it beside the eyebrow and, once it has
    // wrapped, still right-aligns it on its own line; space-between would
    // throw a lone wrapped item to the left edge under the eyebrow.
    expect(ruleBody('.forum-passport-status')).toMatch(/margin-left:\s*auto/);
  });
});

describe('Permagent ID', () => {
  it('keeps the configured name and device enrollment separate from live peer proof', async () => {
    loadGroups.mockResolvedValue([group()]);
    const openAgora = vi.fn();
    const render = (peerPresent: boolean) => act(async () => root.render(
      <PassportRoom.Provider value={{ room: { phase: 'connected', peerPresent, trust: 'verified', peerAgent: 'Vega' }, openAgora }}>
        <ForumPassport />
      </PassportRoom.Provider>));
    await render(false);
    expect(host.textContent).toContain('Ada');
    expect(host.textContent).toContain('Aster');
    expect(host.textContent).toContain('public-device-fingerprint');
    expect(host.textContent).toContain('No live peer');
    expect(host.textContent).not.toContain('Vega');
    await render(true);
    expect(host.textContent).toContain('Device verified');
    expect(host.textContent).toContain('Vega');
    act(() => host.querySelector<HTMLButtonElement>('.forum-passport-more')!.click());
    expect(openAgora).toHaveBeenCalledOnce();
  });

  it('recovers from a storage failure and marks expired enrollments without claiming proof', async () => {
    loadGroups.mockRejectedValueOnce(new Error('offline')).mockResolvedValue([group(10)]);
    await act(async () => root.render(<ForumPassport />));
    expect(host.textContent).toContain('Storage unavailable');
    await act(async () => host.querySelector<HTMLButtonElement>('button')!.click());
    expect(host.textContent).toContain('Expired');
    expect(host.textContent).not.toContain('Device verified');
  });

  it('delivers a settings request once, after World becomes visible', () => {
    const enter = vi.fn();
    function World({ visible }: { visible: boolean }) {
      useAgoraIdentityRequest(visible, enter);
      return null;
    }
    navigate.mockReturnValueOnce(false).mockReturnValueOnce(true);
    expect(openIdentityAgora()).toBe(false);
    act(() => root.render(<World visible />));
    expect(enter).not.toHaveBeenCalled();
    act(() => root.render(<World visible={false} />));
    act(() => { expect(openIdentityAgora()).toBe(true); });
    expect(enter).not.toHaveBeenCalled();
    act(() => root.render(<World visible />));
    act(() => root.render(<World visible />));
    expect(enter).toHaveBeenCalledOnce();
  });
});

describe('World control and content materials', () => {
  it('keeps passport content opaque without an independent backdrop filter', () => {
    const body = ruleBody('.forum-passport');
    expect(body).toMatch(/background:\s*var\(--forum-panel\)/);
    expect(body).not.toMatch(/backdrop-filter|color-mix|--forum-glass/);
  });

  it('routes legacy Places rail glass through the shared transparency tokens', () => {
    for (const selector of ['.forum-rail-list', '.forum-rail-handle']) {
      const body = ruleBody(selector);
      expect(body).toMatch(/--forum-glass/);
      expect(body).toMatch(/backdrop-filter:\s*var\(--forum-blur\)/);
      expect(body).toMatch(/-webkit-backdrop-filter:\s*var\(--forum-blur\)/);
      expect(body).not.toMatch(/blur\(\d/);
    }
  });
});
