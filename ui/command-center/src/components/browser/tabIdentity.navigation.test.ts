import { describe, expect, it } from 'vitest';
import { browserNavigationReady, browserNavigationTiming, updateBrowserPageLoadState } from './tabIdentity';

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

describe('app-observed main-frame timing', () => {
  const url = 'https://example.test/';

  it('times the final committed generation, including an early finish before tab selection', () => {
    const first = updateBrowserPageLoadState(undefined, url, true, 15);
    const redirect = updateBrowserPageLoadState(first, url + 'home', true, 31.8);
    const done = updateBrowserPageLoadState(redirect, url + 'home', false, 94.2);
    const timing = { navigation_generation: 2, open_to_commit_ms: 21, commit_to_finish_ms: 62 };
    expect(browserNavigationTiming(10, done)).toEqual(timing);
    const duplicate = updateBrowserPageLoadState(done, url + 'home', false, 255);
    expect(browserNavigationTiming(10, duplicate)).toEqual(timing);
    expect(browserNavigationTiming(10, updateBrowserPageLoadState(done, url, true, 300))).toBeUndefined();
  });

  it('omits stale, unfinished, unpaired and mismatched observations', () => {
    const started = updateBrowserPageLoadState(undefined, url, true, 8);
    const done = updateBrowserPageLoadState(started, url, false, 20);
    expect(browserNavigationTiming(12, done)).toBeUndefined();
    expect(browserNavigationTiming(0, started)).toBeUndefined();
    expect(browserNavigationTiming(0, updateBrowserPageLoadState(undefined, url, false, 20))).toBeUndefined();
    expect(browserNavigationTiming(0, updateBrowserPageLoadState(started, url + 'old', false, 20))).toBeUndefined();
    expect(browserNavigationTiming(undefined, done)).toBeUndefined();
  });

  it('rejects invalid clocks and preserves legitimate sub-millisecond durations', () => {
    const start = updateBrowserPageLoadState(undefined, url, true, 32);
    const finished = (at: number) => updateBrowserPageLoadState(start, url, false, at);
    for (const at of [31, NaN, Infinity]) expect(browserNavigationTiming(10, finished(at))).toBeUndefined();
    expect(browserNavigationTiming(NaN, finished(50))).toBeUndefined();
    expect(browserNavigationTiming(31.8, finished(32.1))).toEqual({
      navigation_generation: 1, open_to_commit_ms: 0, commit_to_finish_ms: 0,
    });
  });
});
