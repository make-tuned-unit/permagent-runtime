/**
 * Apple's title-style capitalization, for section and group labels (C4).
 *
 * The validation report (T6) confirms Apple's convention: "Lists, tables, and
 * forms optimize for legibility by adopting title-style capitalization for
 * [section headers]. This means section headers no longer render entirely in
 * capital letters" (Adopting Liquid Glass). The app used to get there with CSS
 * `text-transform: uppercase` over whatever casing the string had; with the
 * transform gone, a label shows its own text, so a label built from data
 * (`entity.type` = "person", `status` = "in_progress") is put in title style
 * here rather than shown raw.
 *
 * Rules (Apple Style Guide, title-style capitalization):
 *   - capitalize the first and last word, and every word in between except
 *     articles, coordinating conjunctions and prepositions of four or fewer
 *     letters (a, an, the, and, but, or, nor, for, so, yet, as, at, by, in,
 *     of, off, on, per, to, up, via, from, into, onto, over, with);
 *   - leave a word that already carries a capital after its first letter, or
 *     a digit (JSON, iOS, McKinsey, v2), exactly as written;
 *   - capitalize both halves of a hyphenated compound ("Read-Only");
 *   - underscores in data values read as spaces ("in_progress" -> "In Progress").
 */
const MINOR = new Set([
  'a', 'an', 'the', 'and', 'but', 'or', 'nor', 'for', 'so', 'yet',
  'as', 'at', 'by', 'in', 'of', 'off', 'on', 'per', 'to', 'up', 'via',
  'from', 'into', 'onto', 'over', 'with', 'vs',
]);

function capitalize(word: string): string {
  // Leave acronyms, mixed-case names and words with digits as written.
  if (/[A-Z]/.test(word.slice(1)) || /\d/.test(word)) return word;
  return word.charAt(0).toUpperCase() + word.slice(1);
}

export function titleCase(text: string): string {
  const words = text.replace(/_/g, ' ').split(/(\s+)/);
  const real = words.map((w, i) => (/\S/.test(w) ? i : -1)).filter(i => i >= 0);
  const first = real[0];
  const last = real[real.length - 1];
  return words.map((w, i) => {
    if (!/\S/.test(w)) return w;
    const lower = w.toLowerCase();
    if (i !== first && i !== last && MINOR.has(lower) && w === lower) return w;
    return w.split('-').map(capitalize).join('-');
  }).join('');
}

/** `titleCase` for a ReactNode that may be a plain string. */
export function titleCaseNode<T>(node: T): T | string {
  return typeof node === 'string' ? titleCase(node) : node;
}
