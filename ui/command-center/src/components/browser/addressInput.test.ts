/** @vitest-environment jsdom */
import { beforeEach, describe, expect, it } from 'vitest';
import { SEARCH_TEMPLATE_KEY, DUCKDUCKGO_SEARCH, GOOGLE_SEARCH, getSearchTemplate, resolveAddress } from './addressInput';

beforeEach(() => localStorage.clear());

describe('resolveAddress', () => {
  it('opens URLs and hostnames with no search engine configured', () => {
    expect(resolveAddress('https://example.org/a', null)).toEqual({ kind: 'url', url: 'https://example.org/a' });
    expect(resolveAddress('example.org', null)).toEqual({ kind: 'url', url: 'https://example.org/' });
    expect(resolveAddress('localhost:3000/x', null)).toEqual({ kind: 'url', url: 'http://localhost:3000/x' });
  });

  it('searches with DuckDuckGo when no engine has been configured', () => {
    expect(resolveAddress('best pizza near me', null)).toEqual({ kind: 'url', url: 'https://duckduckgo.com/?q=best%20pizza%20near%20me' });
  });

  it('uses the user-configured engine for free text', () => {
    expect(resolveAddress('a b', 'https://search.example/?q=%s')).toEqual({ kind: 'url', url: 'https://search.example/?q=a%20b' });
  });

  it('only a well-formed stored template counts', () => {
    expect(getSearchTemplate()).toBe(DUCKDUCKGO_SEARCH);
    localStorage.setItem(SEARCH_TEMPLATE_KEY, 'not a url');
    expect(getSearchTemplate()).toBe(DUCKDUCKGO_SEARCH);
    localStorage.setItem(SEARCH_TEMPLATE_KEY, 'https://search.example/?q=%s');
    expect(getSearchTemplate()).toBe('https://search.example/?q=%s');
  });

  it('empty input is empty', () => {
    expect(resolveAddress('  ', null)).toEqual({ kind: 'empty' });
  });
});

it('uses Google when chosen and encodes query punctuation', () => {
  localStorage.setItem(SEARCH_TEMPLATE_KEY, GOOGLE_SEARCH);
  expect(resolveAddress('C++ & café?', getSearchTemplate())).toEqual({ kind: 'url', url: 'https://www.google.com/search?q=C%2B%2B%20%26%20caf%C3%A9%3F' });
});
it.each([
  ['sub.example.co.uk:8443/path', 'https://sub.example.co.uk:8443/path'],
  ['192.168.1.2:8080', 'http://192.168.1.2:8080/'],
  ['127.0.0.1:8000', 'http://127.0.0.1:8000/'],
  ['[::1]:8080', 'http://[::1]:8080/'],
  ['https://example.com/path?q=one#two', 'https://example.com/path?q=one#two'],
])('opens address %s without searching', (input, url) => {
  expect(resolveAddress(input, GOOGLE_SEARCH)).toEqual({ kind: 'url', url });
});
it.each(['person@example.com', 'example.com documentation', 'javascript:alert(1)'])('searches ordinary input %s', query => {
  expect(resolveAddress(query)).toEqual({ kind: 'url', url: 'https://duckduckgo.com/?q=' + encodeURIComponent(query) });
});

it.each(['', '  ', 'off', 'false', 'disabled', 'not a url'])('migrates legacy preference %s to working DuckDuckGo search', value => {
  localStorage.setItem(SEARCH_TEMPLATE_KEY, value);
  expect(getSearchTemplate()).toBe(DUCKDUCKGO_SEARCH);
  expect(resolveAddress('migration check', getSearchTemplate())).toEqual({ kind: 'url', url: 'https://duckduckgo.com/?q=migration%20check' });
});
