import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./api', () => ({
  api: { getVoiceHomeSession: vi.fn(), createSession: vi.fn() },
}));

import { api } from './api';
import { forgetVoiceSession, resetVoiceHomeSession, resolveVoiceHomeSession, setCachedCurrentChatSession } from './voiceHomeSession';

const home = vi.mocked(api.getVoiceHomeSession);
const create = vi.mocked(api.createSession);

function memoryStorage() {
  const m = new Map<string, string>();
  return {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => void m.set(k, v),
    removeItem: (k: string) => void m.delete(k),
  };
}

describe('resolveVoiceHomeSession', () => {
  beforeEach(() => {
    resetVoiceHomeSession();
    home.mockReset();
    create.mockReset();
    vi.stubGlobal('localStorage', memoryStorage());
  });
  afterEach(() => { vi.unstubAllGlobals(); });

  it('uses the daemon voice-home session and caches it', async () => {
    home.mockResolvedValue({ session_id: 'voice-1', name: 'Henry — voice', created: false });
    expect(await resolveVoiceHomeSession()).toBe('voice-1');
    expect(await resolveVoiceHomeSession()).toBe('voice-1');
    expect(home).toHaveBeenCalledTimes(1);
    expect(create).not.toHaveBeenCalled();
  });

  it('shares one in-flight request between concurrent callers', async () => {
    home.mockResolvedValue({ session_id: 'voice-1', name: 'n', created: true });
    const [a, b] = await Promise.all([resolveVoiceHomeSession(), resolveVoiceHomeSession()]);
    expect(a).toBe(b);
    expect(home).toHaveBeenCalledTimes(1);
  });

  it('keeps an explicit B cache selection when an older A resolver completes', async () => {
    let finish!: (value: { session_id: string; name: string; created: boolean }) => void;
    home.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    const staleA = resolveVoiceHomeSession();
    setCachedCurrentChatSession('session-B');
    expect(await resolveVoiceHomeSession()).toBe('session-B');
    finish({ session_id: 'session-A', name: 'A', created: false });
    await expect(staleA).resolves.toBe('session-A');
    expect(await resolveVoiceHomeSession()).toBe('session-B');
  });

  it('does not let a reset resolver clear a newer in-flight request', async () => {
    let finishOld!: (value: { session_id: string; name: string; created: boolean }) => void;
    let finishNew!: (value: { session_id: string; name: string; created: boolean }) => void;
    home.mockReturnValueOnce(new Promise(resolve => { finishOld = resolve; }))
      .mockReturnValueOnce(new Promise(resolve => { finishNew = resolve; }));
    const old = resolveVoiceHomeSession();
    resetVoiceHomeSession();
    const fresh = resolveVoiceHomeSession();
    finishOld({ session_id: 'old-A', name: 'A', created: false });
    await expect(old).resolves.toBe('old-A');
    // The second call must still share the newer request, not start request 3.
    const sharedFresh = resolveVoiceHomeSession();
    expect(home).toHaveBeenCalledTimes(2);
    finishNew({ session_id: 'new-B', name: 'B', created: false });
    await expect(Promise.all([fresh, sharedFresh])).resolves.toEqual(['new-B', 'new-B']);
  });

  it('falls back to a fresh plain chat when the daemon route fails, and reuses it', async () => {
    home.mockRejectedValue(new Error('404'));
    create.mockResolvedValue({ id: 'fresh-1' } as never);
    expect(await resolveVoiceHomeSession()).toBe('fresh-1');
    resetVoiceHomeSession();
    expect(await resolveVoiceHomeSession()).toBe('fresh-1');
    expect(create).toHaveBeenCalledTimes(1);
    // Created with no working dir and no project: never a coding session.
    expect(create).toHaveBeenCalledWith();
  });

  it('rejects a home removed before its lookup completed', async () => {
    home.mockResolvedValueOnce({ session_id: 'old', name: 'old', created: false })
      .mockResolvedValueOnce({ session_id: 'new', name: 'new', created: true });
    const lookup = resolveVoiceHomeSession();
    forgetVoiceSession('old');
    await expect(lookup).rejects.toThrow('deleted');
    expect(await resolveVoiceHomeSession()).toBe('new');
  });

  it('forgets a deleted offline fallback without dropping the next session on a repeated event', async () => {
    home.mockRejectedValue(new Error('down'));
    create.mockResolvedValueOnce({ id: 'deleted' } as never).mockResolvedValueOnce({ id: 'new' } as never);
    expect(await resolveVoiceHomeSession()).toBe('deleted');
    expect(forgetVoiceSession('other')).toBe(false);
    expect(forgetVoiceSession('deleted')).toBe(true);
    expect(await resolveVoiceHomeSession()).toBe('new');
    expect(forgetVoiceSession('deleted')).toBe(false);
    expect(await resolveVoiceHomeSession()).toBe('new');
    expect(create).toHaveBeenCalledTimes(2);
  });

  it('prefers the daemon again once it answers, dropping the fallback', async () => {
    home.mockRejectedValueOnce(new Error('down'));
    create.mockResolvedValue({ id: 'fresh-1' } as never);
    await resolveVoiceHomeSession();
    resetVoiceHomeSession();
    home.mockResolvedValue({ session_id: 'voice-9', name: 'n', created: false });
    expect(await resolveVoiceHomeSession()).toBe('voice-9');
  });

  it('rejects (and does not cache) when both paths fail', async () => {
    home.mockRejectedValue(new Error('down'));
    create.mockRejectedValue(new Error('down'));
    await expect(resolveVoiceHomeSession()).rejects.toThrow('down');
    home.mockResolvedValue({ session_id: 'voice-2', name: 'n', created: false });
    expect(await resolveVoiceHomeSession()).toBe('voice-2');
  });
});
