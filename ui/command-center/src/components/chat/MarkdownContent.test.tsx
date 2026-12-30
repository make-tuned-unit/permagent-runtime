/**
 * @vitest-environment jsdom
 *
 * MarkdownContent: remote pictures need their own click; `untrusted` makes text other people or a model wrote inert.
 */

import { describe, expect, it, vi, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const openInBrowser = vi.fn();
const { copy } = vi.hoisted(() => ({ copy: vi.fn() }));
vi.mock('../../lib/clipboard', () => ({ useCopyToClipboard: () => ({ state: 'idle', copy }) }));
vi.mock('../../lib/api', () => ({ getApiBaseUrl: () => 'http://daemon.test:3001' }));
vi.mock('shiki', () => ({ codeToHtml: () => Promise.resolve('') }));
vi.mock('../../hooks/useBrowserNavigate', () => ({ useBrowserNavigate: () => openInBrowser }));

import { MarkdownContent } from './MarkdownContent';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement | null = null;
let root: Root | null = null;

function render(content: string, untrusted?: boolean) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root!.render(untrusted === undefined
    ? <MarkdownContent content={content} />
    : <MarkdownContent content={content} untrusted={untrusted} />));
  return container;
}

afterEach(() => {
  act(() => root?.unmount());
  container?.remove();
  container = null; root = null;
  openInBrowser.mockReset();
});

const IMAGES = '![inline](https://evil.example/p.png?d=secret)\n\n![ref][1]\n\n[1]: https://evil.example/r.png?d=secret2';

describe('ordinary answers', () => {
  it('holds images, strips voice tags, and keeps non-web links clickable as before', () => {
    const el = render(`${IMAGES}\n\n[warm] hello [pause] there\n\n[mail](mailto:a@b.co) [rel](//host/x)`);
    expect(el.querySelector('img')).toBeNull();
    const buttons = el.querySelectorAll<HTMLButtonElement>('button[aria-label="Show picture from evil.example"]');
    expect(buttons).toHaveLength(2);
    act(() => buttons[1].click());
    expect(el.querySelectorAll('img')).toHaveLength(1);
    expect(el.querySelector('img')?.getAttribute('src')).toBe('https://evil.example/r.png?d=secret2');
    expect(el.textContent).not.toContain('[warm]');
    expect(el.textContent).not.toContain('[pause]');
    expect(el.querySelector('a[href="mailto:a@b.co"]')).not.toBeNull();
    expect(el.querySelector('a[href="//host/x"]')?.getAttribute('target')).toBe('_blank');
  });

  it('shows the real host and never follows the enclosing link on a picture click', () => {
    const md = '[![Map](https://good.example@else.example/a)](https://somewhere.example/)';
    const el = render(md);
    expect(el.textContent).toContain('else.example');
    expect(el.querySelector('a button')).toBeNull();
    expect(el.querySelector('a')?.textContent).toContain('somewhere.example');
    expect(el.querySelector('img')).toBeNull();
    act(() => el.querySelector<HTMLButtonElement>('button[aria-label="Show picture from else.example"]')!.click());
    expect(openInBrowser).not.toHaveBeenCalled();
    expect(el.querySelector('img')).not.toBeNull();
    const larger = el.querySelector<HTMLButtonElement>('button[aria-label="View larger picture from else.example"]')!;
    act(() => larger.click());
    expect(document.body.querySelectorAll('img')).toHaveLength(2);
    expect(openInBrowser).not.toHaveBeenCalled();
    act(() => root!.render(<MarkdownContent content={md + ' more'} />));
    expect(el.querySelector('img')).not.toBeNull();
    act(() => root!.render(<MarkdownContent content={md.replace('/a)', '/a?q=2)')} />));
    expect(el.querySelector('img')).toBeNull();
  });

  it('allows local pictures only, never relaxing link rules', () => {
    const el = render('![a](data:image/png;base64,YQ==) ![b](blob:preview) ![c](http://daemon.test:3001/x) '
      + '![d](file:///tmp/x) ![e](x.png) ![f](//cdn.example/x) [link](data:image/png;base64,YQ==)');
    expect(Array.from(el.querySelectorAll('img'), img => img.getAttribute('src')))
      .toEqual(['data:image/png;base64,YQ==', 'blob:preview', 'http://daemon.test:3001/x']);
    expect(el.querySelector('a')?.getAttribute('href')).toBe('');
    expect(el.querySelector('button')).toBeNull();
  });

  it('keeps voice tags in inline code and copies the source of an unfinished block', () => {
    const code = '[long]$x = 5\n# [soft] keep this';
    const el = render('[warm] Run `[long]$x`\n\n```powershell\n' + code);
    expect(el.textContent).not.toContain('[warm]');
    expect(el.querySelector('code')?.textContent).toBe('[long]$x');
    act(() => el.querySelector<HTMLButtonElement>('button[aria-label="Copy powershell code"]')!.click());
    expect(copy).toHaveBeenCalledWith(code);
  });

  it('routes http(s) links to the in-app browser', () => {
    const el = render('[site](https://example.com/a)');
    const a = el.querySelector('a')!;
    act(() => { a.click(); });
    expect(openInBrowser).toHaveBeenCalledWith('https://example.com/a');
  });

  it('untrusted={false} is the same as omitting it', () => {
    const md = `${IMAGES}\n\n[warm] x\n\nline one\nline two`;
    const omitted = render(md).innerHTML;
    act(() => root!.unmount()); container!.remove();
    expect(render(md, false).innerHTML).toBe(omitted);
  });
});

describe('untrusted', () => {
  it('renders no <img> for inline or reference images, showing alt and URL as text', () => {
    const el = render(IMAGES, true);
    expect(el.querySelector('img')).toBeNull();
    expect(el.querySelector('a')).toBeNull();
    expect(el.textContent).toContain('inline');
    expect(el.textContent).toContain('https://evil.example/p.png?d=secret');
    expect(el.textContent).toContain('ref');
    expect(el.textContent).toContain('https://evil.example/r.png?d=secret2');
  });

  it('keeps voice-tag text as written', () => {
    const el = render('[warm] lead and a [long] term plan', true);
    expect(el.textContent).toContain('[warm] lead');
    expect(el.textContent).toContain('[long] term');
  });

  it('only http(s) hrefs become links; everything else is text', () => {
    const el = render([
      '[a](https://ok.example/x)', '[b](http://ok.example/y)', '[c](//evil.example/p)', '[d](#frag)', '[e](?view=chat&session=1)',
      '[f](mailto:x@y.co)', '[g](permagent://do)', '[h](javascript:alert(1))', '[i](tauri://x)',
    ].join('\n\n'), true);
    const hrefs = Array.from(el.querySelectorAll('a')).map(a => a.getAttribute('href'));
    expect(hrefs).toEqual(['https://ok.example/x', 'http://ok.example/y']);
    for (const t of ['c', 'd', 'e', 'f', 'g', 'h', 'i']) expect(el.textContent).toContain(t);
  });

  it('opens http(s) links in the in-app browser', () => {
    const el = render('[site](https://example.com/a)', true);
    act(() => { el.querySelector('a')!.click(); });
    expect(openInBrowser).toHaveBeenCalledWith('https://example.com/a');
  });

  it('shows the real host on every link whose text is not exactly where it goes', () => {
    const el = render([
      '[https://zoom.us/rec/1](https://evil.example/login)',
      '[Open zoom.us/rec/1](https://evil.two/x)',
      '[zoom.us recording](https://evil.three/x)',
      '[![zoom](https://zoom.us/a.png)](https://evil.four/x)',
      '[https://zoom.us@evil.five/login](https://zoom.us@evil.five/login)',
      '[Zoom recording](https://zoom.us/rec/2)',
    ].join('\n\n'), true);
    const t = el.textContent!;
    expect(t).toContain('(evil.example)');
    expect(t).toContain('(evil.two)');
    expect(t).toContain('(evil.three)');
    expect(t).toContain('(evil.four)');
    expect(t).toContain('(evil.five)');
    expect(t).toContain('(zoom.us)');
    expect(t).not.toContain('(zoom.us@');
  });

  it('adds no hint when the text is the address itself or names the same host', () => {
    const el = render('[https://zoom.us/rec/1](https://zoom.us/rec/1) and [zoom.us/rec/2](https://zoom.us/rec/2) and www.example.com/a', true);
    expect(el.textContent).not.toMatch(/\(zoom\.us\)|\(www\.example\.com\)/);
  });

  it('preserves single line breaks in paragraphs and list items', () => {
    const el = render('Call Sam\nPrice: 40k\n\n- one\n  two', true);
    expect(el.querySelector('p')?.style.whiteSpace).toBe('pre-line');
    expect(el.querySelector('li')?.style.whiteSpace).toBe('pre-line');
  });
});

describe('inline code in a narrow chat', () => {
  const PATH = '/Users/j/Documents/dev/picker/pre_surge_scanner/.venv/bin/python';

  it('prefers to break after / _ - . and no longer breaks anywhere ("/Use" then "rs/j")', () => {
    const code = render('Run `' + PATH + '` now').querySelector('code')!;
    expect(code.style.wordBreak).toBe('normal');
    expect(code.style.overflowWrap).toBe('anywhere'); // mid-word only when one part is wider than the line
    // A break opportunity after every slash and between the parts of a name.
    expect(code.querySelectorAll('wbr').length).toBeGreaterThanOrEqual(8);
    const html = code.innerHTML;
    expect(html).toContain('Users/<wbr>');
    expect(html).toContain('pre_<wbr>surge_<wbr>scanner');
    expect(html).toContain('/<wbr>.venv');
  });

  it('copying gives the exact original string: the break hints add no characters', () => {
    const code = render('`' + PATH + '`').querySelector('code')!;
    expect(code.textContent).toBe(PATH);
  });

  it('leaves short and plain inline code alone', () => {
    const code = render('`npm`').querySelector('code')!;
    expect(code.querySelectorAll('wbr')).toHaveLength(0);
    expect(code.textContent).toBe('npm');
  });
});
