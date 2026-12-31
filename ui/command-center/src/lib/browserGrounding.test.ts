// @vitest-environment jsdom
//
// Exercises the REAL injected grounding logic. The test loads the exact file
// `ui/desktop/src-tauri/src/browser_grounding.js` that browser.rs injects into
// the WKWebView (via include_str!), so there is one source of truth and no
// drift between what's tested and what ships. The script only defines globals,
// so we wrap it in `new Function` and return the pieces under test; free
// references to `document` / `window` / `location` resolve to the jsdom globals.

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';

interface SnapshotElement {
  ref: number;
  role: string;
  name: string;
  tag: string;
  value?: string;
  options?: Array<{
    label: string;
    value: string;
    label_truncated: boolean;
    value_truncated: boolean;
    disabled: boolean;
    selected: boolean;
  }>;
  options_truncated?: boolean;
  consequence?: string;
}
interface Snapshot {
  url: string;
  elements: SnapshotElement[];
  truncated: boolean;
  status: string;
  generation: string;
}
interface ActResult {
  ok: boolean;
  error?: string;
  snapshot?: Snapshot;
}
interface ChangeState {
  changed: boolean;
  quiet_ms: number;
  loading: boolean;
}

const here = dirname(fileURLToPath(import.meta.url));
const scriptPath = resolve(here, '../../../desktop/src-tauri/src/browser_grounding.js');
const src = readFileSync(scriptPath, 'utf8');

const grounding = new Function(
  src +
    '; return {' +
    ' snapshot: __permagentSnapshot,' +
    ' act: __permagentAct,' +
    ' isWebScheme: __permagentIsWebScheme,' +
    ' name: __permagentName,' +
    ' role: __permagentRole,' +
    ' changeState: __permagentChangeState,' +
    ' stopWatch: __permagentStopWatch' +
    ' };',
)() as {
  snapshot: (max?: number, gen?: string) => Snapshot;
  act: (
    args: { ref: number; action: string; value?: string },
    max?: number,
    expectedGen?: string,
    nextGen?: string,
  ) => ActResult;
  isWebScheme: (protocol: string) => boolean;
  name: (el: Element) => string;
  role: (el: Element) => string;
  changeState: () => ChangeState;
  stopWatch: () => void;
};

/** Find the ref a snapshot assigned to the first element matching `predicate`. */
function refOf(snap: Snapshot, predicate: (e: SnapshotElement) => boolean): number {
  const el = snap.elements.find(predicate);
  if (!el) throw new Error('no matching element in snapshot');
  return el.ref;
}

beforeEach(() => {
  grounding.stopWatch();
  document.body.innerHTML = '';
});

describe('web-scheme guard', () => {
  it('accepts only http(s) — the file://-and-custom-scheme rail', () => {
    expect(grounding.isWebScheme('http:')).toBe(true);
    expect(grounding.isWebScheme('https:')).toBe(true);
    expect(grounding.isWebScheme('file:')).toBe(false);
    expect(grounding.isWebScheme('about:')).toBe(false);
    expect(grounding.isWebScheme('data:')).toBe(false);
    expect(grounding.isWebScheme('permagent:')).toBe(false);
  });
});

describe('snapshot walker', () => {
  it('stamps stable refs on interactive elements in document order', () => {
    document.body.innerHTML = `
      <a href="/home">Home</a>
      <p>not interactive</p>
      <button>Search</button>
      <input type="text" aria-label="Email" />
    `;
    const snap = grounding.snapshot();
    expect(snap.status).toBe('ok');
    expect(snap.elements.map((e) => e.tag)).toEqual(['a', 'button', 'input']);
    expect(snap.elements.map((e) => e.ref)).toEqual([0, 1, 2]);
    // Refs are physically stamped for act() to find.
    expect(document.querySelector('a')!.getAttribute('data-permagent-ref')).toBe('0');
    expect(document.querySelector('input')!.getAttribute('data-permagent-ref')).toBe('2');
  });

  it('renumbers from 0 on every snapshot (never carries stale refs)', () => {
    document.body.innerHTML = `<button>One</button>`;
    grounding.snapshot();
    // Add an element before the button; a fresh snapshot must renumber.
    document.body.insertAdjacentHTML('afterbegin', `<a href="/x">X</a>`);
    const snap = grounding.snapshot();
    expect(snap.elements.map((e) => e.tag)).toEqual(['a', 'button']);
    // Exactly the current elements carry refs — no leftovers.
    expect(document.querySelectorAll('[data-permagent-ref]').length).toBe(2);
  });

  it('computes the accessible name by priority', () => {
    // aria-label wins over text
    document.body.innerHTML = `<button aria-label="Close dialog">X</button>`;
    expect(grounding.snapshot().elements[0].name).toBe('Close dialog');

    // aria-labelledby resolves referenced text
    document.body.innerHTML = `<span id="lbl">Send message</span><button aria-labelledby="lbl">go</button>`;
    expect(refOf(grounding.snapshot(), (e) => e.tag === 'button')).toBeGreaterThanOrEqual(0);
    expect(grounding.snapshot().elements.find((e) => e.tag === 'button')!.name).toBe('Send message');

    // <label> names a form control that has no text of its own
    document.body.innerHTML = `<label for="e">Email address</label><input id="e" />`;
    expect(grounding.snapshot().elements.find((e) => e.tag === 'input')!.name).toBe('Email address');

    // placeholder is used when there's no label/text
    document.body.innerHTML = `<input placeholder="Search…" />`;
    expect(grounding.snapshot().elements[0].name).toBe('Search…');

    // visible text for a plain link
    document.body.innerHTML = `<a href="/x">Read more</a>`;
    expect(grounding.snapshot().elements[0].name).toBe('Read more');

    // title is the last resort
    document.body.innerHTML = `<a href="/x" title="Tooltip only"></a>`;
    expect(grounding.snapshot().elements[0].name).toBe('Tooltip only');
  });

  it('derives roles from tag/type and honors explicit role', () => {
    document.body.innerHTML = `
      <a href="/x">l</a>
      <button>b</button>
      <input type="checkbox" aria-label="c" />
      <select aria-label="s"><option>a</option></select>
      <div role="tab" tabindex="0">t</div>
    `;
    const byTag = (t: string, i = 0) => grounding.snapshot().elements.filter((e) => e.tag === t)[i];
    expect(byTag('a').role).toBe('link');
    expect(byTag('button').role).toBe('button');
    expect(byTag('input').role).toBe('checkbox');
    expect(byTag('select').role).toBe('combobox');
    expect(grounding.snapshot().elements.find((e) => e.tag === 'div')!.role).toBe('tab');
  });

  it('reports form-control values and masks passwords', () => {
    document.body.innerHTML = `
      <input type="text" aria-label="name" value="Ada" />
      <input type="checkbox" aria-label="agree" checked />
      <input type="password" aria-label="pw" value="hunter2" />
    `;
    const snap = grounding.snapshot();
    const val = (name: string) => snap.elements.find((e) => e.name === name)!.value;
    expect(val('name')).toBe('Ada');
    expect(val('agree')).toBe('checked');
    expect(val('pw')).toBe('••••'); // never the real password
  });

  it('masks a sensitive textarea and keeps ordinary fields readable (S2, S3, L1)', () => {
    document.body.innerHTML = `
      <textarea aria-label="Secret value">sk-live-abc</textarea>
      <textarea aria-label="Notes">buy milk</textarea>
      <input type="text" name="newPassword" value="p4ss" />
      <input type="text" name="pincode" autocomplete="postal-code" value="560001" />
      <input type="text" name="secret_name" value="DEPLOY_KEY" />
    `;
    const snap = grounding.snapshot();
    const val = (pick: (e: { name?: string }) => boolean) => snap.elements.find(pick)!.value;
    expect(val((e) => e.name === 'Secret value')).toBe('••••');
    expect(val((e) => e.name === 'Notes')).toBe('buy milk');
    expect(snap.elements.filter((e) => e.tag === 'input').map((e) => e.value)).toEqual([
      '••••',
      '560001',
      'DEPLOY_KEY',
    ]);
  });

  it('snapshots bounded native select labels, values, selected and disabled state', () => {
    document.body.innerHTML = `
      <label for="location">Location</label>
      <select id="location">
        <option value="551" selected>Costco Dartmouth, Nova Scotia</option>
        <optgroup label="Unavailable" disabled><option value="old">Old location</option></optgroup>
        ${Array.from({ length: 15 }, (_, i) => `<option value="extra-${i}">Extra ${i}</option>`).join('')}
      </select>`;
    const element = grounding.snapshot().elements.find((item) => item.tag === 'select')!;
    expect(element.name).toBe('Location');
    expect(element.options?.[0]).toMatchObject({
      label: 'Costco Dartmouth, Nova Scotia', value: '551', selected: true, disabled: false,
    });
    expect(element.options?.[1]).toMatchObject({ label: 'Old location', disabled: true });
    expect(element.options).toHaveLength(12);
    expect(element.options_truncated).toBe(true);
  });

  it('preserves opaque option values exactly while normalizing display labels', () => {
    document.body.innerHTML = '<label for="location">Location</label><select id="location"></select>';
    const select = document.querySelector('select') as HTMLSelectElement;
    const first = document.createElement('option');
    first.value = ' 551 ';
    first.textContent = 'North  Dartmouth';
    const second = document.createElement('option');
    second.value = ' 551\nEast ';
    second.textContent = 'North\nEast';
    select.append(first, second);

    const snapshot = grounding.snapshot();
    const element = snapshot.elements.find((item) => item.tag === 'select')!;
    expect(element.options?.map((option) => option.value)).toEqual([' 551 ', ' 551\nEast ']);
    expect(element.options?.map((option) => option.label)).toEqual(['North Dartmouth', 'North East']);

    const result = grounding.act(
      { ref: element.ref, action: 'select', value: ' 551\nEast ' },
      150,
      snapshot.generation,
      'after-value-select',
    );
    expect(result.ok).toBe(true);
    expect(select.value).toBe(' 551\nEast ');
  });

  it('caps option data across the whole page', () => {
    document.body.innerHTML = Array.from({ length: 8 }, (_, select) =>
      `<select aria-label="Select ${select}">${Array.from({ length: 20 }, (_, option) =>
        `<option value="${select}-${option}">Option ${select}-${option}</option>`).join('')}</select>`,
    ).join('');
    const snapshot = grounding.snapshot();
    const count = snapshot.elements.reduce((sum, element) => sum + (element.options?.length || 0), 0);
    expect(count).toBeLessThanOrEqual(60);
    expect(snapshot.elements[snapshot.elements.length - 1]?.options_truncated).toBe(true);
  });

  it('excludes hidden / aria-hidden / disabled elements', () => {
    document.body.innerHTML = `
      <button>visible</button>
      <button hidden>hidden-attr</button>
      <button style="display:none">display-none</button>
      <button aria-hidden="true">aria-hidden</button>
      <button disabled>disabled</button>
    `;
    const names = grounding.snapshot().elements.map((e) => e.name);
    expect(names).toEqual(['visible']);
  });

  it('caps the element count and flags truncation', () => {
    document.body.innerHTML = Array.from({ length: 10 }, (_, i) => `<button>b${i}</button>`).join('');
    const snap = grounding.snapshot(3);
    expect(snap.elements.length).toBe(3);
    expect(snap.truncated).toBe(true);
    // Uncapped: all present, not truncated.
    const full = grounding.snapshot(50);
    expect(full.elements.length).toBe(10);
    expect(full.truncated).toBe(false);
  });
});

describe('act dispatcher', () => {
  it('clicks exactly once and fires the pointer/mouse sequence', () => {
    document.body.innerHTML = `<button>Go</button>`;
    const snap = grounding.snapshot();
    const btn = document.querySelector('button')!;
    let clicks = 0;
    let mousedowns = 0;
    btn.addEventListener('click', () => (clicks += 1));
    btn.addEventListener('mousedown', () => (mousedowns += 1));

    const res = grounding.act({ ref: refOf(snap, (e) => e.tag === 'button'), action: 'click' });
    expect(res.ok).toBe(true);
    expect(clicks).toBe(1); // not double-fired
    expect(mousedowns).toBe(1);
    expect(res.snapshot?.status).toBe('ok'); // fresh snapshot handed back
  });

  it('toggles a checkbox via the native default action', () => {
    document.body.innerHTML = `<input type="checkbox" aria-label="agree" />`;
    const snap = grounding.snapshot();
    const box = document.querySelector('input')!;
    expect((box as HTMLInputElement).checked).toBe(false);
    const res = grounding.act({ ref: refOf(snap, (e) => e.tag === 'input'), action: 'click' });
    expect(res.ok).toBe(true);
    expect((box as HTMLInputElement).checked).toBe(true);
    // The fresh snapshot reflects the new state.
    expect(res.snapshot?.elements.find((e) => e.name === 'agree')?.value).toBe('checked');
  });

  it('types into an input and fires input + change', () => {
    document.body.innerHTML = `<input type="text" aria-label="Email" />`;
    const snap = grounding.snapshot();
    const input = document.querySelector('input') as HTMLInputElement;
    let inputs = 0;
    let changes = 0;
    input.addEventListener('input', () => (inputs += 1));
    input.addEventListener('change', () => (changes += 1));

    const res = grounding.act(
      { ref: refOf(snap, (e) => e.tag === 'input'), action: 'type', value: 'me@example.com' },
      50,
    );
    expect(res.ok).toBe(true);
    expect(input.value).toBe('me@example.com');
    expect(inputs).toBe(1);
    expect(changes).toBe(1);
  });

  it('selects an option by value and by visible label', () => {
    document.body.innerHTML = `
      <select aria-label="Country">
        <option value="us">United States</option>
        <option value="ca">Canada</option>
      </select>`;
    const select = document.querySelector('select') as HTMLSelectElement;
    let changes = 0;
    select.addEventListener('change', () => (changes += 1));

    // by value
    let ref = refOf(grounding.snapshot(), (e) => e.tag === 'select');
    expect(grounding.act({ ref, action: 'select', value: 'ca' }).ok).toBe(true);
    expect(select.value).toBe('ca');

    // by visible label
    ref = refOf(grounding.snapshot(), (e) => e.tag === 'select');
    expect(grounding.act({ ref, action: 'select', value: 'United States' }).ok).toBe(true);
    expect(select.value).toBe('us');
    expect(changes).toBe(2);
  });

  it('refuses ambiguous and disabled native options without changing the select', () => {
    document.body.innerHTML = `
      <select aria-label="Location">
        <option value="one">Dartmouth</option>
        <option value="two">Dartmouth</option>
        <optgroup label="Unavailable" disabled><option value="closed">Closed Site</option></optgroup>
      </select>`;
    const select = document.querySelector('select') as HTMLSelectElement;
    const first = grounding.snapshot();
    const ref = refOf(first, (element) => element.tag === 'select');
    const ambiguous = grounding.act({ ref, action: 'select', value: 'Dartmouth' }, 150, first.generation, 'after-ambiguous');
    expect(ambiguous.ok).toBe(false);
    expect(ambiguous.error).toMatch(/ambiguous/);
    expect(select.value).toBe('one'); // no silent first-match selection
    expect(ambiguous.snapshot?.generation).toBe('after-ambiguous');

    const second = grounding.snapshot(150, 'before-disabled');
    const disabled = grounding.act({ ref: refOf(second, (element) => element.tag === 'select'), action: 'select', value: 'Closed Site' }, 150, second.generation, 'after-disabled');
    expect(disabled.ok).toBe(false);
    expect(disabled.error).toMatch(/disabled/);
    expect(select.value).toBe('one');
    expect(disabled.snapshot?.elements.find((element) => element.tag === 'select')?.options?.[2]?.disabled).toBe(true);
  });

  it('quotes hostile unmatched values and returns a fresh bounded snapshot after refusal', () => {
    document.body.innerHTML = `<select aria-label="Location"><option value="551">Dartmouth</option></select>`;
    const before = grounding.snapshot(150, 'before-refusal');
    const ref = refOf(before, (element) => element.tag === 'select');
    const rejected = grounding.act(
      { ref, action: 'select', value: 'Missing "quote"\\nchoice' },
      150,
      before.generation,
      'after-refusal',
    );
    expect(rejected.ok).toBe(false);
    expect(rejected.error).toContain('"Missing');
    expect(rejected.snapshot?.generation).toBe('after-refusal');
    expect(rejected.snapshot?.elements.find((element) => element.tag === 'select')?.options?.[0])
      .toMatchObject({ label: 'Dartmouth', value: '551' });
  });

  // Reported 2026-09-21: `type` was the one action that ignored its own
  // result. Typing into an element with no `value` property silently did
  // nothing and still returned ok, so the agent was told it had filled a field
  // it had not touched — and a browser agent that cannot trust its own action
  // results will loop or confidently proceed on a false premise.
  it('reports a failure when the element cannot take text, instead of a false success', () => {
    // A link: in the snapshot (so the model can reference it) but with no
    // `value` property, which is the exact shape that used to fail silently.
    document.body.innerHTML = `<a href="/somewhere">Somewhere</a>`;
    const ref = refOf(grounding.snapshot(), (e) => e.tag === 'a');
    const res = grounding.act({ ref, action: 'type', value: 'hello' });
    expect(res.ok).toBe(false);
    expect(res.error).toMatch(/does not accept text/);
  });

  it('still reports success when the field really does take the text', () => {
    document.body.innerHTML = `<input aria-label="q" />`;
    const ref = refOf(grounding.snapshot(), (e) => e.tag === 'input');
    const res = grounding.act({ ref, action: 'type', value: 'hello' });
    expect(res.ok).toBe(true);
    expect((document.querySelector('input') as HTMLInputElement).value).toBe('hello');
  });

  it('returns a structured error when no option matches', () => {
    document.body.innerHTML = `<select aria-label="s"><option value="a">A</option></select>`;
    const ref = refOf(grounding.snapshot(), (e) => e.tag === 'select');
    const res = grounding.act({ ref, action: 'select', value: 'nope' });
    expect(res.ok).toBe(false);
    expect(res.error).toMatch(/no option matched/);
    expect(res.snapshot).toBeDefined(); // still hands back a snapshot to re-ground
  });

  it('returns a structured error for a missing ref (no throw)', () => {
    document.body.innerHTML = `<button>x</button>`;
    grounding.snapshot();
    const res = grounding.act({ ref: 999, action: 'click' });
    expect(res.ok).toBe(false);
    expect(res.error).toMatch(/not found/);
  });
});

describe('snapshot generation (#939 cross-session ref stomping)', () => {
  it('stamps the generation it was given and reports it back', () => {
    document.body.innerHTML = `<button>Go</button>`;
    const snap = grounding.snapshot(150, 'gen-a');
    expect(snap.generation).toBe('gen-a');
    expect(document.documentElement.getAttribute('data-permagent-gen')).toBe('gen-a');
  });

  it('refuses an act whose refs came from a superseded snapshot', () => {
    // Session A snapshots and gets ref 0 → the Cancel button.
    document.body.innerHTML = `<button>Cancel</button>`;
    const a = grounding.snapshot(150, 'gen-a');
    const ref = refOf(a, (e) => e.tag === 'button');

    // Session B snapshots the same page. Refs are cleared and restamped from 0,
    // so A's "ref 0" now points at B's numbering — on a page whose URL never
    // changed, which is why the URL guard cannot catch this.
    document.body.innerHTML = `<button>Delete everything</button>`;
    grounding.snapshot(150, 'gen-b');

    let clicked = 0;
    document.querySelector('button')!.addEventListener('click', () => (clicked += 1));

    const res = grounding.act({ ref, action: 'click' }, 150, 'gen-a', 'gen-c');
    expect(res.ok).toBe(false);
    expect(res.error).toMatch(/re-snapshotted/);
    expect(clicked).toBe(0); // refused BEFORE touching the page
  });

  it('allows an act whose generation still matches, and re-stamps for the next one', () => {
    document.body.innerHTML = `<button>Go</button>`;
    const snap = grounding.snapshot(150, 'gen-a');
    const ref = refOf(snap, (e) => e.tag === 'button');

    const res = grounding.act({ ref, action: 'click' }, 150, 'gen-a', 'gen-b');
    expect(res.ok).toBe(true);
    // The fresh post-action snapshot belongs to the NEXT generation, so the
    // refs it hands back are the only ones now valid.
    expect(res.snapshot?.generation).toBe('gen-b');
    expect(document.documentElement.getAttribute('data-permagent-gen')).toBe('gen-b');
  });

  it('skips the check when no generation is supplied (older caller)', () => {
    document.body.innerHTML = `<button>Go</button>`;
    const snap = grounding.snapshot();
    const ref = refOf(snap, (e) => e.tag === 'button');
    expect(grounding.act({ ref, action: 'click' }).ok).toBe(true);
  });
});

describe('consequential controls (the browser gate)', () => {
  it('tags a Buy now button, a Delete link and a checkout submit in the snapshot; Next stays plain', () => {
    document.body.innerHTML =
      '<button>Buy now</button><a href="/x">Delete account</a><button>Next</button>' +
      '<form action="/cart/checkout"><button type="submit">Continue</button></form>';
    const snap = grounding.snapshot(50, 'g1');
    const byName = (n: string) => snap.elements.find((e) => e.name === n)!;
    expect(byName('Buy now').consequence).toBe('desktop_purchase');
    expect(byName('Delete account').consequence).toBe('desktop_delete');
    expect(byName('Next').consequence).toBeUndefined();
    expect(byName('Continue').consequence).toBe('desktop_purchase');
  });

  it('refuses a click on a control that became consequential after the snapshot', () => {
    document.body.innerHTML = '<button>Next</button>';
    const snap = grounding.snapshot(50, 'g1');
    const ref = refOf(snap, (e) => e.name === 'Next');
    // The page flips the label before the click lands.
    document.querySelector('button')!.textContent = 'Place order';
    let clicked = 0;
    document.querySelector('button')!.addEventListener('click', () => clicked++);
    const r = grounding.act({ ref, action: 'click' }, 50, 'g1', 'g2');
    expect(r.ok).toBe(false);
    expect(r.error).toMatch(/changed since the snapshot/);
    expect(clicked).toBe(0);
  });

  it('lets a consequential click run when the snapshot already carried its class', () => {
    document.body.innerHTML = '<button>Buy now</button>';
    const snap = grounding.snapshot(50, 'g1');
    const ref = refOf(snap, (e) => e.name === 'Buy now');
    let clicked = 0;
    document.querySelector('button')!.addEventListener('click', () => clicked++);
    const r = grounding.act({ ref, action: 'click' }, 50, 'g1', 'g2');
    expect(r.ok).toBe(true);
    expect(clicked).toBe(1);
  });

  it('does not treat a cookie "Accept all" button as a form commit', () => {
    document.body.innerHTML = '<button type="button">Accept all</button>';
    const snap = grounding.snapshot(50, 'g1');
    expect(snap.elements[0].consequence).toBeUndefined();
  });
});

describe('fast snapshots and live action checks', () => {
  it('reads an ordinary form without scanning all peers for every field', () => {
    document.body.innerHTML = '<form>' + Array.from({ length: 40 }, (_, i) =>
      '<input name="recipient' + i + '" value="value' + i + '">').join('') + '</form>';
    const form = document.querySelector('form')!;
    const query = form.querySelectorAll.bind(form);
    let scans = 0;
    form.querySelectorAll = ((selector: string) => {
      scans++;
      return query(selector);
    }) as typeof form.querySelectorAll;
    const snap = grounding.snapshot(150, 'plain');
    expect(snap.elements).toHaveLength(40);
    expect(snap.elements[39].value).toBe('value39');
    expect(scans).toBe(0);
  });

  it('rechecks postal context at action time when the surrounding form changes', () => {
    document.body.innerHTML =
      '<form><input aria-label="PIN code" value="123"><input name="city"><input name="street"></form>';
    expect(grounding.snapshot(150, 'address').elements[0].value).toBe('123');
    document.querySelector('form')!.insertAdjacentHTML('beforeend', '<input autocomplete="cc-number">');
    const result = grounding.act({ ref: 0, action: 'type', value: '456' }, 150, 'address', 'payment');
    expect(result.ok).toBe(false);
    expect(result.snapshot?.elements[0].value).toBe('••••');
    expect(document.querySelector('input')!.value).toBe('123');
  });

  it.each(['hidden', 'disabled', 'aria-disabled'])('does not click a target that became %s', attr => {
    document.body.innerHTML = '<button>Next</button>';
    grounding.snapshot(150, 'open');
    const button = document.querySelector('button')!;
    let fired = 0;
    button.addEventListener('pointerdown', () => fired++);
    button.addEventListener('click', () => fired++);
    button.setAttribute(attr, 'true');
    const result = grounding.act({ ref: 0, action: 'click' }, 150, 'open', 'changed');
    expect(result.ok).toBe(false);
    expect(fired).toBe(0);
    expect(result.snapshot?.generation).toBe('changed');
  });

  it('does not overwrite a field that became read only', () => {
    document.body.innerHTML = '<input value="Original">';
    grounding.snapshot(150, 'edit');
    const field = document.querySelector('input')!;
    field.readOnly = true;
    const result = grounding.act({ ref: 0, action: 'type', value: 'Other' }, 150, 'edit', 'locked');
    expect(result.ok).toBe(false);
    expect(field.value).toBe('Original');
  });

  it('classifies custom click targets and refuses a changed action before firing', () => {
    document.body.innerHTML = '<span onclick="">Buy now</span><div tabindex="0">Next</div>';
    const initial = grounding.snapshot(150, 'custom');
    expect(initial.elements[0].consequence).toBe('desktop_purchase');
    const next = document.querySelector('div')!;
    next.textContent = 'Delete item';
    let clicked = false;
    next.addEventListener('click', () => { clicked = true; });
    const result = grounding.act({ ref: 1, action: 'click' }, 150, 'custom', 'changed');
    expect(result.ok).toBe(false);
    expect(clicked).toBe(false);
    expect(result.snapshot?.elements[1].consequence).toBe('desktop_delete');
  });

  it('does not ask before focusing an editor, toggling a setting or opening a card', () => {
    const prose = 'Blue enamel mug, 350 ml. You can order it in four colours, send it as a gift or pay on delivery.';
    document.body.innerHTML =
      '<div contenteditable="true" tabindex="0">Please delete the old draft</div>' +
      '<div role="textbox" contenteditable="true" tabindex="0" aria-label="Reply"></div>' +
      '<div role="checkbox" tabindex="0">Send me news</div>' +
      '<div role="tab" tabindex="0" onclick="">Share</div>' +
      '<div tabindex="0">' + prose + '</div>';
    const snap = grounding.snapshot(150, 'quiet');
    expect(snap.elements).toHaveLength(5);
    expect(snap.elements.map((e) => e.consequence)).toEqual(Array(5).fill(undefined));
    // Opening the card still works; the gate only stays out of the way.
    expect(grounding.act({ ref: 4, action: 'click' }, 150, 'quiet', 'next').ok).toBe(true);
  });

  it('still asks when an area names the action itself or begins with it', () => {
    const tail = ' and get it tomorrow at your default address, with free returns for the next thirty days.';
    document.body.innerHTML =
      '<div onclick="">Buy now' + tail + '</div>' +
      '<div tabindex="0" aria-label="Delete account">Everything you saved goes away' + tail + '</div>' +
      '<div contenteditable="true" onclick="">Place order</div>' +
      '<div role="button" tabindex="0">Choose this plan, then confirm your order' + tail + '</div>';
    const snap = grounding.snapshot(150, 'area');
    expect(snap.elements.map((e) => e.consequence)).toEqual([
      'desktop_purchase', 'desktop_delete', 'desktop_purchase', 'desktop_purchase',
    ]);
  });
});

describe('click settle watch (__permagentChangeState)', () => {
  it('observes a DOM change 200 ms after the click and then becomes quiet', () => {
    vi.useFakeTimers();
    try {
      document.body.innerHTML = '<button>Save</button><div id="status">idle</div>';
      const btn = document.querySelector('button')!;
      btn.addEventListener('click', () => {
        setTimeout(() => {
          document.getElementById('status')!.textContent = 'Saved';
          const done = document.createElement('button');
          done.textContent = 'Continue';
          document.body.appendChild(done);
        }, 200);
      });

      const before = grounding.snapshot(150, 'g1');
      const clicked = grounding.act({ ref: before.elements[0].ref, action: 'click' }, 150, 'g1', 'g2');
      expect(clicked.ok).toBe(true);
      // Stamping data-permagent-* attributes during snapshot is not a page change.
      expect(grounding.changeState().changed).toBe(false);

      vi.advanceTimersByTime(150);
      expect(grounding.changeState().changed).toBe(false);

      vi.advanceTimersByTime(50);
      const rightAfter = grounding.changeState();
      expect(rightAfter.changed).toBe(true);
      expect(rightAfter.quiet_ms).toBe(0);

      vi.advanceTimersByTime(260);
      const settled = grounding.changeState();
      expect(settled.changed).toBe(true);
      expect(settled.loading).toBe(false);
      expect(settled.quiet_ms).toBeGreaterThanOrEqual(250);

      grounding.stopWatch();
      const after = grounding.snapshot(150, 'g3');
      expect(after.elements.map((e) => e.name)).toContain('Continue');
      expect(after.generation).toBe('g3');
    } finally {
      vi.useRealTimers();
    }
  });

  it('stays unchanged on an inert click even if another snapshot stamps refs', () => {
    vi.useFakeTimers();
    try {
      document.body.innerHTML = '<button>Noop</button>';
      const snap = grounding.snapshot(150, 'g1');
      expect(grounding.act({ ref: snap.elements[0].ref, action: 'click' }, 150, 'g1', 'g2').ok).toBe(true);
      // Another session's snapshot only touches data-permagent-* attributes.
      grounding.snapshot(150, 'g-other');
      vi.advanceTimersByTime(1500);
      const state = grounding.changeState();
      expect(state.changed).toBe(false);
      expect(state.loading).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('never reports quiet on a page that keeps mutating', () => {
    vi.useFakeTimers();
    let timer: ReturnType<typeof setInterval> | undefined;
    try {
      document.body.innerHTML = '<button>Start</button><span id="tick">0</span>';
      let count = 0;
      document.querySelector('button')!.addEventListener('click', () => {
        timer = setInterval(() => {
          count += 1;
          document.getElementById('tick')!.textContent = String(count);
        }, 50);
      });
      const snap = grounding.snapshot(150, 'g1');
      expect(grounding.act({ ref: snap.elements[0].ref, action: 'click' }, 150, 'g1', 'g2').ok).toBe(true);

      for (let i = 0; i < 30; i += 1) {
        vi.advanceTimersByTime(50);
        const state = grounding.changeState();
        expect(state.changed).toBe(true);
        expect(state.quiet_ms).toBeLessThan(250);
      }
    } finally {
      if (timer) clearInterval(timer);
      vi.useRealTimers();
    }
  });

  it('treats a missing watch (after navigation to a new document) as changed', () => {
    vi.useFakeTimers();
    try {
      // No watch is installed on a freshly navigated document.
      grounding.stopWatch();
      const first = grounding.changeState();
      expect(first.changed).toBe(true);
      expect(first.quiet_ms).toBe(0);
      vi.advanceTimersByTime(260);
      const settled = grounding.changeState();
      expect(settled.changed).toBe(true);
      expect(settled.loading).toBe(false);
      expect(settled.quiet_ms).toBeGreaterThanOrEqual(250);
    } finally {
      vi.useRealTimers();
    }
  });

  it('marks beforeunload as loading and observes checkbox toggles without DOM mutation', () => {
    document.body.innerHTML = '<button>Submit</button><input type="checkbox" aria-label="Agree" />';
    const snap = grounding.snapshot(150, 'g1');
    expect(grounding.act({ ref: refOf(snap, (e) => e.tag === 'button'), action: 'click' }, 150, 'g1', 'g2').ok).toBe(true);
    window.dispatchEvent(new Event('beforeunload'));
    expect(grounding.changeState().loading).toBe(true);

    const snap2 = grounding.snapshot(150, 'g3');
    expect(grounding.act({ ref: refOf(snap2, (e) => e.tag === 'input'), action: 'click' }, 150, 'g3', 'g4').ok).toBe(true);
    expect(grounding.changeState().changed).toBe(true);
  });

  it('stops the watch when a click handler throws', () => {
    document.body.innerHTML = '<button>Boom</button>';
    const snap = grounding.snapshot(150, 'g1');
    const btn = document.querySelector('button')!;
    btn.click = () => { throw new Error('handler exploded'); };
    const res = grounding.act({ ref: snap.elements[0].ref, action: 'click' }, 150, 'g1', 'g2');
    expect(res.ok).toBe(false);
    expect((window as unknown as { __permagentWatching?: unknown }).__permagentWatching).toBeUndefined();
  });
});
