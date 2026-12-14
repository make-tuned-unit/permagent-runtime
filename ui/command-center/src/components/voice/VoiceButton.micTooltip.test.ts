import { describe, expect, it } from 'vitest';
import { micTooltip } from './VoiceButton';

describe('micTooltip', () => {
  it('says the composer mic is voice chat, not dictation, while idle', () => {
    const tip = micTooltip('idle', 'Henry');
    expect(tip).toMatch(/not dictation/i);
    expect(tip).toContain('Henry');
    expect(tip).toMatch(/spacebar/i);
  });

  it('says so again when it is ready to hold-to-talk', () => {
    const tip = micTooltip('ready', 'Henry');
    expect(tip).toMatch(/hold to talk/i);
    expect(tip).toMatch(/not typed into the box/i);
  });

  it('keeps the short status labels once a turn is under way', () => {
    expect(micTooltip('recording', 'Henry')).toBe('Listening...');
    expect(micTooltip('connecting', 'Henry')).toBe('Connecting...');
    expect(micTooltip('playing', 'Henry')).toMatch(/interrupt/i);
  });
});
