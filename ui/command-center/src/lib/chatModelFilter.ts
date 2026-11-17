/**
 * Which model ids can be chosen to run the CHAT.
 *
 * Provider model lists (the known-models floor, a live `/v1/models` fetch, a
 * custom provider that skips canonical filtering) include models whose output
 * the chat cannot parse: image generators (`gpt-image-*`, `gemini-*-image`,
 * `imagen-*`, `dall-e-*`, `nova-canvas`), text-to-speech, native-audio and
 * realtime models, speech-to-text, OCR, embeddings, moderation and video
 * models. Picked as the chat model they fail in confusing ways — Google's
 * format drops image parts, so an image model's reply simply vanishes. Images
 * are made by the `generate_image` tool, never by choosing an image model.
 *
 * Name-based on purpose: the picker only ever sees ids, and these families
 * name themselves consistently. Vision-INPUT chat models (`gpt-4o`,
 * `*-vision-*`) are untouched, and so are OpenAI's chat models that can also
 * return images (`gpt-5-image`, `gpt-5.4-image-2`): they answer in text.
 */

/** A whole dash/underscore/dot-separated token that marks a non-chat model. */
const NON_CHAT_TOKENS = new Set([
  'image', 'imagen', 'tts', 'transcribe', 'whisper', 'realtime', 'ocr',
  'embedding', 'embed', 'moderation', 'sora', 'veo', 'video',
]);

/** Families identified by how the id starts. */
const NON_CHAT_PREFIXES = [
  'dall-e', 'flux', 'stable-diffusion', 'sdxl', 'sd3', 'seedream', 'recraft', 'ideogram',
  'nova-canvas', 'nova-reel', 'wan', 'kling', 'seedance', 'hunyuan-video',
];

/** OpenAI chat models (`gpt-5-image`, `gpt-5.4-image-2`) carry an `image`
 *  token but chat in text; `gpt-image-*` (no version first) does not match. */
const CHAT_MODEL_WITH_IMAGE_TOKEN = /^gpt-\d/;

function isNonChatSegment(segment: string): boolean {
  // Prefixes are checked on each dot-separated part too, for vendor-qualified
  // ids such as `amazon.nova-canvas-v1:0`.
  const parts = segment.split('.');
  if (parts.some(part => NON_CHAT_PREFIXES.some(prefix => part.startsWith(prefix)))) return true;
  if (segment.includes('native-audio')) return true;
  const imageIsChat = CHAT_MODEL_WITH_IMAGE_TOKEN.test(segment);
  return segment
    .split(/[-_.:@]+/)
    .some(token => NON_CHAT_TOKENS.has(token) && !(imageIsChat && token === 'image'));
}

/** Every path segment is checked: a host-qualified id such as
 *  `fal-ai/flux/schnell` names its family before the last slash. */
export function isChatSelectableModel(id: string): boolean {
  const segments = id.toLowerCase().split('/').map(s => s.trim()).filter(Boolean);
  if (segments.length === 0) return false;
  return !segments.some(isNonChatSegment);
}
