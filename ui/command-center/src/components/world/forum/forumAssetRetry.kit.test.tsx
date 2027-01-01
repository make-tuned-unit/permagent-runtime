/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { clearForumAsset, guardForumAssetRequest, noteForumAssetLoaded, noteForumAssetRequest, resetForumAssetRetryForTests, useForumAssetHealth } from './forumAssetRetry';
import { WORLD_ASSET_DEADLINE_MS } from './ForumStageStatus';
import { ForumStageStatus } from './ForumStageStatus';
import { getWorldAgents, withKitAttempt, agentKitUrl, AGENT_V4_KIT_URL } from './heroRobot';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
beforeEach(() => { resetForumAssetRetryForTests(); vi.useFakeTimers(); localStorage.clear(); window.history.replaceState({}, '', '/'); });
afterEach(() => { vi.useRealTimers(); });

it('clearing one asset never drops a kit that loaded fine (the portraits and the Agora share it)', () => {
  const loadedClear = vi.fn(), failedClear = vi.fn();
  noteForumAssetRequest('gltf:kit.glb', ['kit.glb'], loadedClear); noteForumAssetLoaded('kit.glb');
  noteForumAssetRequest('gltf:hung.glb', ['hung.glb'], failedClear);
  clearForumAsset('kit.glb'); clearForumAsset('hung.glb');
  expect(loadedClear).not.toHaveBeenCalled();
  expect(failedClear).toHaveBeenCalledTimes(1);
});

it('a retry asks for a different URL, so it cannot join the request that hung', () => {
  expect(withKitAttempt('a.glb?v=1', 0)).toBe('a.glb?v=1');
  expect(withKitAttempt('a.glb?v=1', 2)).toBe('a.glb?v=1&retry=2');
  expect(withKitAttempt('a.glb', 1)).toBe('a.glb?retry=1');
  expect(agentKitUrl(0)).toBe(AGENT_V4_KIT_URL);
  expect(agentKitUrl(1)).not.toBe(AGENT_V4_KIT_URL);
});

it('a timed-out texture stays reported, while a kit that timed out and then loaded on its retry URL stops being reported', () => {
  const seen: { n: number } = { n: 0 };
  function Probe() { seen.n = useForumAssetHealth().timedOut; return null; }
  const host = document.createElement('div'); const root = createRoot(host);
  act(() => root.render(<Probe />));
  act(() => { guardForumAssetRequest('world/stone.webp', undefined, () => {}); guardForumAssetRequest('world/agents-v4/agents-v4.glb?v=1', undefined, () => {}); });
  act(() => { vi.advanceTimersByTime(WORLD_ASSET_DEADLINE_MS); });
  expect(seen.n).toBe(2);
  let loaded = false;
  act(() => { guardForumAssetRequest('world/agents-v4/agents-v4.glb?v=1&retry=1', () => { loaded = true; }, () => {}).onLoad({}); });
  expect(loaded).toBe(true);
  expect(seen.n).toBe(1); // the texture is still outstanding
  act(() => root.unmount());
});

it('a stored world-agents value no longer selects the old robots; the URL parameter still does, for development', () => {
  localStorage.setItem('permagent.world.agents', 'v3');
  expect(getWorldAgents()).toBe('v4');
  window.history.replaceState({}, '', '/?worldAgents=v3');
  expect(getWorldAgents()).toBe('v3');
});

it('the status box announces failure once (alert) and loading politely (status), never both', () => {
  const host = document.createElement('div'); document.body.append(host); const root = createRoot(host);
  act(() => root.render(<ForumStageStatus state="failed" onRetry={() => {}} />));
  const alert = host.querySelector('[role=alert]')!;
  expect(alert).toBeTruthy(); expect(alert.getAttribute('aria-live')).toBeNull();
  act(() => root.render(<ForumStageStatus state="loading" onRetry={() => {}} />));
  expect(host.querySelector('[role=alert]')).toBeNull();
  expect(host.querySelector('[role=status]')).toBeTruthy();
  act(() => root.unmount()); host.remove();
});
