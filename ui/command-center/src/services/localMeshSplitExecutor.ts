import {
  isPinnedMeshSplitExecutor, MESH_SPLIT_LIMITS, MESH_SPLIT_MODEL,
  type MeshSplitActivationFrame, type MeshSplitExecutor, type MeshSplitExecutorDescription,
  type MeshSplitJob, type MeshSplitRole,
} from './meshSplitExecutor';

function wirePin() {
  const { modelId, revision, manifestSha256 } = MESH_SPLIT_MODEL;
  return { modelId, revision, manifestSha256 };
}

const encode = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes));

function readFrame(frame: unknown, seq: number): MeshSplitActivationFrame {
  if (!frame || typeof frame !== 'object' || Array.isArray(frame)) throw new Error('The local runner returned no activation.');
  const raw = frame as Record<string, unknown>;
  const count = raw.positionCount;
  if (raw.sequence !== seq || (raw.phase !== 'prefill' && raw.phase !== 'decode')
    || typeof raw.positionStart !== 'number' || !Number.isInteger(raw.positionStart) || raw.positionStart < 0
    || typeof count !== 'number' || !Number.isInteger(count) || count < 1 || count > MESH_SPLIT_LIMITS.maxChunkPositions
    || typeof raw.returnToken !== 'boolean' || typeof raw.finalPrefill !== 'boolean'
    || raw.hiddenSize !== 576 || raw.dtype !== 'bfloat16'
    || typeof raw.bytes !== 'string' || raw.bytes.length !== count * 1536) {
    throw new Error('The local runner returned an invalid activation.');
  }
  const bytes = Uint8Array.from(atob(raw.bytes), c => c.charCodeAt(0));
  if (bytes.length !== count * MESH_SPLIT_MODEL.activationBytesPerPosition) throw new Error('Incomplete activation.');
  return { sequence: seq, phase: raw.phase, positionStart: raw.positionStart, positionCount: count,
    finalPrefill: raw.finalPrefill, returnToken: raw.returnToken, dtype: 'bfloat16', hiddenSize: 576, bytes };
}

/** Address and code are supplied by this device's owner and kept only in this room's memory. */
export class LocalMeshSplitExecutor implements MeshSplitExecutor {
  private readonly base: string;
  constructor(address: string, private readonly code: string) {
    const url = new URL(address);
    if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || !url.port || url.username
        || url.password || url.pathname !== '/' || url.search || url.hash
        || !/^http:\/\/127\.0\.0\.1:[1-9][0-9]{0,4}\/?$/.test(address.trim())) {
      throw new Error('Enter the 127.0.0.1 address printed by this device’s runner.');
    }
    if (!/^[A-Za-z0-9_-]{43}$/.test(code)) throw new Error('Enter the connection code printed by the runner.');
    this.base = url.origin;
  }

  private async call(path: string, body: unknown, signal?: AbortSignal): Promise<Record<string, unknown>> {
    const controller = new AbortController();
    const abort = () => controller.abort();
    if (signal?.aborted) abort();
    signal?.addEventListener('abort', abort, { once: true });
    const timeout = setTimeout(abort, 8000);
    try {
      const response = await fetch(this.base + path, {
        method: 'POST', headers: { Authorization: 'Bearer ' + this.code, 'Content-Type': 'application/json' },
        body: JSON.stringify(body), redirect: 'error', credentials: 'omit', cache: 'no-store',
        referrerPolicy: 'no-referrer', signal: controller.signal,
      });
      const size = Number(response.headers.get('Content-Length'));
      if (!Number.isSafeInteger(size) || size <= 0 || size > 24576 || !response.body) throw new Error('Invalid local runner response.');
      const reader = response.body.getReader();
      const buffer = new Uint8Array(size);
      let used = 0;
      try {
        for (;;) {
          const part = await reader.read();
          if (part.done) break;
          if (used + part.value.length > size) throw new Error('Runner response exceeded the allowed size.');
          buffer.set(part.value, used);
          used += part.value.length;
        }
      } finally {
        if (used !== size) void reader.cancel().catch(() => {});
        reader.releaseLock();
      }
      if (used !== size) throw new Error('Incomplete local runner response.');
      const json = JSON.parse(new TextDecoder().decode(buffer));
      if (!response.ok) throw new Error(typeof json?.error === 'string' ? json.error.slice(0, 180) : 'The local runner declined this request.');
      if (!json || typeof json !== 'object' || Array.isArray(json)) throw new Error('Invalid local runner response.');
      return json;
    } catch (error) {
      if (signal?.aborted) throw new Error('The split job was cancelled.');
      if (controller.signal.aborted || error instanceof TypeError) {
        throw new Error('The runner on this Mac stopped responding. Check the runner window and reconnect it.');
      }
      if (error instanceof SyntaxError) throw new Error('The runner returned an unreadable response. Restart the local runner.');
      throw error;
    } finally {
      clearTimeout(timeout);
      signal?.removeEventListener('abort', abort);
    }
  }

  async describe(): Promise<MeshSplitExecutorDescription | null> {
    const raw = await this.call('/describe', {});
    if ((raw.role !== 'rank0' && raw.role !== 'rank1') || !raw.model || !raw.capacity) return null;
    const description = raw as unknown as MeshSplitExecutorDescription;
    return isPinnedMeshSplitExecutor(description, raw.role) ? description : null;
  }

  private async start(job: MeshSplitJob, role: MeshSplitRole, signal: AbortSignal, prompt?: string) {
    if (job.role !== role || !/^[0-9a-f-]{36}$/.test(job.jobId)) throw new Error('Invalid Mesh stage assignment.');
    const result = await this.call('/jobs', { jobId: job.jobId, model: wirePin(), role, expiresAt: job.expiresAt,
      maxPromptTokens: job.maxPromptTokens, maxOutputTokens: job.maxOutputTokens, ...(prompt === undefined ? {} : { prompt }) }, signal);
    if (result.ready !== true) throw new Error('Local stage did not accept this job.');
  }

  async runRank0({ job, prompt, transport, signal }: Parameters<MeshSplitExecutor['runRank0']>[0]) {
    await this.start(job, 'rank0', signal, prompt);
    try {
      let tokenId: number | undefined;
      for (let sequence = 0; sequence <= job.maxPromptTokens + job.maxOutputTokens; sequence++) {
        const response = await this.call('/jobs/' + job.jobId + '/step', { sequence, tokenId }, signal);
        if (response.done === true) {
          if (typeof response.answer !== 'string' || typeof response.generatedTokens !== 'number'
              || !Number.isInteger(response.generatedTokens) || response.generatedTokens < 0
              || response.generatedTokens > job.maxOutputTokens) throw new Error('Invalid local completion.');
          return { answer: response.answer, generatedTokens: response.generatedTokens };
        }
        const frame = readFrame(response.frame, sequence);
        await transport.sendActivation(frame);
        tokenId = undefined;
        if (frame.returnToken) {
          const returned = await transport.receiveToken(signal);
          if (returned.sequence !== sequence) throw new Error('Token from a different generation step.');
          tokenId = returned.tokenId;
        }
      }
      throw new Error('The split job reached its step budget.');
    } finally {
      await this.cancel(job.jobId);
    }
  }

  async runRank1({ job, transport, signal }: Parameters<MeshSplitExecutor['runRank1']>[0]) {
    await this.start(job, 'rank1', signal);
    let generatedTokens = 0;
    try {
      for (;;) {
        const frame = await transport.receiveActivation(signal);
        if (!frame) return { generatedTokens };
        const response = await this.call('/jobs/' + job.jobId + '/step', { ...frame, bytes: encode(frame.bytes) }, signal);
        if (frame.returnToken) {
          if (response.sequence !== frame.sequence || typeof response.tokenId !== 'number' || !Number.isInteger(response.tokenId)
              || response.tokenId < 0 || response.tokenId >= 49152) throw new Error('Invalid local token result.');
          await transport.sendToken({ sequence: frame.sequence, tokenId: response.tokenId });
          generatedTokens++;
        } else if (response.accepted !== true) throw new Error('Local stage did not accept this prefill chunk.');
      }
    } finally {
      await this.cancel(job.jobId);
    }
  }

  async cancel(jobId: string) {
    if (/^[0-9a-f-]{36}$/.test(jobId)) {
      // A stopped runner releases its own memory. A live runner also enforces the original lease deadline.
      await this.call('/jobs/' + jobId + '/close', {}).catch(() => {});
    }
  }
}
