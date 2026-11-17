/**
 * Snapshot serializer for DOM nodes: React's `useId` values, renumbered per
 * snapshot (R3-N3).
 *
 * React 18 hands out client ids — `:r0:`, `:r1:`, … `:ra:` — from one
 * counter per test FILE, so a DOM snapshot recorded in a full run holds
 * different ids from the same case run alone with `-t` (Wizard.layout failed
 * filtered), and from the same case after a test is added above it. Per-test
 * normalisation (ChatChrome.layout's stableIds, the forum places'
 * stableHtml) fixed it one file at a time; this is the one fix for every DOM
 * snapshot, registered in vite.config.ts `test.snapshotSerializers`.
 *
 * Each id is renumbered in order of first appearance within ONE snapshot —
 * `:id1:`, `:id2:`, … — walking the elements in document order and each
 * element's attributes sorted by name (the order the snapshot prints them),
 * so `for`/`id`/`aria-*` pairs stay readable and distinguishable: a label
 * pointing at the wrong field still changes the snapshot. A suffixed id
 * (`:r7:-help`) keeps its suffix.
 *
 * Only attribute values are read and rewritten, and the replacement cannot
 * match the pattern again, so handing the normalised clone back to the
 * printer does not recurse into this serializer. Text content is untouched.
 * Duck-typed (nodeType), so it is inert in the node environment.
 */
import type { SnapshotSerializer } from 'vitest';

const REACT_ID = /:r[0-9a-z]+:/g;
const HAS_REACT_ID = /:r[0-9a-z]+:/;

type DomRoot = Element | DocumentFragment;

function isDomRoot(val: unknown): val is DomRoot {
  if (typeof val !== 'object' || val === null) return false;
  const node = val as { nodeType?: unknown; cloneNode?: unknown; querySelectorAll?: unknown };
  return (node.nodeType === 1 || node.nodeType === 11)
    && typeof node.cloneNode === 'function' && typeof node.querySelectorAll === 'function';
}

/** The root (if it is an element) and every element under it, in document order. */
function elementsOf(root: DomRoot): Element[] {
  const below = Array.from(root.querySelectorAll('*'));
  return root.nodeType === 1 ? [root as Element, ...below] : below;
}

function hasReactId(root: DomRoot): boolean {
  return elementsOf(root).some(el => el.getAttributeNames().some(name => HAS_REACT_ID.test(el.getAttribute(name) ?? '')));
}

/**
 * Renumber React ids in place, in the order described above. Exported so a
 * string snapshot (the forum places' `stableHtml`) numbers ids exactly as a
 * DOM snapshot does, rather than collapsing them all to one placeholder.
 */
export function renumberReactIds<T extends DomRoot>(root: T): T {
  const ids = new Map<string, string>();
  for (const el of elementsOf(root)) {
    for (const name of el.getAttributeNames().sort()) {
      const value = el.getAttribute(name) ?? '';
      if (!HAS_REACT_ID.test(value)) continue;
      el.setAttribute(name, value.replace(REACT_ID, id => {
        let stable = ids.get(id);
        if (!stable) { stable = `:id${ids.size + 1}:`; ids.set(id, stable); }
        return stable;
      }));
    }
  }
  return root;
}

const serializer: SnapshotSerializer = {
  test: val => isDomRoot(val) && hasReactId(val),
  serialize(val, config, indentation, depth, refs, printer) {
    const clone = renumberReactIds((val as DomRoot).cloneNode(true) as DomRoot);
    return printer(clone, config, indentation, depth, refs);
  },
};

export default serializer;
