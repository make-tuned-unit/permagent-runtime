import { sceneChildren, settleStartup, findInScene } from './forumStartupTestUtils';
/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
const gpu = vi.hoisted(() => ({ props: null as Record<string, any> | null }));
vi.mock('@react-three/fiber', () => ({ Canvas: (props: Record<string, any>) => { if (props.className === 'forum-canvas') gpu.props = props; return null; } }));
vi.mock('./HeroAgentPortrait', () => ({ HeroAgentPortrait: () => null }));
vi.mock('./ForumPassport', () => ({ ForumPassport: () => null }));
vi.mock('../shared/useOrchestratorName', () => ({ useOrchestratorName: () => 'Aster' }));
vi.mock('./ForumConversation', () => ({ ForumConversation: () => null }));
vi.mock('./ForumCapabilities', () => ({ ForumCapabilities: () => null }));
vi.mock('../agents/goalActivity', () => ({ useActiveGoals: () => ({ goals: [], loaded: true }) }));
import { ForumView } from './ForumView';
import { HabitatNavigation } from './HabitatScene';
import { ForumLightingPreparation } from './ForumLightingPreparation';
import { ForumEnvironment } from './ForumEnvironment';
import { ForumStageReady, ForumRevealReady } from './ForumStageStatus';
import { HabitatScene } from './HabitatScene';
import { HeroGardenAgents, HeroGardenDecor } from './HeroGardenKit';
import { gardenGateApproach } from './meshPortal';
import { HABITAT_ARRIVAL } from './habitatLayout';
import { ForumWalk } from './ForumWalk';
import { setTheme } from '../../../styles/tokens';
import { useCommandCenter } from '../../../lib/store';
import { getFloatOpen } from '../../../lib/floatHenry';
import { isWorldPanelOpen, isWorldSurfaceVisible } from '../../../lib/floatHenryState';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
let shellWidth = 1024;
class Observer { constructor(private callback: ResizeObserverCallback) {} observe() { this.callback([{ contentRect: { width: shellWidth, height: 640 } }] as ResizeObserverEntry[], this as unknown as ResizeObserver); } disconnect() {} }
beforeEach(() => {
  localStorage.clear(); localStorage.setItem('permagent.forum.lighting', 'day');
  shellWidth = 1024;
  localStorage.setItem('permagent-reduce-motion', 'true');
  window.history.replaceState({}, '', '/'); vi.stubGlobal('fetch', vi.fn(async (url: string) => ({ ok: true, json: async () => ({ version: String(url).includes('agents-v4') ? 'agents-kit-v4' : 'hero-kit-v3b' }) })));
  vi.stubGlobal('ResizeObserver', Observer);
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(() => ({ width: shellWidth, height: 640, top: 0, bottom: 640, left: 0, right: shellWidth, x: 0, y: 0, toJSON: () => ({}) }));
  useCommandCenter.setState({ daemonAuthError: null, chatDockOpen: false, chatLauncherSize: { width: 44, height: 44 } });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals(); act(() => setTheme('dark')); });
/** `reveal` false leaves the scene as it is while loading (the cover is up). */
async function render(reveal = true) {
  await act(async () => root.render(<ForumView />));
  await settleStartup();
  act(() => {
    const children = sceneChildren(gpu.props!);
    children.find((c: any) => c?.type === ForumStageReady).props.onReady();
    children.find((c: any) => c?.type === ForumLightingPreparation).props.onPrepared('day');
  });
  act(() => sceneChildren(gpu.props!).find((c: any) => c?.type === 'group').props.children.find((c: any) => c?.type === ForumEnvironment).props.onApplied('day'));
  if (!reveal) return;
  // Everything the scene reports when it is complete: ground, structures, planting, decor, agents, then a drawn frame.
  await act(async () => { await Promise.resolve(); });
  await settleStartup();
  const scene = () => ({ children: gpu.props!.children });
  act(() => { const habitat = findInScene(scene(), HabitatScene)[0].props; habitat.onReady(); habitat.onArchitecture(); habitat.onPlanting(); });
  act(() => { findInScene(scene(), HeroGardenDecor)[0]?.props.onBuilt?.(); findInScene(scene(), HeroGardenAgents)[0]?.props.onBuilt?.(); });
  act(() => findInScene(scene(), ForumRevealReady)[0].props.onReady());
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 400)); });
}
function button(text: string) { return [...host.querySelectorAll('button')].find(b => b.textContent === text)!; }
function click(text: string) { act(() => button(text).click()); }
it('keeps the same walk mounted with input suspended across workspace leave and return', async () => {
  await render(); click('Walk the world');
  const walk = () => sceneChildren(gpu.props!).find((child: any) => child?.type === ForumWalk);
  const start = walk().props.start;
  expect(walk().props.active).toBe(true);
  act(() => root.render(<ForumView visible={false} />));
  expect(walk().props.active).toBe(false); expect(walk().props.start).toBe(start);
  expect(sceneChildren(gpu.props!).some((child: any) => child?.type === HabitatNavigation)).toBe(false);
  act(() => root.render(<ForumView />));
  expect(walk().props.active).toBe(true); expect(walk().props.start).toBe(start);
  expect(button('Walk the world')).toBeUndefined();
  expect(button('Overview').getAttribute('aria-pressed')).toBe('false');
});
it('enters the Agora directly from the garden and returns on the garden side of the gate', async () => {
  await render(); click('Enter Agora');
  const back=button('Return to the Forum');
  expect(back).toBeTruthy();
  expect(button('Walk the world')).toBeUndefined();
  act(()=>back.click()); click('Walk the world');
  const walk=sceneChildren(gpu.props!).find((child:any)=>child?.type===ForumWalk);
  expect(walk.props.start).toEqual(gardenGateApproach());
  expect(walk.props.gardenGate).toBe(true);
});
it('exposes the desktop avatar toggle in the default World header without starting voice', async () => {
  await render();
  const pin = host.querySelector<HTMLButtonElement>('[aria-label="Float Agent outside World"]')!;
  expect(pin).toBeTruthy();
  expect(pin.tagName).toBe('BUTTON');
  expect(pin.getAttribute('aria-pressed')).toBe('false');
  pin.focus();
  expect(document.activeElement).toBe(pin);
  act(() => {
    pin.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    // Native button activation synthesizes this click for Enter/Space.
    pin.click();
  });
  expect(getFloatOpen()).toBe(true);
  const unpin = host.querySelector<HTMLButtonElement>('[aria-label="Float Agent outside World"]')!;
  expect(unpin.getAttribute('aria-pressed')).toBe('true');
  expect(localStorage.getItem('permagent-voice-start')).toBeNull();
  expect(useCommandCenter.getState().voiceEngine).toBeNull();
});
it('reports the World panel to the float without page visibility, but still pauses its own render on hide', async () => {
  await render();
  expect(isWorldPanelOpen()).toBe(true);
  expect(isWorldSurfaceVisible()).toBe(true);
  // Minimise, Cmd-H or another Space: the page is hidden, the panel is still open.
  Object.defineProperty(document, 'hidden', { configurable: true, value: true });
  act(() => { document.dispatchEvent(new Event('visibilitychange')); });
  expect(isWorldPanelOpen()).toBe(true);
  expect(isWorldSurfaceVisible()).toBe(false);
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
  act(() => { document.dispatchEvent(new Event('visibilitychange')); });
  // Leaving World for another panel releases it.
  act(() => root.render(<ForumView visible={false} />));
  expect(isWorldPanelOpen()).toBe(false);
});
it('arrives at eye level with the desk closed and exposes exactly one explicit overview action while walking', async () => {
  await render(); expect(gpu.props!.camera.position).toEqual(HABITAT_ARRIVAL.position);
  expect(gpu.props!.camera).toMatchObject({ fov: 72, near: .25, far: 6000 });
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('closed');
  expect(localStorage.getItem('permagent.forum.desk')).toBeNull();
  expect(button('Overview').getAttribute('aria-pressed')).toBe('false');
  expect(sceneChildren(gpu.props!).find((c: any) => c?.type === HabitatNavigation).props.overview).toBe(false);
  click('Walk the world'); expect(button('Walk the world')).toBeUndefined();
  expect([...host.querySelectorAll('button')].filter(b => /overview/i.test(b.textContent ?? ''))).toHaveLength(1);
  click('Overview'); expect(button('Overview').getAttribute('aria-pressed')).toBe('true');
  expect(sceneChildren(gpu.props!).find((c: any) => c?.type === HabitatNavigation).props.overview).toBe(true);
});
it('walks from the bank facing the cascade and can return directly to Water garden', async () => {
  await render();
  click('Water garden'); click('Walk the world');
  const walk = sceneChildren(gpu.props!).find((c: any) => c?.type === ForumWalk).props;
  expect(walk.start).toEqual([1.25, 0, -3.9]);
  expect(walk.heading).toBeCloseTo(Math.atan2(-4.2, 3.25));
  expect(button('Water garden').getAttribute('aria-pressed')).toBe('false');
  click('Water garden');
  const nav = sceneChildren(gpu.props!).find((c: any) => c?.type === HabitatNavigation).props;
  expect(nav).toMatchObject({ waterGarden: true, follow: null, focusAgent: null, overview: false });
  click('Enter Agora');
  expect(button('Water garden')).toBeUndefined();
});
it('preserves the chosen place, desk and explicit overview across workspace leave and return', async () => {
  await render(); click('Agent desk');
  const archive = [...host.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find(b => b.textContent?.includes('Garden archive'))!;
  act(() => archive.click());
  const navigation = () => sceneChildren(gpu.props!).find((c: any) => c?.type === HabitatNavigation).props;
  expect(navigation().district.id).toBe('gallery');
  act(() => root.render(<ForumView visible={false} />));
  act(() => root.render(<ForumView />));
  expect(navigation().district.id).toBe('gallery'); expect(navigation().overview).toBe(false);
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('open');
  click('Overview'); const revision = navigation().overviewRevision;
  act(() => root.render(<ForumView visible={false} />)); act(() => root.render(<ForumView />));
  expect(navigation().overview).toBe(true); expect(navigation().overviewRevision).toBe(revision);
  click('Overview'); expect(navigation().overviewRevision).toBe(revision + 1);
});
it.each(['open', 'closed', 'invalid', null])('only restores an explicit desk preference at launch: %s', async preference => {
  if (preference) localStorage.setItem('permagent.forum.desk', preference);
  await render();
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe(preference === 'open' ? 'open' : 'closed');
});
it('keeps automatic desk opening in-session without making it a launch default', async () => {
  await render(); click('Give a brief');
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('open');
  act(() => root.render(<ForumView visible={false} />)); act(() => root.render(<ForumView />));
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('open');
  expect(localStorage.getItem('permagent.forum.desk')).toBeNull();
  act(() => root.unmount()); root = createRoot(host); await render();
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('closed');
});
it('persists only the deliberate desk toggle and starts a new camera session at arrival', async () => {
  await render(); click('Agent desk'); click('Overview');
  expect(localStorage.getItem('permagent.forum.desk')).toBe('open');
  act(() => root.unmount()); root = createRoot(host); await render();
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('open');
  expect(button('Overview').getAttribute('aria-pressed')).toBe('false');
  click('Agent desk'); expect(localStorage.getItem('permagent.forum.desk')).toBe('closed');
});
it('opens lighting directly from the HUD and Escape closes only appearance, restoring focus', async () => {
  await render(); click('Agent desk'); click('World appearance');
  const select = host.querySelector<HTMLSelectElement>('[aria-label="World lighting"]')!;
  expect(select.closest('[role="dialog"]')?.hasAttribute('hidden')).toBe(false);
  expect(document.activeElement).toBe(select);
  act(() => select.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })));
  expect(select.closest('[role="dialog"]')?.hasAttribute('hidden')).toBe(true);
  expect(document.activeElement).toBe(button('World appearance'));
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('open');
  expect(host.querySelector('.agent-desk-body')?.textContent).toContain('World details & attribution');
});
it('keeps Close outside the scrolling desk body and preserves its focus return', async () => {
  await render(); click('Agent desk');
  const body = host.querySelector<HTMLElement>('.agent-desk-body')!;
  const close = host.querySelector<HTMLButtonElement>('[aria-label="Close agent desk"]')!;
  expect(body.contains(close)).toBe(false); expect(body.style.overflowY).toBe('auto');
  expect(close.parentElement!.style.position).toBe('sticky');
  body.scrollTop = 1000; act(() => close.click());
  expect(document.activeElement).toBe(button('Agent desk'));
  expect(host.querySelector('.forum-shell')?.getAttribute('data-desk')).toBe('closed');
});
it('DOM World loading, cover up', async () => {
  act(() => setTheme('dark'));
  await render(false);
  expect(host.querySelector('[data-testid="forum-loading-cover"]')).toBeTruthy();
  expect(host).toMatchSnapshot();
});
it('DOM World revealed, cover gone', async () => {
  await render();
  expect(host.querySelector('[data-testid="forum-loading-cover"]')).toBeNull();
  expect(host.querySelector('.forum-sr-only')?.textContent).toBe('World ready.');
});
for (const [width, height] of [[1280, 800], [1024, 640]]) for (const theme of ['dark', 'silver'] as const) for (const dock of [false, true]) for (const screen of ['arrival', 'overview', 'appearance', 'desk', 'overview-desk'] as const) {
  it(`DOM World ${screen} ${width}x${height} ${theme} dock-${dock ? 'open' : 'closed'}`, async () => {
    Object.defineProperties(window, { innerWidth: { configurable: true, value: width }, innerHeight: { configurable: true, value: height } });
    shellWidth = width - 240 - (dock ? (width < 1200 ? 320 : 384) : 0);
    host.style.width = `${shellWidth}px`; host.style.height = `${height - 28}px`;
    act(() => { setTheme(theme); useCommandCenter.setState({ chatDockOpen: dock, chatLauncherSize: dock ? null : { width: 44, height: 44 } }); });
    await render(); if (screen.startsWith('overview')) click('Overview'); if (screen.includes('desk')) click('Agent desk'); if (screen === 'appearance') click('World appearance');
    expect(host).toMatchSnapshot();
  });
}

it('clears World controls temporarily without losing camera or desk preferences', async () => {
  await render();
  click('Overview');
  const world = host.querySelector('.forum-world')!;
  const dock = host.querySelector('.habitat-agent-dock');
  click('Hide controls');
  expect(world.getAttribute('data-unobstructed')).toBe('true');
  expect(button('Show controls').getAttribute('aria-pressed')).toBe('true');
  const external = document.createElement('input');
  document.body.appendChild(external);
  act(() => { external.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
  external.remove();
  expect(world.getAttribute('data-unobstructed')).toBe('true');
  act(() => { window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })); });
  expect(world.hasAttribute('data-unobstructed')).toBe(false);
  expect(host.querySelector('.habitat-agent-dock')).toBe(dock);
  expect(button('Overview').getAttribute('aria-pressed')).toBe('true');
  expect(localStorage.getItem('permagent.forum.desk')).toBeNull();
  click('Hide controls');
  click('Show controls');
  expect(world.hasAttribute('data-unobstructed')).toBe(false);
});

it('stops following without resetting the camera the user just framed', async () => {
  await render();
  const navigation = () => sceneChildren(gpu.props!).find((c: any) => c?.type === HabitatNavigation).props;
  click('Movement +');
  click('Follow');
  const subject = navigation().focusAgent;
  expect(navigation().follow).toBe(subject.id);
  click('Stop following');
  expect(navigation().follow).toBeNull();
  expect(navigation().focusAgent).toBe(subject);
});

it('scopes destination picking to the visible movement controls and lets Escape cancel it', async () => {
  await render();
  click('Movement +');
  click('Move agent');
  const escape = (target: EventTarget) => {
    const event = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    act(() => { target.dispatchEvent(event); });
    return event.defaultPrevented;
  };
  const external = document.createElement('input');
  document.body.appendChild(external);
  expect(escape(external)).toBe(false);
  external.remove();
  expect(button('Cancel destination')).toBeDefined();
  expect(escape(button('Cancel destination'))).toBe(true);
  expect(button('Cancel destination')).toBeUndefined();
  click('Move agent');
  click('Agent desk');
  click('Agent desk');
  expect(button('Cancel destination')).toBeUndefined();
  click('Movement +');
  click('Move agent');
  act(() => root.render(<ForumView visible={false} />));
  act(() => root.render(<ForumView />));
  expect(button('Cancel destination')).toBeUndefined();
});
