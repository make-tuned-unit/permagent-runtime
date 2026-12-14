/** @vitest-environment jsdom
 *
 * R3-N3: the DOM snapshot serializer registered in vite.config.ts. These
 * inline snapshots hold `:idN:`, never `:rN:` — without the serializer they
 * print the raw React ids and fail.
 */
import { act, useId } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it } from 'vitest';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

it('renumbers React ids per snapshot, in order of first appearance, keeping suffixes and pairs apart', () => {
  const host = document.createElement('div');
  host.innerHTML = '<label for=":r7:">Name</label>'
    + '<input id=":r7:" aria-describedby=":r7:-help :ra:">'
    + '<p id=":r7:-help">Help</p><p id=":ra:">:r3: in text is left alone</p>';
  expect(host).toMatchInlineSnapshot(`
    <div>
      <label
        for=":id1:"
      >
        Name
      </label>
      <input
        aria-describedby=":id1:-help :id2:"
        id=":id1:"
      />
      <p
        id=":id1:-help"
      >
        Help
      </p>
      <p
        id=":id2:"
      >
        :r3: in text is left alone
      </p>
    </div>
  `);
  // The node itself is not rewritten — only what the snapshot records.
  expect(host.querySelector('input')!.id).toBe(':r7:');
});

function Labelled() {
  const id = useId();
  return <><label htmlFor={id}>Name</label><input id={id} /></>;
}

it('records the same snapshot whatever the useId counter stood at', () => {
  const render = (burn: number) => {
    const host = document.createElement('div');
    const root = createRoot(host);
    act(() => root.render(<>{Array.from({ length: burn }, (_, i) => <span key={i} hidden><Labelled /></span>)}<Labelled /></>));
    // The burnt ids' spans come first; keep only the last label + input.
    const out = document.createElement('div');
    out.append(...Array.from(host.childNodes).slice(burn).map(n => n.cloneNode(true)));
    act(() => root.unmount());
    return out;
  };
  const a = render(0);
  const b = render(5);
  expect(a.querySelector('input')!.id).not.toBe(b.querySelector('input')!.id);
  expect(a).toMatchInlineSnapshot(`
    <div>
      <label
        for=":id1:"
      >
        Name
      </label>
      <input
        id=":id1:"
      />
    </div>
  `);
  expect(b).toMatchInlineSnapshot(`
    <div>
      <label
        for=":id1:"
      >
        Name
      </label>
      <input
        id=":id1:"
      />
    </div>
  `);
});
