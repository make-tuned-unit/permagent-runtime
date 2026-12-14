import { describe, expect, it } from 'vitest';
import { chooseDoneColumn, chooseReopenColumn, isTerminalColumn } from './api';

const col = (id: string, name: string, position: number, stateBinding: string | null = null) => ({ id, name, position, stateBinding });

describe('which column a ticked to-do moves to (the board\'s own terminal rule)', () => {
  it('prefers the column bound complete, whatever it is called', () => {
    expect(chooseDoneColumn([col('t', 'To do', 0), col('s', 'Shipped', 1, 'complete'), col('d', 'Done', 2)])).toBe('s');
  });
  it('else a column named done, complete or completed, by position', () => {
    expect(chooseDoneColumn([col('t', 'To do', 0), col('c', 'Completed', 2), col('d', 'Done', 1)])).toBe('d');
  });
  it('never ticks into a cancelled column, even when it comes first', () => {
    expect(chooseDoneColumn([col('x', 'Cancelled', 0), col('d', 'Done', 1)])).toBe('d');
    expect(chooseDoneColumn([col('x', 'Cancelled', 0, 'cancelled'), col('t', 'To do', 1)])).toBeUndefined();
  });
  it('says there is none when the board has no Done column', () => {
    expect(chooseDoneColumn([col('a', 'Backlog', 0), col('b', 'Doing', 1)])).toBeUndefined();
  });
  it('reopens into the first column that is not terminal, by position', () => {
    expect(chooseReopenColumn([col('d', 'Done', 0), col('b', 'Doing', 2), col('t', 'To do', 1)])).toBe('t');
    expect(chooseReopenColumn([col('s', 'Shipped', 0, 'complete'), col('t', 'Todo', 1)])).toBe('t');
  });
  it('terminal means a bound state or a terminal name', () => {
    expect(isTerminalColumn(col('a', 'Anything', 0, 'cancelled'))).toBe(true);
    expect(isTerminalColumn(col('a', 'canceled', 0))).toBe(true);
    expect(isTerminalColumn(col('a', 'Doing', 0))).toBe(false);
  });
});
