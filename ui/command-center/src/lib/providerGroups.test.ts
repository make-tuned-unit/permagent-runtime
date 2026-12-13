import { describe, expect, it } from 'vitest';
import { groupByVendor, vendorLabel, vendorOf } from './providerGroups';
import type { ProviderInfo } from './store';

function p(name: string, extra: Partial<ProviderInfo> = {}): ProviderInfo {
  return {
    name, displayName: name, description: '', defaultModel: 'm', knownModels: ['m'],
    configKeys: [], isConfigured: true, isDefault: false, providerType: 'Builtin', ...extra,
  };
}

describe('groupByVendor', () => {
  it('puts a custom entry under its vendor, after the native provider', () => {
    const groups = groupByVendor([
      p('custom_anthropic_haiku55', { displayName: 'Anthropic - Haiku 5.5', vendor: 'anthropic', isCustom: true }),
      p('openai', { displayName: 'OpenAI', vendor: 'openai' }),
      p('anthropic', { displayName: 'Anthropic', vendor: 'anthropic' }),
    ]);
    expect(groups.map(g => g.vendor)).toEqual(['anthropic', 'openai']);
    expect(groups[0].label).toBe('Anthropic');
    // Native first, custom nested after, exact provider ids kept.
    expect(groups[0].providers.map(x => x.name)).toEqual(['anthropic', 'custom_anthropic_haiku55']);
  });

  it('names a group by its vendor when only a custom entry exists', () => {
    const [g] = groupByVendor([p('custom_deepseek', { vendor: 'deepseek', isCustom: true })]);
    expect(g.label).toBe('DeepSeek');
    expect(g.providers).toHaveLength(1);
  });

  it('keeps every provider in its own group for a daemon that sends no vendor', () => {
    const groups = groupByVendor([p('anthropic'), p('openai'), p('custom_anthropic_haiku55')]);
    expect(groups.map(g => g.providers.map(x => x.name))).toEqual([
      ['anthropic'], ['openai'], ['custom_anthropic_haiku55'],
    ]);
  });

  it('is case-insensitive and never loses a provider', () => {
    const input = [p('a', { vendor: 'Anthropic' }), p('b', { vendor: 'anthropic', isCustom: true }), p('c', { vendor: 'x' })];
    const out = groupByVendor(input).flatMap(g => g.providers.map(x => x.name)).sort();
    expect(out).toEqual(['a', 'b', 'c']);
    expect(vendorOf(input[0])).toBe('anthropic');
    expect(vendorLabel('zzz')).toBe('Zzz');
  });
});
