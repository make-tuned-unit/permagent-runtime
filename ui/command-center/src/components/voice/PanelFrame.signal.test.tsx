/** @vitest-environment jsdom
 *
 * Lane D: the live meeting panel plays the start and stop signals only for a REAL
 * recording edge (the first snapshot is a silent baseline), through the shared motion layer.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { PanelFrame } from './PanelFrame';
import { feedActivity, motionCoordinator, resetSurfaceActivity } from '../common/useSurfaceMotion';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement; let root: Root;
beforeEach(() => {
  resetSurfaceActivity(); motionCoordinator.reset();
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });
const surface = () => host.querySelector<HTMLElement>('[data-surface]')!;
const feed = (live: boolean, terminal = false) => act(() => { feedActivity({ source: 'meetings', ok: true, entities: live ? [{ id: 'meeting-1', revision: 'live' }] : [], terminalIds: terminal ? ['meeting-1'] : undefined }); });

describe('PanelFrame signal', () => {
  it('plays start on a real recording edge, not on the baseline or an identical update', () => {
    act(() => root.render(<PanelFrame docked={false} label="Meeting in progress" signal>x</PanelFrame>));
    feed(false);
    expect(surface().dataset.signalLast).toBeUndefined();
    feed(true);
    expect(surface().dataset.signalLast).toBe('start');
    feed(true);
    expect(motionCoordinator.stats().admitted).toBe(1);
    expect(host.querySelector('.pa-signal')!.getAttribute('aria-hidden')).toBe('true');
  });
  it('plays stop only for a confirmed end, and a panel without signal never listens', () => {
    act(() => root.render(<PanelFrame docked label="Meeting in progress" signal>x</PanelFrame>));
    feed(true); feed(false, true);
    expect(surface().dataset.signalLast).toBe('stop');
    act(() => root.render(<PanelFrame docked={false} label="Your notes">x</PanelFrame>));
    expect(host.querySelector('.pa-signal')).toBeNull();
  });
  it('a docked panel is a glass card', () => {
    act(() => root.render(<PanelFrame docked label="Meeting in progress" signal>x</PanelFrame>));
    expect(surface().hasAttribute('data-pa-card')).toBe(true);
  });
});
