import { describe, expect, it } from 'vitest';
import {
  formatPricePerMtok,
  harnessLaunchDetail,
  harnessLaunchLine,
  readHarnessLaunchRoute,
} from './harnessRoute';

// 2026-11-06, flow-tests Area 3 B1: the Build tab must name the model a
// Permagent launch starts on, its price, and whether it is the user's choice.
describe('readHarnessLaunchRoute', () => {
  it('names a substitute and says it is not the chosen model', () => {
    const route = readHarnessLaunchRoute({
      resolved_routes: {
        harness: {
          provider: 'openai',
          model: 'gpt-5.4-mini',
          source: 'coordinator_fallback',
          notice: 'anthropic/claude-haiku-5-5 is not graduated as a coordinator; using openai/gpt-5.4-mini',
          requested_provider: 'anthropic',
          requested_model: 'claude-haiku-5-5',
          input_usd_per_mtok: 0.75,
          output_usd_per_mtok: 4.5,
        },
      },
    });
    expect(route).not.toBeNull();
    expect(route!.differsFromChosen).toBe(true);
    expect(harnessLaunchLine(route!)).toBe(
      'starts on openai/gpt-5.4-mini · $0.75 in / $4.50 out per Mtok · not your chosen anthropic/claude-haiku-5-5',
    );
    expect(harnessLaunchDetail(route!)).toContain('not graduated');
  });

  it('runs on the user model when the cross-provider fallback is declined', () => {
    const route = readHarnessLaunchRoute({
      resolved_routes: {
        harness: {
          provider: 'anthropic',
          model: 'claude-haiku-5-5',
          source: 'session_model',
          notice: 'anthropic/claude-haiku-5-5 is not graduated as a coordinator, but it stays in control',
          requested_provider: 'anthropic',
          requested_model: 'claude-haiku-5-5',
          declined_fallback: 'openai/gpt-5.4-mini',
          input_usd_per_mtok: 1,
          output_usd_per_mtok: 5,
        },
      },
      harness_workers: [{ role: 'mechanical', provider: 'ollama', model: 'qwen2.5-coder:7b' }],
    });
    expect(route!.differsFromChosen).toBe(false);
    expect(harnessLaunchLine(route!)).toBe('starts on anthropic/claude-haiku-5-5 · $1.00 in / $5.00 out per Mtok');
    const detail = harnessLaunchDetail(route!);
    expect(detail).toContain('stays in control');
    expect(detail).toContain('mechanical: ollama/qwen2.5-coder:7b (local — no per-token price)');
  });

  it('falls back to the source label on an older daemon and to null with no harness row', () => {
    const old = readHarnessLaunchRoute({
      resolved_routes: { harness: { provider: 'openai', model: 'gpt-5.4-mini', source: 'coordinator_fallback' } },
    });
    expect(old!.differsFromChosen).toBe(true);
    expect(old!.price).toBe('no published price');
    expect(readHarnessLaunchRoute({ resolved_routes: { chat: { provider: 'a', model: 'b', source: 'x' } } })).toBeNull();
    expect(readHarnessLaunchRoute(null)).toBeNull();
  });
});

describe('formatPricePerMtok', () => {
  it('distinguishes zero, missing, invalid and tiny prices', () => {
    expect(formatPricePerMtok('custom', 0, undefined)).toBe('$0.00 in / unknown out per Mtok');
    expect(formatPricePerMtok('custom', -0.1, 0.000001)).toBe('unknown in / <$0.0001 out per Mtok');
    expect(formatPricePerMtok('custom', NaN, Infinity)).toBe('no published price');
  });

  it('keeps sub-cent rates visible', () => {
    expect(formatPricePerMtok('deepseek', 0.003, 0.6)).toBe('$0.0030 in / $0.60 out per Mtok');
  });
});
