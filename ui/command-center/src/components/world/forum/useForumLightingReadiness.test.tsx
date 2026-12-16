/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it } from 'vitest';
import { useForumLightingReadiness } from './useForumLightingReadiness';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

it('a "slow" report never replaces a final failure, and a final failure replaces a slow one', () => {
  let api!: ReturnType<typeof useForumLightingReadiness>;
  function Probe() { api = useForumLightingReadiness('night'); return null; }
  const host = document.createElement('div'); const root = createRoot(host);
  act(() => root.render(<Probe />));
  act(() => api.failed('night', 'slow'));
  expect([api.error, api.slow]).toEqual([true, true]);
  act(() => api.failed('night'));
  expect([api.error, api.slow]).toEqual([true, false]);
  act(() => api.failed('night', 'slow'));
  expect([api.error, api.slow]).toEqual([true, false]); // still final
  act(() => api.prepared('night'));
  expect(api.error).toBe(false);
  act(() => root.unmount());
});
