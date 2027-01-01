/**
 * useDictation — record a short mic clip and get back transcribed text.
 *
 * Captures raw PCM via the Web Audio API (NOT MediaRecorder) and encodes it as
 * WAV in-browser, then POSTs to `/api/dictation/transcribe` for local Whisper
 * transcription. The Web-Audio-to-WAV path is deliberate: MediaRecorder emits
 * Opus/WebM, which the server-side decoder (symphonia) does not reliably
 * decode, whereas WAV is universally decodable. The transcript is handed back
 * through `onText` so a caller (e.g. the Notes composer) can append it.
 *
 * A 503 from the endpoint means dictation isn't set up on this install (no
 * local model configured); it surfaces as `error` for the caller to show,
 * rather than throwing the whole surface into a broken state.
 *
 * The audio is kept until its words have been handed to `onText`. A failure
 * leaves the state `unsent`, and only `retry` or `discard` lead out of it. It
 * is kept in memory: it goes when the caller unmounts.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../lib/api';
import { emitActivity } from '../lib/emitActivity';

/** `error`: nothing was recorded. `unsent`: a recording waits for `retry` or `discard`. */
export type DictationState = 'idle' | 'recording' | 'transcribing' | 'error' | 'unsent';

/** The daemon refuses audio above 25 MiB (`MAX_AUDIO_SIZE` in goose-server's
 *  `routes/dictation.rs`), so a longer recording goes out in parts below that. */
export const MAX_PART_BYTES = 24 * 1024 * 1024;

const WAV_HEADER_BYTES = 44;

/** One upload. `text` is null until the daemon has answered for it. */
interface Part { wav: Blob; text: string | null }

export function useDictation(onText: (text: string) => void, maxPartBytes = MAX_PART_BYTES) {
  const [state, setState] = useState<DictationState>('idle');
  const [error, setError] = useState<string | null>(null);

  const ctxRef = useRef<AudioContext | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const procRef = useRef<ScriptProcessorNode | null>(null);
  const chunksRef = useRef<Float32Array[]>([]);
  const rateRef = useRef<number>(16000);
  /** The stopped recording, until its words are delivered or it is discarded. */
  const unsentRef = useRef<Part[] | null>(null);
  /** A start or an upload is under way. `state` lags behind a double click. */
  const busyRef = useRef(false);
  const mountedRef = useRef(true);

  const teardown = useCallback(() => {
    try { procRef.current?.disconnect(); } catch { /* already gone */ }
    streamRef.current?.getTracks().forEach(t => t.stop());
    const ctx = ctxRef.current;
    if (ctx && ctx.state !== 'closed') void ctx.close();
    procRef.current = null;
    ctxRef.current = null;
    streamRef.current = null;
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      teardown();
    };
  }, [teardown]);

  const start = useCallback(async () => {
    if (busyRef.current || streamRef.current || unsentRef.current) return;
    busyRef.current = true;
    setError(null);
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      // Unmounted while the permission prompt was open.
      if (!mountedRef.current) {
        stream.getTracks().forEach(t => t.stop());
        return;
      }
      streamRef.current = stream;
      // 16 kHz is what the model hears and keeps the upload small; fall back to
      // the device's rate if the webview refuses it. The WAV header always
      // carries the real rate, so either way decodes correctly.
      let ctx: AudioContext;
      try { ctx = new AudioContext({ sampleRate: 16000 }); } catch { ctx = new AudioContext(); }
      ctxRef.current = ctx;
      rateRef.current = ctx.sampleRate;
      const source = ctx.createMediaStreamSource(stream);
      // ScriptProcessorNode is deprecated but universally available in the
      // desktop webview and needs no worklet-module loading — the right
      // trade-off for a short push-to-dictate capture.
      const proc = ctx.createScriptProcessor(4096, 1, 1);
      procRef.current = proc;
      chunksRef.current = [];
      proc.onaudioprocess = (e: AudioProcessingEvent) => {
        chunksRef.current.push(new Float32Array(e.inputBuffer.getChannelData(0)));
      };
      source.connect(proc);
      proc.connect(ctx.destination);
      setState('recording');
    } catch {
      teardown();
      if (!mountedRef.current) return;
      setError('Microphone access was blocked');
      setState('error');
    } finally {
      busyRef.current = false;
    }
  }, [teardown]);

  /** Upload what has no words yet, in order, then deliver the whole text once. */
  const send = useCallback(async () => {
    const parts = unsentRef.current;
    if (!parts || busyRef.current) return;
    busyRef.current = true;
    setError(null);
    setState('transcribing');
    try {
      for (const part of parts) {
        if (part.text !== null) continue;
        const { text } = await api.transcribeAudio(part.wav);
        if (!mountedRef.current) return;
        part.text = text.trim();
      }
      const words = parts.map(p => p.text).filter(Boolean).join(' ');
      if (!words) {
        // Nothing was understood, so a retry has to send all of it again.
        for (const part of parts) part.text = null;
        throw new Error("Didn't catch anything");
      }
      onText(words);
      unsentRef.current = null;
      // Genuine voice usage — report engagement so the coach stops offering to
      // teach dictation. No transcript in the payload: the text reaches Brain
      // via the resulting chat/notes turn; this signal is usage-only.
      emitActivity('dictation_completed', 'voice', { char_count: words.length });
      setState('idle');
    } catch (e) {
      if (!mountedRef.current) return;
      setError((e instanceof Error ? e.message : '') || 'Transcription failed');
      setState('unsent');
    } finally {
      busyRef.current = false;
    }
  }, [onText]);

  const stop = useCallback(async () => {
    if (!streamRef.current) return;
    const chunks = chunksRef.current;
    const rate = rateRef.current;
    chunksRef.current = [];
    teardown();

    const parts = wavParts(chunks, rate, maxPartBytes);
    if (parts.length === 0) { setState('idle'); return; }
    unsentRef.current = parts;
    await send();
  }, [teardown, send, maxPartBytes]);

  /** Throw the unsent recording away. */
  const discard = useCallback(() => {
    if (!unsentRef.current || busyRef.current) return;
    unsentRef.current = null;
    setError(null);
    setState('idle');
  }, []);

  /** Toggle: start when idle, stop+transcribe when recording. Does nothing
   *  while a recording is unsent: a new one would replace it. */
  const toggle = useCallback(() => {
    if (state === 'recording') void stop();
    else if (state === 'idle' || state === 'error') void start();
  }, [state, start, stop]);

  return { state, error, toggle, retry: send, discard };
}

/** One recording as WAV files of at most `maxBytes` each, in order. */
function wavParts(chunks: Float32Array[], rate: number, maxBytes: number): Part[] {
  const merged = new Float32Array(chunks.reduce((n, c) => n + c.length, 0));
  let off = 0;
  for (const c of chunks) { merged.set(c, off); off += c.length; }

  const perPart = Math.max(1, Math.floor((maxBytes - WAV_HEADER_BYTES) / 2));
  const parts: Part[] = [];
  for (let at = 0; at < merged.length; at += perPart) {
    const wav = encodeWav(merged.subarray(at, at + perPart), rate);
    parts.push({ wav: new Blob([wav], { type: 'audio/wav' }), text: null });
  }
  return parts;
}

/** Encode mono Float32 PCM `[-1, 1]` as a 16-bit PCM WAV. Exported for the
 *  chunked meeting-dictation variant (useMeetingDictation). */
export function encodeWav(samples: Float32Array, sampleRate: number): ArrayBuffer {
  const buffer = new ArrayBuffer(WAV_HEADER_BYTES + samples.length * 2);
  const view = new DataView(buffer);
  const writeStr = (off: number, s: string) => {
    for (let i = 0; i < s.length; i++) view.setUint8(off + i, s.charCodeAt(i));
  };
  writeStr(0, 'RIFF');
  view.setUint32(4, 36 + samples.length * 2, true);
  writeStr(8, 'WAVE');
  writeStr(12, 'fmt ');
  view.setUint32(16, 16, true); // fmt chunk size
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true); // byte rate
  view.setUint16(32, 2, true); // block align
  view.setUint16(34, 16, true); // bits per sample
  writeStr(36, 'data');
  view.setUint32(40, samples.length * 2, true);
  let off = 44;
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]));
    view.setInt16(off, s < 0 ? s * 0x8000 : s * 0x7fff, true);
    off += 2;
  }
  return buffer;
}
