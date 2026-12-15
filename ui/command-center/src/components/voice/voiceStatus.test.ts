import { describe, expect, it } from 'vitest';
import { handsFreeStatusLabel } from './voiceStatus';

describe('handsFreeStatusLabel', () => {
  it('names the required wake phrase instead of claiming to listen for bare speech', () => {
    expect(handsFreeStatusLabel('ready', 'Hey Henry')).toBe('Say “Hey Henry”');
  });

  it('keeps active turn states explicit', () => {
    expect(handsFreeStatusLabel('recording', 'Hey Henry')).toBe('Listening');
    expect(handsFreeStatusLabel('processing', 'Hey Henry')).toBe('Waiting for a reply');
    expect(handsFreeStatusLabel('connecting')).toBe('Connecting');
    expect(handsFreeStatusLabel('error')).toBe('Voice unavailable');
    expect(handsFreeStatusLabel('idle')).toBe('Voice disconnected');
  });

  it('uses the ordinary hands-free label when the wake gate is not armed', () => {
    expect(handsFreeStatusLabel('ready')).toBe('Hands-free');
  });
});
