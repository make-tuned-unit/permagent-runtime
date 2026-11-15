import { describe, expect, it } from 'vitest';
import { browserNavigationReady, updateBrowserPageLoadState } from './tabIdentity';

describe('browser navigation readiness', () => {
  it('advances generation at commit and marks it ready only after finish', () => {
    const committed = updateBrowserPageLoadState(
      undefined,
      'https://appointments.example.test/november',
      true,
    );
    expect(committed).toEqual({
      generation: 1,
      url: 'https://appointments.example.test/november',
      committed: true,
      loading: true,
    });

    const redirectedCommit = updateBrowserPageLoadState(
      committed,
      'https://tires.example.test/home',
      true,
    );
    expect(redirectedCommit.generation).toBe(2);
    expect(redirectedCommit.loading).toBe(true);

    const finished = updateBrowserPageLoadState(
      redirectedCommit,
      'https://tires.example.test/home',
      false,
    );
    expect(finished).toEqual({
      generation: 2,
      url: 'https://tires.example.test/home',
      committed: true,
      loading: false,
    });
  });

  it('does not claim readiness when finish arrives without a commit', () => {
    expect(updateBrowserPageLoadState(undefined, 'https://example.test/', false)).toEqual({
      generation: 0,
      url: 'https://example.test/',
      committed: false,
      loading: false,
    });
  });

  it('waits for React tab selection, the read bridge, and the final redirected load', () => {
    const loading = updateBrowserPageLoadState(
      undefined,
      'https://appointments.example.test/november',
      true,
    );
    const redirected = updateBrowserPageLoadState(
      loading,
      'https://tires.example.test/home',
      true,
    );
    const finished = updateBrowserPageLoadState(
      redirected,
      'https://tires.example.test/home',
      false,
    );
    const base = {
      tabId: 'new-tab',
      webviewId: 'native-7',
      minimumGeneration: 0,
      activeTabId: 'new-tab',
      activeTabWebviewId: 'native-7',
      readBridgeWebviewId: 'native-7',
      page: finished,
    };

    expect(browserNavigationReady({ ...base, activeTabId: 'old-tab' })).toBe(false);
    expect(browserNavigationReady({ ...base, readBridgeWebviewId: 'old-view' })).toBe(false);
    expect(browserNavigationReady({ ...base, page: redirected })).toBe(false);
    expect(browserNavigationReady({ ...base, page: { ...finished, committed: false } })).toBe(false);
    expect(browserNavigationReady({ ...base, minimumGeneration: finished.generation })).toBe(false);
    expect(browserNavigationReady({ ...base, webviewId: 'different-view' })).toBe(false);
    expect(browserNavigationReady(base)).toBe(true);
  });

  it('rejects a reused webview stale finish, then accepts its fresh redirected navigation', () => {
    const oldCommit = updateBrowserPageLoadState(
      undefined,
      'https://old.test/page',
      true,
    );
    const oldFinished = updateBrowserPageLoadState(
      oldCommit,
      'https://old.test/page',
      false,
    );
    const base = {
      tabId: 'new-tab',
      webviewId: 'reused-native-view',
      minimumGeneration: oldFinished.generation,
      activeTabId: 'new-tab',
      activeTabWebviewId: 'reused-native-view',
      readBridgeWebviewId: 'reused-native-view',
    };

    // A delayed finish callback does not advance the generation and must not
    // let the prior page satisfy this request.
    const lateFinish = updateBrowserPageLoadState(
      oldFinished,
      'https://old.test/page',
      false,
    );
    expect(lateFinish.generation).toBe(oldFinished.generation);
    expect(browserNavigationReady({ ...base, page: lateFinish })).toBe(false);

    const freshStart = updateBrowserPageLoadState(
      lateFinish,
      'https://appointments.test/new',
      true,
    );
    const redirectedStart = updateBrowserPageLoadState(
      freshStart,
      'https://checkout.example.test/session',
      true,
    );
    const redirectedFinish = updateBrowserPageLoadState(
      redirectedStart,
      'https://checkout.example.test/session',
      false,
    );
    expect(redirectedFinish.generation).toBeGreaterThan(oldFinished.generation);
    expect(browserNavigationReady({ ...base, page: redirectedFinish })).toBe(true);
  });
});
