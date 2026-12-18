/** @vitest-environment jsdom
 *
 * A tool card parked for the owner's approval used to say "Approval requested"
 * with no way to answer, while the status pill said "not stuck". The card now
 * shows the reason and the exact action with Approve / Deny, answered through
 * the Decision Inbox route; the pill says the turn is waiting on the owner.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ToolResult } from './ToolResult';
import { ToolApprovalActions, ARM_DELAY_MS, sanitizeApprovalText, approvalTargetApp } from './ToolApprovalActions';
import { StreamingIndicator, WAITING_FOR_OWNER_LABEL, CONTINUING_DESKTOP_LABEL } from '../chat/StreamingIndicator';
import type { ToolCall } from '../../lib/store';
import type { Decision, DecisionsClient } from '../dashboard/decisions/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const flush = async () => { await act(async () => { await Promise.resolve(); await Promise.resolve(); }); };
const arm = async () => { await act(async () => { await new Promise(r => setTimeout(r, ARM_DELAY_MS + 60)); }); };

function decision(requestId: string): Decision {
  return {
    id: 'dec-1', kind: 'tool_approval', goal_id: null, project_id: null, tier: 2,
    headline: 'Permagent wants to press Delete in Notes', detail: '', status: 'open',
    payload: { request_id: requestId, session_id: 'sess-1', tool_name: 'desktop__desktop_click', arguments: { element_id: 'e12' } },
    rank: null, answer: null, answer_note: null, answer_choice_id: null, answer_input: null,
    acted_by: null, created_at: '2026-11-25T00:00:00Z', resolved_at: null,
  };
}

function fakeClient(over: Partial<Pick<DecisionsClient, 'list' | 'answer'>> = {}) {
  const answer = vi.fn(async () => ({ kind: 'answered', decision: decision('x'), effect: null, effect_error: null }) as never);
  const list = vi.fn(async () => ({ decisions: [decision('call-1')] }) as never);
  return { list, answer, ...over } as Pick<DecisionsClient, 'list' | 'answer'> & { answer: typeof answer; list: typeof list };
}

const call: ToolCall = {
  id: 'call-1', name: 'desktop__desktop_click', arguments: { element_id: 'e12' },
  live: true, awaitingApproval: true, approvalPrompt: 'Press "Delete" in Notes: this deletes a note.',
};

const q = (id: string) => container.querySelector(`[data-testid="${id}"]`) as HTMLButtonElement | null;

describe('ToolApprovalActions', () => {
  it('shows the reason, the exact action and Approve / Deny', async () => {
    const client = fakeClient();
    act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
    await flush();
    await arm();
    expect(q('tool-approval-reason')!.textContent).toContain('this deletes a note');
    expect(q('tool-approval-action')!.textContent).toContain('desktop click');
    expect(q('tool-approval-action')!.textContent).toContain('e12');
    expect(q('tool-approval-approve')!.disabled).toBe(false);
    expect(q('tool-approval-deny')!.disabled).toBe(false);
  });

  it('ignores clicks until 500 ms after it appears, never autofocuses, and Enter answers nothing', async () => {
    const client = fakeClient();
    act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
    await flush();
    expect(q('tool-approval-approve')!.disabled).toBe(true);
    await act(async () => { q('tool-approval-approve')!.click(); q('tool-approval-deny')!.click(); });
    expect(client.answer).not.toHaveBeenCalled();
    await arm();
    expect(q('tool-approval-approve')!.disabled).toBe(false);
    expect(document.activeElement === q('tool-approval-approve') || document.activeElement === q('tool-approval-deny')).toBe(false);
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true }));
    });
    expect(client.answer).not.toHaveBeenCalled();
  });

  it('does not match a request id from another session', async () => {
    vi.useFakeTimers();
    try {
      const client = fakeClient();
      act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="some-other-session" />); });
      for (let i = 0; i < 8; i++) { await act(async () => { await vi.advanceTimersByTimeAsync(1600); }); }
      expect(q('tool-approval-missing')).not.toBeNull();
      expect(client.answer).not.toHaveBeenCalled();
    } finally { vi.useRealTimers(); }
  });

  it('Approve and Deny carry equal visual weight', async () => {
    const client = fakeClient();
    act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
    await flush();
    expect(q('tool-approval-approve')!.className).toBe(q('tool-approval-deny')!.className);
  });

  it('cleans the reason: strips bidi, zero-width and control characters and caps the length', async () => {
    expect(sanitizeApprovalText('Press \u202eDelete\u202c in\u200b No\u0007tes\n\nnow', 300)).toBe('Press Delete in Notes now');
    expect(sanitizeApprovalText('x'.repeat(1000), 300).length).toBe(300);
    const client = fakeClient();
    const spoof: ToolCall = { ...call, approvalPrompt: 'Press "Cancel"\u202e in Notes \u0000' + 'y'.repeat(900) };
    act(() => { root.render(<ToolApprovalActions call={spoof} client={client} sessionId="sess-1" />); });
    await flush();
    const text = q('tool-approval-reason')!.textContent!;
    expect(text).not.toMatch(/[\u202e\u0000]/);
    expect(text.length).toBeLessThanOrEqual(300);
  });

  it('answers through the decision route: Approve sends approve, Deny sends reject', async () => {
    const client = fakeClient();
    act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
    await flush();
    await arm();
    await act(async () => { q('tool-approval-deny')!.click(); });
    await flush();
    expect(client.answer).toHaveBeenCalledTimes(1);
    expect(client.answer).toHaveBeenCalledWith('dec-1', { answer: 'reject' });
    expect(q('tool-approval-outcome')!.textContent).toContain('Denied');
    expect(q('tool-approval-approve')).toBeNull();
  });

  it('repeated clicks cause exactly one answer, even Approve then Deny', async () => {
    let release: (v: unknown) => void = () => {};
    const client = fakeClient({ answer: vi.fn(() => new Promise(r => { release = r; })) as never });
    act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
    await flush();
    await arm();
    const approve = q('tool-approval-approve')!;
    const deny = q('tool-approval-deny')!;
    await act(async () => { approve.click(); approve.click(); approve.click(); deny.click(); });
    expect(client.answer).toHaveBeenCalledTimes(1);
    expect(client.answer).toHaveBeenCalledWith('dec-1', { answer: 'approve' });
    await act(async () => { release({ kind: 'answered', decision: decision('x'), effect: null, effect_error: null }); });
    await flush();
    expect(q('tool-approval-outcome')!.textContent).toContain('Approved');
    expect(client.answer).toHaveBeenCalledTimes(1);
  });

  it('a failed answer says so and allows one more try', async () => {
    const answer = vi.fn()
      .mockRejectedValueOnce(new Error('offline'))
      .mockResolvedValueOnce({ kind: 'answered', decision: decision('x'), effect: null, effect_error: null });
    const client = fakeClient({ answer: answer as never });
    act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
    await flush();
    await arm();
    await act(async () => { q('tool-approval-approve')!.click(); });
    await flush();
    expect(q('tool-approval-error')!.textContent).toContain('did not go through');
    // The shared Button holds its pending phase for at least 700 ms.
    await act(async () => { await new Promise(r => setTimeout(r, 900)); });
    await act(async () => { q('tool-approval-approve')!.click(); });
    await flush();
    expect(answer).toHaveBeenCalledTimes(2);
    expect(q('tool-approval-outcome')!.textContent).toContain('Approved');
  });

  it('finds its decision among 11+ open items (the default page holds only 10)', async () => {
    const others = Array.from({ length: 14 }, (_, i) => ({ ...decision(`other-${i}`), id: `dec-other-${i}`, kind: 'risk_gate' }));
    const mine = decision('call-1');
    const list = vi.fn(async (opts?: { all?: boolean }) => (
      { decisions: opts?.all ? [...others, mine] : others.slice(0, 10) }) as never);
    const client = fakeClient({ list: list as never });
    act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
    await flush();
    await arm();
    expect(list).toHaveBeenCalledWith({ all: true });
    expect(q('tool-approval-missing')).toBeNull();
    expect(q('tool-approval-approve')!.disabled).toBe(false);
  });

  it('when no request is found it points to the Decision Inbox instead of dead buttons', async () => {
    vi.useFakeTimers();
    try {
      const client = fakeClient({ list: vi.fn(async () => ({ decisions: [] }) as never) });
      act(() => { root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />); });
      for (let i = 0; i < 8; i++) { await act(async () => { await vi.advanceTimersByTimeAsync(1600); }); }
      expect(q('tool-approval-missing')!.textContent).toContain('Decision Inbox');
      expect(q('tool-approval-approve')).toBeNull();
      expect(client.answer).not.toHaveBeenCalled();
    } finally { vi.useRealTimers(); }
  });
});

describe('ToolResult wiring', () => {
  it('a card parked for approval shows the controls; a running or finished card does not', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    act(() => { useCommandCenter.setState({ isStreaming: true } as never); });
    act(() => { root.render(<ToolResult call={call} activityId="m:call-1" />); });
    expect(container.textContent).toContain('Approval requested');
    expect(q('tool-approval')).not.toBeNull();
    act(() => { root.render(<ToolResult call={{ ...call, awaitingApproval: false }} activityId="m:call-1" />); });
    expect(q('tool-approval')).toBeNull();
    act(() => { root.render(<ToolResult call={{ ...call, result: 'ok', success: true }} activityId="m:call-1" />); });
    expect(q('tool-approval')).toBeNull();
    act(() => { useCommandCenter.setState({ isStreaming: false } as never); });
  });
});

describe('StreamingIndicator status', () => {
  const msg = (calls: ToolCall[]) => ({ id: 'live', role: 'assistant', content: '', timestamp: 't', tool_calls: calls });

  it('says "Waiting for you" while a call is parked on approval, never "not stuck"', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    vi.useFakeTimers();
    try {
      act(() => { useCommandCenter.setState({ chatMessages: [msg([call])] } as never); });
      act(() => { root.render(<StreamingIndicator />); });
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000); }); // past the "longer task" stage
      expect(container.textContent).toContain(WAITING_FOR_OWNER_LABEL);
      expect(container.textContent).toContain('approve or deny above');
      expect(container.textContent).not.toContain('not stuck');
      expect(container.querySelector('[role=status]')?.textContent).toBe(WAITING_FOR_OWNER_LABEL);
    } finally {
      vi.useRealTimers();
      act(() => { useCommandCenter.setState({ chatMessages: [] } as never); });
    }
  });

  it('only ticks while visible and keeps elapsed time out of the live status', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    vi.useFakeTimers();
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
    const visibility = (value: boolean) => act(() => {
      hidden.mockReturnValue(value);
      document.dispatchEvent(new Event('visibilitychange'));
    });
    try {
      act(() => { useCommandCenter.setState({ chatMessages: [] }); root.render(<StreamingIndicator />); });
      act(() => { vi.advanceTimersByTime(2000); });
      expect(container.textContent).toBe('Waiting for a reply');
      act(() => { vi.advanceTimersByTime(1000); });
      expect(container.textContent).toContain('3s');
      visibility(true);
      act(() => { vi.advanceTimersByTime(60_000); });
      expect(container.textContent).toContain('3s');
      expect(container.textContent).not.toContain('1m');
      visibility(false);
      expect(container.textContent).toContain('1m 3s');
      expect(container.querySelector('[role=status]')?.textContent).toBe('Waiting for a reply');
      act(() => root.render(null));
    } finally {
      hidden.mockRestore();
      vi.useRealTimers();
    }
  });

  it('describes a live tool without claiming progress', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    act(() => { useCommandCenter.setState({ chatMessages: [msg([{ ...call, awaitingApproval: false }])] } as never); });
    act(() => { root.render(<StreamingIndicator />); });
    expect(container.textContent).toContain('Waiting for a tool');
    expect(container.textContent).not.toContain('Waiting for you');
    act(() => { useCommandCenter.setState({ chatMessages: [] } as never); });
  });
});

describe('after Approve (R2)', () => {
  const desktopCall: ToolCall = { ...call, approvalPrompt: 'Press "Delete" in "Notes" (AXButton): this deletes a note.' };
  const msg = (calls: ToolCall[]) => ({ id: 'live', role: 'assistant', content: '', timestamp: 't', tool_calls: calls });

  it('a desktop call says to click back to the target app, never just "Continuing"', async () => {
    const client = fakeClient();
    act(() => { root.render(<ToolApprovalActions call={desktopCall} client={client} sessionId="sess-1" />); });
    await flush();
    await arm();
    await act(async () => { q('tool-approval-approve')!.click(); });
    await flush();
    const t = q('tool-approval-outcome')!.textContent!;
    expect(t).toContain('Approved — click back to Notes to continue');
    expect(t).not.toContain('Continuing');
  });

  it('falls back to "the app", and a non-desktop call keeps the plain copy', async () => {
    const client = fakeClient();
    act(() => { root.render(<ToolApprovalActions call={{ ...call, approvalPrompt: undefined }} client={client} sessionId="sess-1" />); });
    await flush();
    await arm();
    await act(async () => { q('tool-approval-approve')!.click(); });
    await flush();
    expect(q('tool-approval-outcome')!.textContent).toContain('click back to the app to continue');
    act(() => { root.unmount(); root = createRoot(container); });
    const shell: ToolCall = { id: 'call-1', name: 'developer__shell', arguments: {}, live: true, awaitingApproval: true };
    act(() => { root.render(<ToolApprovalActions call={shell} client={fakeClient()} sessionId="sess-1" />); });
    await flush();
    await arm();
    await act(async () => { q('tool-approval-approve')!.click(); });
    await flush();
    expect(q('tool-approval-outcome')!.textContent).toBe('Approved. Continuing.');
  });

  it('the target app comes from the reason\'s LAST in-"App" part, so a label cannot supply it', () => {
    expect(approvalTargetApp('Press "x in \\"Evil\\" (" in "Notes" (AXButton)')).toBe('Notes');
    expect(approvalTargetApp(undefined)).toBeNull();
    expect(approvalTargetApp('no app here')).toBeNull();
  });

  it('answering marks the call in the store; the pill stops saying Waiting for you', async () => {
    const { useCommandCenter } = await import('../../lib/store');
    act(() => { useCommandCenter.setState({ chatMessages: [msg([desktopCall])] } as never); });
    act(() => { root.render(<StreamingIndicator />); });
    expect(container.textContent).toContain(WAITING_FOR_OWNER_LABEL);
    act(() => { useCommandCenter.getState().markApprovalAnswered('call-1'); });
    expect(useCommandCenter.getState().chatMessages[0].tool_calls![0].approvalAnswered).toBe(true);
    expect(container.textContent).not.toContain('Waiting for you');
    expect(container.textContent).toContain(CONTINUING_DESKTOP_LABEL);
    // A non-desktop call, once answered, is just the normal working copy.
    act(() => { useCommandCenter.setState({ chatMessages: [msg([{ ...call, name: 'developer__shell', approvalAnswered: true }])] } as never); });
    expect(container.textContent).not.toContain('Waiting for you');
    expect(container.textContent).not.toContain(CONTINUING_DESKTOP_LABEL);
    expect(container.textContent).toContain('Waiting for a reply');
    act(() => { useCommandCenter.setState({ chatMessages: [] } as never); });
  });
});

it('disarms a reused card immediately when the active session changes', async () => {
  const client = fakeClient();
  act(() => root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />));
  await flush();
  await arm();
  expect(q('tool-approval-approve')!.disabled).toBe(false);
  act(() => root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-2" />));
  expect(q('tool-approval-approve')!.disabled).toBe(true);
  act(() => q('tool-approval-approve')!.click());
  expect(client.answer).not.toHaveBeenCalled();
});

it('lets the owner inspect the end of a long action before answering', async () => {
  const d = decision('call-1');
  d.payload = { ...d.payload as object, arguments: { text: 'x'.repeat(750) + ' final words' } };
  const client = fakeClient({ list: vi.fn(async () => ({ decisions: [d] })) as never });
  act(() => root.render(<ToolApprovalActions call={call} client={client} sessionId="sess-1" />));
  await flush();
  expect(q('tool-approval-action')!.textContent).not.toContain('final words');
  act(() => container.querySelector<HTMLButtonElement>('[aria-expanded=false]')!.click());
  expect(q('tool-approval-action')!.textContent).toContain('final words');
  expect(client.answer).not.toHaveBeenCalled();
});
