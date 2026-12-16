import { settleStartup } from './forumStartupTestUtils';
/** @vitest-environment jsdom */
import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
const gpu = vi.hoisted(() => ({ props: null as Record<string, any> | null }));
vi.mock('@react-three/fiber', () => ({ useLoader: Object.assign(() => null, { clear() {} }), Canvas: (props: Record<string, any>) => { gpu.props = props; return <canvas />; } }));
vi.mock('./HeroAgentPortrait', () => ({ HeroAgentPortrait: () => null }));
vi.mock('./ForumConversation', () => ({ ForumConversation: () => null }));
vi.mock('./ForumCapabilities', () => ({ ForumCapabilities: () => null }));
vi.mock('../agents/goalActivity', () => ({ useActiveGoals: () => ({ goals: [], loaded: true }) }));
import { ForumView } from './ForumView';
import { ForumAgents } from './ForumAgents';
import { HeroGardenAgents, HeroGardenDecor } from './HeroGardenKit';
import { HabitatScene } from './HabitatScene';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { ForumStageReady, ForumRevealReady } from './ForumStageStatus';
import { ForumLightingPreparation } from './ForumLightingPreparation';
import { ForumEnvironment } from './ForumEnvironment';
import { KIT_RETRY_DELAYS_MS } from './useKitPart';
import { setReduceMotion } from '../../../styles/tokens';
import { guardForumAssetRequest, resetForumAssetRetryForTests } from './forumAssetRetry';
import { WORLD_ASSET_DEADLINE_MS } from './ForumStageStatus';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root, host: HTMLDivElement;
let manifests: { hero: () => Promise<unknown>; agents: () => Promise<unknown> };
const ok = (version: string) => async () => ({ ok: true, json: async () => ({ version }) });
beforeEach(() => {
  resetForumAssetRetryForTests(); vi.useFakeTimers(); localStorage.clear(); window.history.replaceState({}, '', '/');
  manifests = { hero: ok('hero-kit-v3b'), agents: ok('agents-kit-v4') };
  vi.stubGlobal('fetch', vi.fn(async (url: string) => String(url).includes('agents-v4/manifest') ? manifests.agents() : manifests.hero()));
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); vi.useRealTimers(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });

/** Every element of the given type anywhere in the mocked Canvas' (unrendered) element tree. */
function all(type: unknown): any[] {
  const out: any[] = [];
  const visit = (node: any) => {
    if (Array.isArray(node)) { node.forEach(visit); return; }
    if (!node || typeof node !== 'object') return;
    if (node.type === type) out.push(node);
    if (node.props?.children) visit(node.props.children);
    if (node.props?.fallback) visit(node.props.fallback);
  };
  visit(gpu.props!.children);
  return out;
}
const boot = async () => {
  act(() => root.render(<ForumView />));
  settleStartup();
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  settleStartup();
};
const cover = () => host.querySelector('[data-testid="forum-loading-cover"]');
const garden = () => all(HeroGardenAgents)[0];
/** The error boundary that wraps a given 3D component. */
const boundaryOf = (type: unknown) => all(GardenAssetBoundary).find(b => React.Children.toArray(b.props.children).some((c: any) => c?.type === type || React.Children.toArray(c?.props?.children).some((d: any) => d?.type === type)));
const reportScene = () => {
  const prepare = all(ForumLightingPreparation)[0], environment = all(ForumEnvironment)[0];
  act(() => prepare.props.onPrepared(prepare.props.appearance));
  act(() => environment.props.onApplied(environment.props.request));
  act(() => all(ForumStageReady)[0].props.onReady());
};

it('never mounts the old characters in the garden, whatever the kit is doing', async () => {
  manifests.agents = () => new Promise(() => {}); // the agents manifest is slow
  await boot();
  expect(all(ForumAgents)).toHaveLength(0);
  expect(all(HeroGardenAgents)).toHaveLength(0);
  // a version this build does not accept
  manifests.agents = ok('agents-kit-v0');
  act(() => root.unmount()); root = createRoot(host); await boot();
  expect(all(ForumAgents)).toHaveLength(0);
});

it('mounts the agents only once their manifest is accepted, and keeps the cover up meanwhile', async () => {
  let release!: () => void;
  manifests.agents = () => new Promise(resolve => { release = () => resolve({ ok: true, json: async () => ({ version: 'agents-kit-v4' }) }); });
  await boot();
  expect(all(HeroGardenAgents)).toHaveLength(0);
  expect(cover()?.getAttribute('data-revealed')).toBe('false');
  await act(async () => { release(); await vi.advanceTimersByTimeAsync(0); });
  expect(all(HeroGardenAgents)).toHaveLength(1);
});

it('a failed agents kit is retried with backoff, then reported with a Retry, while the decor and the controls stay', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  await boot();
  expect(all(HeroGardenDecor)).toHaveLength(1);
  for (let i = 0; i <= KIT_RETRY_DELAYS_MS.length; i++) {
    const agentBoundary = boundaryOf(HeroGardenAgents);
    expect(agentBoundary).toBeTruthy();
    act(() => agentBoundary.props.onFailure());
    expect(all(HeroGardenAgents)).toHaveLength(0);
    expect(all(ForumAgents)).toHaveLength(0);
    if (i < KIT_RETRY_DELAYS_MS.length) { await act(async () => { await vi.advanceTimersByTimeAsync(KIT_RETRY_DELAYS_MS[i]); }); settleStartup(); }
  }
  expect(host.textContent).toContain('The agents could not load');
  expect(all(HeroGardenDecor)).toHaveLength(1); // decor untouched by the agents' failure
  expect(host.textContent).toContain('Give a brief'); // agent controls remain
  expect([...host.querySelectorAll('button')].some(b => b.textContent === 'Retry World')).toBe(true);
  await act(async () => { [...host.querySelectorAll('button')].find(b => b.textContent === 'Retry World')!.click(); await vi.advanceTimersByTimeAsync(0); });
  settleStartup();
  expect(host.textContent).not.toContain('The agents could not load');
});

it('a decor failure leaves the agents mounted and the agents keep their own state', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  await boot();
  expect(all(HeroGardenAgents)).toHaveLength(1);
  for (let i = 0; i <= KIT_RETRY_DELAYS_MS.length; i++) {
    act(() => boundaryOf(HeroGardenDecor).props.onFailure());
    expect(all(HeroGardenAgents)).toHaveLength(1);
    if (i < KIT_RETRY_DELAYS_MS.length) { await act(async () => { await vi.advanceTimersByTimeAsync(KIT_RETRY_DELAYS_MS[i]); }); settleStartup(); }
  }
  expect(host.textContent).toContain('Some garden detail could not load');
  expect(all(HeroGardenAgents)).toHaveLength(1);
  expect(all(ForumAgents)).toHaveLength(0);
});

it('reveals once, and only after ground, structures, planting, lighting, decor and agents are all ready', async () => {
  await boot();
  const scene = all(HabitatScene)[0];
  const revealFrames = () => act(() => all(ForumRevealReady)[0].props.onReady());
  const flushCover = () => act(() => { vi.advanceTimersByTime(400); });
  reportScene();
  act(() => garden().props.onBuilt()); act(() => all(HeroGardenDecor)[0].props.onBuilt());
  // agents are built but there is no ground, structure or planting yet: the cover must stay
  expect(all(ForumRevealReady)[0].props.active).toBe(false);
  expect(cover()?.getAttribute('data-revealed')).toBe('false');
  act(() => scene.props.onReady());
  expect(all(ForumRevealReady)[0].props.active).toBe(false);
  act(() => scene.props.onArchitecture());
  expect(all(ForumRevealReady)[0].props.active).toBe(false);
  act(() => scene.props.onPlanting());
  expect(all(ForumRevealReady)[0].props.active).toBe(true);
  expect(cover()?.getAttribute('data-revealed')).toBe('false'); // no frame showing everything has been drawn yet
  revealFrames();
  expect(cover()?.getAttribute('data-revealed')).toBe('true');
  flushCover();
  expect(cover()).toBeNull();
});

it('an incomplete scene is shown after the deadline and says the agents are still arriving, with a Retry', async () => {
  manifests.agents = () => new Promise(() => {}); // never answers
  await boot();
  expect(host.textContent).not.toContain('Still loading the agents');
  await act(async () => { await vi.advanceTimersByTimeAsync(61_000); });
  expect(cover()?.getAttribute('data-revealed') ?? 'gone').not.toBe('false');
  expect(host.textContent).toContain('Still loading the agents');
  expect([...host.querySelectorAll('button')].some(b => b.textContent === 'Retry World')).toBe(true);
  expect(all(ForumAgents)).toHaveLength(0);
});

it('the cover follows Reduce Motion', async () => {
  setReduceMotion(false);
  await boot();
  expect(cover()?.getAttribute('data-reduced')).toBeNull();
  act(() => setReduceMotion(true));
  expect(cover()?.getAttribute('data-reduced')).toBe('true');
  setReduceMotion(null as never);
});

const lightingProps = () => all(ForumLightingPreparation)[0].props;
const completeScene = (opts: { lighting?: boolean } = {}) => {
  const scene = all(HabitatScene)[0];
  if (opts.lighting !== false) reportScene();
  act(() => all(ForumStageReady)[0].props.onReady());
  act(() => { scene.props.onReady(); scene.props.onArchitecture(); scene.props.onPlanting(); });
  act(() => garden()?.props.onBuilt()); act(() => all(HeroGardenDecor)[0]?.props.onBuilt());
};

it('a final lighting failure finishes the scene with a notice instead of holding the cover, and Retry World retries the lighting', async () => {
  await boot();
  const before = lightingProps().attempt;
  act(() => all(ForumStageReady)[0].props.onReady());
  act(() => lightingProps().onFailure(lightingProps().appearance));
  completeScene({ lighting: false });
  expect(all(ForumRevealReady)[0].props.active).toBe(true);
  act(() => all(ForumRevealReady)[0].props.onReady());
  expect(cover()?.getAttribute('data-revealed')).toBe('true');
  expect(host.textContent).toContain('Could not apply');
  await act(async () => { [...host.querySelectorAll('button')].find(b => b.textContent === 'Retry World')!.click(); await vi.advanceTimersByTimeAsync(0); });
  settleStartup();
  expect(lightingProps().attempt).toBe(before + 1);
});

it('a retry of a failed agents kit loads a different URL', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  await boot();
  expect(garden().props.attempt).toBe(0);
  act(() => boundaryOf(HeroGardenAgents).props.onFailure());
  await act(async () => { await vi.advanceTimersByTimeAsync(KIT_RETRY_DELAYS_MS[0]); });
  settleStartup();
  expect(garden().props.attempt).toBe(1);
});

it('hiding the World and coming back during the load neither forces the reveal nor loses the scene', async () => {
  await boot();
  act(() => root.render(<ForumView visible={false} />));
  await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
  expect(cover()?.getAttribute('data-revealed')).toBe('false'); // not forced while nobody is looking
  act(() => root.render(<ForumView />));
  settleStartup();
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  settleStartup();
  completeScene();
  act(() => all(ForumRevealReady)[0].props.onReady());
  expect(cover()?.getAttribute('data-revealed')).toBe('true');
});

it('a restored WebGL context rebuilds the World behind the cover instead of trusting the old scene', async () => {
  await boot();
  completeScene();
  act(() => all(ForumRevealReady)[0].props.onReady());
  expect(cover()?.getAttribute('data-revealed')).toBe('true');
  const before = all(ForumLightingPreparation)[0].props.attempt;
  act(() => all(ForumStageReady)[0].props.onFailure()); // context lost
  expect(host.textContent).toContain('World could not start');
  act(() => all(ForumStageReady)[0].props.onRestored()); // context restored
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  settleStartup(); settleStartup();
  expect(host.textContent).not.toContain('World could not start');
  expect(cover()?.getAttribute('data-revealed')).toBe('false'); // covered again while the World is rebuilt
  expect(all(ForumLightingPreparation)[0].props.attempt).toBe(before + 1); // lighting is prepared (and the environment baked) again
  completeScene({ lighting: false });
  expect(all(ForumRevealReady)[0].props.active).toBe(false); // the old applied lighting does not count: the new bake is awaited
  completeScene();
  expect(all(ForumRevealReady)[0].props.active).toBe(true);
  act(() => all(ForumRevealReady)[0].props.onReady());
  expect(cover()?.getAttribute('data-revealed')).toBe('true');
  // a day and night switch after the reveal never brings the cover back
  act(() => { [...host.querySelectorAll('button')].find(b => b.textContent === 'World appearance')!.click(); });
  const select = host.querySelector('select[aria-label="World lighting"]') as HTMLSelectElement;
  const other = select.value === 'night' ? 'day' : 'night';
  act(() => { Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')!.set!.call(select, other); select.dispatchEvent(new Event('change', { bubbles: true })); });
  settleStartup();
  expect(cover()?.getAttribute('data-revealed')).toBe('true');
});

it('repeated context losses stop rebuilding and leave the notice with Retry', async () => {
  await boot();
  for (let i = 0; i < 4; i++) {
    act(() => all(ForumStageReady)[0].props.onFailure());
    act(() => all(ForumStageReady)[0].props.onRestored());
    settleStartup();
  }
  expect(host.textContent).toContain('World could not start');
  expect([...host.querySelectorAll('button')].some(b => b.textContent === 'Retry World')).toBe(true);
});

it('keeps the canvas inert while the cover is up and releases it at the reveal', async () => {
  await boot();
  const canvasHost = () => host.querySelector('.forum-canvas');
  // the mocked Canvas renders no .forum-canvas element, so give the effect one to act on
  const fake = document.createElement('div'); fake.className = 'forum-canvas'; host.querySelector('.forum-world')!.append(fake);
  act(() => { root.render(<ForumView />); });
  expect(canvasHost()?.hasAttribute('inert')).toBe(true);
  completeScene();
  act(() => all(ForumRevealReady)[0].props.onReady());
  expect(canvasHost()?.hasAttribute('inert')).toBe(false);
});

it('a manual Retry World with healthy kits keeps the same kit URLs, and a failed kit gets a new one', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  await boot();
  // Both kits have loaded, but something else (here: the lighting) is slow, so the cover offers Retry World.
  act(() => garden().props.onBuilt()); act(() => all(HeroGardenDecor)[0].props.onBuilt());
  const { agentKitUrl } = await import('./heroRobot');
  const urls = () => [agentKitUrl(), all(HeroGardenDecor)[0].props.attempt, garden().props.attempt];
  const before = urls();
  const retryButton = () => [...host.querySelectorAll('button')].find(b => b.textContent === 'Retry World');
  for (let i = 0; i < 2; i++) {
    await act(async () => { await vi.advanceTimersByTimeAsync(11_000); });
    expect(retryButton()).toBeTruthy();
    await act(async () => { retryButton()!.click(); await vi.advanceTimersByTimeAsync(0); });
    settleStartup(); await act(async () => { await vi.advanceTimersByTimeAsync(0); }); settleStartup();
    act(() => garden().props.onBuilt()); act(() => all(HeroGardenDecor)[0].props.onBuilt());
  }
  expect(urls()).toEqual(before);
  expect(before.slice(1)).toEqual([0, 0]);
  // a kit that failed does get a different URL
  act(() => boundaryOf(HeroGardenAgents).props.onFailure());
  await act(async () => { await vi.advanceTimersByTimeAsync(KIT_RETRY_DELAYS_MS[0]); });
  settleStartup();
  expect(garden().props.attempt).toBe(1);
  expect(agentKitUrl()).toContain('retry=1');
});

it('a night sky that is merely slow keeps the cover up instead of announcing a failure, and applies when it arrives', async () => {
  localStorage.setItem('permagent.forum.lighting', 'night');
  await boot();
  const prep = () => all(ForumLightingPreparation)[0].props;
  act(() => prep().onFailure('night', 'slow')); // the 5 s patience ran out, the texture is still loading
  completeScene({ lighting: false });
  act(() => all(ForumRevealReady)[0].props.onReady());
  expect(cover()?.getAttribute('data-revealed')).toBe('false');
  expect(host.textContent).not.toContain('Could not apply');
  act(() => prep().onPrepared('night'));
  act(() => all(ForumEnvironment)[0].props.onApplied('night'));
  settleStartup();
  act(() => all(ForumRevealReady)[0].props.onReady());
  expect(cover()?.getAttribute('data-revealed')).toBe('true');
});

it('"World ready." is not announced while the agents are still loading', async () => {
  manifests.agents = () => new Promise(() => {});
  await boot();
  completeScene();
  act(() => all(ForumRevealReady)[0].props.onReady());
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  expect(host.querySelector('.forum-sr-only')?.textContent).toBe('');
});

it('a timed-out texture keeps its notice after the kits have loaded fine', async () => {
  await boot();
  completeScene();
  act(() => all(ForumRevealReady)[0].props.onReady());
  act(() => { guardForumAssetRequest('world/garden-materials/stone.webp', undefined, () => {}); });
  await act(async () => { await vi.advanceTimersByTimeAsync(WORLD_ASSET_DEADLINE_MS); });
  expect(host.textContent).toContain('scenery did not load');
});

it('leaving the campus starts the ground, structure and planting flags over', async () => {
  window.history.replaceState({}, '', '/?campus=1');
  await boot();
  act(() => { [...host.querySelectorAll('button')].find(b => b.textContent === 'World appearance')!.click(); });
  expect([...host.querySelectorAll('button')].some(b => b.textContent === 'Previous campus')).toBe(false);
  act(() => { [...host.querySelectorAll('button')].find(b => b.textContent === 'Compact garden')!.click(); });
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  settleStartup();
  reportScene();
  act(() => garden()?.props.onBuilt?.());
  // Nothing of the new layout has reported yet: the scene is not complete.
  expect(all(ForumRevealReady)[0].props.active).toBe(false);
  const scene = all(HabitatScene)[0];
  act(() => { scene.props.onReady(); scene.props.onArchitecture(); });
  expect(all(ForumRevealReady)[0].props.active).toBe(false); // planting still missing
  act(() => scene.props.onPlanting());
  act(() => garden().props.onBuilt()); act(() => all(HeroGardenDecor)[0].props.onBuilt());
  expect(all(ForumRevealReady)[0].props.active).toBe(true);
});
