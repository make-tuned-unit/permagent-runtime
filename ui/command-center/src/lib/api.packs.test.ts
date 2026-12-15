import { afterEach, expect, it, vi } from 'vitest';
import { api } from './api';

afterEach(() => { vi.unstubAllGlobals(); });

it('binds the role-routing write to the exact reviewed mappings', async () => {
  vi.stubGlobal('window', { location: { hash: '', pathname: '/', search: '' } });
  vi.stubGlobal('localStorage', { getItem: () => 'tok-test', setItem: () => undefined });
  const expected = [{ role: 'edit', provider: 'custom', model: 'small' }];
  const fetchMock = vi.fn(async () => Response.json({ applied: expected }));
  vi.stubGlobal('fetch', fetchMock);
  await expect(api.applyPacks(expected)).resolves.toEqual({ applied: expected });
  expect(fetchMock).toHaveBeenCalledWith(expect.stringContaining('/api/packs/apply'), expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ expected }),
  }));
});
