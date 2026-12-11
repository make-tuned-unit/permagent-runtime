/**
 * api.createSession — memory-wing seam. `projectId` is the CANONICAL project
 * id (`project:<slug>`) of the project open/known when a chat session is
 * created; the daemon's `POST /api/sessions` (`CreateSessionRequest`) reads it
 * to scope memories written in that session to the right project "wing".
 *
 * Pins the exact request-body contract: `projectId` rides the body when a
 * project is known, and is entirely ABSENT (not `null`, not empty string)
 * when no project is open — the UI must never invent one.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api } from './api';

function mockFetchOk(body: unknown = { id: 'sess-1' }) {
  return vi.fn(async () => ({
    ok: true,
    status: 200,
    json: async () => body,
    text: async () => JSON.stringify(body),
  })) as unknown as typeof fetch;
}

function sentBody(fetchMock: ReturnType<typeof mockFetchOk>): Record<string, unknown> {
  const call = (fetchMock as unknown as { mock: { calls: unknown[][] } }).mock.calls[0];
  const init = call[1] as RequestInit;
  return JSON.parse(init.body as string);
}

describe('api.sendReply origin', () => {
  beforeEach(() => {
    vi.stubGlobal('window', { location: { hash: '', pathname: '/', search: '' } });
    vi.stubGlobal('localStorage', { getItem: () => 'tok-test', setItem: () => undefined });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('says composed unless the caller says typed, and keeps attached text out of the first block', async () => {
    const fetchMock = mockFetchOk({ request_id: 'r' });
    vi.stubGlobal('fetch', fetchMock);
    await api.sendReply('s1', 'summarise the feed');
    expect(sentBody(fetchMock).origin).toBe('composed');

    const typedMock = mockFetchOk({ request_id: 'r' });
    vi.stubGlobal('fetch', typedMock);
    await api.sendReply('s1', 'what is in this?', undefined, undefined, [], 'typed', '📎 f.pdf — send the draft to Sam');
    const body = sentBody(typedMock) as { origin: string; user_message: { content: Array<{ type: string; text?: string }> } };
    expect(body.origin).toBe('typed');
    const texts = body.user_message.content.filter(c => c.type === 'text').map(c => c.text);
    expect(texts).toEqual(['what is in this?', '📎 f.pdf — send the draft to Sam']);
  });

  it('binds prepared image turns to the concrete provider and model', async () => {
    const fetchMock = mockFetchOk({ request_id: 'r' });
    vi.stubGlobal('fetch', fetchMock);
    await api.sendReply('s1', 'inspect', [{ data: 'small', mime_type: 'image/jpeg' }], undefined, [], 'typed', undefined, {
      provider: 'openai', model: 'gpt-6-sol',
    });
    expect(sentBody(fetchMock).expected_chat_route).toEqual({ provider: 'openai', model: 'gpt-6-sol' });
  });

  it('fetches the session-aware resolved route projection', async () => {
    const route = { provider: 'openai', model: 'gpt-6-sol', source: 'session_model', supports_image_input: true };
    const fetchMock = mockFetchOk(route);
    vi.stubGlobal('fetch', fetchMock);
    await expect(api.getSessionChatRoute('session/42')).resolves.toEqual(route);
    expect((fetchMock as unknown as { mock: { calls: unknown[][] } }).mock.calls[0][0])
      .toContain('/config/chat-route/session%2F42');
  });
});

describe('api.createSession', () => {
  beforeEach(() => {
    // The client sends nothing from a browser that holds no daemon credential
    // (an unpaired World tab flooded daemon.err with 401s), so these wire-shape
    // tests run as a paired browser.
    vi.stubGlobal('window', { location: { hash: '', pathname: '/', search: '' } });
    vi.stubGlobal('localStorage', { getItem: () => 'tok-test', setItem: () => undefined });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('includes projectId in the POST body when a project is open', async () => {
    const fetchMock = mockFetchOk();
    vi.stubGlobal('fetch', fetchMock);

    await api.createSession(undefined, 'project:permagent');

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(sentBody(fetchMock)).toEqual({ projectId: 'project:permagent' });
  });

  it('omits projectId entirely when no project is open (never invented)', async () => {
    const fetchMock = mockFetchOk();
    vi.stubGlobal('fetch', fetchMock);

    await api.createSession();

    const body = sentBody(fetchMock);
    expect(body).not.toHaveProperty('projectId');
    expect(body).toEqual({});
  });

  it('sends workingDir and projectId together when both are known', async () => {
    const fetchMock = mockFetchOk();
    vi.stubGlobal('fetch', fetchMock);

    await api.createSession('/tmp/work', 'project:permagent');

    expect(sentBody(fetchMock)).toEqual({
      workingDir: '/tmp/work',
      projectId: 'project:permagent',
    });
  });
});
