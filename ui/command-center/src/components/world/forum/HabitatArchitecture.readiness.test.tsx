/** @vitest-environment jsdom */
import { Suspense, act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { Texture } from 'three';

const fixture = vi.hoisted(() => ({
  group: {}, applyMaps: vi.fn(), load: vi.fn(),
}));
vi.mock('./useForumBuild', () => ({ useForumBuild: () => fixture }));
vi.mock('./useForumTexture', () => ({ useForumTexture: fixture.load }));
vi.mock('./CraftedLibrary', () => ({ CraftedLibrary: () => null }));
vi.mock('./CraftedDesks', () => ({ CraftedDesks: () => null }));

import { HabitatArchitecture } from './HabitatArchitecture';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

it('shows architecture during texture upload and finishes the same meshes without restarting the build', async () => {
  let settle!: () => void;
  const pending = new Promise<void>(resolve => { settle = resolve; });
  fixture.load.mockImplementation(() => { throw pending; });
  const onReady = vi.fn();
  const host = document.createElement('div');
  const root = createRoot(host);
  const photos = Array.from({length: 9}, () => new Texture());
  try {
    await act(async () => {
      root.render(<Suspense fallback="loading"><HabitatArchitecture onReady={onReady}/></Suspense>);
    });
    const group = host.querySelector('primitive');
    expect(group).not.toBeNull();
    expect(onReady).toHaveBeenCalledOnce();
    expect(fixture.applyMaps).not.toHaveBeenCalled();
    fixture.load.mockReturnValue(photos);
    await act(async () => { settle(); await pending; });
    expect(fixture.applyMaps).toHaveBeenCalledWith(photos);
    expect(host.querySelector('primitive')).toBe(group);
    expect(onReady).toHaveBeenCalledOnce();
  } finally {
    act(() => root.unmount());
    photos.forEach(texture => texture.dispose());
  }
});
