import type { Decision } from './types';

export function isMobileGate(d: Decision): boolean {
  const action = d.payload?.action_class;
  return d.kind === 'risk_gate' && (action === 'voice_project_work'
    || action === 'voice_project_audit' || action === 'voice_guard_fixes');
}

/** Never seed a chat, activity record, OS notification or persisted Undo with a hydrated title. */
export function safeHeadline(d: Decision, fallback = d.headline): string {
  return isMobileGate(d) ? 'Mobile request' : fallback;
}

const present = (value: unknown) => typeof value === 'string' && value.trim().length > 0;

/** Keep in sync with OpenDecision.canApprove on iOS. A stored work decision
 * is a placeholder until the daemon hydrates the owner's live preview. */
export function hasMobileScope(d: Decision): boolean {
  if (!isMobileGate(d) || d.tier !== 2 || d.status !== 'open' || !/^[A-Za-z0-9_-]+$/.test(d.id)
    || !present(d.headline) || !present(d.detail) || d.payload?.description !== d.detail) return false;
  if (d.payload.action_class !== 'voice_project_work') return present(d.project_id);
  const by = d.payload.requested_by;
  if (by !== 'paired_phone_request' && by !== 'paired_phone_voice') return false;
  if (d.project_id === null) return d.headline.startsWith('Create ') && d.detail.startsWith('Create project “');
  return present(d.project_id) && d.headline.startsWith('Update ') && d.detail.startsWith('Update project “');
}

function visible(element: HTMLElement): boolean {
  if (!element.isConnected || element.closest('[hidden], [inert], [aria-hidden="true"]')) return false;
  for (let node: HTMLElement | null = element; node; node = node.parentElement) {
    const style = getComputedStyle(node);
    if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse' || style.opacity === '0') return false;
  }
  return true;
}

function displayed(d: Decision, button: HTMLButtonElement): boolean {
  const doc = button.ownerDocument;
  const dialogs = [...doc.querySelectorAll<HTMLElement>('[role="dialog"][aria-modal="true"]')].filter(visible);
  const panel = button.closest('[role="dialog"]');
  const section = button.closest('[data-mobile-review]');
  const title = section?.querySelector('h2');
  const scope = section?.querySelector<HTMLElement>('[data-mobile-scope]');
  return !doc.hidden && !!panel && (!dialogs.length || dialogs[dialogs.length - 1].contains(button))
    && section?.getAttribute('data-mobile-review') === d.id && !!title && !!scope
    && title.textContent === d.headline && scope.textContent === d.detail
    && visible(button) && visible(title) && visible(scope);
}

/** Only the inline review button creates this one-shot, in-memory proof.
 * A saved hold, event, model suggestion or replayed JSON cannot carry it. */
export class MobileReview {
  readonly #preview: Decision;
  readonly #button: HTMLButtonElement;
  #used = false;

  private constructor(d: Decision, button: HTMLButtonElement) {
    this.#preview = { ...d, payload: { ...d.payload } };
    this.#button = button;
  }

  static begin(d: Decision, button: HTMLButtonElement): MobileReview | null {
    return hasMobileScope(d) && displayed(d, button) ? new MobileReview(d, button) : null;
  }

  get id(): string { return this.#preview.id; }

  consume(items: Decision[]): boolean {
    if (this.#used) return false;
    this.#used = true;
    const d = this.#preview;
    const same = Array.isArray(items) ? items.filter(row => row?.id === d.id) : [];
    const row = same[0];
    return same.length === 1 && hasMobileScope(row) && row.project_id === d.project_id
      && row.goal_id === d.goal_id && row.headline === d.headline && row.detail === d.detail
      && row.payload?.action_class === d.payload?.action_class
      && row.payload?.requested_by === d.payload?.requested_by && displayed(d, this.#button);
  }
}
