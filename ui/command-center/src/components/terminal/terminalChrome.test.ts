/**
 * R15 terminal chrome — design gates + PTY-rect freeze.
 *
 * Gate 1: no hardcoded colours / radii / shadows in chrome files.
 * Gate 2/7: glass only via useGlass; content stays opaque; no backdropFilter.
 * Gate 6: PTY attach/setup + terminalReattach are byte-identical to pre-chrome,
 *          and CHROME_GEOM holds the paddings that set the leftover.
 */
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { concentric, radius, space, getThemedColors, setTheme, alpha } from '../../styles/tokens';
import {
  CHIP_BTN_RADIUS,
  CHIP_RADIUS,
  CHROME_GEOM,
  CHROME_RADIUS,
  DROP_RADIUS,
  chromeBareVars,
  dangerWash,
} from './terminalChrome';

const DIR = new URL('.', import.meta.url);
const CHROME_FILES = [
  'TerminalManager.tsx',
  'Terminal.tsx',
  'terminalChrome.ts',
] as const;

function read(name: string): string {
  return readFileSync(new URL(name, DIR), 'utf8');
}

/** Strip block + line comments so issue refs like `#557` are not colour hits. */
function withoutComments(src: string): string {
  return src
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/(^|[^:])\/\/.*$/gm, '$1');
}

describe('CHROME_GEOM freezes the paddings that set the PTY leftover', () => {
  it('matches the pre-glass Tailwind / inline values', () => {
    expect(CHROME_GEOM.tabPadY).toBe(6);
    expect(CHROME_GEOM.tabPadX).toBe(12);
    expect(CHROME_GEOM.tabGap).toBe(6);
    expect(CHROME_GEOM.railPadY).toBe(6);
    expect(CHROME_GEOM.popOutPadX).toBe(8);
    expect(CHROME_GEOM.newTabPadX).toBe(10);
    expect(CHROME_GEOM.dropMargin).toBe(8);
    expect(CHROME_GEOM.chipInset).toBe(8);
    expect(CHROME_GEOM.chipPadY).toBe(8);
    expect(CHROME_GEOM.chipPadX).toBe(12);
    expect(CHROME_GEOM.chipBtnPadY).toBe(4);
    expect(CHROME_GEOM.chipBtnPadX).toBe(8);
    expect(CHROME_GEOM.chipBtnGap).toBe(4);
  });

  it('is wired from the space scale', () => {
    expect(CHROME_GEOM.tabPadY).toBe(space.sm);
    expect(CHROME_GEOM.tabPadX).toBe(space.xl);
    expect(CHROME_GEOM.dropMargin).toBe(space.md);
    expect(CHROME_GEOM.chipBtnPadY).toBe(space.xs);
  });
});

describe('PTY attach / reattach behaviour is frozen (gate 6)', () => {
  it('keeps terminalReattach.ts byte-identical to the pre-R15 hash', () => {
    // Captured 2026-09-02 before any chrome restyle. Do not touch reattach /
    // minimize-recover logic from a visual lane.
    // RE-FROZEN 2026-09-19 for a behaviour fix, not a restyle: a tab restored
    // over a dead PTY now bumps `respawn` (its pane remounts and spawns a
    // shell) and drops its launch fields. Pinned in terminalReattach.test.ts.
    const src = read('terminalReattach.ts');
    const hash = createHash('sha256').update(src).digest('hex');
    expect(hash).toBe('934da4e8115ea84666c1779be3a9d7316aa870788b6a40c4bb90b8234daea5c2');
  });

  it('keeps the Terminal mount/setup effect (attach + fit + listeners) byte-identical', () => {
    const src = read('Terminal.tsx');
    const body = src.slice(
      src.indexOf('const term = new XTerm({'),
      src.indexOf('}, []); // Mount once'),
    );
    const hash = createHash('sha256').update(body).digest('hex');
    // RE-FROZEN 2026-09-18, at the dogfood merge. The previous hash
    // (bd440f3e…) was captured on a snapshot that predated the runtime lane's
    // `onPtyData` tap, which adds `onPtyDataRef.current?.(…)` beside the three
    // existing `term.write(…)` calls (live chunk, replay backlog, reattach
    // replay) and changes nothing else in this effect — the merged body is
    // byte-identical to the runtime branch's.
    //
    // That is the gate working, not failing: it is here so a VISUAL lane
    // cannot quietly edit attach/reattach, and a visual lane did not. Moving
    // the hash is only ever correct alongside a deliberate behavioural change,
    // stated — as this one is.
    // RE-FROZEN 2026-09-24 for a behaviour fix: the reattach branch now
    // re-arms an undelivered Grow follow-up prompt (`armFollowUp`), because a
    // Build-pane remount between spawn and delivery cancelled it and nothing
    // re-armed it: the harness started and the prompt was never pasted.
    // Pinned in Terminal.followUp.test.tsx.
    // RE-FROZEN 2026-09-24 (second fix that day) for a behaviour fix: the
    // reattach replay is parsed at the grid each byte was PAINTED for
    // (`planReplay`/`writeReplay` over the backend's grid marks) and the
    // xterm is fitted to its container only afterwards. Parsed at the pop-out
    // window's size, a harness's absolute-row frames from every earlier pane
    // size scattered through the screen and scrollback. Pinned in
    // replayGeometry.test.ts and Terminal.reattach.test.tsx.
    // RE-FROZEN 2026-10-07 for a behaviour fix made on 2026-09-27 (5c4a8ee1,
    // "Fail closed on unlinked Grow harness completion") that never moved this
    // pin: the Grow-completion callback in this effect now writes a visible
    // "completion not verified" notice to the terminal when the daemon reports
    // `implemented: false` or the call fails, instead of swallowing it. The
    // hash was stale on the base commit, not changed by this lane.
    // RE-FROZEN 2026-12-29 for a behaviour fix: this effect no longer takes a
    // typed line for a command. Any line could be the password a program asked
    // for, and it was recorded. The shell now says what it ran, the backend
    // reports it (`shell_marks.rs`), and this effect only hears that a command
    // ended, as an event or with the replay. Pinned in
    // Terminal.codingSession.test.tsx.
    expect(hash).toBe('d581991f6ee875f66e52aa70e4d25d414193e2ff0966c254672b68a435e11d32');
  });

  it('still measures the opaque pty-terminal container (no padding on it)', () => {
    const src = read('Terminal.tsx');
    const marker = 'ref={containerRef}';
    const i = src.indexOf(marker);
    const tag = src.slice(i, i + 160);
    expect(tag).toContain('className="pty-terminal h-full w-full"');
    expect(tag).toContain('backgroundColor: xtermBg');
    expect(tag).not.toMatch(/padding/);
    expect(tag).not.toMatch(/backdropFilter/);
  });

  it('keeps the flex-1 content leftover wrapper (no padding)', () => {
    const src = read('TerminalManager.tsx');
    expect(src).toMatch(/className="flex-1 min-h-0 relative"/);
    const i = src.indexOf('className="flex-1 min-h-0 relative"');
    const tag = src.slice(i, i + 120);
    expect(tag).not.toMatch(/padding/);
  });
});

describe('glass language on chrome only (gates 1–4, 7)', () => {
  it('uses useGlass for chrome material and never names backdropFilter', () => {
    const manager = read('TerminalManager.tsx');
    // R1-M8: the chrome strip is a toolbar band — the bar tier.
    expect(manager).toContain("useGlass('bar')");
    expect(manager).toContain('chromeGlass');
    for (const name of CHROME_FILES) {
      const bare = withoutComments(read(name));
      expect(bare, name).not.toMatch(/backdropFilter\s*:/);
      expect(bare, name).not.toMatch(/WebkitBackdropFilter\s*:/);
      expect(bare, name).not.toMatch(/backdrop-filter\s*:/);
    }
  });

  it('keeps the PTY content layer opaque', () => {
    const term = read('Terminal.tsx');
    expect(term).toMatch(/ref=\{containerRef\}[\s\S]{0,120}backgroundColor: xtermBg/);
    const manager = read('TerminalManager.tsx');
    expect(manager).toMatch(/flex-1 min-h-0 relative"[\s\S]{0,80}backgroundColor: colors\.bg/);
  });

  it('has zero hardcoded colours / rgba / boxShadow literals in chrome sources', () => {
    for (const name of CHROME_FILES) {
      const bare = withoutComments(read(name));
      expect(bare.match(/#[0-9a-fA-F]{3,8}\b/) ?? [], name).toEqual([]);
      expect(bare.match(/rgba?\(/) ?? [], name).toEqual([]);
      expect(bare.match(/boxShadow:\s*['"`]/) ?? [], name).toEqual([]);
      expect(bare.match(/borderRadius:\s*\d+/) ?? [], name).toEqual([]);
    }
  });

  it('nests chrome + chip radii concentrically (D4)', () => {
    expect(CHROME_RADIUS).toBe(concentric(radius.glass, radius.glass));
    expect(DROP_RADIUS).toBe(radius.lg);
    expect(CHIP_RADIUS).toBe(radius.md);
    expect(CHIP_BTN_RADIUS).toBe(concentric(CHIP_RADIUS, CHROME_GEOM.chipBtnPadY));
    expect(CHIP_BTN_RADIUS).toBe(4);
  });

  it('chromeBareVars feeds fillHover/fillActive (D10)', () => {
    setTheme('dark');
    const colors = getThemedColors();
    const vars = chromeBareVars(colors) as Record<string, string>;
    expect(vars['--pa-btn-bg-hover']).toBe(colors.fillHover);
    expect(vars['--pa-btn-bg-active']).toBe(colors.fillActive);
  });

  it('dangerWash is a theme-derived tint, not a Tailwind red', () => {
    setTheme('dark');
    const colors = getThemedColors();
    // A2: alpha() instead of the `#RRGGBB` + "33" suffix — same pixels
    // (0x33 / 255 = 0.2), valid for any colour format.
    expect(dangerWash(colors)).toBe(alpha(colors.danger, 0.2));
    expect(dangerWash(colors)).toMatch(/^rgba\(\d+,\d+,\d+,0\.2\)$/);
    expect(withoutComments(read('TerminalManager.tsx'))).not.toMatch(/red-\d+|bg-white\/|text-dark-/);
  });

  it('pending-prompt chip is opaque elevated, not a second glass (D2)', () => {
    const src = read('Terminal.tsx');
    expect(src).toContain('colors.elevationFloating');
    expect(src).toContain('colors.surfaceHi');
    expect(src).not.toContain('useGlass');
  });

  it('uses the shared Tooltip primitive on chrome tip controls', () => {
    expect(read('TerminalManager.tsx')).toMatch(/from ['"]\.\.\/common\/Tooltip['"]/);
    expect(read('TerminalManager.tsx')).toContain('Tooltip content="New terminal (Cmd+T)"');
    expect(read('TerminalManager.tsx')).toContain('Tooltip content="Pop out active terminal"');
    expect(read('TerminalManager.tsx')).not.toMatch(/\btitle="New terminal|\btitle="Pop out/);
  });
});
