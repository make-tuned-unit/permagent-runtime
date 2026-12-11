/**
 * Section and group labels: no ALL CAPS, no added tracking (C4; validation
 * report T6, CONFIRMED for the caps half):
 *
 *   "Lists, tables, and forms optimize for legibility by adopting title-style
 *    capitalization for [section headers]. This means section headers no
 *    longer render entirely in capital letters." (Apple, Adopting Liquid Glass)
 *
 *   "the system font dynamically adjusts tracking at every point size" (HIG
 *    Typography) — so custom wide letter-spacing has no Apple basis.
 *
 * The gate reads every non-test .ts/.tsx/.css under src and fails on:
 *   1. a CSS uppercase transform in any form: `textTransform: 'uppercase'`,
 *      Tailwind `uppercase`, `text-transform: uppercase`;
 *      and `capitalize` / `lowercase` in either form (they re-case data);
 *   2. positive letter-spacing in any form: `letterSpacing: '0.08em'` / `0.6`,
 *      Tailwind `tracking-wide|wider|widest`, CSS `letter-spacing: .08em`
 *      (negative tracking on large display numerals and headings is not a
 *      label and is not this rule);
 *   3. a hard-coded ALL-CAPS label: JSX text or a string literal of capital
 *      words ("WORK ACTIVITY", "STANDING BY"), unless every word is an acronym.
 *      Labels are written in title style instead (lib/titleCase.ts for data).
 *
 * Exempt, each for a stated reason (EXEMPT below): in-scene 3D signage — the
 * carved plaques and nameplates the World draws INTO the scene — and the
 * owner-locked splash tagline. Legitimately uppercase content (acronyms,
 * ticker symbols, monogram initials made with `.toUpperCase()` on data,
 * date-format placeholders, tag names) is content, not a CSS transform.
 */
import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';


const SRC = fileURLToPath(new URL('..', import.meta.url));

/** Path prefix -> why it is not a UI section label. */
const EXEMPT: Record<string, string> = {
  'components/world/props/': 'in-scene 3D signage (engraved plaques on world props), not UI chrome',
  'components/world/areas/': 'in-scene 3D signage (the Agora and antechamber plaques), not UI chrome',
  'components/world/agents/': 'in-scene nameplates floating over agent models, not UI chrome',
  'components/splash/Splash.tsx': 'the brand tagline, case and styling owner-locked ("TAGLINE LOCKED"), not a section label',
};
const exempt = (rel: string) => Object.keys(EXEMPT).some(p => rel.startsWith(p));

/** Words that are uppercase because they ARE uppercase. */
const ACRONYMS = new Set(('API URL ID JSON CPU GPU RAM SSH HTTP HTTPS CSV PDF AI LLM MCP UI UX OK USD EUR GBP ISO UTC '
  + 'DNS SQL HTML CSS JS TS PR CI CD QA KPI ROI FAQ SDK IP OS MB GB KB TB ETA TTS STT ASR SMS VAT AWS GCP NPM CLI ESC '
  + 'TODO DM BTC ETH YTD MTD IPA SF PNG JPG SVG GIF').split(' '));
/** Literals that are data formats or DOM/HTTP tokens, not labels. */
const NOT_LABELS = new Set(['YYYY-MM-DD', 'INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'SECTION', 'PATCH', 'POST', 'AAPL', 'RIFF', 'WAVE', 'ECDSA', 'NO TOKEN']);

function files(dir: string, ext: RegExp, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules' || entry === '__snapshots__') continue;
    const p = join(dir, entry);
    if (statSync(p).isDirectory()) files(p, ext, out);
    else if (ext.test(entry) && !/\.(test|spec)\.tsx?$/.test(entry)) out.push(p);
  }
  return out;
}
const rel = (f: string) => relative(SRC, f).split(sep).join('/');
const lineAt = (s: string, i: number) => s.slice(0, i).split('\n').length;
const blankComments = (s: string) => s
  .replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '))
  .replace(/(^|[\s;{}(,])\/\/[^\n]*/g, (m, lead: string) => lead + ' '.repeat(m.length - lead.length));

const POSITIVE = String.raw`(?:0?\.\d*[1-9]\d*|[1-9][\d.]*)`;
const TS_RULES: [string, RegExp][] = [
  ['uppercase transform', /textTransform:\s*['"]uppercase['"]/g],
  // Data (names, statuses, memory keys) renders as written: a CSS re-casing
  // cannot tell a label from data, so it is not used at all.
  ['capitalize/lowercase transform', /textTransform:\s*['"](?:capitalize|lowercase)['"]/g],
  ['Tailwind uppercase', /className=(?:"[^"]*\buppercase\b[^"]*"|\{`[^`]*\buppercase\b[^`]*`\})/g],
  ['positive letter-spacing', new RegExp(String.raw`letterSpacing:\s*(?:['"]${POSITIVE}(?:em|px)?['"]|${POSITIVE}\b)`, 'g')],
  ['Tailwind tracking', /\btracking-(?:wide|wider|widest)\b/g],
];
const CSS_RULES: [string, RegExp][] = [
  ['uppercase transform', /text-transform:\s*uppercase/g],
  ['capitalize/lowercase transform', /text-transform:\s*(?:capitalize|lowercase)/g],
  ['positive letter-spacing', new RegExp(String.raw`letter-spacing:\s*${POSITIVE}(?:em|px)`, 'g')],
];

/** A hard-coded ALL-CAPS label in one line of code, or null. */
export function capsLabel(line: string): string | null {
  const re = /(?<=['"`>])([A-Z][A-Z0-9&'’]+(?:[ ·—\-/:]+[A-Z][A-Z0-9&'’]*)*)(?=['"`<])/g;
  for (const m of line.matchAll(re)) {
    const t = m[1];
    const words = t.match(/[A-Z][A-Z0-9&'’]*/g) ?? [];
    if (NOT_LABELS.has(t) || words.every(w => ACRONYMS.has(w)) || t.replace(/[^A-Z]/g, '').length < 4) continue;
    const before = line.slice(0, m.index);
    // a comparison or a wire value, not something drawn
    if (/(?:case|===|!==|==)\s*['"]$/.test(before) || /\b(?:type|kind|status|action|code|key|id|method|event|tagName)\s*[:=]\s*['"]$/.test(before)) continue;
    return t;
  }
  return null;
}

describe('section labels: no caps, no tracking (C4)', () => {
  it('has no uppercase transform and no added tracking anywhere in the renderer', () => {
    const bad: string[] = [];
    for (const file of files(SRC, /\.tsx?$/)) {
      const r = rel(file);
      if (exempt(r)) continue;
      const s = blankComments(readFileSync(file, 'utf8'));
      for (const [what, re] of TS_RULES) for (const m of s.matchAll(re)) bad.push(`${r}:${lineAt(s, m.index!)}  ${what}: ${m[0].slice(0, 60)}`);
    }
    for (const file of files(SRC, /\.css$/)) {
      const r = rel(file);
      const s = readFileSync(file, 'utf8').replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '));
      for (const [what, re] of CSS_RULES) for (const m of s.matchAll(re)) bad.push(`${r}:${lineAt(s, m.index!)}  ${what}: ${m[0]}`);
    }
    expect(bad, 'section/group labels are title case with the system\'s own tracking (T6)').toEqual([]);
  });

  it('writes no label in hard-coded capitals', () => {
    const bad: string[] = [];
    for (const file of files(SRC, /\.tsx?$/)) {
      const r = rel(file);
      if (exempt(r)) continue;
      const lines = blankComments(readFileSync(file, 'utf8')).split('\n');
      lines.forEach((line, i) => {
        const hit = capsLabel(line);
        if (hit) bad.push(`${r}:${i + 1}  '${hit}'`);
      });
    }
    expect(bad, 'write the label in title style (\'Work Activity\'), or titleCase() a data value').toEqual([]);
  });

  it('lists only exemptions that still exist', () => {
    for (const p of Object.keys(EXEMPT)) {
      expect(() => statSync(join(SRC, p)), p).not.toThrow();
    }
  });

  it('catches what it should', () => {
    expect(capsLabel(`<h2>{scope === 'work' ? 'WORK ACTIVITY' : 'EVENT TRACE'}</h2>`)).toBe('WORK ACTIVITY');
    expect(capsLabel(`<Section title="BRIEFINGS">`)).toBe('BRIEFINGS');
    expect(capsLabel(`<label>API URL</label>`)).toBeNull();
    expect(capsLabel(`placeholder="YYYY-MM-DD"`)).toBeNull();
    expect(capsLabel(`if (state === 'RUNNING') {`)).toBeNull();
    const [, re] = TS_RULES.find(([name]) => name === 'positive letter-spacing')!;
    const [, recase] = TS_RULES.find(([name]) => name === 'capitalize/lowercase transform')!;
    expect(`textTransform: 'capitalize'`.match(new RegExp(recase.source))).not.toBeNull();
    expect(`textTransform: 'none'`.match(new RegExp(recase.source))).toBeNull();
    expect(`letterSpacing: '0.08em'`.match(new RegExp(re.source))).not.toBeNull();
    expect(`letterSpacing: '-0.01em'`.match(new RegExp(re.source))).toBeNull();
    expect(`letterSpacing: 0`.match(new RegExp(re.source))).toBeNull();
  });
});

/**
 * H1 (review): data renders EXACTLY as written. Title case is how a label is
 * WRITTEN in the source — never something done to a value at run time: a
 * runtime re-caser turned 'npm' into 'Npm', 'gpt-4o' into 'Gpt-4o', ate
 * underscores and recased people's own column and cluster names. An enum is
 * shown through an explicit label table instead (SEVERITY_LABEL, …), with the
 * raw value as the fallback. So: no title-casing helper exists, and nothing
 * reintroduces one.
 */
describe('no run-time re-casing of displayed values (H1)', () => {
  /** file -> why its helper is not a display re-caser of app data. */
  const ALLOWED: Record<string, string> = {
    'components/settings/modelCatalog.ts': 'pre-existing: builds a model\'s display name from its own id parts (with an acronym list), not used on user or server text elsewhere',
  };
  it('defines and imports no titleCase / sentenceCase helper outside the allow-list', () => {
    const bad: string[] = [];
    for (const file of files(SRC, /\.tsx?$/)) {
      const r = rel(file);
      if (r in ALLOWED) continue;
      const s = blankComments(readFileSync(file, 'utf8'));
      for (const m of s.matchAll(/\b(?:function|const)\s+(titleCase\w*)\b|import\s*\{[^}]*\btitleCase\w*[^}]*\}/g)) {
        bad.push(`${r}:${lineAt(s, m.index!)}  ${m[0].slice(0, 60)}`);
      }
    }
    expect(bad, 'write the label in title case in the source; map enums through a label table').toEqual([]);
  });
});
