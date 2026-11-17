/**
 * @vitest-environment jsdom
 *
 * R2-M4: which focus `box-shadow` actually WINS, not just which selectors
 * exist. focusRingColor.test checks that the L8 halo rules are present; it
 * cannot see that `[data-popover] :focus-visible:not(…)` (0,5,0) out-ranked
 * `.pa-row[data-selected='true']:focus-visible` (0,3,0), so a selected row in
 * a popover (the current session in SessionPicker) drew the OUTSIDE hairline
 * of a button instead of the inset one under its inside ring.
 *
 * This resolves the cascade for `box-shadow` on a focused element by hand:
 * every rule in index.css whose selector matches the element once
 * `:focus-visible` is taken as true (other dynamic states — hover, active,
 * focus-within — taken as false), ranked by specificity, then source order.
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import postcss, { type Rule } from 'postcss';

const CSS = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', 'index.css'), 'utf8');

/** [ids, classes/attributes/pseudo-classes, types] — enough for this file. */
function specificity(sel: string): [number, number, number] {
  let a = 0, b = 0, c = 0;
  // :not(X) / :is(X) count as X; :where(X) counts nothing.
  let rest = sel.replace(/:(not|is|where)\(([^()]*(?:\([^()]*\)[^()]*)*)\)/g, (_m, fn: string, inner: string) => {
    if (fn !== 'where') {
      const best = inner.split(',').map(s => specificity(s.trim()))
        .sort((x, y) => (y[0] - x[0]) || (y[1] - x[1]) || (y[2] - x[2]))[0];
      a += best[0]; b += best[1]; c += best[2];
    }
    return ' ';
  });
  rest = rest.replace(/\[[^\]]*\]/g, () => { b++; return ' '; });
  rest = rest.replace(/::[\w-]+/g, () => { c++; return ' '; });
  rest = rest.replace(/#[\w-]+/g, () => { a++; return ' '; });
  rest = rest.replace(/\.[\w-]+/g, () => { b++; return ' '; });
  rest = rest.replace(/:[\w-]+/g, () => { b++; return ' '; });
  for (const t of rest.split(/[\s>+~]+/)) if (/^[a-z][\w-]*$/i.test(t)) c++;
  return [a, b, c];
}

interface Hit { selector: string; value: string; spec: [number, number, number]; order: number }

/** The box-shadow that wins on `el` while it is focus-visible. */
function winningBoxShadow(el: Element): Hit | null {
  return winning(el, ['box-shadow']);
}

/** The declaration of any of `props` (a longhand and its shorthand) that
 *  wins on `el` while it is focus-visible. */
function winning(el: Element, props: string[]): Hit | null {
  const hits: Hit[] = [];
  let order = 0;
  postcss.parse(CSS).walkRules((rule: Rule) => {
    if (rule.parent?.type === 'atrule') return; // media-gated rules: not in play here
    const decl = rule.nodes.filter(n => n.type === 'decl' && props.includes(n.prop)).pop();
    order++;
    if (!decl || decl.type !== 'decl') return;
    for (const selector of rule.selectors) {
      if (/:(hover|active|focus-within|focus)(?![\w-])/.test(selector.replace(/:focus-visible/g, ''))) continue;
      const asFocused = selector.replace(/:focus-visible/g, '');
      let matches = false;
      try { matches = el.matches(asFocused.trim() || '*'); } catch { matches = false; }
      if (matches) hits.push({ selector, value: decl.value, spec: specificity(selector), order });
    }
  });
  hits.sort((x, y) => (y.spec[0] - x.spec[0]) || (y.spec[1] - x.spec[1]) || (y.spec[2] - x.spec[2]) || (y.order - x.order));
  return hits[0] ?? null;
}

describe('focus box-shadow cascade (R2-M4)', () => {
  document.body.innerHTML = `
    <div data-popover="menu">
      <div id="sel" class="pa-row" data-selected="true" data-interactive="true" role="button" tabindex="0"></div>
      <div id="row" class="pa-row" data-interactive="true" role="button" tabindex="0"></div>
      <button id="btn" class="pa-btn pa-btn--bare"></button>
    </div>
    <div id="page-sel" class="pa-row" data-selected="true" role="button" tabindex="0"></div>`;
  const $ = (id: string) => document.getElementById(id)!;

  it('scores the selectors it ranks the way CSS does', () => {
    expect(specificity(".pa-row[data-selected='true']:focus-visible")).toEqual([0, 3, 0]);
    expect(specificity("[data-popover] :focus-visible:not([role='menuitem']):not(.pa-field)")).toEqual([0, 4, 0]);
    expect(specificity('button:focus-visible')).toEqual([0, 1, 1]);
  });

  it('gives a selected row inside a popover its own INSET hairline, not the popover halo', () => {
    const win = winningBoxShadow($('sel'))!;
    expect(win.selector).toBe(".pa-row[data-selected='true']:focus-visible");
    expect(win.value).toMatch(/^inset\b/);
  });

  it('still gives an ordinary control on popover glass the popover halo', () => {
    for (const id of ['btn', 'row']) {
      const win = winningBoxShadow($(id))!;
      expect(win.selector.startsWith('[data-popover] :focus-visible'), id).toBe(true);
      expect(win.value).toContain('--pa-focus-halo');
    }
  });

  it('gives a selected row on the page the same inset hairline', () => {
    const win = winningBoxShadow($('page-sel'))!;
    expect(win.selector).toBe(".pa-row[data-selected='true']:focus-visible");
  });
});

describe('focus on a listbox option and a panel separator (R3)', () => {
  it('rings the CHOSEN option of a listbox (its wash cannot show focus); others keep the highlight', () => {
    document.body.innerHTML = `
      <div role="listbox">
        <div id="chosen" class="pa-menuitem" role="option" aria-selected="true" tabindex="-1"></div>
        <div id="other" class="pa-menuitem" role="option" aria-selected="false" tabindex="-1"></div>
      </div>`;
    const chosen = winning(document.getElementById('chosen')!, ['outline', 'outline-color'])!;
    expect(chosen.selector).toBe(".pa-menuitem[aria-selected='true']:focus-visible");
    expect(chosen.value).toContain('--pa-focus-ring');
    expect(winningBoxShadow(document.getElementById('chosen')!)!.value).toMatch(/^inset\b.*--pa-focus-halo/);
    expect(winning(document.getElementById('other')!, ['outline', 'outline-color'])!.value).toBe('transparent');
  });

  it("lights a separator in the library's 'focus' state only for keyboard focus or under the pointer", () => {
    // react-resizable-panels reports 'focus' for ANY DOM focus, and a mouse
    // press focuses the separator: a bare [data-separator='focus'] rule kept
    // the rule lit after every drag.
    const lit: string[] = [];
    postcss.parse(CSS).walkRules((rule: Rule) => {
      for (const sel of rule.selectors) if (/\[data-separator='focus'\]/.test(sel) && /__rule/.test(sel)) lit.push(sel);
    });
    expect(lit.length).toBeGreaterThan(0);
    for (const sel of lit) expect(sel, sel).toMatch(/\[data-separator='focus'\]:(focus-visible|hover)\b/);
  });
});
