import { describe, expect, it } from 'vitest';
import type { ProviderInfo } from './store';
import { buildChatModelList, modelKey, tierOf } from './chatModelRows';

const p = (o: Partial<ProviderInfo> & Pick<ProviderInfo, 'name' | 'knownModels'>): ProviderInfo => ({
  displayName: o.name, description: '', defaultModel: o.knownModels[0] ?? '', configKeys: [],
  isConfigured: true, isDefault: false, providerType: 'Builtin', ...o,
});

describe('buildChatModelList', () => {
  const providers = [
    p({ name: 'zai', vendor: 'zai', knownModels: ['glm-5.2'] }),
    p({ name: 'openai', vendor: 'openai', knownModels: ['gpt-5.4'] }),
    p({ name: 'anthropic', vendor: 'anthropic', knownModels: ['claude-haiku-4-5', 'claude-haiku-4-5-20251001', 'claude-opus-4-6'] }),
    p({ name: 'custom_a', vendor: 'anthropic', isCustom: true, knownModels: ['claude-haiku-4-5'] }),
    p({ name: 'qwen38_split', displayName: 'Qwen3.8-27B (split)', knownModels: ['qwen3.8-27b'], local: true }),
    p({ name: 'llamaswap', displayName: 'Llama Swap', knownModels: [], local: true }),
  ];

  it('orders the active vendor first, then A-Z, Local & private after the clouds', () => {
    const l = buildChatModelList(providers, { provider: 'zai', model: 'glm-5.2' });
    expect(l.groups.map(g => g.label)).toEqual(['Anthropic', 'OpenAI', 'Local & private']);
    expect(l.inUse?.vendorLabel).toBe('Z.ai');
  });

  it('is deterministic for unsorted input', () => {
    const a = buildChatModelList(providers, { provider: null, model: null });
    const b = buildChatModelList([...providers].reverse(), { provider: null, model: null });
    expect(a.groups.map(g => g.label)).toEqual(b.groups.map(g => g.label));
  });

  it('merges a dated pin, an alias and a custom route into one row, native first', () => {
    const l = buildChatModelList(providers, { provider: 'anthropic', model: 'claude-opus-4-6' });
    const haiku = l.groups.find(g => g.label === 'Anthropic')!.rows.filter(r => r.label.includes('Haiku'));
    expect(haiku).toHaveLength(1);
    expect(haiku[0].providerName).toBe('anthropic');
  });

  it('puts empty providers in Not available, with a reason', () => {
    const l = buildChatModelList(providers, { provider: null, model: null });
    expect(l.unavailable).toEqual([{ name: 'llamaswap', label: 'Llama Swap', reason: 'Not reachable, or no models loaded' }]);
  });

  it('keeps unconfigured provider rows visible as not set up', () => {
    const l = buildChatModelList([
      ...providers,
      p({ name: 'deepseek', displayName: 'DeepSeek', isConfigured: false, knownModels: ['deepseek-chat'] }),
    ], { provider: null, model: null });
    expect(l.unavailable.find(row => row.name === 'deepseek')?.reason).toBe('Not set up');
  });

  it('keeps the active exact route in its own pinned row', () => {
    const custom = p({ name: 'custom_anthropic', vendor: 'anthropic', isCustom: true, knownModels: ['claude-haiku-5-5'] });
    const native = p({ name: 'anthropic', vendor: 'anthropic', knownModels: ['claude-haiku-5-5'] });
    const l = buildChatModelList([native, custom], { provider: custom.name, model: 'claude-haiku-5-5' });
    expect(l.inUse?.providerName).toBe(custom.name);
    expect(l.groups.flatMap(g => g.rows)).toContainEqual(expect.objectContaining({
      providerName: native.name, model: 'claude-haiku-5-5',
    }));
    expect(l.groups.flatMap(g => g.rows).some(r => r.providerName === custom.name && r.model === 'claude-haiku-5-5')).toBe(false);
  });

  it('uses canonical context metadata when discovery has not run', () => {
    const haiku = p({ name: 'anthropic', vendor: 'anthropic', knownModels: ['claude-haiku-5-5'], modelContextLimits: { 'claude-haiku-5-5': 1_000_000 } });
    const row = buildChatModelList([haiku], { provider: null, model: null }).groups[0].rows[0];
    expect(row.detail).toContain('1M context');
  });

  it('preserves context declared for an undiscovered custom model', () => {
    const custom = p({ name: 'custom_private', vendor: 'selfhosted', isCustom: true,
      knownModels: ['self-hosted-private-model'], modelContextLimits: { 'self-hosted-private-model': 65_536 } });
    const row = buildChatModelList([custom], { provider: null, model: null }).groups[0].rows[0];
    expect(row.detail).toContain('66K context');
  });

  it('keeps an In use row even when the provider list lacks the model', () => {
    const l = buildChatModelList(providers, { provider: 'openai', model: 'gpt-5.5' });
    expect(l.inUse?.label).toBe('GPT 5.5');
  });

  it('never shows an id in a detail line', () => {
    const l = buildChatModelList(providers, { provider: null, model: null });
    for (const g of l.groups) for (const r of g.rows) expect(r.detail).not.toContain(r.model);
  });

  it('tiers and keys', () => {
    expect(tierOf('claude-opus-4-6', false)).toBe('Most capable');
    expect(tierOf('claude-sonnet-5-5', false)).toBe('Balanced');
    expect(tierOf('claude-haiku-5-5', false)).toBe('Fast');
    expect(tierOf('anything', true)).toBe('Local & private');
    expect(modelKey('claude-haiku-4-5-20251001')).toBe(modelKey('claude-haiku-4-5'));
  });

  it('every row has a price or says so; a priced model never says "no price yet"', () => {
    const priced = p({ name: 'anthropic', vendor: 'anthropic', knownModels: ['claude-haiku-5-5'], modelPrices: { 'claude-haiku-5-5': {
      input: 0.1, output: 0.5, upperBound: false,
      longContext: { input: 0.5, output: 2.5 }, contextThreshold: 100_000,
    } } });
    const l = buildChatModelList([priced], { provider: null, model: null });
    expect(l.groups[0].rows[0].detail).toContain('≤100K prompt $0.10 / $0.50 · >100K $0.50 / $2.50 per M tokens');
    expect(l.groups[0].rows[0].detail).not.toContain('no price yet');
  });
});
