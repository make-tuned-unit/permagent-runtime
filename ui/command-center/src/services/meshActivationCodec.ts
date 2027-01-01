import { MESH_SPLIT_LIMITS, MESH_SPLIT_MODEL } from './meshSplitExecutor';

// Each BF16 activation position is exactly 1,152 bytes, divisible by three.
// The runner and room use standard base64 with no padding or whitespace.
const position = MESH_SPLIT_MODEL.activationBytesPerPosition;
const encodedPosition = position / 3 * 4;

export function encodeActivation(bytes: Uint8Array): string {
  if (!bytes.length || bytes.length % position || bytes.length > MESH_SPLIT_LIMITS.maxActivationBytes) {
    throw new Error('Invalid activation size.');
  }
  const native = (bytes as Uint8Array & { toBase64?: () => string }).toBase64;
  if (native) return native.call(bytes);
  let binary = '';
  for (let i = 0; i < bytes.length; ++i) binary += String.fromCharCode(bytes[i]);
  return btoa(binary);
}

export function decodeActivation(value: string): Uint8Array {
  if (!value.length || value.length % encodedPosition || value.length > encodedPosition * MESH_SPLIT_LIMITS.maxChunkPositions
      || /[^A-Za-z0-9+/]/.test(value)) throw new Error('The stage returned a malformed activation encoding.');
  const Reader = Uint8Array as typeof Uint8Array & { fromBase64?: (input: string) => Uint8Array };
  if (Reader.fromBase64) return Reader.fromBase64(value);
  const binary = atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; ++i) bytes[i] = binary.charCodeAt(i);
  return bytes;
}
