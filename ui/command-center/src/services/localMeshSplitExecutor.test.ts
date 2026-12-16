import { afterEach, describe, expect, it, vi } from 'vitest';
import { LocalMeshSplitExecutor } from './localMeshSplitExecutor';
import { MESH_SPLIT_MODEL, type MeshSplitJob, type MeshSplitTransport } from './meshSplitExecutor';

const base = 'http://127.0.0.1:39842';
function fixture() {
  const executor = new LocalMeshSplitExecutor(base, 'a'.repeat(43));
  const job: MeshSplitJob = {
    jobId: crypto.randomUUID(), role: 'rank1', model: MESH_SPLIT_MODEL, layerStart: 15, layerEndExclusive: 30,
    chunkPositions: 8, maxActivationBytes: 9216, maxPromptTokens: 512, maxOutputTokens: 64,
    expiresAt: Date.now() + 30_000,
  };
  const receiveActivation = vi.fn(async () => null);
  const transport: MeshSplitTransport = {
    receiveActivation, receiveToken: vi.fn(), sendActivation: vi.fn(), sendToken: vi.fn(),
  };
  const controller = new AbortController();
  const run = () => executor.runRank1({ job, signal: controller.signal, transport });
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  return { executor, job, run, controller, transport, receiveActivation, request };
}

function reply(data: unknown) {
  const body = JSON.stringify(data);
  return new Response(body, { headers: { 'Content-Length': String(body.length) } });
}

afterEach(() => vi.unstubAllGlobals());

describe('Local runner lifecycle', () => {
  it('discards a rank 0 answer if the room stops during cache release', async () => {
    const { request, job, executor, controller, transport } = fixture();
    request.mockResolvedValueOnce(reply({ ready: true }))
      .mockResolvedValueOnce(reply({ done: true, answer: 'late answer', generatedTokens: 1 }))
      .mockImplementationOnce(async () => {
        controller.abort();
        await Promise.resolve();
        return reply({ closed: true });
      });
    await expect(executor.runRank0({
      job: { ...job, role: 'rank0', layerStart: 0, layerEndExclusive: 15 },
      prompt: 'public input', transport, signal: controller.signal,
    })).rejects.toThrow(/cancelled/);
    expect(request).toHaveBeenCalledTimes(3);
  });

  it('requires a positive cache release acknowledgment before reporting success', async () => {
    const { request, run, job, executor } = fixture();
    request.mockResolvedValueOnce(reply({ ready: true })).mockResolvedValueOnce(reply({ closed: false }));
    await expect(run()).rejects.toThrow(/did not confirm cache release/);
    await executor.cancel(job.jobId);
    expect(request.mock.calls.map(([url]) => url)).toEqual([base + '/jobs', base + '/jobs/' + job.jobId + '/close']);
  });

  it('closes after a lost admission reply and retains the initial error if close fails too', async () => {
    const { request, run, job, receiveActivation } = fixture();
    request.mockRejectedValueOnce(new TypeError('offline')).mockRejectedValueOnce(new Error('close failed'));
    await expect(run()).rejects.toThrow(/stopped responding/);
    expect(receiveActivation).not.toHaveBeenCalled();
    expect(request.mock.calls[1][0]).toBe(base + '/jobs/' + job.jobId + '/close');
  });

  it('coalesces cancellation while starting and never steps a cancelled stage', async () => {
    const { request, run, executor, job, controller, receiveActivation } = fixture();
    let admit!: (response: Response) => void;
    request.mockReturnValueOnce(new Promise(resolve => { admit = resolve; })).mockResolvedValueOnce(reply({ closed: true }));
    const pending = run();
    controller.abort();
    await Promise.all([executor.cancel(job.jobId), executor.cancel(job.jobId)]);
    admit(reply({ ready: true }));
    await expect(pending).rejects.toThrow(/cancelled/);
    expect(request).toHaveBeenCalledTimes(2);
    expect(request.mock.calls[1][1]?.signal?.aborted).toBe(false);
    expect(receiveActivation).not.toHaveBeenCalled();
  });

  it('closes once per accepted job and ignores cancellation for unstarted offers', async () => {
    const { request, run, job, executor } = fixture();
    await executor.cancel(job.jobId);
    expect(request).not.toHaveBeenCalled();
    for (let i = 0; i < 2; i++) {
      job.jobId = crypto.randomUUID();
      request.mockResolvedValueOnce(reply({ ready: true })).mockResolvedValueOnce(reply({ closed: true }));
      await expect(run()).resolves.toEqual({ generatedTokens: 0 });
      await executor.cancel(job.jobId);
    }
    expect(request).toHaveBeenCalledTimes(4);
  });
});
