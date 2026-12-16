import { expect, it } from 'vitest';
import { programsReady, supportsParallelCompile } from './ForumProgramGate';

it('holds a frame while any program is still compiling and releases it when all are ready', () => {
  const programs = [{ isReady: () => true }, { isReady: () => false }];
  const gl = { info: { programs } } as never;
  expect(programsReady(gl)).toBe(false);
  programs[1] = { isReady: () => true };
  expect(programsReady(gl)).toBe(true);
});
it('never holds frames when the renderer cannot report program state', () => {
  expect(programsReady({ info: {} } as never)).toBe(true);
  expect(programsReady({ info: { programs: [{}] } } as never)).toBe(true);
  expect(supportsParallelCompile({ extensions: { has: () => false } } as never)).toBe(false);
  expect(supportsParallelCompile({ extensions: { has: (n: string) => n === 'KHR_parallel_shader_compile' } } as never)).toBe(true);
});
