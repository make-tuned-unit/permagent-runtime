/**
 * Voice replies carry delivery tags (`[pause]`, `[warm]`, …) that the voice
 * server reads to shape speech (`crates/goose-server/src/voice/prosody.rs`).
 * They are saved in the chat message, so every place that SHOWS that text
 * must drop them. Only the known tags are removed, and never a markdown link
 * (`[text](url)`), so ordinary bracketed words survive.
 */
const DELIVERY_TAGS = [
  'pause', 'long', 'excited', 'warm', 'calm', 'gentle', 'soft', 'serious', 'thoughtful', 'playful',
];
const TAG_RE = new RegExp(`\\[(?:${DELIVERY_TAGS.join('|')})\\](?!\\()[ \\t]*`, 'gi');

export function stripVoiceDeliveryTags(text: string): string {
  if (!text || text.indexOf('[') === -1) return text;
  // Plain-text fallbacks and the transcript need the same result as Markdown.
  // Scan complete runs of delimiters so a shorter run inside a code example
  // cannot close it. Keep unfinished code intact while an answer streams.
  let fence = '';
  let fenceDepth = 0;
  let inline = 0;
  return text.split(/(?<=\n)/).map(line => {
    const prefix = /^(?: {0,3}>[ \t]?)+/.exec(line)?.[0] ?? '';
    const depth = prefix.split('>').length - 1;
    const body = line.slice(prefix.length);
    const marker = /^ {0,3}(`{3,}|~{3,})(.*)/.exec(body);
    // The end of a quote also ends a fence inside that quote. An extra
    // quote marker or four spaces inside a block are literal code.
    if (depth < fenceDepth) fence = '';
    if (fence) {
      if (depth === fenceDepth && marker && marker[1].startsWith(fence) && !marker[2].trim()) fence = '';
      return line;
    }
    if (!inline && marker && !(marker[1][0] === '`' && marker[2].includes('`'))) {
      fence = marker[1];
      fenceDepth = depth;
      return line;
    }
    if (!inline && /^(?: {4}|\t)/.test(body)) return line;
    if (!body.trim()) inline = 0;
    let start = 0;
    let result = '';
    for (const match of line.matchAll(/`+/g)) {
      const at = match.index!;
      const width = match[0].length;
      if (inline) {
        if (inline !== width) continue;
        result += line.slice(start, at + width);
        start = at + width;
        inline = 0;
      } else {
        // Only an odd run of backslashes escapes the first backtick.
        // The remaining backticks can still open a span.
        let slashes = 0;
        while (line[at - slashes - 1] === '\\') slashes++;
        const escaped = slashes % 2;
        if (width === escaped) continue;
        result += line.slice(start, at + escaped).replace(TAG_RE, '');
        start = at + escaped;
        inline = width - escaped;
      }
    }
    return result + (inline ? line.slice(start) : line.slice(start).replace(TAG_RE, ''));
  }).join('');
}
