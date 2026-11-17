/** @vitest-environment jsdom */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { getThemedColors } from '../../styles/tokens';
import { Button } from './Button';
import { findHitAreaConflicts } from './hitAreaGuard';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let container: HTMLDivElement;
beforeEach(() => { container = document.createElement('div'); document.body.append(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });
const colors = getThemedColors();

describe('hit-area guard (A6)', () => {
  it('fails an extended control beside a destructive one', () => {
    act(() => root.render(<div><Button colors={colors} size="small">Open</Button><Button colors={colors} size="small" aria-label="Remove bookmark">×</Button></div>));
    expect(findHitAreaConflicts(container)).toHaveLength(1);
  });
  it('fails a destructive data attribute too, and a text label like Discard', () => {
    act(() => root.render(<div><Button colors={colors} size="small">Keep</Button><Button colors={colors} size="small">Discard</Button></div>));
    expect(findHitAreaConflicts(container)).toHaveLength(1);
    act(() => root.render(<div><Button colors={colors} size="small">Keep</Button><Button colors={colors} size="small" data-destructive="">Wipe</Button></div>));
    expect(findHitAreaConflicts(container)).toHaveLength(1);
  });
  it('passes when either one opts out with hitArea="none"', () => {
    act(() => root.render(<div><Button colors={colors} size="small">Open</Button><Button colors={colors} size="small" hitArea="none" aria-label="Remove bookmark">×</Button></div>));
    expect(findHitAreaConflicts(container)).toEqual([]);
    act(() => root.render(<div><Button colors={colors} size="small" hitArea="none">Open</Button><Button colors={colors} size="small" aria-label="Remove bookmark">×</Button></div>));
    expect(findHitAreaConflicts(container)).toEqual([]);
  });
  it('passes full-size controls (no extension) and unrelated pairs', () => {
    act(() => root.render(<div><div><Button colors={colors} size="regular">Open</Button><Button colors={colors} size="regular">Delete</Button></div><div><Button colors={colors} size="small">A</Button><Button colors={colors} size="small">B</Button></div></div>));
    expect(findHitAreaConflicts(container)).toEqual([]);
  });
});
