import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  ACTION_CATEGORY_ORDER,
  groupActionsByCategory,
  normalizeActionCategory,
} from './growActionTabs';
import { GROW_SOURCE } from './growSource';

describe('action category tabs', () => {
  it('has a tab for every category the analyst is allowed to emit', () => {
    const rust = readFileSync(
      join(__dirname, '../../../../../crates/goose/src/growth/recommendation.rs'),
      'utf8',
    );
    const allow = rust.match(/pub const CATEGORIES: &\[&str\] = &\[([^\]]+)\]/s);
    expect(allow, 'the CATEGORIES allowlist was not found').toBeTruthy();
    const keys = allow![1]
      .split(',')
      .map((s) => s.trim().replace(/"/g, ''))
      .filter(Boolean);
    expect(keys.length).toBeGreaterThan(5);
    // Every category the analyst can emit has its own tab. The strip keeps
    // `churn` beyond them for rows minted before phase 3.
    for (const key of keys) {
      expect(ACTION_CATEGORY_ORDER as readonly string[], key).toContain(key);
    }
    expect([...ACTION_CATEGORY_ORDER].filter((k) => !keys.includes(k))).toEqual(['churn']);
  });

  it('groups in a stable tab order, not first-seen order', () => {
    const groups = groupActionsByCategory([
      { category: 'aeo', title: 'FAQ' },
      { category: 'measurement', title: 'Events' },
      { category: 'ux', title: 'Hero' },
      { category: 'measurement', title: 'Funnels' },
    ]);
    expect(groups.map((g) => g.key)).toEqual(['measurement', 'ux', 'aeo']);
    expect(groups[0].actions.map((a) => a.title)).toEqual(['Events', 'Funnels']);
  });

  it('does not invent a tab for a garbled category', () => {
    expect(normalizeActionCategory('vibes')).toBe('ux');
    const groups = groupActionsByCategory([{ category: 'vibes', title: 'x' }]);
    expect(groups).toHaveLength(1);
    expect(groups[0].key).toBe('ux');
  });

  it('omits empty categories so the strip only shows work', () => {
    const groups = groupActionsByCategory([{ category: 'seo', title: 'meta' }]);
    expect(groups.map((g) => g.key)).toEqual(['seo']);
  });

  it('is what the Actions panel renders', () => {
    const source = GROW_SOURCE;
    expect(source).toContain('groupActionsByCategory');
    expect(source).toContain('aria-label="Action category"');
    expect(source).toContain('showCategory={false}');
  });
});
