/**
 * Which model ids can be chosen to run the CHAT.
 *
 * Provider model lists (the known-models floor, a live `/v1/models` fetch, a
 * custom provider that skips canonical filtering) include models whose output
 * the chat cannot parse: image generators (`gpt-image-*`, `gemini-*-image`,
 * `imagen-*`, `dall-e-*`), text-to-speech and native-audio models, speech-to-
 * text, embeddings, moderation and video models. Picked as the chat model they
 * fail in confusing ways — Google's format drops image parts, so an image
 * model's reply simply vanishes. Images are made by the `generate_image` tool,
 * never by choosing an image model in the picker.
 *
 * Name-based on purpose: the picker only ever sees ids, and these families
 * name themselves consistently. Vision-INPUT chat models (`gpt-4o`,
 * `*-vision-*`) are untouched.
 */

/** A whole dash/underscore/dot-separated token that marks a non-chat model. */
const NON_CHAT_TOKENS = new Set([
  'image', 'imagen', 'tts', 'transcribe', 'whisper',
  'embedding', 'embed', 'moderation', 'sora', 'veo',
]);

/** Families identified by how the id starts. */
const NON_CHAT_PREFIXES = ['dall-e', 'flux', 'stable-diffusion', 'sdxl'];

function isNonChatSegment(segment: string): boolean {
  if (NON_CHAT_PREFIXES.some(prefix => segment.startsWith(prefix))) return true;
  if (segment.includes('native-audio')) return true;
  return segment.split(/[-_.:@]+/).some(token => NON_CHAT_TOKENS.has(token));
}

/** Every path segment is checked: a host-qualified id such as
 *  `fal-ai/flux/schnell` names its family before the last slash. */
export function isChatSelectableModel(id: string): boolean {
  const segments = id.toLowerCase().split('/').map(s => s.trim()).filter(Boolean);
  if (segments.length === 0) return false;
  return !segments.some(isNonChatSegment);
}
