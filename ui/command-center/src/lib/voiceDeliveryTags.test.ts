import { describe, expect, it } from 'vitest';
import { stripVoiceDeliveryTags } from './voiceDeliveryTags';

describe('stripVoiceDeliveryTags', () => {
  it('drops the tags a voice reply is saved with', () => {
    expect(stripVoiceDeliveryTags("[pause] Let me add that for you.\n\n[pause] There's a Confirm card."))
      .toBe("Let me add that for you.\n\nThere's a Confirm card.");
    expect(stripVoiceDeliveryTags('[Excited] We shipped it!')).toBe('We shipped it!');
    expect(stripVoiceDeliveryTags('[long] Once upon a time.')).toBe('Once upon a time.');
  });
  it('keeps links and ordinary bracketed words', () => {
    expect(stripVoiceDeliveryTags('Read [the tide table](https://x.example) now.'))
      .toBe('Read [the tide table](https://x.example) now.');
    expect(stripVoiceDeliveryTags('A [HIGH] finding and [pause](https://x.example).'))
      .toBe('A [HIGH] finding and [pause](https://x.example).');
  });
});

describe('code in a voice reply', () => {
  it('keeps multiline spans, escaped delimiters and indented code', () => {
    const example = "``[long] `x`\n[soft] y`` and `[pause]`\n\n    [long]$x = 5";
    expect(stripVoiceDeliveryTags('[warm] ' + example + '\n[pause] done')).toBe(example + '\ndone');
    expect(stripVoiceDeliveryTags('\\` [pause] go')).toBe('\\` go');
  });

  it.each(['    ```', '> ```', '    ~~~'])('keeps literal fence markers inside code (%s)', literal => {
    const fence = literal.includes('~') ? '~~~' : '```';
    const example = [fence + 'markdown', literal, '[long]$x = 5', fence].join('\n');
    expect(stripVoiceDeliveryTags(example + '\n[pause] done')).toBe(example + '\ndone');
    expect(stripVoiceDeliveryTags('    ```\n\n[soft] hello')).toBe('    ```\n\nhello');
  });

  it('ends a quoted fence at the end of the quote', () => {
    const block = '> ```\n> [long]$x';
    expect(stripVoiceDeliveryTags(block + '\n\n[soft] done')).toBe(block + '\n\ndone');
  });

  it.each(['\\\\`[long]$x`', '\\``[long]$x`'])('counts escaped delimiters before a code span (%s)', span => {
    expect(stripVoiceDeliveryTags(span + ' [pause] end')).toBe(span + ' end');
  });

  it.each(['````', '~~~~'])('respects the opening fence width in a quote (%s)', fence => {
    const quote = '> ' + fence + 'text\r\n> ' + fence.slice(1) + '\r\n> [long]$x = 5\r\n> ' + fence;
    expect(stripVoiceDeliveryTags(quote + '\r\n[soft] end')).toBe(quote + '\r\nend');
    expect(stripVoiceDeliveryTags(quote.slice(0, -6))).toBe(quote.slice(0, -6));
  });
});
