/**
 * Audit row 5 / P5 step 7: the chat model picker listed every known model,
 * including image and speech models whose output the chat cannot parse.
 */
import { describe, expect, it } from 'vitest';
import { isChatSelectableModel } from './chatModelFilter';

describe('isChatSelectableModel', () => {
  it('hides image, speech, embedding, moderation and video models', () => {
    for (const id of [
      'gpt-image-2.6-flare', 'gpt-image-1', 'chatgpt-image-latest', 'dall-e-3',
      'gemini-2.5-flash-image', 'gemini-3-pro-image-preview', 'gemini-2.0-flash-preview-image-generation',
      'imagen-4.0-generate-001', 'grok-2-image', 'flux.1-schnell', 'fal-ai/flux/schnell',
      'tts-1', 'tts-1-hd', 'gpt-4o-mini-tts', 'gemini-2.5-flash-preview-tts', 'gemini-2.5-pro-preview-tts',
      'gemini-2.5-flash-native-audio-preview-09-2025',
      'whisper-1', 'gpt-4o-transcribe', 'text-embedding-3-small', 'nomic-embed-text',
      'omni-moderation-latest', 'sora-2', 'veo-3.0-generate-preview',
      'gpt-realtime', 'gpt-realtime-mini', 'gpt-4o-realtime-preview', 'gpt-4o-mini-realtime-preview',
      'amazon.nova-canvas-v1:0', 'amazon.nova-reel-v1:1', 'nova-canvas-v1', 'sd3-large', 'sd3.5-medium',
      'mistral-ocr-latest', 'wan2.1-t2v-turbo', 'wan-2.2-i2v', 'kling-v2.1', 'seedance-1-pro',
      'hunyuan-video', 'fal-ai/hunyuan-video', 'gpt-4o-mini-tts',
    ]) {
      expect(isChatSelectableModel(id), id).toBe(false);
    }
  });

  it('keeps chat models, including vision-input and audio-capable chat models', () => {
    for (const id of [
      'gpt-5.6-sol', 'gpt-4o', 'gpt-4o-audio-preview', 'claude-opus-5-5', 'claude-haiku-4-5-20251001',
      'gemini-2.5-pro', 'gemini-2.5-flash', 'gemini-3-pro-preview', 'deepseek-flash',
      'llama-3.2-11b-vision-instruct', 'qwen2.5:7b', 'openrouter/anthropic/claude-sonnet-5',
      'gpt-5-image', 'gpt-5-image-mini', 'gpt-5.4-image-2', 'openai/gpt-5-image',
    ]) {
      expect(isChatSelectableModel(id), id).toBe(true);
    }
  });
});
