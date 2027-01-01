/**
 * Local executor seam for one bounded two-device Mesh split inference job.
 *
 * This module deliberately provides types only. An absent executor means the
 * feature is unavailable; verified presence alone never starts inference.
 * The executor runs one 15-layer stage and receives activation/token transport
 * callbacks supplied by the verified room controller.
 */

export const MESH_SPLIT_MODEL = Object.freeze({
  modelId: 'mlx-community/SmolLM2-135M-Instruct',
  revision: '422de227b90002f443a21a58b1087f6ee7632731',
  manifestSha256: 'b10eb8615b8db89ccb99225bf48fe3cfe6c3d7dfe8f2e0bbcfcc736df5a7294b',
  layerCount: 30,
  hiddenSize: 576,
  activationDtype: 'bfloat16',
  activationBytesPerPosition: 1_152,
} as const);

export const MESH_SPLIT_LIMITS = Object.freeze({
  rankCount: 2,
  maxPromptTokens: 512,
  maxOutputTokens: 64,
  maxChunkPositions: 8,
  maxActivationBytes: 9_216,
  maxInFlightJobs: 1,
  jobTtlMs: 2 * 60_000,
} as const);

/** Optional lower caps use the same field and transport. Legacy peers require 64. */
export const MESH_OUTPUT_LIMITS = Object.freeze([16, 32, MESH_SPLIT_LIMITS.maxOutputTokens] as const);

export function isSplitOutputLimit(limit: unknown): limit is typeof MESH_OUTPUT_LIMITS[number] {
  return MESH_OUTPUT_LIMITS.some(value => value === limit);
}

export type MeshSplitRole = 'rank0' | 'rank1';

export interface MeshSplitModelPin {
  modelId: string;
  revision: string;
  manifestSha256: string;
}

export interface MeshSplitCapacity {
  maxPromptTokens: number;
  maxOutputTokens: number;
  maxChunkPositions: number;
  maxActivationBytes: number;
  maxInFlightJobs: number;
}

/**
 * A model description is not a claim that a job is running. Callers compare
 * every pin and capacity with the fixed protocol limits before admission.
 */
export interface MeshSplitExecutorDescription {
  model: MeshSplitModelPin;
  role: MeshSplitRole;
  capacity: MeshSplitCapacity;
}

export interface MeshSplitJob {
  jobId: string;
  model: typeof MESH_SPLIT_MODEL;
  role: MeshSplitRole;
  layerStart: 0 | 15;
  layerEndExclusive: 15 | 30;
  maxPromptTokens: number;
  maxOutputTokens: number;
  chunkPositions: 8;
  maxActivationBytes: 9_216;
  expiresAt: number;
}

/**
 * An activation frame is encoded as base64 in the room packet. With eight
 * BF16 positions it is 9,216 bytes (12,288 base64 characters), within the
 * bounded WebRTC control-message envelope. `returnToken` is false for
 * intermediate prefill chunks, true on final prefill and every decode step.
 */
export interface MeshSplitActivationFrame {
  sequence: number;
  phase: 'prefill' | 'decode';
  positionStart: number;
  positionCount: number;
  finalPrefill: boolean;
  returnToken: boolean;
  dtype: typeof MESH_SPLIT_MODEL.activationDtype;
  hiddenSize: typeof MESH_SPLIT_MODEL.hiddenSize;
  bytes: Uint8Array;
}

export interface MeshSplitTokenFrame {
  sequence: number;
  tokenId: number;
}

export type MeshSplitEndReason = 'complete' | 'cancelled' | 'rejected' | 'expired' | 'failed';

/** Data callbacks are bound by MeshRoomController to the current verified room. */
export interface MeshSplitTransport {
  sendActivation(frame: MeshSplitActivationFrame): Promise<void>;
  /** Null means a valid `complete` terminal frame; cancellation rejects via signal. */
  receiveActivation(signal: AbortSignal): Promise<MeshSplitActivationFrame | null>;
  sendToken(frame: MeshSplitTokenFrame): Promise<void>;
  receiveToken(signal: AbortSignal): Promise<MeshSplitTokenFrame>;
}

export interface MeshSplitExecutionResult {
  generatedTokens: number;
  /** Present only on rank 0; it decodes the IDs returned by rank 1 locally. */
  answer?: string;
}

/**
 * Application-provided implementation. It must describe the actual loaded
 * stage and enforce the exact model pin before executing. Implementations
 * must honor abort/cancel by releasing request KV/cache state. The room
 * controller owns the terminal packet and rank 1's clean end-of-stream.
 */
export interface MeshSplitExecutor {
  describe(): Promise<MeshSplitExecutorDescription | null>;
  runRank0(input: {
    job: MeshSplitJob;
    prompt: string;
    transport: MeshSplitTransport;
    signal: AbortSignal;
  }): Promise<MeshSplitExecutionResult>;
  runRank1(input: {
    job: MeshSplitJob;
    transport: MeshSplitTransport;
    signal: AbortSignal;
  }): Promise<MeshSplitExecutionResult>;
  cancel(jobId: string): Promise<void> | void;
}

/** The local runner reports the pin alone. If an offer also supplies
 * architecture fields, each must match the same fixed model. */
export function isPinnedMeshSplitModel(value: unknown): value is MeshSplitModelPin {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const pin = value as Record<string, unknown>;
  return pin.modelId === MESH_SPLIT_MODEL.modelId && pin.revision === MESH_SPLIT_MODEL.revision
    && pin.manifestSha256 === MESH_SPLIT_MODEL.manifestSha256
    && Object.keys(pin).every(key => Object.prototype.hasOwnProperty.call(MESH_SPLIT_MODEL, key)
      && pin[key] === MESH_SPLIT_MODEL[key as keyof typeof MESH_SPLIT_MODEL]);
}

export function isPinnedMeshSplitExecutor(
  description: MeshSplitExecutorDescription | null,
  requiredRole: MeshSplitRole,
): description is MeshSplitExecutorDescription {
  if (!description || (requiredRole !== 'rank0' && requiredRole !== 'rank1') || description.role !== requiredRole
      || !isPinnedMeshSplitModel(description.model) || !description.capacity) return false;
  const capacity = description.capacity;
  return Number.isSafeInteger(capacity.maxPromptTokens) && capacity.maxPromptTokens >= MESH_SPLIT_LIMITS.maxPromptTokens
    && Number.isSafeInteger(capacity.maxOutputTokens) && capacity.maxOutputTokens >= MESH_SPLIT_LIMITS.maxOutputTokens
    && Number.isSafeInteger(capacity.maxChunkPositions) && capacity.maxChunkPositions >= MESH_SPLIT_LIMITS.maxChunkPositions
    && Number.isSafeInteger(capacity.maxActivationBytes) && capacity.maxActivationBytes >= MESH_SPLIT_LIMITS.maxActivationBytes
    && Number.isSafeInteger(capacity.maxInFlightJobs) && capacity.maxInFlightJobs >= 1;
}
